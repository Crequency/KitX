//! Console 本地 API 的纯 JSON 映射（协议 1 additive）：grants.list / audit.list。
//!
//! 不在这里做授权判定或存储修改：Authorizer / GrantStore 是唯一权威。
//! 所有字段都来自 gov 模型；audit 只返回 AuditRecord 的摘要（无输入原文）。

use kitx_governance::{AuditRecord, Constraints, Grant, Principal, ResourcePattern, UsageSnapshot};
use kitx_standard::json::{JsonValue, Number};

use crate::wire;

/// 列表默认条数（audit.list / invocations.list）。
pub const DEFAULT_LIST_LIMIT: usize = 50;
/// 列表单页硬上限（协议解析与 Node 方法都拒绝更大的值）。
pub const MAX_LIST_LIMIT: usize = 200;
/// Node 内存保留的最近 invocation 条数（倒序 VecDeque ceiling）。
pub const MAX_RECENT_INVOCATIONS: usize = 200;

fn number_u64(value: u64) -> JsonValue {
    JsonValue::Number(Number::new(value.to_string()))
}

fn optional_string(value: Option<&str>) -> JsonValue {
    match value {
        Some(text) => wire::string(text),
        None => JsonValue::Null,
    }
}

fn optional_number_u64(value: Option<u64>) -> JsonValue {
    match value {
        Some(value) => number_u64(value),
        None => JsonValue::Null,
    }
}

fn string_array(values: &[String]) -> JsonValue {
    JsonValue::Array(values.iter().map(|value| wire::string(value)).collect())
}

/// Principal → wire JSON（kind/id/accountId/deviceId/onBehalfOf）。
pub fn principal_to_json(principal: &Principal) -> JsonValue {
    let mut pairs: Vec<(&str, JsonValue)> = vec![
        ("kind", wire::string(principal.kind.as_str())),
        ("id", wire::string(&principal.id)),
    ];
    if let Some(account_id) = &principal.account_id {
        pairs.push(("accountId", wire::string(account_id)));
    }
    if let Some(device_id) = &principal.device_id {
        pairs.push(("deviceId", wire::string(device_id)));
    }
    if let Some(on_behalf_of) = &principal.on_behalf_of {
        pairs.push(("onBehalfOf", principal_to_json(on_behalf_of)));
    }
    wire::object(pairs)
}

/// ResourcePattern → wire JSON（kind/pattern + 合同里使用的 kind:pattern spec）。
pub fn resource_pattern_to_json(pattern: &ResourcePattern) -> JsonValue {
    wire::object(vec![
        ("kind", wire::string(pattern.kind.as_str())),
        ("pattern", wire::string(&pattern.pattern)),
        ("spec", wire::string(&pattern.as_spec())),
    ])
}

/// Constraints → wire JSON（缺省约束用 null/0 表达，字段恒在便于 UI 展示）。
pub fn constraints_to_json(constraints: Option<&Constraints>) -> JsonValue {
    let default = Constraints::default();
    let constraints = constraints.unwrap_or(&default);
    let time_window = match &constraints.time_window {
        Some(window) => wire::object(vec![
            ("from", wire::string(&window.from)),
            ("to", wire::string(&window.to)),
            ("timeZone", optional_string(window.time_zone.as_deref())),
        ]),
        None => JsonValue::Null,
    };
    wire::object(vec![
        (
            "expiresAt",
            match constraints.expires_at {
                Some(value) => wire::number(value),
                None => JsonValue::Null,
            },
        ),
        ("maxCalls", optional_number_u64(constraints.max_calls)),
        (
            "maxConcurrency",
            optional_number_u64(constraints.max_concurrency.map(|value| value as u64)),
        ),
        ("maxBytes", optional_number_u64(constraints.max_bytes)),
        ("costUnits", number_u64(constraints.cost_units)),
        (
            "requireApproval",
            wire::boolean(constraints.require_approval),
        ),
        ("timeWindow", time_window),
    ])
}

