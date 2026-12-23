//! Invocation 请求 / 结果信封校验（spec/06、spec/07、spec/12 §2.2）。
//!
//! 契约解析：invocation 取 params.capability/major（支持内联 @major 别名）；
//! result 优先顶层 capability+major，缺失回落到 binding.capability/major。
//! 找不到契约时：同 capability 有其它 major -> version_not_supported；
//! 该 capability 不存在 -> capability_unavailable。

use crate::contract::Standard;
use crate::datetime;
use crate::error::{lookup_code, KitxError};
use crate::error_object;
use crate::json::JsonValue;
use crate::regex_lite;
use crate::resource_ref;
use crate::types::{self, TypeEnv};

const CAP_PATTERN: &str = "^kitx(\\.[a-z]([a-z0-9-]*[a-z0-9])?)+$";
const SHA_PATTERN: &str = "^sha256:[0-9a-f]{64}$";
const INVOCATION_ID_PATTERN: &str = "^inv-[0-9A-HJKMNP-TV-Z]{26}$";

/// 宿主保留的 pre-binding 身份（spec/06 §4.2，errata E7）。
pub const KITX_HOST_UNBOUND: &str = "kitx.host.unbound";
/// pre-binding 且契约未解析时的全零哨兵摘要（sha256: + 64 个 0）。
pub const KITX_NO_CONTRACT_DIGEST: &str =
    "sha256:0000000000000000000000000000000000000000000000000000000000000000";

/// spec/07 §7 的唯一映射：error.code -> 结果信封 status。
/// protocol/transport/lifecycle 不得进入结果信封（返回 None）。
fn expected_status_for_error_code(code: &str) -> Option<&'static str> {
    match code {
        "cancelled" => return Some("cancelled"),
        "timed_out" => return Some("timed_out"),
        "outcome_unknown" => return Some("unknown"),
        _ => {}
    }
    match lookup_code(code) {
        Some(info) => match info.layer {
            "contract" | "permission" | "resource" => Some("failed"),
            _ => None,
        },
        None => None,
    }
}

fn gs<'a>(v: &'a JsonValue, key: &str) -> Result<&'a str, KitxError> {
    match v.lookup(key) {
        None => Err(KitxError::missing(key)),
        Some(x) => x
            .as_str()
            .ok_or_else(|| KitxError::type_mismatch(format!("{} must be a string", key))),
    }
}

fn keys(v: &JsonValue, allowed: &[&str]) -> Result<(), KitxError> {
    if let Some(pairs) = v.as_object() {
        for (k, _) in pairs.iter() {
            if !allowed.contains(&k.as_str()) {
                return Err(KitxError::unknown_field(k));
            }
        }
    }
    Ok(())
}

fn check_str_len(s: &str, min: usize, max: usize, what: &str) -> Result<(), KitxError> {
    let n = s.chars().count();
    if n < min || n > max {
        return Err(KitxError::out_of_range(format!(
            "{} length must be {}..={}",
            what, min, max
        )));
    }
    Ok(())
}

fn check_protocol(v: &JsonValue) -> Result<(), KitxError> {
    match v.lookup("protocol") {
        None => Err(KitxError::missing("protocol")),
        Some(p) => match p.as_integer() {
            Some(1) => Ok(()),
            Some(_) => Err(KitxError::protocol(
                "protocol.version_unsupported",
                "protocol version is not supported",
            )),
            None => Err(KitxError::type_mismatch("protocol must be the integer 1")),
        },
    }
}

pub fn type_env_from_contract(contract: &JsonValue) -> TypeEnv {
    let mut named: Vec<(String, JsonValue)> = Vec::new();
    if let Some(arr) = contract.lookup("types").and_then(|v| v.as_array()) {
        for item in arr.iter() {
            let name = item.lookup("name").and_then(|v| v.as_str());
            let ty = item.lookup("type");
            if let (Some(n), Some(t)) = (name, ty) {
                named.push((n.to_string(), t.clone()));
            }
        }
    }
    TypeEnv::with_named(named)
}

