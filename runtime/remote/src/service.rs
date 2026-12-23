//! 目标 Node 的远程入口：入站校验（会话绑定 → 签名 → 期限 → 重放 → 契约摘要 →
//! 衰减预检）→ 构造 `InvocationRequest` → Kernel 执行 → 签名结果回传。
//!
//! 安全边界：
//! - 身份只来自 `SessionView.peer`（m3-session 握手验证结果），绝不来自信封自称；
//! - 信封 `fromNode/toNode/sessionId/transcriptDigest` 必须与当前会话一致；
//! - 信封签名（Ed25519 抽象）必须由已认证对端密钥验证通过，signer 必须等于 fromNode；
//! - nonce 在 TTL 窗口内只能使用一次；deadline 已过的信封绝不进入 Kernel；
//! - 授权仍由 Kernel 内安装的 governance Authorizer（`GovernanceAuthorizer`）执行，
//!   principal 为 `VerifiedPeer::kernel_principal()`；远端不能自报 principal 或 Grant；
//! - 携带 `delegation` 时只做只读预检（ParentScope ⊆ 目标端的 Grant），真正扣额由 Kernel 一次完成。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use kitx_governance::{
    AuthorizationDecision, AuthorizeRequest, Authorizer as GovernanceAuthorizerApi, Effects,
    ResourceKind, ResourcePattern,
};
use kitx_kernel::{BindingRequest, CallControl, ErrorCode, InvocationRequest, Kernel};
use kitx_standard::json::JsonValue;

use crate::delegation::DelegationLedger;
use crate::envelope::{
    check_protocol, sign_cancel_ack, sign_result, verify_call_signature, verify_cancel_signature,
    RemoteCall, RemoteCancel, RemoteCancelAck, RemoteFailure, RemoteFrame, RemoteResult,
    REMOTE_PROTOCOL_VERSION,
};
use crate::error::RemoteError;
use crate::identity_bridge::SessionTrustCheck;
use crate::nonce::{NonceSource, OsNonceSource};
use crate::replay::ReplayBook;
use crate::resources::{
    sign_resource_read_response, verify_resource_read_signature, ResourceBytes,
    ResourceReadRequest, ResourceReadResponse, TMPFS_READ_CAPABILITY, TMPFS_READ_MAJOR,
};
use crate::scope::{preview_delegation, RemoteScope};
use crate::session::SessionView;
use crate::signing::{EnvelopeSigner, EnvelopeVerifier};
use crate::util::{base64url_encode, obj, u64_json};

/// 入站 requestId 最大长度。
pub const MAX_REQUEST_ID_LEN: usize = 128;
/// 入站 issuedAt 相对本机时钟的前向容差（时钟偏差）。
pub const CLOCK_SKEW_MS: i64 = 30_000;
/// 重放窗口 TTL 与容量。
pub const REPLAY_TTL_MS: i64 = 10 * 60 * 1000;
pub const REPLAY_CAPACITY: usize = 4096;

#[derive(Clone, Debug)]
struct InflightCall {
    session_id: String,
    caller_node: String,
    request_id: String,
    invocation_id: String,
    started_at_ms: i64,
}

/// 目标 Node 的远程服务。`Arc<RemoteService>` 可被 InMemory 传输或真实会话线程共享。
pub struct RemoteService {
    local_node_id: String,
    kernel: Arc<Kernel>,
    governance: Arc<GovernanceAuthorizerApi>,
    signer: Arc<dyn EnvelopeSigner>,
    verifier: Arc<dyn EnvelopeVerifier>,
    resources: Arc<ResourceBytes>,
    /// 每次 Call/Cancel/ResourceRead 前重验会话 peer 的 blocked/吊销（R2P1-01）。
    trust_check: Arc<dyn SessionTrustCheck>,
    replay: Mutex<ReplayBook>,
    /// P1-04（第二轮）：目标端签发并保存的不可变 delegation 票与累计余额（按 ticket id）。
    delegations: Mutex<DelegationLedger>,
    inflight: Mutex<HashMap<String, InflightCall>>,
}

