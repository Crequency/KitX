//! Operator-authored peer grants：生产路径的远程 peer 授权（替代 test-only `--listen-e2e-grant-peer`）。
//!
//! 目标：远程节点调用仍由目标端 Kernel 的 `GovernanceAuthorizer`（同一 `GrantStore`）真正判定；
//! 这里的 loader 只是把**操作者显式写下的**受限 Grant 解析为 `kitx_governance::Grant` 并插入
//! `GrantStore`。没有缺省 wildcard，并且 operator 解析边界**显式拒绝显式/隐式通配**：
//! capability pattern 含 `*` 直接报错，缺省 `@major`（等价 `@*`）也拒绝；resource pattern 含 `*` 或 `?` 直接报错。
//! 通用 Governance 的 wildcard 规则不变（只收紧 operator 文件这一条生产限权路径）。
//! `capabilities` 必填、`resources` 必填（可空数组）、`constraints.maxCalls` 必填。每个 Grant 的 subject 必须精确等于远端 `VerifiedPeer.governance_principal()`：
//! `device(nodeId).accountId(issuer/account).deviceId(nodeId)`。
//!
//! 文件（version 1，root object）：
//! ```json
//! {
//!   "version": 1,
//!   "grants": [{
//!     "grantId": "grant-operator-camera",
//!     "issuer": { "kind": "local_user", "id": "operator" },
//!     "subject": { "kind": "device", "id": "<nodeId>", "accountId": "<issuer>/<account>", "deviceId": "<nodeId>" },
//!     "capabilities": ["kitx.camera.capture@1", "kitx.tmpfs.read@1"],
//!     "resources": ["device:camera", { "kind": "resource", "pattern": "acct-photo" }],
//!     "constraints": { "maxCalls": 4, "maxBytes": 1048576, "maxConcurrency": 1, "expiresAt": "2026-12-21T00:00:00Z" }
//!   }]
//! }
//! ```
//! - `issuer` 可省（默认 `local_user:operator`）；`subject` 必填且必须为 device 主体（`id==deviceId`，
//!   `accountId` 必填 = remote 的 `VerifiedPeer.scoped_account_id()`）。
//! - `resources` 支持字符串 `"kind:pattern"` 或 `{ "kind": "...", "pattern": "..." }`；必填，可为 []。
//! - `constraints.maxCalls` 必填且 >= 1；`maxBytes`/`maxConcurrency` 可选；`expiresAt` 可选
//!   （RFC 3339 UTC 字符串或 epoch ms 数字）。未知字段/未知约束直接拒绝，不静默忽略。
//! - operator peer grant 不可转授（`delegable` 只能为 false，`delegationChain` 只能为空）。
//! - 撤销用 `GrantStore::revoke`（或本模块 `revoke_operator_grant`）；到期由 governance 按
//!   `constraints.expiresAt` 拒绝。每次允许/拒绝在 `Authorizer::audit_records()` 中带 grantId。
//!
//! CLI 集成（m2-ipc-cli）：`--operator-grant-file <json>` → `install_operator_grant_file(
//! assembled.governance.store(), &path)` → 日志每项 `OperatorGrantSummary::to_line()`。

use std::collections::HashSet;
use std::fmt;
use std::path::Path;

use kitx_governance::{
    Constraints, Grant, GrantStore, Principal, PrincipalKind, ResourceKind, ResourcePattern,
};
use kitx_standard::json::JsonValue;

/// operator grant 文件当前版本。
pub const OPERATOR_GRANT_FILE_VERSION: u32 = 1;
/// `issuer` 省略时的默认本地操作者 id（`Principal::local_user`）。
pub const OPERATOR_ISSUER_ID: &str = "operator";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OperatorGrantError {
    pub reason: &'static str,
    pub message: String,
}

impl OperatorGrantError {
    fn invalid(message: impl Into<String>) -> Self {
        Self {
            reason: "invalid_operator_grant",
            message: message.into(),
        }
    }

    pub fn reason(&self) -> &'static str {
        self.reason
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for OperatorGrantError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.reason, self.message)
    }
}

impl std::error::Error for OperatorGrantError {}