fn validate_principal(v: &JsonValue) -> Result<(), KitxError> {
    if v.as_object().is_none() {
        return Err(KitxError::type_mismatch("principal must be an object"));
    }
    keys(v, &["kind", "id", "accountId", "deviceId", "onBehalfOf"])?;
    let kind = gs(v, "kind")?;
    if !matches!(
        kind,
        "account"
            | "device"
            | "local_user"
            | "provider_instance"
            | "workflow_instance"
            | "agent_session"
    ) {
        return Err(KitxError::type_mismatch("invalid principal.kind"));
    }
    let id = gs(v, "id")?;
    check_str_len(id, 1, 128, "principal.id")?;
    for k in ["accountId", "deviceId"] {
        if let Some(x) = v.lookup(k) {
            let s = x.as_str().ok_or_else(|| {
                KitxError::type_mismatch(format!("principal.{} must be a string", k))
            })?;
            check_str_len(s, 0, 128, k)?;
        }
    }
    if let Some(ob) = v.lookup("onBehalfOf") {
        validate_principal(ob)?;
    }
    Ok(())
}

fn params_of(v: &JsonValue) -> Result<&JsonValue, KitxError> {
    let p = v
        .lookup("params")
        .ok_or_else(|| KitxError::missing("params"))?;
    if p.as_object().is_none() {
        return Err(KitxError::type_mismatch("params must be an object"));
    }
    Ok(p)
}

/// 请求帧（method: invoke / cancel / status / resolve_approval / resource.lease /
/// resource.release / ping / shutdown）。
pub fn validate_invocation_request(v: &JsonValue, standard: &Standard) -> Result<(), KitxError> {
    if v.as_object().is_none() {
        return Err(KitxError::type_mismatch(
            "invocation request must be an object",
        ));
    }
    check_protocol(v)?;
    let id = gs(v, "id")?;
    check_str_len(id, 1, 128, "id")?;
    let method = gs(v, "method")?;
    match method {
        "invoke" => validate_invoke(v, standard),
        "cancel" => validate_cancel(v),
        "status" => validate_status(v),
        "resolve_approval" => validate_resolve_approval(v),
        "resource.lease" => validate_lease(v),
        "resource.release" => validate_release(v),
        "ping" | "shutdown" => Ok(()),
        other => Err(KitxError::type_mismatch(format!(
            "unknown method: {}",
            other
        ))),
    }
}

fn validate_cancel(v: &JsonValue) -> Result<(), KitxError> {
    let params = params_of(v)?;
    keys(params, &["requestId", "invocationId"])?;
    let has_r = params.has("requestId");
    let has_i = params.has("invocationId");
    if has_r == has_i {
        return Err(KitxError::invalid_plain(
            "cancel params require exactly one of requestId or invocationId",
        ));
    }
    if let Some(r) = params.lookup("requestId") {
        let s = r
            .as_str()
            .ok_or_else(|| KitxError::type_mismatch("requestId must be a string"))?;
        check_str_len(s, 1, 128, "requestId")?;
    }
    if let Some(i) = params.lookup("invocationId") {
        let s = i
            .as_str()
            .ok_or_else(|| KitxError::type_mismatch("invocationId must be a string"))?;
        if !regex_lite::is_match(INVOCATION_ID_PATTERN, s) {
            return Err(KitxError::type_mismatch("invalid invocationId"));
        }
    }
    Ok(())
}

fn validate_status(v: &JsonValue) -> Result<(), KitxError> {
    let params = params_of(v)?;
    keys(params, &["invocationId", "idempotencyKey"])?;
    let has_i = params.has("invocationId");
    let has_k = params.has("idempotencyKey");
    if has_i == has_k {
        return Err(KitxError::invalid_plain(
            "status params require exactly one of invocationId or idempotencyKey",
        ));
    }
    if let Some(i) = params.lookup("invocationId") {
        let s = i
            .as_str()
            .ok_or_else(|| KitxError::type_mismatch("invocationId must be a string"))?;
        if !regex_lite::is_match(INVOCATION_ID_PATTERN, s) {
            return Err(KitxError::type_mismatch("invalid invocationId"));
        }
    }
    if let Some(k) = params.lookup("idempotencyKey") {
        let s = k
            .as_str()
            .ok_or_else(|| KitxError::type_mismatch("idempotencyKey must be a string"))?;
        check_str_len(s, 1, 128, "idempotencyKey")?;
    }
    Ok(())
}