/// Grant + UsageSnapshot → Console grants.list 条目。
///
/// usage 计数直接取自 GrantStore::usage（不重算）；remaining 只对显式上限做 saturating_sub。
pub fn grant_to_json(grant: &Grant, usage: &UsageSnapshot) -> JsonValue {
    let constraints = grant.constraints.clone().unwrap_or_default();
    let remaining_calls = constraints
        .max_calls
        .map(|maximum| maximum.saturating_sub(usage.calls_used));
    let remaining_bytes = constraints
        .max_bytes
        .map(|maximum| maximum.saturating_sub(usage.bytes_used));
    let remaining_concurrency = constraints
        .max_concurrency
        .map(|maximum| (maximum as u64).saturating_sub(usage.active_calls as u64));
    let remaining_cost_units = constraints.cost_units.saturating_sub(usage.cost_units_used);

    wire::object(vec![
        ("grantId", wire::string(&grant.grant_id)),
        ("issuer", principal_to_json(&grant.issuer)),
        ("subject", principal_to_json(&grant.subject)),
        ("capabilities", string_array(&grant.capabilities)),
        (
            "resources",
            JsonValue::Array(
                grant
                    .resources
                    .iter()
                    .map(resource_pattern_to_json)
                    .collect(),
            ),
        ),
        (
            "constraints",
            constraints_to_json(grant.constraints.as_ref()),
        ),
        ("delegable", wire::boolean(grant.delegable)),
        ("delegationChain", string_array(&grant.delegation_chain)),
        (
            "revokedAt",
            match grant.revoked_at {
                Some(value) => wire::number(value),
                None => JsonValue::Null,
            },
        ),
        (
            "usage",
            wire::object(vec![
                ("callsUsed", number_u64(usage.calls_used)),
                ("bytesUsed", number_u64(usage.bytes_used)),
                ("costUnitsUsed", number_u64(usage.cost_units_used)),
                ("activeCalls", number_u64(usage.active_calls as u64)),
            ]),
        ),
        (
            "remaining",
            wire::object(vec![
                ("calls", optional_number_u64(remaining_calls)),
                ("bytes", optional_number_u64(remaining_bytes)),
                ("concurrency", optional_number_u64(remaining_concurrency)),
                ("costUnits", number_u64(remaining_cost_units)),
            ]),
        ),
    ])
}

