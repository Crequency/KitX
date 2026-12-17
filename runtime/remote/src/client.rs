//! 调用方：能力路由结果 → 签名调用信封 → 传输交换 → 校验结果签名/绑定 → 返回。
//! 同时提供取消（Cancel → CancelAck）与分块资源下载（每帧独立签名 + 逐帧授权 + 完整摘要校验）。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use kitx_governance::ResourceRef;
use kitx_standard::json::JsonValue;

use crate::envelope::{
    check_protocol, sign_call, sign_cancel, verify_cancel_ack_signature, verify_result_signature,
    RemoteBudget, RemoteCall, RemoteCancel, RemoteCancelAck, RemoteFrame, RemoteResult,
    REMOTE_PROTOCOL_VERSION,
};
use crate::error::RemoteError;
use crate::nonce::{NonceSource, OsNonceSource};
use crate::resources::{
    sign_resource_read, verify_resource_bytes, verify_resource_read_response_signature,
    ResourceReadRequest, ResourceReadResponse,
};
use crate::session::SessionView;
use crate::signing::{EnvelopeSigner, EnvelopeVerifier};
use crate::transport::RemoteTransport;
use crate::util::is_lower_hex;

/// 一次远程调用的请求参数（路由结果 + 输入 + 预算/衰减）。
#[derive(Clone, Debug)]
pub struct CallRequest {
    pub target_node: String,
    pub capability: String,
    pub major: u32,
    pub input: JsonValue,
    pub timeout_ms: u64,
    pub contract_digest: Option<String>,
    pub budget: RemoteBudget,
    pub delegation: Option<crate::scope::RemoteScope>,
    pub idempotency_key: Option<String>,
    pub invocation_id: Option<String>,
    pub trace_id: Option<String>,
}

impl CallRequest {
    pub fn new(
        target_node: impl Into<String>,
        capability: impl Into<String>,
        major: u32,
        input: JsonValue,
        timeout_ms: u64,
    ) -> Self {
        Self {
            target_node: target_node.into(),
            capability: capability.into(),
            major,
            input,
            timeout_ms,
            contract_digest: None,
            budget: RemoteBudget::default(),
            delegation: None,
            idempotency_key: None,
            invocation_id: None,
            trace_id: None,
        }
    }

    pub fn with_contract_digest(mut self, digest: impl Into<String>) -> Self {
        self.contract_digest = Some(digest.into());
        self
    }

    pub fn with_budget(mut self, budget: RemoteBudget) -> Self {
        self.budget = budget;
        self
    }

    pub fn with_delegation(mut self, delegation: crate::scope::RemoteScope) -> Self {
        self.delegation = Some(delegation);
        self
    }

    pub fn with_idempotency_key(mut self, key: impl Into<String>) -> Self {
        self.idempotency_key = Some(key.into());
        self
    }

    pub fn with_invocation_id(mut self, invocation_id: impl Into<String>) -> Self {
        self.invocation_id = Some(invocation_id.into());
        self
    }

    pub fn with_trace_id(mut self, trace_id: impl Into<String>) -> Self {
        self.trace_id = Some(trace_id.into());
        self
    }
}

/// 远程调用客户端。每实例绑定一个传输（一条已认证会话/一个对端）与一个设备签名密钥。
/// nonce 由注入的 `NonceSource` 产生：`new` 默认 OS CSPRNG（`OsNonceSource`），
/// 重建 client 不会重置/复用 nonce；测试用 `with_nonce_source` 注入确定性源。
pub struct RemoteClient {
    transport: Arc<dyn RemoteTransport>,
    signer: Arc<dyn EnvelopeSigner>,
    verifier: Arc<dyn EnvelopeVerifier>,
    nonce_source: Arc<dyn NonceSource>,
    /// 只用于本端线程内的 requestId 序号（不是 nonce，不参与防重放安全属性）。
    request_counter: AtomicU64,
}

impl RemoteClient {
    /// 生产默认：nonce 来自 OS CSPRNG（kitx-network SoftwareCrypto → getrandom）。
    pub fn new(
        transport: Arc<dyn RemoteTransport>,
        signer: Arc<dyn EnvelopeSigner>,
        verifier: Arc<dyn EnvelopeVerifier>,
    ) -> Self {
        Self::with_nonce_source(transport, signer, verifier, Arc::new(OsNonceSource::new()))
    }