impl RemoteService {
    pub fn new(
        local_node_id: impl Into<String>,
        kernel: Arc<Kernel>,
        governance: Arc<GovernanceAuthorizerApi>,
        signer: Arc<dyn EnvelopeSigner>,
        verifier: Arc<dyn EnvelopeVerifier>,
        resources: Arc<ResourceBytes>,
        trust_check: Arc<dyn SessionTrustCheck>,
    ) -> Self {
        Self {
            local_node_id: local_node_id.into(),
            kernel,
            governance,
            signer,
            verifier,
            resources,
            trust_check,
            replay: Mutex::new(ReplayBook::new(REPLAY_TTL_MS, REPLAY_CAPACITY)),
            delegations: Mutex::new(DelegationLedger::new()),
            inflight: Mutex::new(HashMap::new()),
        }
    }

    pub fn local_node_id(&self) -> &str {
        &self.local_node_id
    }

    pub fn kernel(&self) -> &Arc<Kernel> {
        &self.kernel
    }

    pub fn governance(&self) -> &Arc<GovernanceAuthorizerApi> {
        &self.governance
    }

    pub fn resources(&self) -> &Arc<ResourceBytes> {
        &self.resources
    }

    pub fn inflight_len(&self) -> usize {
        self.inflight
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }

    pub fn replay_len(&self) -> usize {
        self.replay
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }

    /// 目标端受信控制面签发不可变 delegation 票（P1-04 第二轮）。
    ///
    /// **不是远程可调用能力**：只能在本地 Node/已授权父调用的控制上下文中调用；远程信封不能
    /// 自报 remaining 或伪造 ticket。票内容（allowedCapabilities/major/resources/expiresAt）与
    /// 初始余额在此固定；返回带 `grant_id = ticket_id` 的 scope 副本（供调用方随后放进信封）。
    /// ticket id 由 CSPRNG 生成；同一 ticket 的余额跨 session 累计，不随新 session 重置。
    pub fn issue_delegation_ticket(
        &self,
        subject_node: &str,
        scope: &RemoteScope,
        now_ms: i64,
    ) -> Result<RemoteScope, RemoteError> {
        scope.validate()?;
        if scope.grant_id.is_some() {
            return Err(RemoteError::invalid_argument(
                "the scope passed to issue_delegation_ticket must not already carry a ticket id",
            ));
        }
        let nonce = OsNonceSource::new().next_nonce()?;
        let ticket_id = format!("dlg-{nonce}");
        let mut ledger = self
            .delegations
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        ledger.issue(&ticket_id, subject_node, scope, now_ms)
    }

    /// 当前目标端保存的 delegation ticket 数（诊断/测试）。
    pub fn delegation_len(&self) -> usize {
        self.delegations
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }

    /// 某 ticket 的剩余调用额度（诊断/测试；不存在 → None）。
    pub fn delegation_remaining_calls(&self, ticket_id: &str) -> Option<u64> {
        self.delegations
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remaining_calls(ticket_id)
    }

    /// 某 ticket 的剩余字节额度（诊断/测试；不存在 → None）。
    pub fn delegation_remaining_bytes(&self, ticket_id: &str) -> Option<u64> {
        self.delegations
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remaining_bytes(ticket_id)
    }

    /// 处理一帧入站请求。Call 的失败也包装为签名 `RemoteResult`（嵌入标准错误对象）；
    /// Cancel / ResourceRead 的失败用通用 `RemoteFrame::Failure` 返回。
    pub fn handle(
        &self,
        frame: RemoteFrame,
        session: &SessionView,
        now_ms: i64,
    ) -> Result<RemoteFrame, RemoteError> {
        match frame {
            RemoteFrame::Call(call) => Ok(RemoteFrame::Result(
                self.handle_call(call, session, now_ms)?,
            )),
            RemoteFrame::Cancel(cancel) => {
                let request_id = cancel.request_id.clone();
                let nonce = cancel.nonce.clone();
                match self.handle_cancel(cancel, session, now_ms) {
                    Ok(ack) => Ok(RemoteFrame::CancelAck(ack)),
                    Err(error) => Ok(RemoteFrame::Failure(self.failure_frame(
                        session,
                        &request_id,
                        Some(&nonce),
                        error,
                    ))),
                }
            }
            RemoteFrame::ResourceRead(request) => {
                let request_id = request.request_id.clone();
                let nonce = request.nonce.clone();
                match self.handle_resource_read(request, session, now_ms) {
                    Ok(response) => Ok(RemoteFrame::ResourceChunk(response)),
                    Err(error) => Ok(RemoteFrame::Failure(self.failure_frame(
                        session,
                        &request_id,
                        Some(&nonce),
                        error,
                    ))),
                }
            }
            _ => Err(RemoteError::protocol(
                "unexpected_frame",
                "the remote service only accepts call/cancel/resourceRead frames",
            )),
        }
    }

