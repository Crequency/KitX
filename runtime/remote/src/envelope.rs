//! 远程调用信封：签名覆盖 session / transcript / nonce / deadline 的规范化 JSON 形状。
//!
//! 所有信封的签名输入都是 `signing::signing_bytes(&envelope.unsigned_json())`。
//! wire 字段采用 camelCase；`kind` 只在外层 `RemoteFrame` 上出现。
//! 未知字段被忽略（向前兼容），缺失/类型错误 → `invalid_argument`。

use kitx_standard::json::JsonValue;

use crate::error::RemoteError;
use crate::replay::nonce_for;
use crate::resources::{ResourceReadRequest, ResourceReadResponse};
use crate::scope::RemoteScope;
use crate::signing::{
    sign_unsigned, verify_unsigned, EnvelopeSignature, EnvelopeSigner, EnvelopeVerifier,
};
use crate::util::{obj, opt_str, req_bool, req_str, req_u64, string_list, u64_json};

/// kitx-remote 应用层协议版本（独立于标准 invocation protocol 与网络帧协议）。
pub const REMOTE_PROTOCOL_VERSION: u32 = 1;

pub fn check_protocol(protocol: u32) -> Result<(), RemoteError> {
    if protocol != REMOTE_PROTOCOL_VERSION {
        return Err(RemoteError::new(
            kitx_kernel::ErrorCode::VERSION_NOT_SUPPORTED,
            format!(
                "remote protocol version {protocol} is not supported (expected {REMOTE_PROTOCOL_VERSION})"
            ),
        )
        .with_reason("remote_protocol_unsupported"));
    }
    Ok(())
}

/// 调用预算（与 kernel `Budget` 同构）；缺省 (0,1,0,0)，即不允许子调用。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RemoteBudget {
    pub max_calls: u64,
    pub max_depth: u32,
    pub max_bytes: u64,
    pub cost_units: u64,
}

impl Default for RemoteBudget {
    fn default() -> Self {
        Self {
            max_calls: 0,
            max_depth: 1,
            max_bytes: 0,
            cost_units: 0,
        }
    }
}

impl RemoteBudget {
    pub fn new(max_calls: u64, max_depth: u32, max_bytes: u64, cost_units: u64) -> Self {
        Self {
            max_calls,
            max_depth,
            max_bytes,
            cost_units,
        }
    }

    pub fn to_json(&self) -> JsonValue {
        obj(vec![
            ("maxCalls", u64_json(self.max_calls)),
            ("maxDepth", u64_json(self.max_depth as u64)),
            ("maxBytes", u64_json(self.max_bytes)),
            ("costUnits", u64_json(self.cost_units)),
        ])
    }

    pub fn from_json(value: &JsonValue) -> Result<Self, RemoteError> {
        let max_depth = req_u64(value, "maxDepth")?;
        if max_depth > u32::MAX as u64 {
            return Err(RemoteError::invalid(
                "out_of_range",
                "budget.maxDepth is too large",
            ));
        }
        Ok(Self {
            max_calls: req_u64(value, "maxCalls")?,
            max_depth: max_depth as u32,
            max_bytes: req_u64(value, "maxBytes")?,
            cost_units: req_u64(value, "costUnits")?,
        })
    }

    pub fn to_kernel_budget(&self) -> kitx_kernel::Budget {
        kitx_kernel::Budget::new(
            self.max_calls,
            self.max_depth,
            self.max_bytes,
            self.cost_units,
        )
    }

    pub fn from_kernel_budget(budget: &kitx_kernel::Budget) -> Self {
        Self {
            max_calls: budget.max_calls,
            max_depth: budget.max_depth,
            max_bytes: budget.max_bytes,
            cost_units: budget.cost_units,
        }
    }
}

/// 远程能力调用信封（发送方签名）。
#[derive(Clone, Debug, PartialEq)]
pub struct RemoteCall {
    pub protocol: u32,
    pub request_id: String,
    pub invocation_id: String,
    pub trace_id: Option<String>,
    pub from_node: String,
    pub to_node: String,
    pub session_id: String,
    pub transcript_digest: String,
    pub capability: String,
    pub major: u32,
    pub contract_digest: Option<String>,
    pub input: JsonValue,
    pub deadline_unix_ms: u64,
    pub issued_at_unix_ms: u64,
    pub nonce: String,
    pub budget: RemoteBudget,
    pub delegation: Option<RemoteScope>,
    pub idempotency_key: Option<String>,
    pub signature: Option<EnvelopeSignature>,
}