    /// 注入 nonce 源（单测可用确定性实现；生产必须传 CSPRNG 源）。
    pub fn with_nonce_source(
        transport: Arc<dyn RemoteTransport>,
        signer: Arc<dyn EnvelopeSigner>,
        verifier: Arc<dyn EnvelopeVerifier>,
        nonce_source: Arc<dyn NonceSource>,
    ) -> Self {
        Self {
            transport,
            signer,
            verifier,
            nonce_source,
            request_counter: AtomicU64::new(0),
        }
    }

    pub fn transport(&self) -> &Arc<dyn RemoteTransport> {
        &self.transport
    }

    pub fn nonce_source(&self) -> &Arc<dyn NonceSource> {
        &self.nonce_source
    }

    fn next_nonce(&self) -> Result<String, RemoteError> {
        let nonce = self.nonce_source.next_nonce()?;
        if !is_lower_hex(&nonce, crate::replay::NONCE_HEX_LEN) {
            return Err(RemoteError::internal(
                "NonceSource returned a nonce that is not 32 lowercase hex characters",
            ));
        }
        Ok(nonce)
    }

    /// 构造并签名一个调用信封（不发送）。单测可据此改写字段后重新 sign_call 做负例。
    pub fn build_call(
        &self,
        request: &CallRequest,
        now_ms: i64,
    ) -> Result<RemoteCall, RemoteError> {
        let session = self.transport.session().clone();
        if request.target_node != session.peer.node_id {
            return Err(RemoteError::invalid(
                "target_node_mismatch",
                "the current transport session is not with the requested target node",
            ));
        }
        if self.signer.node_id() != session.local_node_id {
            return Err(RemoteError::permission_denied(
                "signer_identity_mismatch",
                "the local signer node id does not match the session local node",
            ));
        }
        let sequence = self.request_counter.fetch_add(1, Ordering::Relaxed);
        let now_u64 = now_ms.max(0) as u64;
        let request_id = format!("rreq-{now_u64:x}-{sequence}");
        let invocation_id = request
            .invocation_id
            .clone()
            .unwrap_or_else(kitx_kernel::InvocationId::generate);
        let call = RemoteCall {
            protocol: REMOTE_PROTOCOL_VERSION,
            request_id,
            invocation_id,
            trace_id: request.trace_id.clone(),
            from_node: session.local_node_id.clone(),
            to_node: session.peer.node_id.clone(),
            session_id: session.peer.session_id.clone(),
            transcript_digest: session.peer.transcript_digest.clone(),
            capability: request.capability.clone(),
            major: request.major,
            contract_digest: request.contract_digest.clone(),
            input: request.input.clone(),
            deadline_unix_ms: now_u64.saturating_add(request.timeout_ms),
            issued_at_unix_ms: now_u64,
            nonce: self.next_nonce()?,
            budget: request.budget,
            delegation: request.delegation.clone(),
            idempotency_key: request.idempotency_key.clone(),
            signature: None,
        };
        sign_call(call, self.signer.as_ref())
    }

    /// 发起一次远程调用并返回已校验的结果信封。
    pub fn call(&self, request: &CallRequest, now_ms: i64) -> Result<RemoteResult, RemoteError> {
        let session = self.transport.session().clone();
        let signed = self.build_call(request, now_ms)?;
        let response = self
            .transport
            .exchange(RemoteFrame::Call(signed.clone()), now_ms)?;
        match response {
            RemoteFrame::Result(result) => {
                verify_result_for_call(&signed, &result, &session, self.verifier.as_ref())?;
                Ok(result)
            }
            RemoteFrame::Failure(failure) => Err(failure.error),
            _ => Err(RemoteError::protocol(
                "unexpected_frame",
                "expected a result frame from the remote callee",
            )),
        }
    }