/// AuditRecord → Console audit.list 条目。只含摘要字段；不返回输入原文。
pub fn audit_record_to_json(record: &AuditRecord) -> JsonValue {
    wire::object(vec![
        ("atMs", wire::number(record.at_ms)),
        (
            "principal",
            wire::object(vec![
                ("kind", wire::string(record.principal_kind)),
                ("id", wire::string(&record.principal_id)),
                ("onBehalfOf", string_array(&record.on_behalf_of)),
            ]),
        ),
        ("capability", wire::string(&record.capability)),
        ("major", wire::number(record.major as i64)),
        ("grantId", optional_string(record.grant_id.as_deref())),
        (
            "capabilityPattern",
            optional_string(record.capability_pattern.as_deref()),
        ),
        ("matchedResources", string_array(&record.matched_resources)),
        (
            "requestedResources",
            string_array(&record.requested_resources),
        ),
        ("decision", wire::string(record.decision.as_str())),
        ("errorCode", optional_string(record.error_code)),
        ("reason", optional_string(record.reason)),
        ("missing", string_array(&record.missing)),
        ("approvalId", optional_string(record.approval_id.as_deref())),
        (
            "inputDigest",
            optional_string(record.input_digest.as_deref()),
        ),
        ("binding", optional_string(record.binding.as_deref())),
        ("traceId", optional_string(record.trace_id.as_deref())),
        ("runId", optional_string(record.run_id.as_deref())),
        ("nodeId", optional_string(record.node_id.as_deref())),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use kitx_governance::{Principal, ResourceKind};

    fn sample_grant() -> Grant {
        let issuer = Principal::account("issuer.test/acct-1");
        let subject = Principal::device("node-1")
            .with_account_id("issuer.test/acct-1")
            .with_device_id("node-1");
        Grant::new(
            "grant-console-unit",
            issuer,
            subject,
            vec!["kitx.system.info@1".to_string()],
            vec![ResourcePattern::new(ResourceKind::Device, "camera").unwrap()],
        )
        .with_constraints(Constraints {
            expires_at: Some(1_890_000_000_000),
            max_calls: Some(4),
            max_bytes: Some(100),
            max_concurrency: Some(2),
            ..Default::default()
        })
        .with_revoked_at(Some(1_790_000_000_000))
    }

    #[test]
    fn grant_json_has_usage_remaining_and_no_plaintext_secrets() {
        let grant = sample_grant();
        let usage = UsageSnapshot {
            calls_used: 1,
            bytes_used: 40,
            cost_units_used: 0,
            active_calls: 0,
        };
        let json = grant_to_json(&grant, &usage);
        assert_eq!(
            json.lookup("grantId").and_then(JsonValue::as_str),
            Some("grant-console-unit")
        );
        assert_eq!(
            json.lookup("revokedAt").and_then(JsonValue::as_integer),
            Some(1_790_000_000_000)
        );
        assert_eq!(
            json.lookup("usage")
                .and_then(|u| u.lookup("callsUsed"))
                .and_then(JsonValue::as_integer),
            Some(1)
        );
        assert_eq!(
            json.lookup("remaining")
                .and_then(|r| r.lookup("calls"))
                .and_then(JsonValue::as_integer),
            Some(3)
        );
        assert_eq!(
            json.lookup("remaining")
                .and_then(|r| r.lookup("bytes"))
                .and_then(JsonValue::as_integer),
            Some(60)
        );
        assert_eq!(
            json.lookup("remaining")
                .and_then(|r| r.lookup("concurrency"))
                .and_then(JsonValue::as_integer),
            Some(2)
        );
        assert_eq!(
            json.lookup("constraints")
                .and_then(|c| c.lookup("requireApproval"))
                .and_then(JsonValue::as_bool),
            Some(false)
        );
        assert_eq!(
            json.lookup("resources")
                .and_then(|r| r.as_array())
                .map(|a| a.len()),
            Some(1)
        );
        assert!(json.lookup("input").is_none());
    }

    #[test]
    fn audit_json_has_decision_and_digest_but_no_input_plaintext() {
        let record = AuditRecord {
            at_ms: 1_700_000_000_000,
            principal_kind: "local_user",
            principal_id: "u-test".to_string(),
            on_behalf_of: vec!["device:node-x".to_string()],
            capability: "kitx.tmpfs.read".to_string(),
            major: 1,
            grant_id: Some("grant-x".to_string()),
            capability_pattern: Some("kitx.tmpfs.read@1".to_string()),
            matched_resources: vec!["resource:acct-photo".to_string()],
            requested_resources: vec!["resource:acct-photo".to_string()],
            decision: kitx_governance::AuditDecision::Deny,
            error_code: Some("permission.denied"),
            reason: Some("quota_exceeded"),
            missing: Vec::new(),
            approval_id: None,
            input_digest: Some("sha256:abc".to_string()),
            binding: Some("kitx.system.info".to_string()),
            trace_id: Some("trace-1".to_string()),
            run_id: None,
            node_id: Some("node-test".to_string()),
        };
        let json = audit_record_to_json(&record);
        assert_eq!(
            json.lookup("decision").and_then(JsonValue::as_str),
            Some("deny")
        );
        assert_eq!(
            json.lookup("reason").and_then(JsonValue::as_str),
            Some("quota_exceeded")
        );
        assert_eq!(
            json.lookup("inputDigest").and_then(JsonValue::as_str),
            Some("sha256:abc")
        );
        assert!(json.lookup("input").is_none());
        assert!(json.lookup("output").is_none());
    }
}