/// 可审计的 operator grant 摘要（不含内部 usage；usage 从 GrantStore::usage 读）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OperatorGrantSummary {
    pub grant_id: String,
    pub issuer: String,
    pub subject_node_id: String,
    pub subject_account_scope: String,
    pub capabilities: Vec<String>,
    pub resources: Vec<String>,
    pub max_calls: Option<u64>,
    pub max_bytes: Option<u64>,
    pub max_concurrency: Option<u32>,
    pub expires_at_unix_ms: Option<i64>,
}

fn optional_u64(
    value: Option<&JsonValue>,
    context: &str,
    key: &str,
) -> Result<Option<u64>, OperatorGrantError> {
    let Some(raw) = value else { return Ok(None) };
    let Some(number) = raw.as_integer() else {
        return Err(OperatorGrantError::invalid(format!(
            "{context}.{key} must be an integer"
        )));
    };
    u64::try_from(number)
        .map(Some)
        .map_err(|_| OperatorGrantError::invalid(format!("{context}.{key} is out of range")))
}

impl OperatorGrantSummary {
    /// 稳定的单行摘要（CLI 可写 stderr；不含输入原文/凭据）。
    pub fn to_line(&self) -> String {
        let list = |items: &[String]| {
            if items.is_empty() {
                "-".to_string()
            } else {
                items.join(",")
            }
        };
        format!(
            "[operator-grant] grantId={} issuer={} subject={} account={} capabilities={} resources={} maxCalls={} maxBytes={} maxConcurrency={} expiresAtUnixMs={}",
            self.grant_id,
            self.issuer,
            self.subject_node_id,
            self.subject_account_scope,
            list(&self.capabilities),
            list(&self.resources),
            self.max_calls.map(|v| v.to_string()).unwrap_or_else(|| "-".to_string()),
            self.max_bytes.map(|v| v.to_string()).unwrap_or_else(|| "-".to_string()),
            self.max_concurrency.map(|v| v.to_string()).unwrap_or_else(|| "-".to_string()),
            self.expires_at_unix_ms.map(|v| v.to_string()).unwrap_or_else(|| "-".to_string()),
        )
    }
}

/// `Grant` → 摘要（日志/审计/测试断言用）。
pub fn describe_operator_grant(grant: &Grant) -> OperatorGrantSummary {
    let constraints = grant.constraints.as_ref();
    OperatorGrantSummary {
        grant_id: grant.grant_id.clone(),
        issuer: format!("{}:{}", grant.issuer.kind.as_str(), grant.issuer.id),
        subject_node_id: grant.subject.id.clone(),
        subject_account_scope: grant.subject.account_id.clone().unwrap_or_default(),
        capabilities: grant.capabilities.clone(),
        resources: grant
            .resources
            .iter()
            .map(ResourcePattern::as_spec)
            .collect(),
        max_calls: constraints.and_then(|value| value.max_calls),
        max_bytes: constraints.and_then(|value| value.max_bytes),
        max_concurrency: constraints.and_then(|value| value.max_concurrency),
        expires_at_unix_ms: constraints.and_then(|value| value.expires_at),
    }
}

pub fn summarize_operator_grants(grants: &[Grant]) -> Vec<OperatorGrantSummary> {
    grants.iter().map(describe_operator_grant).collect()
}

fn object<'a>(
    value: &'a JsonValue,
    context: &str,
) -> Result<&'a Vec<(String, JsonValue)>, OperatorGrantError> {
    value
        .as_object()
        .ok_or_else(|| OperatorGrantError::invalid(format!("{context} must be a JSON object")))
}

fn check_known_fields(
    object: &[(String, JsonValue)],
    allowed: &[&str],
    context: &str,
) -> Result<(), OperatorGrantError> {
    for (key, _) in object {
        if !allowed.contains(&key.as_str()) {
            return Err(OperatorGrantError::invalid(format!(
                "{context} contains unknown field `{key}`"
            )));
        }
    }
    Ok(())
}