    /// 发起远程取消（在同一会话上）。只为当前调用方持有的 in-flight invocation 生效。
    pub fn cancel(
        &self,
        invocation_id: &str,
        timeout_ms: u64,
        now_ms: i64,
    ) -> Result<RemoteCancelAck, RemoteError> {
        let session = self.transport.session().clone();
        let sequence = self.request_counter.fetch_add(1, Ordering::Relaxed);
        let now_u64 = now_ms.max(0) as u64;
        let cancel = RemoteCancel {
            protocol: REMOTE_PROTOCOL_VERSION,
            request_id: format!("rcancel-{now_u64:x}-{sequence}"),
            invocation_id: invocation_id.to_string(),
            from_node: session.local_node_id.clone(),
            to_node: session.peer.node_id.clone(),
            session_id: session.peer.session_id.clone(),
            transcript_digest: session.peer.transcript_digest.clone(),
            issued_at_unix_ms: now_u64,
            deadline_unix_ms: now_u64.saturating_add(timeout_ms),
            nonce: self.next_nonce()?,
            signature: None,
        };
        let signed = sign_cancel(cancel, self.signer.as_ref())?;
        let response = self
            .transport
            .exchange(RemoteFrame::Cancel(signed.clone()), now_ms)?;
        match response {
            RemoteFrame::CancelAck(ack) => {
                verify_cancel_ack_for_request(&signed, &ack, &session, self.verifier.as_ref())?;
                Ok(ack)
            }
            RemoteFrame::Failure(failure) => Err(failure.error),
            _ => Err(RemoteError::protocol(
                "unexpected_frame",
                "expected a cancelAck frame from the remote callee",
            )),
        }
    }

    /// 分块下载一个 ResourceRef 的完整内容并校验完整 SHA-256 / size。
    /// 每个分块请求都独立签名、独立授权（kitx.tmpfs.read@1），计入目标端 Grant 用量。
    pub fn download_resource(
        &self,
        reference: &ResourceRef,
        now_ms: i64,
        timeout_ms: u64,
        chunk_size: u32,
    ) -> Result<Vec<u8>, RemoteError> {
        reference.validate().map_err(RemoteError::from)?;
        if chunk_size == 0 {
            return Err(RemoteError::invalid_argument(
                "chunk_size must be at least 1",
            ));
        }
        let session = self.transport.session().clone();
        let now_u64 = now_ms.max(0) as u64;
        let mut offset = 0u64;
        let mut collected: Vec<u8> =
            Vec::with_capacity(reference.size.min(8 * 1024 * 1024) as usize);
        let mut done = reference.size == 0;
        let mut iterations: usize = 0;
        while !done {
            iterations += 1;
            if iterations > 100_000 {
                return Err(RemoteError::protocol(
                    "resource_chunk_limit",
                    "too many resource chunks; aborting",
                ));
            }
            let sequence = self.request_counter.fetch_add(1, Ordering::Relaxed);
            let request = ResourceReadRequest {
                protocol: REMOTE_PROTOCOL_VERSION,
                request_id: format!("rres-{now_u64:x}-{sequence}"),
                from_node: session.local_node_id.clone(),
                to_node: session.peer.node_id.clone(),
                session_id: session.peer.session_id.clone(),
                transcript_digest: session.peer.transcript_digest.clone(),
                resource: reference.clone(),
                offset,
                max_bytes: chunk_size,
                deadline_unix_ms: now_u64.saturating_add(timeout_ms),
                issued_at_unix_ms: now_u64,
                nonce: self.next_nonce()?,
                signature: None,
            };
            let signed = sign_resource_read(request, self.signer.as_ref())?;
            let response = self
                .transport
                .exchange(RemoteFrame::ResourceRead(signed.clone()), now_ms)?;
            match response {
                RemoteFrame::ResourceChunk(response) => {
                    verify_resource_response_for_request(
                        &signed,
                        &response,
                        &session,
                        self.verifier.as_ref(),
                    )?;
                    if response.total_size != reference.size {
                        return Err(RemoteError::protocol(
                            "resource_size_mismatch",
                            "resource chunk totalSize does not match the reference size",
                        ));
                    }
                    if response.offset != offset {
                        return Err(RemoteError::protocol(
                            "resource_offset_mismatch",
                            "resource chunk offset does not match the requested offset",
                        ));
                    }
                    let data = response.decoded_data()?;
                    if data.len() as u64 > chunk_size as u64 {
                        return Err(RemoteError::protocol(
                            "resource_chunk_too_large",
                            "resource chunk exceeds the requested maxBytes",
                        ));
                    }
                    if offset.saturating_add(data.len() as u64) > reference.size {
                        return Err(RemoteError::protocol(
                            "resource_chunk_overflow",
                            "resource chunk goes beyond the reference size",
                        ));
                    }
                    collected.extend_from_slice(&data);
                    offset += data.len() as u64;
                    done = response.done;
                    if done && offset != reference.size {
                        return Err(RemoteError::protocol(
                            "resource_incomplete",
                            "remote marked the resource done before all bytes arrived",
                        ));
                    }
                    if !done && data.is_empty() {
                        return Err(RemoteError::protocol(
                            "resource_stalled",
                            "remote returned an empty chunk without done=true",
                        ));
                    }
                }
                RemoteFrame::Failure(failure) => return Err(failure.error),
                _ => {
                    return Err(RemoteError::protocol(
                        "unexpected_frame",
                        "expected a resourceChunk frame from the remote owner",
                    ))
                }
            }
        }
        verify_resource_bytes(reference, &collected)?;
        Ok(collected)
    }
}