impl RemoteCall {
    /// 签名覆盖的 JSON（不含 signature 字段）。
    pub fn unsigned_json(&self) -> JsonValue {
        let mut pairs: Vec<(&str, JsonValue)> = vec![
            ("protocol", u64_json(self.protocol as u64)),
            ("requestId", JsonValue::String(self.request_id.clone())),
            (
                "invocationId",
                JsonValue::String(self.invocation_id.clone()),
            ),
            ("fromNode", JsonValue::String(self.from_node.clone())),
            ("toNode", JsonValue::String(self.to_node.clone())),
            ("sessionId", JsonValue::String(self.session_id.clone())),
            (
                "transcriptDigest",
                JsonValue::String(self.transcript_digest.clone()),
            ),
            ("capability", JsonValue::String(self.capability.clone())),
            ("major", u64_json(self.major as u64)),
            ("input", self.input.clone()),
            ("deadlineUnixMs", u64_json(self.deadline_unix_ms)),
            ("issuedAtUnixMs", u64_json(self.issued_at_unix_ms)),
            ("nonce", JsonValue::String(self.nonce.clone())),
            ("budget", self.budget.to_json()),
        ];
        if let Some(trace_id) = &self.trace_id {
            pairs.push(("traceId", JsonValue::String(trace_id.clone())));
        }
        if let Some(contract_digest) = &self.contract_digest {
            pairs.push(("contractDigest", JsonValue::String(contract_digest.clone())));
        }
        if let Some(delegation) = &self.delegation {
            pairs.push(("delegation", delegation.to_json()));
        }
        if let Some(idempotency_key) = &self.idempotency_key {
            pairs.push(("idempotencyKey", JsonValue::String(idempotency_key.clone())));
        }
        obj(pairs)
    }

    pub fn to_json(&self) -> JsonValue {
        let mut value = self.unsigned_json();
        if let Some(signature) = &self.signature {
            if let JsonValue::Object(pairs) = &mut value {
                pairs.push(("signature".to_string(), signature.to_json()));
            }
        }
        value
    }

    pub fn from_json(value: &JsonValue) -> Result<Self, RemoteError> {
        let protocol = req_u64(value, "protocol")?;
        let major = req_u64(value, "major")?;
        if protocol > u32::MAX as u64 || major > u32::MAX as u64 {
            return Err(RemoteError::invalid(
                "out_of_range",
                "protocol/major is too large",
            ));
        }
        let input = value
            .lookup("input")
            .cloned()
            .ok_or_else(|| RemoteError::invalid_argument("missing field `input`"))?;
        let delegation = match value.lookup("delegation") {
            None | Some(JsonValue::Null) => None,
            Some(item) => Some(RemoteScope::from_json(item)?),
        };
        Ok(Self {
            protocol: protocol as u32,
            request_id: req_str(value, "requestId")?,
            invocation_id: req_str(value, "invocationId")?,
            trace_id: opt_str(value, "traceId")?,
            from_node: req_str(value, "fromNode")?,
            to_node: req_str(value, "toNode")?,
            session_id: req_str(value, "sessionId")?,
            transcript_digest: req_str(value, "transcriptDigest")?,
            capability: req_str(value, "capability")?,
            major: major as u32,
            contract_digest: opt_str(value, "contractDigest")?,
            input,
            deadline_unix_ms: req_u64(value, "deadlineUnixMs")?,
            issued_at_unix_ms: req_u64(value, "issuedAtUnixMs")?,
            nonce: req_str(value, "nonce")?,
            budget: RemoteBudget::from_json(
                value
                    .lookup("budget")
                    .ok_or_else(|| RemoteError::invalid_argument("missing field `budget`"))?,
            )?,
            delegation,
            idempotency_key: opt_str(value, "idempotencyKey")?,
            signature: signature_from_json(value)?,
        })
    }
}

/// 远程调用结果信封：`result` 是 kitx-kernel 的 InvocationResult wire JSON
/// （成功含 output、失败含 error；远端预检失败也合成同形状结果）。
#[derive(Clone, Debug, PartialEq)]
pub struct RemoteResult {
    pub protocol: u32,
    pub request_id: String,
    pub invocation_id: String,
    pub from_node: String,
    pub to_node: String,
    pub session_id: String,
    pub transcript_digest: String,
    pub request_nonce: String,
    pub result: JsonValue,
    pub signature: Option<EnvelopeSignature>,
}