fn validate_resolve_approval(v: &JsonValue) -> Result<(), KitxError> {
    let params = params_of(v)?;
    keys(params, &["requestId", "approved"])?;
    let rid = gs(params, "requestId")?;
    check_str_len(rid, 1, 128, "requestId")?;
    match params.lookup("approved").and_then(|x| x.as_bool()) {
        Some(_) => Ok(()),
        None => Err(KitxError::missing("approved")),
    }
}

fn validate_lease(v: &JsonValue) -> Result<(), KitxError> {
    let params = params_of(v)?;
    keys(params, &["resource", "ttlMs", "holder"])?;
    let res = params
        .lookup("resource")
        .ok_or_else(|| KitxError::missing("resource"))?;
    if res.as_object().is_none() {
        return Err(KitxError::type_mismatch(
            "params.resource must be an object",
        ));
    }
    resource_ref::validate_resource_ref(res)?;
    match params.lookup("ttlMs") {
        Some(x) => match x.as_integer() {
            Some(n) if n >= 1 => {}
            Some(_) => return Err(KitxError::out_of_range("ttlMs must be >= 1")),
            None => return Err(KitxError::type_mismatch("ttlMs must be an integer")),
        },
        None => return Err(KitxError::missing("ttlMs")),
    }
    if let Some(h) = params.lookup("holder") {
        let s = h
            .as_str()
            .ok_or_else(|| KitxError::type_mismatch("holder must be a string"))?;
        check_str_len(s, 0, 128, "holder")?;
    }
    Ok(())
}

fn validate_release(v: &JsonValue) -> Result<(), KitxError> {
    let params = params_of(v)?;
    keys(params, &["leaseId"])?;
    let id = gs(params, "leaseId")?;
    check_str_len(id, 0, 128, "leaseId")?;
    Ok(())
}