fn required_string<'a>(
    value: &'a JsonValue,
    key: &str,
    context: &str,
) -> Result<&'a str, OperatorGrantError> {
    let text = value
        .lookup(key)
        .and_then(JsonValue::as_str)
        .ok_or_else(|| OperatorGrantError::invalid(format!("{context}.{key} must be a string")))?;
    if text.is_empty() {
        return Err(OperatorGrantError::invalid(format!(
            "{context}.{key} must not be empty"
        )));
    }
    Ok(text)
}

fn parse_principal(value: &JsonValue, context: &str) -> Result<Principal, OperatorGrantError> {
    let fields = object(value, context)?;
    check_known_fields(fields, &["kind", "id", "accountId", "deviceId"], context)?;
    let kind_text = required_string(value, "kind", context)?;
    let kind = PrincipalKind::from_str(kind_text).ok_or_else(|| {
        OperatorGrantError::invalid(format!("{context}.kind is not a known principal kind"))
    })?;
    let id = required_string(value, "id", context)?;
    let mut principal = Principal::new(kind, id);
    if let Some(account) = value.lookup("accountId") {
        let text = account
            .as_str()
            .filter(|text| !text.is_empty())
            .ok_or_else(|| {
                OperatorGrantError::invalid(format!(
                    "{context}.accountId must be a non-empty string"
                ))
            })?;
        principal = principal.with_account_id(text);
    }
    if let Some(device) = value.lookup("deviceId") {
        let text = device
            .as_str()
            .filter(|text| !text.is_empty())
            .ok_or_else(|| {
                OperatorGrantError::invalid(format!(
                    "{context}.deviceId must be a non-empty string"
                ))
            })?;
        principal = principal.with_device_id(text);
    }
    principal.validate().map_err(|error| {
        OperatorGrantError::invalid(format!(
            "{context}: {}: {}",
            error.code_str(),
            error.message()
        ))
    })?;
    Ok(principal)
}

fn parse_resource_pattern(
    value: &JsonValue,
    context: &str,
) -> Result<ResourcePattern, OperatorGrantError> {
    if let Some(text) = value.as_str() {
        if !text.contains(':') && (text.contains('*') || text.contains('?')) {
            return Err(OperatorGrantError::invalid(format!(
                "{context} must not contain wildcard characters '*' or '?' (operator grants must name concrete resources): {text}"
            )));
        }
        let pattern = ResourcePattern::parse(text).map_err(|error| {
            OperatorGrantError::invalid(format!(
                "{context}: {}: {}",
                error.code_str(),
                error.message()
            ))
        })?;
        reject_operator_resource_wildcard(&pattern, context)?;
        return Ok(pattern);
    }
    let fields = object(value, context)?;
    check_known_fields(fields, &["kind", "pattern"], context)?;
    let kind_text = required_string(value, "kind", context)?;
    let kind = ResourceKind::from_str(kind_text).ok_or_else(|| {
        OperatorGrantError::invalid(format!("{context}.kind is not a known resource kind"))
    })?;
    let pattern_text = required_string(value, "pattern", context)?;
    let pattern = ResourcePattern::new(kind, pattern_text).map_err(|error| {
        OperatorGrantError::invalid(format!(
            "{context}: {}: {}",
            error.code_str(),
            error.message()
        ))
    })?;
    reject_operator_resource_wildcard(&pattern, context)?;
    Ok(pattern)
}

/// operator grant 是生产限权路径：resource 必须是具体值，不能含路径/媒体/网络通配。
/// 通用 Governance 的 wildcard 语义不变；这里只在 operator 文件解析边界收紧。
fn reject_operator_resource_wildcard(
    pattern: &ResourcePattern,
    context: &str,
) -> Result<(), OperatorGrantError> {
    if pattern.pattern.contains('*') || pattern.pattern.contains('?') {
        return Err(OperatorGrantError::invalid(format!(
            "{context} must not contain wildcard characters '*' or '?' (operator grants must name concrete resources): {}",
            pattern.as_spec()
        )));
    }
    Ok(())
}