impl RemoteResult {
    pub fn unsigned_json(&self) -> JsonValue {
        obj(vec![
            ("protocol", u64_json(self.protocol as u64)),
            ("requestId", JsonValue::String(self.request_id.clone())),
            (
                "invocationId",
                JsonValue::String(self.invocation_id.clone()),
            ),
            ("fromNode", JsonValue::String(self.from_node.clone())),
            ("toNode", JsonValue::String(self.to_node.clone())),
            ("sessionId", JsonValue::String(self.session_id.clone())),
            (
                "transcriptDigest",
                JsonValue::String(self.transcript_digest.clone()),
            ),
            (
                "requestNonce",
                JsonValue::String(self.request_nonce.clone()),
            ),
            ("result", self.result.clone()),
        ])
    }

    pub fn to_json(&self) -> JsonValue {
        let mut value = self.unsigned_json();
        if let Some(signature) = &self.signature {
            if let JsonValue::Object(pairs) = &mut value {
                pairs.push(("signature".to_string(), signature.to_json()));
            }
        }
        value
    }

    pub fn from_json(value: &JsonValue) -> Result<Self, RemoteError> {
        let protocol = req_u64(value, "protocol")?;
        if protocol > u32::MAX as u64 {
            return Err(RemoteError::invalid(
                "out_of_range",
                "protocol is too large",
            ));
        }
        let result = value
            .lookup("result")
            .cloned()
            .ok_or_else(|| RemoteError::invalid_argument("missing field `result`"))?;
        Ok(Self {
            protocol: protocol as u32,
            request_id: req_str(value, "requestId")?,
            invocation_id: req_str(value, "invocationId")?,
            from_node: req_str(value, "fromNode")?,
            to_node: req_str(value, "toNode")?,
            session_id: req_str(value, "sessionId")?,
            transcript_digest: req_str(value, "transcriptDigest")?,
            request_nonce: req_str(value, "requestNonce")?,
            result,
            signature: signature_from_json(value)?,
        })
    }

    pub fn status(&self) -> Option<&str> {
        self.result
            .lookup("status")
            .and_then(|value| value.as_str())
    }

    pub fn is_success(&self) -> bool {
        self.status() == Some("succeeded")
    }

    pub fn output(&self) -> Option<&JsonValue> {
        self.result.lookup("output")
    }

    pub fn error(&self) -> Option<&JsonValue> {
        self.result.lookup("error")
    }

    pub fn error_code(&self) -> Option<&str> {
        self.error()
            .and_then(|error| error.lookup("code"))
            .and_then(|code| code.as_str())
    }
}

/// 远程取消请求（发送方签名）。
#[derive(Clone, Debug, PartialEq)]
pub struct RemoteCancel {
    pub protocol: u32,
    pub request_id: String,
    pub invocation_id: String,
    pub from_node: String,
    pub to_node: String,
    pub session_id: String,
    pub transcript_digest: String,
    pub issued_at_unix_ms: u64,
    pub deadline_unix_ms: u64,
    pub nonce: String,
    pub signature: Option<EnvelopeSignature>,
}

impl RemoteCancel {
    pub fn unsigned_json(&self) -> JsonValue {
        obj(vec![
            ("protocol", u64_json(self.protocol as u64)),
            ("requestId", JsonValue::String(self.request_id.clone())),
            (
                "invocationId",
                JsonValue::String(self.invocation_id.clone()),
            ),
            ("fromNode", JsonValue::String(self.from_node.clone())),
            ("toNode", JsonValue::String(self.to_node.clone())),
            ("sessionId", JsonValue::String(self.session_id.clone())),
            (
                "transcriptDigest",
                JsonValue::String(self.transcript_digest.clone()),
            ),
            ("issuedAtUnixMs", u64_json(self.issued_at_unix_ms)),
            ("deadlineUnixMs", u64_json(self.deadline_unix_ms)),
            ("nonce", JsonValue::String(self.nonce.clone())),
        ])
    }

    pub fn to_json(&self) -> JsonValue {
        let mut value = self.unsigned_json();
        if let Some(signature) = &self.signature {
            if let JsonValue::Object(pairs) = &mut value {
                pairs.push(("signature".to_string(), signature.to_json()));
            }
        }
        value
    }

