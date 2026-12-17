//! Wire JSON ↔ `kitx_kernel` 类型之间的薄转换。
//!
//! 所有「wire 形状 → Kernel 内部类型」的适配集中在这里，Node 其余模块只依赖
//! 记录在 `records/m2-kernel-core.md` §1 中的稳定接口。

use kitx_kernel::{
    BindingRequest, Budget, CatalogueEntry, InvocationRequest, Kernel, KernelError, Principal,
};
use kitx_standard::json::JsonValue;

use crate::protocol::InvokeWire;
use crate::time;
use crate::ulid;
use crate::wire::{self, WireError};

/// 未给期限、契约也未给默认值时的兜底（避免无界运行）；M2 的默认期限常量。
pub const FALLBACK_DEADLINE_MS: u64 = 30_000;

pub fn kernel_error_to_wire(error: &KernelError) -> WireError {
    WireError {
        code: error.code().as_str().to_string(),
        layer: error.layer().as_str().to_string(),
        retryable: error.retryable(),
        message: error.message().to_string(),
        details: error.details().cloned(),
    }
}

pub fn principal_from_json(value: &JsonValue) -> Result<Principal, WireError> {
    Principal::from_json(value).map_err(|error| kernel_error_to_wire(&error))
}

/// 把归一的 wire invoke 变成 `InvocationRequest`。
///
/// 这里失败（principal/deadline/budget/binding 形状非法）一律作为协议帧不合法
/// （`protocol.error`）回 ErrorFrame；语义性的期限冲突（timeoutMs 与 deadline 同给）
/// 仍然把两个字段都交给 Kernel，由它产出标准的 `invalid_argument` 结果信封。
pub fn build_invocation_request(
    request_id: &str,
    invocation_id: &str,
    invoke: &InvokeWire,
    default_principal: &JsonValue,
    trace_id: &str,
) -> Result<InvocationRequest, WireError> {
    let principal_value = invoke.principal.as_ref().unwrap_or(default_principal);
    let principal = principal_from_json(principal_value)?;

    let mut request = InvocationRequest::new(
        request_id,
        invoke.capability.as_str(),
        invoke.major,
        invoke.input.clone(),
        principal,
    )
    .with_invocation_id(invocation_id.to_string())
    .with_trace_id(trace_id);

    if let Some(timeout_ms) = invoke.timeout_ms {
        request = request.with_timeout_ms(timeout_ms);
    }
    if let Some(text) = &invoke.deadline {
        let parsed = time::parse_utc_ms(text).ok_or_else(|| {
            WireError::protocol(
                "protocol.error",
                "invoke.params.deadline must be an RFC 3339 UTC timestamp",
            )
        })?;
        if parsed < 0 {
            return Err(WireError::protocol(
                "protocol.error",
                "invoke.params.deadline must not be before the Unix epoch",
            ));
        }
        request = request.with_deadline_unix_ms(parsed as u64);
    }
    if let Some(budget) = &invoke.budget {
        let parsed = Budget::from_json(budget).map_err(|error| kernel_error_to_wire(&error))?;
        request = request.with_budget(parsed);
    }
    if let Some(binding) = &invoke.binding {
        request = request.with_binding(binding_request_from_json(binding)?);
    }
    if let Some(key) = &invoke.idempotency_key {
        request = request.with_idempotency_key(key.clone());
    }
    if let Some(digest) = &invoke.expected_contract_digest {
        request = request.with_expected_contract_digest(digest.clone());
    }
    if let Some(parent) = &invoke.parent_invocation_id {
        request = request.with_parent_invocation_id(parent.clone());
    }
    Ok(request)
}

/// `{policy?, providerId?, providerVersion?, contractDigest?}` → `BindingRequest`。
/// 交给 Kernel 自己的 `BindingRequest::from_json`（与 Kernel 的字段校验保持一致）。
fn binding_request_from_json(value: &JsonValue) -> Result<BindingRequest, WireError> {
    BindingRequest::from_json(value).map_err(|error| kernel_error_to_wire(&error))
}

/// 能力目录条目 → `capabilities` 的公开形状（IPC 文档 §3.3）。
/// 复用 `CatalogueEntry::to_json()`（Kernel 的公开形状），只补一个 `id = cap@major`。
pub fn catalogue_entry_to_json(entry: &CatalogueEntry) -> JsonValue {
    let id = entry.key();
    let mut value = entry.to_json();
    if let JsonValue::Object(pairs) = &mut value {
        pairs.insert(2, ("id".to_string(), wire::string(&id)));
    }
    value
}

/// 取消原因枚举 → wire 字符串（spec/06 §6 的六个词）。
pub fn cancel_reason_str(reason: &kitx_kernel::CancelReason) -> &'static str {
    reason.as_str()
}

/// 计算 Node 的期限看门狗时刻：请求期限 + 契约上下限夹取；期限冲突时交 Kernel 处理。
pub fn effective_deadline_unix_ms(
    kernel: &Kernel,
    capability: &str,
    major: u32,
    timeout_ms: Option<u64>,
    deadline_text: Option<&str>,
) -> Option<u64> {
    if timeout_ms.is_some() && deadline_text.is_some() {
        return None;
    }
    let now = ulid::now_unix_ms();
    let absolute = match deadline_text {
        Some(text) => match time::parse_utc_ms(text) {
            Some(ms) if ms >= 0 => Some(ms as u64),
            _ => None,
        },
        None => None,
    };
    if deadline_text.is_some() && absolute.is_none() {
        return None;
    }
    let catalogue = kernel.catalogue();
    let entry = catalogue
        .iter()
        .find(|entry| entry.capability == capability && entry.major == major);
    let default_ms = entry
        .map(|entry| entry.default_deadline_ms)
        .unwrap_or(FALLBACK_DEADLINE_MS);
    let max_ms = entry
        .map(|entry| entry.max_deadline_ms)
        .unwrap_or(FALLBACK_DEADLINE_MS)
        .max(1);
    let requested = match (timeout_ms, absolute) {
        (Some(ms), _) => now.saturating_add(ms),
        (_, Some(ms)) => ms,
        _ => now.saturating_add(default_ms),
    };
    let clamped = requested
        .min(now.saturating_add(max_ms))
        .max(now.saturating_add(1));
    Some(clamped)
}