fn validate_invoke(v: &JsonValue, standard: &Standard) -> Result<(), KitxError> {
    let params = params_of(v)?;

    // 迁移别名：params.input 与 params.params 同时出现 -> protocol.error（spec/06 §3.1）
    if params.lookup("input").is_some() && params.lookup("params").is_some() {
        return Err(KitxError::protocol(
            "protocol.error",
            "params.input and params.params are mutually exclusive",
        ));
    }

    let cap_val = params
        .lookup("capability")
        .ok_or_else(|| KitxError::missing("capability"))?;
    let cap_raw = cap_val
        .as_str()
        .ok_or_else(|| KitxError::type_mismatch("capability must be a string"))?;
    let mut capability: String = cap_raw.to_string();
    let mut inline_major: Option<i64> = None;
    if let Some(at) = cap_raw.rfind('@') {
        let base = &cap_raw[..at];
        let tail = &cap_raw[at + 1..];
        if tail.is_empty() || !tail.bytes().all(|b| b.is_ascii_digit()) {
            return Err(KitxError::invalid_plain("invalid inline @major"));
        }
        let m = tail
            .parse::<i64>()
            .map_err(|_| KitxError::invalid_plain("invalid inline @major"))?;
        if m < 1 {
            return Err(KitxError::out_of_range("inline major must be >= 1"));
        }
        capability = base.to_string();
        inline_major = Some(m);
    }
    if !regex_lite::is_match(CAP_PATTERN, &capability) {
        return Err(KitxError::type_mismatch("invalid capability id"));
    }

    let explicit_major: Option<i64> = match params.lookup("major") {
        None => None,
        Some(mv) => match mv.as_integer() {
            Some(n) if n >= 1 => Some(n as i64),
            Some(_) => return Err(KitxError::out_of_range("major must be >= 1")),
            None => return Err(KitxError::type_mismatch("major must be an integer")),
        },
    };
    let major: i64 = match (explicit_major, inline_major) {
        (Some(a), Some(b)) => {
            if a != b {
                return Err(KitxError::protocol(
                    "protocol.error",
                    "inline @major conflicts with major",
                ));
            }
            a
        }
        (Some(a), None) => a,
        (None, Some(b)) => b,
        (None, None) => return Err(KitxError::missing("major")),
    };

    let input = match params.lookup("input") {
        Some(x) => x,
        None => match params.lookup("params") {
            Some(x) => x,
            None => return Err(KitxError::missing("input")),
        },
    };
    if input.as_object().is_none() {
        return Err(KitxError::type_mismatch("input must be an object"));
    }

    if let Some(p) = params.lookup("principal") {
        validate_principal(p)?;
    }
    if let Some(t) = params.lookup("timeoutMs") {
        match t.as_integer() {
            Some(n) if n >= 1 => {}
            Some(_) => return Err(KitxError::out_of_range("timeoutMs must be >= 1")),
            None => return Err(KitxError::type_mismatch("timeoutMs must be an integer")),
        }
    }
    if let Some(d) = params.lookup("deadline") {
        let s = d
            .as_str()
            .ok_or_else(|| KitxError::type_mismatch("deadline must be a string"))?;
        datetime::validate_datetime(s, None)?;
    }
    if params.lookup("timeoutMs").is_some() && params.lookup("deadline").is_some() {
        return Err(KitxError::invalid_plain(
            "timeoutMs and deadline are mutually exclusive",
        ));
    }
    if let Some(b) = params.lookup("budget") {
        if b.as_object().is_none() {
            return Err(KitxError::type_mismatch("budget must be an object"));
        }
        keys(b, &["maxCalls", "maxDepth", "maxBytes", "costUnits"])?;
        for (k, minv) in [
            ("maxCalls", 0i128),
            ("maxDepth", 1i128),
            ("maxBytes", 0i128),
            ("costUnits", 0i128),
        ] {
            if let Some(x) = b.lookup(k) {
                match x.as_integer() {
                    Some(n) if n >= minv => {}
                    Some(_) => {
                        return Err(KitxError::out_of_range(format!(
                            "budget.{} out of range",
                            k
                        )))
                    }
                    None => {
                        return Err(KitxError::type_mismatch(format!(
                            "budget.{} must be an integer",
                            k
                        )))
                    }
                }
            }
        }
    }
    if let Some(bd) = params.lookup("binding") {
        if bd.as_object().is_none() {
            return Err(KitxError::type_mismatch("binding must be an object"));
        }
        keys(
            bd,
            &["policy", "providerId", "providerVersion", "contractDigest"],
        )?;
        if let Some(p) = bd.lookup("policy") {
            match p.as_str() {
                Some("pinned") | Some("compatible") | Some("dynamic") => {}
                _ => return Err(KitxError::type_mismatch("invalid binding.policy")),
            }
        }
        if let Some(p) = bd.lookup("providerId") {
            let s = p
                .as_str()
                .ok_or_else(|| KitxError::type_mismatch("binding.providerId must be a string"))?;
            if !regex_lite::is_match(CAP_PATTERN, s) {
                return Err(KitxError::type_mismatch("invalid binding.providerId"));
            }
        }
        if let Some(p) = bd.lookup("providerVersion") {
            if p.as_str().is_none() {
                return Err(KitxError::type_mismatch(
                    "binding.providerVersion must be a string",
                ));
            }
        }
        if let Some(p) = bd.lookup("contractDigest") {
            let s = p.as_str().ok_or_else(|| {
                KitxError::type_mismatch("binding.contractDigest must be a string")
            })?;
            if !regex_lite::is_match(SHA_PATTERN, s) {
                return Err(KitxError::type_mismatch("invalid binding.contractDigest"));
            }
        }
    }
    if let Some(k) = params.lookup("idempotencyKey") {
        let s = k
            .as_str()
            .ok_or_else(|| KitxError::type_mismatch("idempotencyKey must be a string"))?;
        check_str_len(s, 1, 128, "idempotencyKey")?;
    }
    if let Some(x) = params.lookup("expectedContractDigest") {
        let s = x
            .as_str()
            .ok_or_else(|| KitxError::type_mismatch("expectedContractDigest must be a string"))?;
        if !regex_lite::is_match(SHA_PATTERN, s) {
            return Err(KitxError::type_mismatch("invalid expectedContractDigest"));
        }
    }
    if let Some(x) = params.lookup("traceId") {
        let s = x
            .as_str()
            .ok_or_else(|| KitxError::type_mismatch("traceId must be a string"))?;
        check_str_len(s, 0, 128, "traceId")?;
    }
    if let Some(x) = params.lookup("parentInvocationId") {
        if !x.is_null() {
            if x.as_str().is_none() {
                return Err(KitxError::type_mismatch(
                    "parentInvocationId must be a string or null",
                ));
            }
        }
    }

    // 契约解析与校验
    let contract = standard.load_contract(&capability, major)?;
    let actual_digest = contract
        .lookup("digest")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if let Some(exp) = params
        .lookup("expectedContractDigest")
        .and_then(|v| v.as_str())
    {
        if exp != actual_digest.as_str() {
            return Err(KitxError::new(
                "contract_mismatch",
                None,
                "expectedContractDigest does not match the contract digest",
            ));
        }
    }
    if let Some(cd) = params
        .lookup("binding")
        .and_then(|b| b.lookup("contractDigest"))
        .and_then(|v| v.as_str())
    {
        if cd != actual_digest.as_str() {
            return Err(KitxError::new(
                "contract_mismatch",
                None,
                "binding.contractDigest does not match the contract digest",
            ));
        }
    }

    let env = type_env_from_contract(&contract);
    let request_ty = contract
        .lookup("request")
        .ok_or_else(|| KitxError::internal("contract missing request type"))?;
    types::validate_value(request_ty, input, &env, 0)?;

    // semantics 相关的幂等键规则（spec/06 §5）
    let sem = contract.lookup("semantics");
    let idem = sem
        .and_then(|s| s.lookup("idempotency"))
        .and_then(|v| v.as_str())
        .unwrap_or("none");
    let effects = sem
        .and_then(|s| s.lookup("effects"))
        .and_then(|v| v.as_str())
        .unwrap_or("pure");
    let has_key = params.lookup("idempotencyKey").is_some();
    if has_key && idem == "none" {
        return Err(KitxError::invalid(
            "idempotency_unsupported",
            "contract idempotency is none",
        ));
    }
    if idem == "caller_key" && (effects == "external" || effects == "destructive") && !has_key {
        return Err(KitxError::invalid(
            "missing",
            "idempotencyKey is required for this contract",
        ));
    }
    Ok(())
}