    pub fn from_json(value: &JsonValue) -> Result<Self, RemoteError> {
        let protocol = req_u64(value, "protocol")?;
        if protocol > u32::MAX as u64 {
            return Err(RemoteError::invalid(
                "out_of_range",
                "protocol is too large",
            ));
        }
        Ok(Self {
            protocol: protocol as u32,
            request_id: req_str(value, "requestId")?,
            invocation_id: req_str(value, "invocationId")?,
            from_node: req_str(value, "fromNode")?,
            to_node: req_str(value, "toNode")?,
            session_id: req_str(value, "sessionId")?,
            transcript_digest: req_str(value, "transcriptDigest")?,
            issued_at_unix_ms: req_u64(value, "issuedAtUnixMs")?,
            deadline_unix_ms: req_u64(value, "deadlineUnixMs")?,
            nonce: req_str(value, "nonce")?,
            signature: signature_from_json(value)?,
        })
    }
}

/// 取消应答（服务端签名）。
#[derive(Clone, Debug, PartialEq)]
pub struct RemoteCancelAck {
    pub protocol: u32,
    pub request_id: String,
    pub invocation_id: String,
    pub from_node: String,
    pub to_node: String,
    pub session_id: String,
    pub transcript_digest: String,
    pub request_nonce: String,
    pub cancelled: bool,
    pub reason: String,
    pub status: Option<String>,
    pub signature: Option<EnvelopeSignature>,
}

impl RemoteCancelAck {
    pub fn unsigned_json(&self) -> JsonValue {
        let mut pairs: Vec<(&str, JsonValue)> = vec![
            ("protocol", u64_json(self.protocol as u64)),
            ("requestId", JsonValue::String(self.request_id.clone())),
            (
                "invocationId",
                JsonValue::String(self.invocation_id.clone()),
            ),
            ("fromNode", JsonValue::String(self.from_node.clone())),
            ("toNode", JsonValue::String(self.to_node.clone())),
            ("sessionId", JsonValue::String(self.session_id.clone())),
            (
                "transcriptDigest",
                JsonValue::String(self.transcript_digest.clone()),
            ),
            (
                "requestNonce",
                JsonValue::String(self.request_nonce.clone()),
            ),
            ("cancelled", JsonValue::Bool(self.cancelled)),
            ("reason", JsonValue::String(self.reason.clone())),
        ];
        if let Some(status) = &self.status {
            pairs.push(("status", JsonValue::String(status.clone())));
        }
        obj(pairs)
    }

    pub fn to_json(&self) -> JsonValue {
        let mut value = self.unsigned_json();
        if let Some(signature) = &self.signature {
            if let JsonValue::Object(pairs) = &mut value {
                pairs.push(("signature".to_string(), signature.to_json()));
            }
        }
        value
    }

    pub fn from_json(value: &JsonValue) -> Result<Self, RemoteError> {
        let protocol = req_u64(value, "protocol")?;
        if protocol > u32::MAX as u64 {
            return Err(RemoteError::invalid(
                "out_of_range",
                "protocol is too large",
            ));
        }
        Ok(Self {
            protocol: protocol as u32,
            request_id: req_str(value, "requestId")?,
            invocation_id: req_str(value, "invocationId")?,
            from_node: req_str(value, "fromNode")?,
            to_node: req_str(value, "toNode")?,
            session_id: req_str(value, "sessionId")?,
            transcript_digest: req_str(value, "transcriptDigest")?,
            request_nonce: req_str(value, "requestNonce")?,
            cancelled: req_bool(value, "cancelled")?,
            reason: req_str(value, "reason")?,
            status: opt_str(value, "status")?,
            signature: signature_from_json(value)?,
        })
    }
}

/// 非调用类请求（取消 / 资源读取）的通用结构化失败帧。
#[derive(Clone, Debug, PartialEq)]
pub struct RemoteFailure {
    pub protocol: u32,
    pub request_id: String,
    pub from_node: String,
    pub to_node: String,
    pub session_id: String,
    pub transcript_digest: String,
    pub request_nonce: Option<String>,
    pub error: RemoteError,
}

impl RemoteFailure {
    pub fn to_json(&self) -> JsonValue {
        let mut pairs: Vec<(&str, JsonValue)> = vec![
            ("protocol", u64_json(self.protocol as u64)),
            ("requestId", JsonValue::String(self.request_id.clone())),
            ("fromNode", JsonValue::String(self.from_node.clone())),
            ("toNode", JsonValue::String(self.to_node.clone())),
            ("sessionId", JsonValue::String(self.session_id.clone())),
            (
                "transcriptDigest",
                JsonValue::String(self.transcript_digest.clone()),
            ),
            ("error", self.error.to_json()),
        ];
        if let Some(nonce) = &self.request_nonce {
            pairs.push(("requestNonce", JsonValue::String(nonce.clone())));
        }
        obj(pairs)
    }