fn parse_expires_at(value: &JsonValue, context: &str) -> Result<Option<i64>, OperatorGrantError> {
    let Some(raw) = value.lookup("expiresAt") else {
        return Ok(None);
    };
    if let Some(text) = raw.as_str() {
        let parsed = crate::time::parse_utc_ms(text).ok_or_else(|| {
            OperatorGrantError::invalid(format!(
                "{context}.expiresAt must be an RFC 3339 UTC timestamp"
            ))
        })?;
        return Ok(Some(parsed));
    }
    if let Some(number) = raw.as_integer() {
        let parsed = i64::try_from(number).map_err(|_| {
            OperatorGrantError::invalid(format!("{context}.expiresAt is out of range"))
        })?;
        return Ok(Some(parsed));
    }
    Err(OperatorGrantError::invalid(format!(
        "{context}.expiresAt must be an RFC 3339 string or an epoch-ms integer"
    )))
}

fn parse_grant(value: &JsonValue, index: usize) -> Result<Grant, OperatorGrantError> {
    let context = format!("grants[{index}]");
    let fields = object(value, &context)?;
    check_known_fields(
        fields,
        &[
            "grantId",
            "issuer",
            "subject",
            "capabilities",
            "resources",
            "constraints",
            "delegable",
            "delegationChain",
        ],
        &context,
    )?;

    let grant_id = required_string(value, "grantId", &context)?.to_string();
    let issuer = match value.lookup("issuer") {
        Some(issuer) => parse_principal(issuer, &format!("{context}.issuer"))?,
        None => Principal::local_user(OPERATOR_ISSUER_ID),
    };
    let subject_value = value
        .lookup("subject")
        .ok_or_else(|| OperatorGrantError::invalid(format!("{context}.subject is required")))?;
    let subject = parse_principal(subject_value, &format!("{context}.subject"))?;
    if subject.kind != PrincipalKind::Device {
        return Err(OperatorGrantError::invalid(format!(
            "{context}.subject must be a device principal"
        )));
    }
    if subject.account_id.as_deref().unwrap_or("").is_empty() {
        return Err(OperatorGrantError::invalid(format!(
            "{context}.subject.accountId is required (issuer/account scope)"
        )));
    }
    if subject.device_id.as_deref() != Some(subject.id.as_str()) {
        return Err(OperatorGrantError::invalid(format!(
            "{context}.subject.deviceId must equal subject.id"
        )));
    }

    let capabilities = value
        .lookup("capabilities")
        .and_then(JsonValue::as_array)
        .ok_or_else(|| {
            OperatorGrantError::invalid(format!("{context}.capabilities must be an array"))
        })?;
    if capabilities.is_empty() {
        return Err(OperatorGrantError::invalid(format!(
            "{context}.capabilities must not be empty"
        )));
    }
    let mut parsed_capabilities = Vec::with_capacity(capabilities.len());
    for (capability_index, capability) in capabilities.iter().enumerate() {
        let text = capability
            .as_str()
            .filter(|text| !text.is_empty())
            .ok_or_else(|| {
                OperatorGrantError::invalid(format!(
                    "{context}.capabilities[{capability_index}] must be a non-empty string"
                ))
            })?;
        if text.contains('*') {
            return Err(OperatorGrantError::invalid(format!(
                "{context}.capabilities[{capability_index}] must not contain wildcard '*' (operator grants must name concrete capabilities): {text}"
            )));
        }
        // spec/09 §3.1: 能力模式缺省 @major 等价 @*，在 operator 路径也属于隐式通配，必须要求明确 major。
        if !text.contains('@') {
            return Err(OperatorGrantError::invalid(format!(
                "{context}.capabilities[{capability_index}] must include a concrete @major (implicit @* wildcard is not allowed in operator grants): {text}"
            )));
        }
        parsed_capabilities.push(text.to_string());
    }

    let resources = value
        .lookup("resources")
        .and_then(JsonValue::as_array)
        .ok_or_else(|| {
            OperatorGrantError::invalid(format!("{context}.resources must be an array (may be [])"))
        })?;
    let mut parsed_resources = Vec::with_capacity(resources.len());
    for (resource_index, resource) in resources.iter().enumerate() {
        parsed_resources.push(parse_resource_pattern(
            resource,
            &format!("{context}.resources[{resource_index}]"),
        )?);
    }

    if let Some(delegable) = value.lookup("delegable") {
        match delegable.as_bool() {
            Some(false) => {}
            _ => {
                return Err(OperatorGrantError::invalid(format!(
                    "{context}.delegable must be false for an operator peer grant"
                )))
            }
        }
    }
    if let Some(chain) = value.lookup("delegationChain") {
        if chain
            .as_array()
            .map(|items| !items.is_empty())
            .unwrap_or(true)
        {
            return Err(OperatorGrantError::invalid(format!(
                "{context}.delegationChain must be empty for an operator peer grant"
            )));
        }
    }

    let constraints_value = value.lookup("constraints").ok_or_else(|| {
        OperatorGrantError::invalid(format!(
            "{context}.constraints is required (at least maxCalls)"
        ))
    })?;
    let constraint_context = format!("{context}.constraints");
    let constraint_fields = object(constraints_value, &constraint_context)?;
    check_known_fields(
        constraint_fields,
        &["maxCalls", "maxBytes", "maxConcurrency", "expiresAt"],
        &constraint_context,
    )?;
    let max_calls = required_u64(constraints_value, "maxCalls", &constraint_context)?;
    if max_calls == 0 {
        return Err(OperatorGrantError::invalid(format!(
            "{constraint_context}.maxCalls must be at least 1"
        )));
    }
    let max_bytes = optional_u64(
        constraints_value.lookup("maxBytes"),
        &constraint_context,
        "maxBytes",
    )?;
    let max_concurrency = match optional_u64(
        constraints_value.lookup("maxConcurrency"),
        &constraint_context,
        "maxConcurrency",
    )? {
        Some(value) => {
            if value == 0 {
                return Err(OperatorGrantError::invalid(format!(
                    "{constraint_context}.maxConcurrency must be at least 1"
                )));
            }
            Some(u32::try_from(value).map_err(|_| {
                OperatorGrantError::invalid(format!(
                    "{constraint_context}.maxConcurrency is out of range"
                ))
            })?)
        }
        None => None,
    };
    let expires_at = parse_expires_at(constraints_value, &constraint_context)?;
    let constraints = Constraints {
        expires_at,
        max_calls: Some(max_calls),
        max_concurrency,
        max_bytes,
        cost_units: 0,
        time_window: None,
        require_approval: false,
    };

    let grant = Grant::new(
        grant_id,
        issuer,
        subject,
        parsed_capabilities,
        parsed_resources,
    )
    .with_constraints(constraints);
    grant.validate().map_err(|error| {
        OperatorGrantError::invalid(format!(
            "{context}: {}: {}",
            error.code_str(),
            error.message()
        ))
    })?;
    Ok(grant)
}