    fn failure_frame(
        &self,
        session: &SessionView,
        request_id: &str,
        request_nonce: Option<&str>,
        error: RemoteError,
    ) -> RemoteFailure {
        RemoteFailure {
            protocol: REMOTE_PROTOCOL_VERSION,
            request_id: request_id.to_string(),
            from_node: session.local_node_id.clone(),
            to_node: session.peer.node_id.clone(),
            session_id: session.peer.session_id.clone(),
            transcript_digest: session.peer.transcript_digest.clone(),
            request_nonce: request_nonce.map(|nonce| nonce.to_string()),
            error,
        }
    }

    fn handle_call(
        &self,
        call: RemoteCall,
        session: &SessionView,
        now_ms: i64,
    ) -> Result<RemoteResult, RemoteError> {
        match self.process_call(&call, session, now_ms) {
            Ok(result) => sign_result(result, self.signer.as_ref()),
            Err(error) => {
                let failed = self.failed_result(&call, error, session);
                sign_result(failed, self.signer.as_ref())
            }
        }
    }

    fn failed_result(
        &self,
        call: &RemoteCall,
        error: RemoteError,
        session: &SessionView,
    ) -> RemoteResult {
        let status = kitx_kernel::status_for_error_code(error.code).as_str();
        let result = obj(vec![
            ("protocol", u64_json(1)),
            ("id", JsonValue::String(call.request_id.clone())),
            (
                "invocationId",
                JsonValue::String(call.invocation_id.clone()),
            ),
            ("status", JsonValue::String(status.to_string())),
            ("error", error.to_error_object().to_json()),
            ("replayed", JsonValue::Bool(false)),
        ]);
        RemoteResult {
            protocol: REMOTE_PROTOCOL_VERSION,
            request_id: call.request_id.clone(),
            invocation_id: call.invocation_id.clone(),
            from_node: session.local_node_id.clone(),
            to_node: call.from_node.clone(),
            session_id: session.peer.session_id.clone(),
            transcript_digest: session.peer.transcript_digest.clone(),
            request_nonce: call.nonce.clone(),
            result,
            signature: None,
        }
    }