/// 校验 RemoteResult 是否绑定到本次调用（requestId/invocationId/nonce/session）并验证签名。
pub fn verify_result_for_call(
    call: &RemoteCall,
    result: &RemoteResult,
    session: &SessionView,
    verifier: &dyn EnvelopeVerifier,
) -> Result<(), RemoteError> {
    check_protocol(result.protocol)?;
    if result.from_node != session.peer.node_id || result.to_node != session.local_node_id {
        return Err(RemoteError::permission_denied(
            "result_addressing_mismatch",
            "result envelope is not addressed from the session peer to this node",
        ));
    }
    if result.session_id != call.session_id || result.transcript_digest != call.transcript_digest {
        return Err(RemoteError::permission_denied(
            "session_binding_mismatch",
            "result envelope session binding does not match the call",
        ));
    }
    if result.request_id != call.request_id
        || result.invocation_id != call.invocation_id
        || result.request_nonce != call.nonce
    {
        return Err(RemoteError::protocol(
            "result_correlation_mismatch",
            "result envelope does not match the requestId/invocationId/nonce of this call",
        ));
    }
    verify_result_signature(verifier, result, &session.peer.signing_public_key)
}

/// 校验 CancelAck 与取消请求绑定并验证签名。
pub fn verify_cancel_ack_for_request(
    cancel: &RemoteCancel,
    ack: &RemoteCancelAck,
    session: &SessionView,
    verifier: &dyn EnvelopeVerifier,
) -> Result<(), RemoteError> {
    check_protocol(ack.protocol)?;
    if ack.from_node != session.peer.node_id || ack.to_node != session.local_node_id {
        return Err(RemoteError::permission_denied(
            "ack_addressing_mismatch",
            "cancelAck envelope is not addressed from the session peer to this node",
        ));
    }
    if ack.session_id != cancel.session_id || ack.transcript_digest != cancel.transcript_digest {
        return Err(RemoteError::permission_denied(
            "session_binding_mismatch",
            "cancelAck session binding does not match the cancel request",
        ));
    }
    if ack.request_id != cancel.request_id
        || ack.invocation_id != cancel.invocation_id
        || ack.request_nonce != cancel.nonce
    {
        return Err(RemoteError::protocol(
            "ack_correlation_mismatch",
            "cancelAck does not match the requestId/invocationId/nonce of this cancel",
        ));
    }
    verify_cancel_ack_signature(verifier, ack, &session.peer.signing_public_key)
}

/// 校验资源分块响应与请求绑定并验证签名。
pub fn verify_resource_response_for_request(
    request: &ResourceReadRequest,
    response: &ResourceReadResponse,
    session: &SessionView,
    verifier: &dyn EnvelopeVerifier,
) -> Result<(), RemoteError> {
    check_protocol(response.protocol)?;
    if response.from_node != session.peer.node_id || response.to_node != session.local_node_id {
        return Err(RemoteError::permission_denied(
            "chunk_addressing_mismatch",
            "resource chunk is not addressed from the session peer to this node",
        ));
    }
    if response.session_id != request.session_id
        || response.transcript_digest != request.transcript_digest
    {
        return Err(RemoteError::permission_denied(
            "session_binding_mismatch",
            "resource chunk session binding does not match the request",
        ));
    }
    if response.request_id != request.request_id || response.request_nonce != request.nonce {
        return Err(RemoteError::protocol(
            "chunk_correlation_mismatch",
            "resource chunk does not match the requestId/nonce of this request",
        ));
    }
    if response.resource != request.resource {
        return Err(RemoteError::protocol(
            "resource_reference_mismatch",
            "resource chunk is for a different ResourceRef revision",
        ));
    }
    verify_resource_read_response_signature(verifier, response, &session.peer.signing_public_key)
}