fn required_u64(value: &JsonValue, key: &str, context: &str) -> Result<u64, OperatorGrantError> {
    let raw = value
        .lookup(key)
        .ok_or_else(|| OperatorGrantError::invalid(format!("{context}.{key} is required")))?;
    let Some(number) = raw.as_integer() else {
        return Err(OperatorGrantError::invalid(format!(
            "{context}.{key} must be an integer"
        )));
    };
    u64::try_from(number)
        .map_err(|_| OperatorGrantError::invalid(format!("{context}.{key} is out of range")))
}

/// 解析 operator peer-grant 文档（version 1）。不触碰 GrantStore。
pub fn parse_operator_grant_document(text: &str) -> Result<Vec<Grant>, OperatorGrantError> {
    let value = kitx_standard::json::parse_json(text)
        .map_err(|_| OperatorGrantError::invalid("operator grant document is not valid JSON"))?;
    let fields = object(&value, "operator grant document")?;
    check_known_fields(fields, &["version", "grants"], "operator grant document")?;
    let version = value
        .lookup("version")
        .and_then(JsonValue::as_integer)
        .ok_or_else(|| {
            OperatorGrantError::invalid("operator grant document.version is required")
        })?;
    if version != OPERATOR_GRANT_FILE_VERSION as i128 {
        return Err(OperatorGrantError::invalid(format!(
            "unsupported operator grant document version {version}; expected {OPERATOR_GRANT_FILE_VERSION}"
        )));
    }
    let grants_value = value
        .lookup("grants")
        .and_then(JsonValue::as_array)
        .ok_or_else(|| {
            OperatorGrantError::invalid("operator grant document.grants must be an array")
        })?;
    let mut grants = Vec::with_capacity(grants_value.len());
    let mut seen = HashSet::new();
    for (index, grant_value) in grants_value.iter().enumerate() {
        let grant = parse_grant(grant_value, index)?;
        if !seen.insert(grant.grant_id.clone()) {
            return Err(OperatorGrantError::invalid(format!(
                "duplicate grantId `{}` in operator grant document",
                grant.grant_id
            )));
        }
        grants.push(grant);
    }
    Ok(grants)
}