    fn process_call(
        &self,
        call: &RemoteCall,
        session: &SessionView,
        now_ms: i64,
    ) -> Result<RemoteResult, RemoteError> {
        check_protocol(call.protocol)?;
        check_session_binding(
            session,
            &call.from_node,
            &call.to_node,
            &call.session_id,
            &call.transcript_digest,
            now_ms,
        )?;
        self.trust_check.check_session_peer(&session.peer, now_ms)?;
        verify_call_signature(
            self.verifier.as_ref(),
            call,
            &session.peer.signing_public_key,
        )?;
        check_envelope_times(call.issued_at_unix_ms, call.deadline_unix_ms, now_ms)?;
        check_request_id(&call.request_id)?;
        if !kitx_kernel::is_valid_invocation_id(&call.invocation_id) {
            return Err(RemoteError::invalid_argument(
                "invocationId must have the kitx invocation id shape (inv- + 26 Crockford base32 chars)",
            ));
        }
        {
            let mut replay = self
                .replay
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            replay.check_and_insert(&call.from_node, &call.session_id, &call.nonce, now_ms)?;
        }
        let Some(contract) = self.kernel.contract(&call.capability, call.major) else {
            return Err(RemoteError::new(
                ErrorCode::CAPABILITY_UNAVAILABLE,
                format!(
                    "no contract is registered for {}@{} on this node",
                    call.capability, call.major
                ),
            ));
        };
        if let Some(expected) = &call.contract_digest {
            if expected != &contract.digest {
                return Err(RemoteError::new(
                    ErrorCode::CONTRACT_MISMATCH,
                    format!(
                        "contract digest mismatch for {}@{}: the caller pinned a different revision",
                        call.capability, call.major
                    ),
                ));
            }
        }
        if let Some(delegation) = &call.delegation {
            // P1-04（第二轮）：只接受目标端签发、绑定 subject 且不可改写字段的 delegation 票；
            // 信封声明的剩余量不作为初始余额；同一 ticket 的余额跨 session 累计。
            let mut ledger = self
                .delegations
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let effective = ledger.prepare(&call.from_node, delegation, now_ms)?;
            preview_delegation(
                &self.governance,
                &contract,
                &session.peer,
                &effective,
                &call.budget,
                now_ms,
            )?;
            // preview 通过后按 ticket id 扣减（与 session 无关）；失败不扣减。
            let ticket_id = effective
                .grant_id
                .clone()
                .ok_or_else(|| RemoteError::internal("delegation ticket id is missing"))?;
            ledger.consume(&ticket_id, &call.budget)?;
            drop(ledger);
        }
        {
            let mut inflight = self
                .inflight
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if inflight.contains_key(&call.invocation_id) {
                return Err(RemoteError::invalid_argument(
                    "this invocationId is already in flight on the target node",
                ));
            }
            inflight.insert(
                call.invocation_id.clone(),
                InflightCall {
                    session_id: session.peer.session_id.clone(),
                    caller_node: call.from_node.clone(),
                    request_id: call.request_id.clone(),
                    invocation_id: call.invocation_id.clone(),
                    started_at_ms: now_ms,
                },
            );
        }
        let mut request = InvocationRequest::new(
            call.request_id.clone(),
            call.capability.clone(),
            call.major,
            call.input.clone(),
            session.peer.kernel_principal(),
        )
        .with_invocation_id(call.invocation_id.clone())
        .with_deadline_unix_ms(call.deadline_unix_ms)
        .with_budget(call.budget.to_kernel_budget())
        .with_binding(BindingRequest::compatible());
        if let Some(trace_id) = &call.trace_id {
            request = request.with_trace_id(trace_id.clone());
        }
        if let Some(idempotency_key) = &call.idempotency_key {
            request = request.with_idempotency_key(idempotency_key.clone());
        }
        if let Some(contract_digest) = &call.contract_digest {
            request = request.with_expected_contract_digest(contract_digest.clone());
        }
        let control = CallControl::new();
        let result = self.kernel.invoke(request, &control);
        {
            let mut inflight = self
                .inflight
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let owned_by_this_call = inflight
                .get(&call.invocation_id)
                .map(|entry| {
                    entry.session_id == session.peer.session_id
                        && entry.caller_node == call.from_node
                })
                .unwrap_or(false);
            if owned_by_this_call {
                inflight.remove(&call.invocation_id);
            }
        }
        Ok(RemoteResult {
            protocol: REMOTE_PROTOCOL_VERSION,
            request_id: call.request_id.clone(),
            invocation_id: call.invocation_id.clone(),
            from_node: session.local_node_id.clone(),
            to_node: call.from_node.clone(),
            session_id: session.peer.session_id.clone(),
            transcript_digest: session.peer.transcript_digest.clone(),
            request_nonce: call.nonce.clone(),
            result: result.to_wire_json(),
            signature: None,
        })
    }