/// 结果信封（spec/06 §4、spec/07 §7）。
pub fn validate_invocation_result(v: &JsonValue, standard: &Standard) -> Result<(), KitxError> {
    if v.as_object().is_none() {
        return Err(KitxError::type_mismatch(
            "invocation result must be an object",
        ));
    }
    check_protocol(v)?;
    let id = gs(v, "id")?;
    check_str_len(id, 1, 128, "id")?;
    let inv_id = gs(v, "invocationId")?;
    if !regex_lite::is_match(INVOCATION_ID_PATTERN, inv_id) {
        return Err(KitxError::type_mismatch("invalid invocationId"));
    }
    let status = gs(v, "status")?;
    if !matches!(
        status,
        "succeeded" | "failed" | "cancelled" | "timed_out" | "unknown"
    ) {
        return Err(KitxError::type_mismatch("invalid status"));
    }
    if !v.has("replayed") {
        return Err(KitxError::missing("replayed"));
    }
    if v.lookup("replayed").and_then(|x| x.as_bool()).is_none() {
        return Err(KitxError::type_mismatch("replayed must be a boolean"));
    }

    let binding = v
        .lookup("binding")
        .ok_or_else(|| KitxError::missing("binding"))?;
    if binding.as_object().is_none() {
        return Err(KitxError::type_mismatch("binding must be an object"));
    }
    for k in [
        "capability",
        "major",
        "contractDigest",
        "providerId",
        "providerVersion",
    ] {
        if !binding.has(k) {
            return Err(KitxError::missing(k));
        }
    }
    let bcap = gs(binding, "capability")?;
    if !regex_lite::is_match(CAP_PATTERN, bcap) {
        return Err(KitxError::type_mismatch("invalid binding.capability"));
    }
    let bmajor: i64 = match binding.lookup("major").and_then(|v| v.as_integer()) {
        Some(n) if n >= 1 => n as i64,
        Some(_) => return Err(KitxError::out_of_range("binding.major must be >= 1")),
        None => return Err(KitxError::type_mismatch("binding.major must be an integer")),
    };
    let bdigest = gs(binding, "contractDigest")?;
    if !regex_lite::is_match(SHA_PATTERN, bdigest) {
        return Err(KitxError::type_mismatch("invalid binding.contractDigest"));
    }
    let bprovider = gs(binding, "providerId")?;
    let _ = gs(binding, "providerVersion")?;
    if let Some(x) = binding.lookup("packageDigest") {
        if x.as_str().is_none() {
            return Err(KitxError::type_mismatch(
                "binding.packageDigest must be a string",
            ));
        }
    }
    if let Some(x) = binding.lookup("node") {
        let s = x
            .as_str()
            .ok_or_else(|| KitxError::type_mismatch("binding.node must be a string"))?;
        check_str_len(s, 0, 128, "binding.node")?;
    }

    if let Some(t) = v.lookup("traceId") {
        if t.as_str().is_none() {
            return Err(KitxError::type_mismatch("traceId must be a string"));
        }
    }
    if let Some(tm) = v.lookup("timing") {
        if tm.as_object().is_none() {
            return Err(KitxError::type_mismatch("timing must be an object"));
        }
        keys(tm, &["startedAt", "endedAt", "durationMs"])?;
        for k in ["startedAt", "endedAt"] {
            if let Some(x) = tm.lookup(k) {
                if x.as_str().is_none() {
                    return Err(KitxError::type_mismatch(format!(
                        "timing.{} must be a string",
                        k
                    )));
                }
            }
        }
        if let Some(dur) = tm.lookup("durationMs") {
            match dur.as_integer() {
                Some(n) if n >= 0 => {}
                Some(_) => return Err(KitxError::out_of_range("timing.durationMs must be >= 0")),
                None => {
                    return Err(KitxError::type_mismatch(
                        "timing.durationMs must be an integer",
                    ))
                }
            }
        }
    }

    // 顶层 capability+major 优先（spec/12 §2.2 errata）；缺失回落 binding.*
    let top_cap_present = v.lookup("capability").is_some();
    let top_major_present = v.lookup("major").is_some();
    let (cap, major): (String, i64) = if top_cap_present || top_major_present {
        let c = match v.lookup("capability") {
            Some(x) => x
                .as_str()
                .ok_or_else(|| KitxError::type_mismatch("capability must be a string"))?
                .to_string(),
            None => return Err(KitxError::missing("capability")),
        };
        let m = match v.lookup("major") {
            Some(x) => match x.as_integer() {
                Some(n) if n >= 1 => n as i64,
                Some(_) => return Err(KitxError::out_of_range("major must be >= 1")),
                None => return Err(KitxError::type_mismatch("major must be an integer")),
            },
            None => return Err(KitxError::missing("major")),
        };
        if !regex_lite::is_match(CAP_PATTERN, &c) {
            return Err(KitxError::type_mismatch("invalid capability id"));
        }
        if c != bcap || m != bmajor {
            return Err(KitxError::invalid_plain(
                "top-level capability/major conflicts with binding",
            ));
        }
        (c, m)
    } else {
        (bcap.to_string(), bmajor)
    };

    // status 与 error/output 一致性（spec/07 §7，errata E6 唯一映射）
    //   cancelled -> cancelled；timed_out -> timed_out；outcome_unknown -> unknown；
    //   其余 contract/permission/resource 层码 -> failed；protocol/transport/lifecycle 不得进入结果信封。
    let mut result_code: &str = "";
    if status == "succeeded" {
        if v.lookup("error").is_some() {
            return Err(KitxError::invalid_plain(
                "succeeded result must not carry error",
            ));
        }
        let output = v
            .lookup("output")
            .ok_or_else(|| KitxError::missing("output"))?;
        if output.as_object().is_none() {
            return Err(KitxError::type_mismatch("output must be an object"));
        }
    } else {
        let err = v
            .lookup("error")
            .ok_or_else(|| KitxError::missing("error"))?;
        error_object::validate_error_object(err)?;
        let code = err.lookup("code").and_then(|x| x.as_str()).unwrap_or("");
        match expected_status_for_error_code(code) {
            Some(expected) if expected == status => {}
            Some(expected) => {
                return Err(KitxError::invalid_plain(format!(
                    "status {} does not match error.code {} (expected {})",
                    status, code, expected
                )));
            }
            None => {
                return Err(KitxError::invalid_plain(format!(
                    "error.code {} is not allowed in a result envelope",
                    code
                )));
            }
        }
        result_code = code;
    }

    let unbound = bprovider == KITX_HOST_UNBOUND;
    let no_contract = bdigest == KITX_NO_CONTRACT_DIGEST;

    // pre-binding 约束（spec/06 §4.2，spec/12 §2.2 errata E7）
    if unbound && status == "succeeded" {
        return Err(KitxError::invalid_plain(
            "pre-binding result (kitx.host.unbound) must not be succeeded",
        ));
    }
    // NO_CONTRACT 的允许码规则只在 unbound（pre-binding）时适用；
    // 已绑定 Provider 给零摘要 -> 落到下方摘要比对 -> contract_mismatch（errata E7 用例）。
    if unbound && no_contract {
        let allowed_code = result_code == "capability_unavailable"
            || result_code == "version_not_supported"
            || result_code.starts_with("permission.");
        if status != "failed" || !allowed_code {
            return Err(KitxError::invalid_plain(
                "NO_CONTRACT is only allowed with status=failed and error.code in {capability_unavailable, version_not_supported} or permission.*",
            ));
        }
    }

    // 精确契约不存在：三态只接受对应的 pre-binding 失败，否则按三态码拒绝。
    if !standard.has_contract(&cap, major) {
        if standard.has_capability_any_major(&cap) {
            let is_legal_shape = unbound
                && no_contract
                && status == "failed"
                && result_code == "version_not_supported";
            if is_legal_shape {
                return Ok(());
            }
            return Err(KitxError::new(
                "version_not_supported",
                Some("major_not_supported"),
                "result does not match the legal pre-binding shape for an unsupported major",
            ));
        }
        let is_legal_shape =
            unbound && no_contract && status == "failed" && result_code == "capability_unavailable";
        if is_legal_shape {
            return Ok(());
        }
        return Err(KitxError::new(
            "capability_unavailable",
            None,
            "result does not match the legal pre-binding shape for an unknown capability",
        ));
    }

    // 契约存在：按 errata E7 的 digest 规则（unbound + NO_CONTRACT 时不比对）。
    let contract = standard.load_contract(&cap, major)?;
    let actual_digest = contract
        .lookup("digest")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let skip_digest_compare = unbound && no_contract;
    if !skip_digest_compare && bdigest != actual_digest.as_str() {
        return Err(KitxError::new(
            "contract_mismatch",
            None,
            "binding.contractDigest does not match the contract digest",
        ));
    }
    if status == "succeeded" {
        let env = type_env_from_contract(&contract);
        let response_ty = contract
            .lookup("response")
            .ok_or_else(|| KitxError::internal("contract missing response type"))?;
        let output = v.lookup("output").unwrap();
        types::validate_value(response_ty, output, &env, 0)?;
    }
    Ok(())
}