/// 从文件读取并解析 operator peer-grant 文档。
pub fn load_operator_grant_file(path: &Path) -> Result<Vec<Grant>, OperatorGrantError> {
    let text = std::fs::read_to_string(path).map_err(|error| {
        OperatorGrantError::invalid(format!(
            "cannot read operator grant file {}: {error}",
            path.display()
        ))
    })?;
    parse_operator_grant_document(&text).map_err(|error| OperatorGrantError {
        reason: error.reason,
        message: format!("{}: {}", path.display(), error.message),
    })
}

/// 把已解析的 grants 安装到目标 Node 的 GrantStore（实际授权仍由 GovernanceAuthorizer 判定）。
pub fn install_operator_grants(
    store: &GrantStore,
    grants: &[Grant],
) -> Result<Vec<OperatorGrantSummary>, OperatorGrantError> {
    let mut seen = HashSet::new();
    for grant in grants {
        if !seen.insert(grant.grant_id.clone()) {
            return Err(OperatorGrantError::invalid(format!(
                "duplicate grantId `{}` in operator grant set",
                grant.grant_id
            )));
        }
        grant.validate().map_err(|error| {
            OperatorGrantError::invalid(format!(
                "grant {}: {}: {}",
                grant.grant_id,
                error.code_str(),
                error.message()
            ))
        })?;
        if grant.delegable {
            return Err(OperatorGrantError::invalid(format!(
                "operator grant {} must not be delegable",
                grant.grant_id
            )));
        }
        if !grant.delegation_chain.is_empty() {
            return Err(OperatorGrantError::invalid(format!(
                "operator grant {} must not carry a delegation chain",
                grant.grant_id
            )));
        }
        if store.get(&grant.grant_id).is_some() {
            return Err(OperatorGrantError::invalid(format!(
                "grantId `{}` already exists in the GrantStore",
                grant.grant_id
            )));
        }
    }
    for grant in grants {
        store.insert(grant.clone()).map_err(|error| {
            OperatorGrantError::invalid(format!(
                "grant {}: {}: {}",
                grant.grant_id,
                error.code_str(),
                error.message()
            ))
        })?;
    }
    Ok(summarize_operator_grants(grants))
}

/// load + install 一步（CLI `--operator-grant-file` 直接调用）。
pub fn install_operator_grant_file(
    store: &GrantStore,
    path: &Path,
) -> Result<Vec<OperatorGrantSummary>, OperatorGrantError> {
    let grants = load_operator_grant_file(path)?;
    install_operator_grants(store, &grants)
}