    fn handle_cancel(
        &self,
        cancel: RemoteCancel,
        session: &SessionView,
        now_ms: i64,
    ) -> Result<RemoteCancelAck, RemoteError> {
        check_protocol(cancel.protocol)?;
        check_session_binding(
            session,
            &cancel.from_node,
            &cancel.to_node,
            &cancel.session_id,
            &cancel.transcript_digest,
            now_ms,
        )?;
        self.trust_check.check_session_peer(&session.peer, now_ms)?;
        verify_cancel_signature(
            self.verifier.as_ref(),
            &cancel,
            &session.peer.signing_public_key,
        )?;
        check_envelope_times(cancel.issued_at_unix_ms, cancel.deadline_unix_ms, now_ms)?;
        check_request_id(&cancel.request_id)?;
        if !kitx_kernel::is_valid_invocation_id(&cancel.invocation_id) {
            return Err(RemoteError::invalid_argument(
                "invocationId must have the kitx invocation id shape",
            ));
        }
        {
            let mut replay = self
                .replay
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            replay.check_and_insert(
                &cancel.from_node,
                &cancel.session_id,
                &cancel.nonce,
                now_ms,
            )?;
        }
        let owner = self
            .inflight
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&cancel.invocation_id)
            .cloned();
        let (cancelled, reason, status) = match owner {
            None => (false, "not_found".to_string(), None),
            Some(entry) => {
                if entry.session_id != session.peer.session_id
                    || entry.caller_node != cancel.from_node
                {
                    return Err(RemoteError::permission_denied(
                        "cancel_owner_mismatch",
                        "only the caller of an in-flight invocation may cancel it",
                    ));
                }
                let result = self.kernel.cancel(&cancel.invocation_id);
                (
                    result.cancelled,
                    result.reason.as_str().to_string(),
                    result.status.map(|status| status.as_str().to_string()),
                )
            }
        };
        let ack = RemoteCancelAck {
            protocol: REMOTE_PROTOCOL_VERSION,
            request_id: cancel.request_id.clone(),
            invocation_id: cancel.invocation_id.clone(),
            from_node: session.local_node_id.clone(),
            to_node: cancel.from_node.clone(),
            session_id: session.peer.session_id.clone(),
            transcript_digest: session.peer.transcript_digest.clone(),
            request_nonce: cancel.nonce.clone(),
            cancelled,
            reason,
            status,
            signature: None,
        };
        sign_cancel_ack(ack, self.signer.as_ref())
    }

    fn handle_resource_read(
        &self,
        request: ResourceReadRequest,
        session: &SessionView,
        now_ms: i64,
    ) -> Result<ResourceReadResponse, RemoteError> {
        check_protocol(request.protocol)?;
        check_session_binding(
            session,
            &request.from_node,
            &request.to_node,
            &request.session_id,
            &request.transcript_digest,
            now_ms,
        )?;
        self.trust_check.check_session_peer(&session.peer, now_ms)?;
        verify_resource_read_signature(
            self.verifier.as_ref(),
            &request,
            &session.peer.signing_public_key,
        )?;
        check_envelope_times(request.issued_at_unix_ms, request.deadline_unix_ms, now_ms)?;
        check_request_id(&request.request_id)?;
        if request.max_bytes == 0 {
            return Err(RemoteError::invalid_argument("maxBytes must be at least 1"));
        }
        {
            let mut replay = self
                .replay
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            replay.check_and_insert(
                &request.from_node,
                &request.session_id,
                &request.nonce,
                now_ms,
            )?;
        }
        let reference = &request.resource;
        if request.offset > reference.size {
            return Err(RemoteError::invalid_argument(
                "offset is beyond the resource size",
            ));
        }
        let remaining = reference.size - request.offset;
        let chunk_len = remaining.min(request.max_bytes as u64);
        if chunk_len == 0 {
            // 空资源：仍走一次授权并返回 done 的空块。
            // 不读取任何字节，但保持一致的授权/取消语义。
        }
        let owner_pattern =
            ResourcePattern::new(ResourceKind::Resource, reference.owner.account.clone())
                .map_err(RemoteError::from)?;
        let input_digest = crate::util::sha256_digest(
            format!(
                "{}:{}:{}:{}",
                reference.file_id, reference.revision, request.offset, chunk_len
            )
            .as_bytes(),
        );
        let authorize_request = AuthorizeRequest::new(
            session.peer.governance_principal(),
            TMPFS_READ_CAPABILITY.to_string(),
            TMPFS_READ_MAJOR,
        )
        .with_resources(vec![owner_pattern])
        .with_effects(Effects::Reads)
        .with_bytes(chunk_len)
        .with_input_digest(input_digest)
        .with_binding(format!(
            "remote:{}:{}",
            session.peer.session_id, session.peer.node_id
        ));
        let decision = self
            .governance
            .authorize(&authorize_request, now_ms)
            .map_err(RemoteError::from)?;
        let authorization = match decision {
            AuthorizationDecision::Allowed(authorization) => authorization,
            AuthorizationDecision::ApprovalRequired(challenge) => {
                let _ = self
                    .governance
                    .resolve_approval(&challenge.approval_id, false, now_ms);
                return Err(RemoteError::new(
                    ErrorCode::PERMISSION_APPROVAL_DENIED,
                    "resource read requires approval, which the M3 remote broker does not provide",
                ));
            }
        };
        let outcome: Result<ResourceReadResponse, RemoteError> = (|| {
            let bytes = self.resources.read_bytes(&request.resource, now_ms)?;
            let start = request.offset as usize;
            let end = start.saturating_add(chunk_len as usize);
            if end > bytes.len() {
                return Err(RemoteError::resource(
                    ErrorCode::RESOURCE_UNAVAILABLE,
                    "resource bytes length disagrees with the reference",
                ));
            }
            let slice = &bytes[start..end];
            let response = ResourceReadResponse {
                protocol: REMOTE_PROTOCOL_VERSION,
                request_id: request.request_id.clone(),
                from_node: session.local_node_id.clone(),
                to_node: request.from_node.clone(),
                session_id: session.peer.session_id.clone(),
                transcript_digest: session.peer.transcript_digest.clone(),
                request_nonce: request.nonce.clone(),
                resource: request.resource.clone(),
                offset: request.offset,
                total_size: reference.size,
                data: base64url_encode(slice),
                done: end == bytes.len(),
                signature: None,
            };
            sign_resource_read_response(response, self.signer.as_ref())
        })();
        let _completed = self.governance.complete(&authorization);
        outcome
    }
}