    pub fn from_json(value: &JsonValue) -> Result<Self, RemoteError> {
        let protocol = req_u64(value, "protocol")?;
        if protocol > u32::MAX as u64 {
            return Err(RemoteError::invalid(
                "out_of_range",
                "protocol is too large",
            ));
        }
        let error = value
            .lookup("error")
            .ok_or_else(|| RemoteError::invalid_argument("missing field `error`"))?;
        Ok(Self {
            protocol: protocol as u32,
            request_id: req_str(value, "requestId")?,
            from_node: req_str(value, "fromNode")?,
            to_node: req_str(value, "toNode")?,
            session_id: req_str(value, "sessionId")?,
            transcript_digest: req_str(value, "transcriptDigest")?,
            request_nonce: opt_str(value, "requestNonce")?,
            error: RemoteError::from_json(error)?,
        })
    }
}

/// m3-session 应用层帧封装（适配层用自定义 FrameKind=0x10 承载 `to_json` 字节）。
#[derive(Clone, Debug, PartialEq)]
pub enum RemoteFrame {
    Call(RemoteCall),
    Result(RemoteResult),
    Cancel(RemoteCancel),
    CancelAck(RemoteCancelAck),
    ResourceRead(ResourceReadRequest),
    ResourceChunk(ResourceReadResponse),
    Failure(RemoteFailure),
}

impl RemoteFrame {
    pub fn to_json(&self) -> JsonValue {
        let (kind, mut value) = match self {
            RemoteFrame::Call(call) => ("call", call.to_json()),
            RemoteFrame::Result(result) => ("result", result.to_json()),
            RemoteFrame::Cancel(cancel) => ("cancel", cancel.to_json()),
            RemoteFrame::CancelAck(ack) => ("cancelAck", ack.to_json()),
            RemoteFrame::ResourceRead(request) => ("resourceRead", request.to_json()),
            RemoteFrame::ResourceChunk(response) => ("resourceChunk", response.to_json()),
            RemoteFrame::Failure(failure) => ("failure", failure.to_json()),
        };
        if let JsonValue::Object(pairs) = &mut value {
            pairs.push(("kind".to_string(), JsonValue::String(kind.to_string())));
        }
        value
    }

    pub fn from_json(value: &JsonValue) -> Result<Self, RemoteError> {
        let kind = req_str(value, "kind")?;
        match kind.as_str() {
            "call" => Ok(RemoteFrame::Call(RemoteCall::from_json(value)?)),
            "result" => Ok(RemoteFrame::Result(RemoteResult::from_json(value)?)),
            "cancel" => Ok(RemoteFrame::Cancel(RemoteCancel::from_json(value)?)),
            "cancelAck" => Ok(RemoteFrame::CancelAck(RemoteCancelAck::from_json(value)?)),
            "resourceRead" => Ok(RemoteFrame::ResourceRead(ResourceReadRequest::from_json(
                value,
            )?)),
            "resourceChunk" => Ok(RemoteFrame::ResourceChunk(ResourceReadResponse::from_json(
                value,
            )?)),
            "failure" => Ok(RemoteFrame::Failure(RemoteFailure::from_json(value)?)),
            other => Err(RemoteError::protocol(
                "unknown_frame_kind",
                format!("unknown remote frame kind `{other}`"),
            )),
        }
    }
}

impl RemoteFrame {
    /// 所有远程帧都携带 requestId（请求与应答同值）；供多路复用/传输层按 requestId 关联。
    pub fn request_id(&self) -> Option<&str> {
        match self {
            RemoteFrame::Call(call) => Some(call.request_id.as_str()),
            RemoteFrame::Result(result) => Some(result.request_id.as_str()),
            RemoteFrame::Cancel(cancel) => Some(cancel.request_id.as_str()),
            RemoteFrame::CancelAck(ack) => Some(ack.request_id.as_str()),
            RemoteFrame::ResourceRead(request) => Some(request.request_id.as_str()),
            RemoteFrame::ResourceChunk(response) => Some(response.request_id.as_str()),
            RemoteFrame::Failure(failure) => Some(failure.request_id.as_str()),
        }
    }

    /// 是否为对某个请求的应答帧（传输层据此路由到 pending waiter 或入站 handler）。
    pub fn is_response(&self) -> bool {
        matches!(
            self,
            RemoteFrame::Result(_)
                | RemoteFrame::CancelAck(_)
                | RemoteFrame::ResourceChunk(_)
                | RemoteFrame::Failure(_)
        )
    }
}