/// 操作者撤销一条 operator peer grant（实际 `GrantStore::revoke` 的语义：立即生效、不可复活）。
pub fn revoke_operator_grant(store: &GrantStore, grant_id: &str, now_ms: i64) -> bool {
    store.revoke(grant_id, now_ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_json(expires_at: &str) -> String {
        format!(
            r#"{{
              "version": 1,
              "grants": [{{
                "grantId": "grant-operator-test",
                "subject": {{"kind":"device","id":"node-test","accountId":"issuer.test/acct-test","deviceId":"node-test"}},
                "capabilities": ["kitx.camera.capture@1"],
                "resources": ["device:camera"],
                "constraints": {{"maxCalls": 2, "maxBytes": 4096, "expiresAt": {expires_at}}}
              }}]
            }}"#
        )
    }

    #[test]
    fn parses_operator_grant_document_and_summary() {
        let grants = parse_operator_grant_document(&sample_json("1893456000000")).expect("parse");
        assert_eq!(grants.len(), 1);
        let grant = &grants[0];
        assert_eq!(grant.grant_id, "grant-operator-test");
        assert_eq!(grant.issuer.kind, PrincipalKind::LocalUser);
        assert_eq!(grant.subject.kind, PrincipalKind::Device);
        assert_eq!(
            grant.subject.account_id.as_deref(),
            Some("issuer.test/acct-test")
        );
        let constraints = grant.constraints.as_ref().expect("constraints");
        assert_eq!(constraints.max_calls, Some(2));
        assert_eq!(constraints.max_bytes, Some(4096));
        assert_eq!(constraints.expires_at, Some(1_893_456_000_000));
        let summary = describe_operator_grant(grant);
        assert!(summary.to_line().contains("maxCalls=2"));
        assert!(summary
            .to_line()
            .contains("capabilities=kitx.camera.capture@1"));
    }

    #[test]
    fn rejects_missing_max_calls_and_unknown_fields() {
        let missing = sample_json("1893456000000").replace(r#""maxCalls": 2, "#, "");
        assert!(parse_operator_grant_document(&missing).is_err());
        let unknown = sample_json("1893456000000")
            .replace(r#""maxCalls": 2"#, r#""maxCalls": 2, "wildcard": true"#);
        assert!(parse_operator_grant_document(&unknown).is_err());
    }

    #[test]
    fn accepts_rfc3339_expires_at() {
        let grants = parse_operator_grant_document(&sample_json(r#""2030-01-01T00:00:00Z""#))
            .expect("RFC3339 expiresAt accepted");
        assert_eq!(
            grants[0].constraints.as_ref().and_then(|c| c.expires_at),
            crate::time::parse_utc_ms("2030-01-01T00:00:00Z")
        );
    }

    #[test]
    fn rejects_wildcard_capability_patterns() {
        for capability in [
            "*",
            "*@1",
            "kitx.*@1",
            "kitx.camera.capture@*",
            // spec/09：缺省 @major 等价 @*，在 operator 路径属于隐式通配，也必须拒绝。
            "kitx.camera.capture",
        ] {
            let document =
                sample_json("1893456000000").replace("kitx.camera.capture@1", capability);
            let error = parse_operator_grant_document(&document)
                .expect_err("operator wildcard capability must be rejected");
            let message = error.to_string();
            assert!(
                message.contains("wildcard"),
                "capability {capability:?} should fail with an explicit wildcard error: {message}"
            );
        }
    }

    #[test]
    fn rejects_wildcard_resource_patterns() {
        let cases = [
            r#"["*"]"#,
            r#"["device:*"]"#,
            r#"[{"kind":"device","pattern":"*"}]"#,
            r#"["resource:*"]"#,
            r#"["path:~/Pictures/**"]"#,
            r#"["media:image/*"]"#,
            r#"["network:*.example.com:443"]"#,
            r#"["device:cam?"]"#,
        ];
        for resources in cases {
            let document = sample_json("1893456000000").replace(r#"["device:camera"]"#, resources);
            let error = parse_operator_grant_document(&document)
                .expect_err("operator wildcard resource must be rejected");
            let message = error.to_string();
            assert!(
                message.contains("wildcard"),
                "resources {resources} should fail with an explicit wildcard error: {message}"
            );
        }
    }

    #[test]
    fn accepts_concrete_capabilities_and_resources() {
        let document = sample_json("1893456000000")
            .replace("kitx.camera.capture@1", "kitx.system.info@1")
            .replace(r#"["device:camera"]"#, r#"["resource:acct-photo"]"#);
        let grants = parse_operator_grant_document(&document).expect("concrete values accepted");
        assert_eq!(
            grants[0].capabilities,
            vec!["kitx.system.info@1".to_string()]
        );
        assert_eq!(
            grants[0]
                .resources
                .iter()
                .map(ResourcePattern::as_spec)
                .collect::<Vec<_>>(),
            vec!["resource:acct-photo".to_string()]
        );

        // object-form concrete resource is accepted too.
        let object_document = sample_json("1893456000000").replace(
            r#"["device:camera"]"#,
            r#"[{"kind":"device","pattern":"camera"}]"#,
        );
        assert!(parse_operator_grant_document(&object_document).is_ok());
    }
}