fn check_request_id(request_id: &str) -> Result<(), RemoteError> {
    if request_id.is_empty() || request_id.len() > MAX_REQUEST_ID_LEN {
        return Err(RemoteError::invalid_argument(format!(
            "requestId must be 1..={MAX_REQUEST_ID_LEN} bytes"
        )));
    }
    if request_id.chars().any(|ch| ch.is_control()) {
        return Err(RemoteError::invalid_argument(
            "requestId must not contain control characters",
        ));
    }
    Ok(())
}

fn check_session_binding(
    session: &SessionView,
    from_node: &str,
    to_node: &str,
    session_id: &str,
    transcript_digest: &str,
    now_ms: i64,
) -> Result<(), RemoteError> {
    if !session.is_valid_at(now_ms) {
        return Err(RemoteError::permission_denied(
            "session_expired",
            "the session or its peer certificate is no longer valid",
        ));
    }
    if from_node != session.peer.node_id {
        return Err(RemoteError::permission_denied(
            "peer_identity_mismatch",
            "envelope fromNode does not match the authenticated session peer",
        ));
    }
    if to_node != session.local_node_id {
        return Err(RemoteError::invalid(
            "wrong_target_node",
            "envelope toNode does not match this node",
        ));
    }
    if session_id != session.peer.session_id || transcript_digest != session.peer.transcript_digest
    {
        return Err(RemoteError::permission_denied(
            "session_binding_mismatch",
            "envelope sessionId/transcriptDigest does not match the current authenticated session",
        ));
    }
    Ok(())
}

fn check_envelope_times(
    issued_at_unix_ms: u64,
    deadline_unix_ms: u64,
    now_ms: i64,
) -> Result<(), RemoteError> {
    let now = now_ms as i128;
    if (deadline_unix_ms as i128) <= now {
        return Err(
            RemoteError::timed_out("remote envelope deadline has already passed")
                .with_reason("deadline_exceeded"),
        );
    }
    if issued_at_unix_ms > deadline_unix_ms {
        return Err(RemoteError::invalid_argument(
            "issuedAtUnixMs must not be after deadlineUnixMs",
        ));
    }
    if (issued_at_unix_ms as i128) > now + CLOCK_SKEW_MS as i128 {
        return Err(RemoteError::permission_denied(
            "clock_skew_exceeded",
            "envelope issuedAt lies too far in the future",
        ));
    }
    Ok(())
}