fn signature_from_json(value: &JsonValue) -> Result<Option<EnvelopeSignature>, RemoteError> {
    match value.lookup("signature") {
        None | Some(JsonValue::Null) => Ok(None),
        Some(item) => Ok(Some(EnvelopeSignature::from_json(item)?)),
    }
}

fn require_signer(signer: &dyn EnvelopeSigner, expected_node: &str) -> Result<(), RemoteError> {
    if signer.node_id() != expected_node {
        return Err(RemoteError::permission_denied(
            "signer_identity_mismatch",
            "the local signer node id does not match the envelope fromNode",
        ));
    }
    Ok(())
}

pub fn sign_call(call: RemoteCall, signer: &dyn EnvelopeSigner) -> Result<RemoteCall, RemoteError> {
    require_signer(signer, &call.from_node)?;
    let signature = sign_unsigned(signer, &call.unsigned_json())?;
    Ok(RemoteCall {
        signature: Some(signature),
        ..call
    })
}

pub fn verify_call_signature(
    verifier: &dyn EnvelopeVerifier,
    call: &RemoteCall,
    signing_public_key: &[u8; 32],
) -> Result<(), RemoteError> {
    verify_unsigned(
        verifier,
        &call.from_node,
        signing_public_key,
        &call.unsigned_json(),
        &call.signature,
    )
}

pub fn sign_result(
    result: RemoteResult,
    signer: &dyn EnvelopeSigner,
) -> Result<RemoteResult, RemoteError> {
    require_signer(signer, &result.from_node)?;
    let signature = sign_unsigned(signer, &result.unsigned_json())?;
    Ok(RemoteResult {
        signature: Some(signature),
        ..result
    })
}

pub fn verify_result_signature(
    verifier: &dyn EnvelopeVerifier,
    result: &RemoteResult,
    signing_public_key: &[u8; 32],
) -> Result<(), RemoteError> {
    verify_unsigned(
        verifier,
        &result.from_node,
        signing_public_key,
        &result.unsigned_json(),
        &result.signature,
    )
}

pub fn sign_cancel(
    cancel: RemoteCancel,
    signer: &dyn EnvelopeSigner,
) -> Result<RemoteCancel, RemoteError> {
    require_signer(signer, &cancel.from_node)?;
    let signature = sign_unsigned(signer, &cancel.unsigned_json())?;
    Ok(RemoteCancel {
        signature: Some(signature),
        ..cancel
    })
}

pub fn verify_cancel_signature(
    verifier: &dyn EnvelopeVerifier,
    cancel: &RemoteCancel,
    signing_public_key: &[u8; 32],
) -> Result<(), RemoteError> {
    verify_unsigned(
        verifier,
        &cancel.from_node,
        signing_public_key,
        &cancel.unsigned_json(),
        &cancel.signature,
    )
}

pub fn sign_cancel_ack(
    ack: RemoteCancelAck,
    signer: &dyn EnvelopeSigner,
) -> Result<RemoteCancelAck, RemoteError> {
    require_signer(signer, &ack.from_node)?;
    let signature = sign_unsigned(signer, &ack.unsigned_json())?;
    Ok(RemoteCancelAck {
        signature: Some(signature),
        ..ack
    })
}

pub fn verify_cancel_ack_signature(
    verifier: &dyn EnvelopeVerifier,
    ack: &RemoteCancelAck,
    signing_public_key: &[u8; 32],
) -> Result<(), RemoteError> {
    verify_unsigned(
        verifier,
        &ack.from_node,
        signing_public_key,
        &ack.unsigned_json(),
        &ack.signature,
    )
}

/// 测试/内存模拟便利：确定性 nonce（生产用 CSPRNG）。
pub fn simulated_nonce(seed: &str, counter: u64) -> String {
    nonce_for(seed, counter)
}

/// `value` 为 JSON 对象时附一个字符串字段（内部小工具，便于合成 wire JSON）。
pub fn with_str_field(mut value: JsonValue, key: &str, text: &str) -> JsonValue {
    if let JsonValue::Object(pairs) = &mut value {
        pairs.push((key.to_string(), JsonValue::String(text.to_string())));
    }
    value
}

/// 解析 `stringList` 的便捷重导出（避免调用方绕道 util）。
pub fn parse_string_list(value: &JsonValue, key: &str) -> Result<Vec<String>, RemoteError> {
    string_list(value, key)
}
