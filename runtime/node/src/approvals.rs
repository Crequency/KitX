//! Console 审批注册表（Phase 1/2）：内存 pending/terminal、一次性唤醒、TTL 与脱敏卡面。
//!
//! 本模块不依赖 server/protocol，也不执行任何工具；它只负责：
//! - `ApprovalView`：可上 wire 的审批卡（**绝不包含 Agent `action.input` 原文**）；
//! - `ApprovalRegistry`：pending 注册/列表/一次性 resolve/过期/按 run 取消；
//! - `ApprovalWait`：worker 侧阻塞等待（channel），server 主循环不阻塞。
//!
//! 安全边界与 Node 其它本地 API 一致：stdio 同 OS 用户可信；这里不校验调用者身份。
//! `requestId` 在 Phase 1 只是 `approvalId` 的兼容别名，不代表 governance 的
//! `ApprovalChallenge.request_id`；旧 `resolve_approval` 仅在唯一匹配时使用。

use std::collections::{HashMap, VecDeque};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kitx_standard::json::{to_json_string, JsonValue, Number};
use kitx_standard::sha256::sha256_hex;

/// 用户审批默认有效期（Lead Wave13：300s，取 min(run deadline)）。
pub const DEFAULT_APPROVAL_TTL_MS: u64 = 300_000;
/// 单张卡允许的最大 JSON 字节（防止把大对象塞进 pending）。
pub const MAX_APPROVAL_CARD_BYTES: usize = 256 * 1024;
/// pending 总上限（超过时 run fail-closed，不静默丢卡）。
pub const MAX_PENDING_APPROVALS: usize = 64;
/// 单个 run 的 pending 上限。
pub const MAX_PENDING_PER_RUN: usize = 16;
/// 终态保留条数（UI 刷新/本地审计；不持久化）。
pub const MAX_TERMINAL_APPROVALS: usize = 256;
/// reason 文本上限（只作展示/审计，不可信文本）。
pub const MAX_REASON_CHARS: usize = 512;
/// approvals.list 默认条数。
pub const DEFAULT_LIST_LIMIT: usize = 50;
/// approvals.list 单页上限（与 audit/invocations 一致）。
pub const MAX_LIST_LIMIT: usize = 200;

fn text(value: &str) -> JsonValue {
    JsonValue::String(value.to_string())
}

fn number(value: u64) -> JsonValue {
    JsonValue::Number(Number::new(value.to_string()))
}

fn opt_text(value: Option<&str>) -> JsonValue {
    match value {
        Some(value) => text(value),
        None => JsonValue::Null,
    }
}

fn sanitize_principal(value: &JsonValue, depth: usize) -> Option<JsonValue> {
    let _ = value.as_object()?;
    let mut pairs: Vec<(&str, JsonValue)> = Vec::new();
    for key in ["kind", "id", "accountId", "deviceId"] {
        if let Some(text) = value.lookup(key).and_then(JsonValue::as_str) {
            if !text.trim().is_empty() {
                pairs.push((key, JsonValue::String(text.to_string())));
            }
        }
    }
    if depth > 0 {
        if let Some(parent) = value.lookup("onBehalfOf") {
            if let Some(parent) = sanitize_principal(parent, depth - 1) {
                pairs.push(("onBehalfOf", parent));
            }
        }
    }
    Some(JsonValue::Object(
        pairs
            .into_iter()
            .map(|(key, value)| (key.to_string(), value))
            .collect(),
    ))
}

fn sanitize_string_list(value: Option<&JsonValue>) -> Option<JsonValue> {
    let items = value?.as_array()?;
    Some(JsonValue::Array(
        items
            .iter()
            .filter_map(JsonValue::as_str)
            .map(|text| JsonValue::String(text.to_string()))
            .collect(),
    ))
}

/// Agent `action` 的**白名单投影**：只保留审批 UI/Audit 需要的字段。
/// input（含任意嵌套 input）与未来未知字段一律不复制。
fn sanitize_agent_action(value: &JsonValue) -> Option<JsonValue> {
    let _ = value.as_object()?;
    let mut pairs: Vec<(&str, JsonValue)> = Vec::new();
    for key in ["class", "summary", "node", "provider", "effects"] {
        if let Some(text) = value.lookup(key).and_then(JsonValue::as_str) {
            pairs.push((key, JsonValue::String(text.to_string())));
        }
    }
    if let Some(capability) = value.lookup("capability").and_then(JsonValue::as_object) {
        let mut fields: Vec<(&str, JsonValue)> = Vec::new();
        if let Some(id) = capability
            .iter()
            .find(|(key, _)| key.as_str() == "id")
            .and_then(|(_, value)| value.as_str())
        {
            fields.push(("id", JsonValue::String(id.to_string())));
        }
        if let Some(major) = capability
            .iter()
            .find(|(key, _)| key.as_str() == "major")
            .and_then(|(_, value)| value.as_integer())
        {
            if major >= 0 {
                fields.push(("major", JsonValue::Number(Number::new(major.to_string()))));
            }
        }
        if !fields.is_empty() {
            pairs.push((
                "capability",
                JsonValue::Object(
                    fields
                        .into_iter()
                        .map(|(key, value)| (key.to_string(), value))
                        .collect(),
                ),
            ));
        }
    }
    if let Some(permissions) = sanitize_string_list(value.lookup("permissions")) {
        pairs.push(("permissions", permissions));
    }
    if let Some(requires) = value
        .lookup("requiresApproval")
        .and_then(JsonValue::as_bool)
    {
        pairs.push(("requiresApproval", JsonValue::Bool(requires)));
    }
    if let Some(cost) = value.lookup("costUnits").and_then(JsonValue::as_integer) {
        if cost >= 0 {
            pairs.push((
                "costUnits",
                JsonValue::Number(Number::new(cost.to_string())),
            ));
        }
    }
    if let Some(cost) = value.lookup("inputDigest").and_then(JsonValue::as_str) {
        pairs.push(("inputDigest", JsonValue::String(cost.to_string())));
    }
    if let Some(install) = value.lookup("install").and_then(sanitize_install) {
        pairs.push(("install", install));
    }
    if let Some(grant) = value.lookup("grant").and_then(sanitize_grant) {
        pairs.push(("grant", grant));
    }
    if let Some(baseline) = value.lookup("baseline").and_then(sanitize_baseline) {
        pairs.push(("baseline", baseline));
    }
    Some(JsonValue::Object(
        pairs
            .into_iter()
            .map(|(key, value)| (key.to_string(), value))
            .collect(),
    ))
}

fn sanitize_install(value: &JsonValue) -> Option<JsonValue> {
    let _ = value.as_object()?;
    let mut pairs: Vec<(&str, JsonValue)> = Vec::new();
    for key in ["providerId", "version", "packageDigest", "reason"] {
        if let Some(text) = value.lookup(key).and_then(JsonValue::as_str) {
            pairs.push((key, JsonValue::String(text.to_string())));
        }
    }
    Some(JsonValue::Object(
        pairs
            .into_iter()
            .map(|(key, value)| (key.to_string(), value))
            .collect(),
    ))
}

fn sanitize_grant(value: &JsonValue) -> Option<JsonValue> {
    let _ = value.as_object()?;
    let mut pairs: Vec<(&str, JsonValue)> = Vec::new();
    if let Some(subject) = value
        .lookup("subject")
        .and_then(|value| sanitize_principal(value, 4))
    {
        pairs.push(("subject", subject));
    }
    if let Some(capabilities) = sanitize_string_list(value.lookup("capabilities")) {
        pairs.push(("capabilities", capabilities));
    }
    if let Some(resources) = sanitize_string_list(value.lookup("resources")) {
        pairs.push(("resources", resources));
    }
    if let Some(reason) = value.lookup("reason").and_then(JsonValue::as_str) {
        pairs.push(("reason", JsonValue::String(reason.to_string())));
    }
    Some(JsonValue::Object(
        pairs
            .into_iter()
            .map(|(key, value)| (key.to_string(), value))
            .collect(),
    ))
}

fn sanitize_baseline(value: &JsonValue) -> Option<JsonValue> {
    let _ = value.as_object()?;
    let mut pairs: Vec<(&str, JsonValue)> = Vec::new();
    for key in ["signature", "sourceRevocation", "platform", "permissions"] {
        if let Some(text) = value.lookup(key).and_then(JsonValue::as_str) {
            pairs.push((key, JsonValue::String(text.to_string())));
        }
    }
    if let Some(clear) = value.lookup("clear").and_then(JsonValue::as_bool) {
        pairs.push(("clear", JsonValue::Bool(clear)));
    }
    if let Some(notes) = sanitize_string_list(value.lookup("notes")) {
        pairs.push(("notes", notes));
    }
    Some(JsonValue::Object(
        pairs
            .into_iter()
            .map(|(key, value)| (key.to_string(), value))
            .collect(),
    ))
}

fn sanitize_workflow_card(value: &JsonValue) -> Option<JsonValue> {
    let Some(_) = value.as_object() else {
        return None;
    };
    let mut pairs: Vec<(&str, JsonValue)> = Vec::new();
    for key in [
        "approvalId",
        "runId",
        "traceId",
        "nodeId",
        "prompt",
        "capability",
        "materialDigest",
    ] {
        if let Some(text) = value.lookup(key).and_then(JsonValue::as_str) {
            pairs.push((key, JsonValue::String(text.to_string())));
        }
    }
    for key in ["permissions", "effects", "gates"] {
        if let Some(items) = sanitize_string_list(value.lookup(key)) {
            pairs.push((key, items));
        }
    }
    for key in ["inputs", "resources"] {
        if let Some(items) = value.lookup(key).and_then(JsonValue::as_array) {
            let sanitized: Vec<JsonValue> = items
                .iter()
                .filter_map(|item| {
                    let mut fields: Vec<(&str, JsonValue)> = Vec::new();
                    let allow: Vec<&str> = if key == "inputs" {
                        vec![
                            "node",
                            "port",
                            "type",
                            "source",
                            "resolved",
                            "digest",
                            "description",
                        ]
                    } else {
                        vec![
                            "node",
                            "port",
                            "fileId",
                            "mediaType",
                            "size",
                            "revision",
                            "digest",
                        ]
                    };
                    for field in allow {
                        if let Some(text) = item.lookup(field).and_then(JsonValue::as_str) {
                            fields.push((field, JsonValue::String(text.to_string())));
                        } else if field == "resolved" {
                            if let Some(flag) = item.lookup(field).and_then(JsonValue::as_bool) {
                                fields.push((field, JsonValue::Bool(flag)));
                            }
                        }
                    }
                    (!fields.is_empty()).then(|| {
                        JsonValue::Object(
                            fields
                                .into_iter()
                                .map(|(key, value)| (key.to_string(), value))
                                .collect(),
                        )
                    })
                })
                .collect();
            pairs.push((key, JsonValue::Array(sanitized)));
        }
    }
    Some(JsonValue::Object(
        pairs
            .into_iter()
            .map(|(key, value)| (key.to_string(), value))
            .collect(),
    ))
}

fn safe_text(value: &str, max_chars: usize) -> String {
    value
        .chars()
        .filter(|character| !character.is_control())
        .take(max_chars)
        .collect()
}

fn string_array(values: &[String]) -> JsonValue {
    JsonValue::Array(values.iter().map(|value| text(value)).collect())
}

fn object(pairs: Vec<(&str, JsonValue)>) -> JsonValue {
    JsonValue::Object(
        pairs
            .into_iter()
            .map(|(key, value)| (key.to_string(), value))
            .collect(),
    )
}

fn string_field<'a>(value: &'a JsonValue, key: &str) -> Option<&'a str> {
    value.lookup(key).and_then(JsonValue::as_str)
}

fn bool_field(value: &JsonValue, key: &str) -> bool {
    value
        .lookup(key)
        .and_then(JsonValue::as_bool)
        .unwrap_or(false)
}

fn strings_field(value: &JsonValue, key: &str) -> Vec<String> {
    value
        .lookup(key)
        .and_then(JsonValue::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(JsonValue::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// 审批状态。终态不可变；`expired`/`cancelled` 也不可再 resolve。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApprovalStatus {
    Pending,
    Approved,
    Denied,
    Expired,
    Cancelled,
}

impl ApprovalStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            ApprovalStatus::Pending => "pending",
            ApprovalStatus::Approved => "approved",
            ApprovalStatus::Denied => "denied",
            ApprovalStatus::Expired => "expired",
            ApprovalStatus::Cancelled => "cancelled",
        }
    }

    pub fn is_terminal(self) -> bool {
        !matches!(self, ApprovalStatus::Pending)
    }

    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "pending" => ApprovalStatus::Pending,
            "approved" => ApprovalStatus::Approved,
            "denied" => ApprovalStatus::Denied,
            "expired" => ApprovalStatus::Expired,
            "cancelled" => ApprovalStatus::Cancelled,
            _ => return None,
        })
    }
}

/// 用户决定：只有批准/拒绝，没有 session/always。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApprovalDecision {
    Approve,
    Deny,
}

impl ApprovalDecision {
    pub fn as_str(self) -> &'static str {
        match self {
            ApprovalDecision::Approve => "approve",
            ApprovalDecision::Deny => "deny",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "approve" => Some(ApprovalDecision::Approve),
            "deny" => Some(ApprovalDecision::Deny),
            _ => None,
        }
    }
}

/// worker 等待到的结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WaitDecision {
    Approved,
    Denied { reason: String },
    Expired,
    Cancelled { reason: String },
}

/// 审批结论的只读视图（wire/审计共用）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovalResolutionView {
    pub approval_id: String,
    pub status: ApprovalStatus,
    pub decision: Option<ApprovalDecision>,
    pub scope: String,
    pub resolved_at_ms: u64,
    pub resolved_by: String,
    pub reason: Option<String>,
    pub already_resolved: bool,
}

impl ApprovalResolutionView {
    pub fn to_json(&self) -> JsonValue {
        object(vec![
            ("approvalId", text(&self.approval_id)),
            ("status", text(self.status.as_str())),
            (
                "decision",
                match self.decision {
                    Some(decision) => text(decision.as_str()),
                    None => JsonValue::Null,
                },
            ),
            ("scope", text(&self.scope)),
            ("resolvedAtMs", number(self.resolved_at_ms)),
            ("resolvedBy", text(&self.resolved_by)),
            ("reason", opt_text(self.reason.as_deref())),
            ("alreadyResolved", JsonValue::Bool(self.already_resolved)),
        ])
    }
}

/// `authorizationScope`：只给 UI 的只读提示，绝不参与 `cardDigest`。
/// 真正签发时 `run.authorize` 必须重新从 card + contract 派生，不能信任此值。
#[derive(Clone, Debug, PartialEq)]
pub struct AuthorizationScopeHint {
    pub eligible: bool,
    pub reason: Option<String>,
    pub subject: Option<JsonValue>,
    pub capabilities: Vec<String>,
    pub resources: Vec<JsonValue>,
    pub max_calls: u64,
    pub expires_at_ms: u64,
}

impl AuthorizationScopeHint {
    pub fn to_json(&self) -> JsonValue {
        object(vec![
            ("eligible", JsonValue::Bool(self.eligible)),
            ("reason", opt_text(self.reason.as_deref())),
            ("subject", self.subject.clone().unwrap_or(JsonValue::Null)),
            ("capabilities", string_array(&self.capabilities)),
            ("resources", JsonValue::Array(self.resources.clone())),
            ("maxCalls", number(self.max_calls)),
            ("expiresAtMs", number(self.expires_at_ms)),
        ])
    }
}
/// 可上 Console wire 的审批卡。公开构造器只有 `from_agent_card` /
/// `from_workflow_request` / `for_test`；它们都会生成 `cardDigest`。
#[derive(Clone)]
pub struct ApprovalView {
    pub approval_id: String,
    /// Phase 1 兼容别名，等于 approval_id；不表示 governance 的 request_id。
    pub request_id: String,
    pub source: String,
    pub kind: String,
    pub status: ApprovalStatus,
    pub run_id: String,
    pub trace_id: String,
    pub node_id: Option<String>,
    pub capability: Option<String>,
    pub provider: Option<String>,
    pub summary: String,
    pub reason: String,
    pub permissions: Vec<String>,
    pub effects: Option<String>,
    pub requires_approval: bool,
    pub created_at_ms: u64,
    pub expires_at_ms: u64,
    pub resolved_at_ms: Option<u64>,
    pub resolution: Option<ApprovalResolutionView>,
    pub card_digest: String,
    /// Agent 动作事实（已去掉 input 原文）；Workflow 时为 None。
    pub action: Option<JsonValue>,
    /// Workflow ApprovalRequest.to_json（本身只含摘要）；Agent 时为 None。
    pub workflow: Option<JsonValue>,
    /// 只读 UI hint；不参与 digest，不作为签发依据。
    pub authorization_scope: Option<AuthorizationScopeHint>,
}

impl std::fmt::Debug for ApprovalView {
    /// 日志/Debug 只打印标识与状态；不打印 action/workflow/summary/reason，
    /// 避免任何被误注入的 input 原文随 `{:?}` 进入日志。
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ApprovalView")
            .field("approval_id", &self.approval_id)
            .field("source", &self.source)
            .field("kind", &self.kind)
            .field("status", &self.status)
            .field("run_id", &self.run_id)
            .field("trace_id", &self.trace_id)
            .field("node_id", &self.node_id)
            .field("capability", &self.capability)
            .field("provider", &self.provider)
            .field("expires_at_ms", &self.expires_at_ms)
            .field("card_digest", &self.card_digest)
            .finish_non_exhaustive()
    }
}

impl ApprovalView {
    /// 只读 UI hint；不参与 `cardDigest`，不作为签发依据。
    pub fn with_authorization_scope(mut self, hint: AuthorizationScopeHint) -> Self {
        self.authorization_scope = Some(hint);
        self
    }

    pub fn authorization_scope(&self) -> Option<&AuthorizationScopeHint> {
        self.authorization_scope.as_ref()
    }

    /// 从 Agent `approval_card_json`（`run_agent` 传给 decide 的 JSON）构造脱敏卡。
    ///
    /// **安全约束**：action 只按 `sanitize_agent_action` 的显式白名单投影，
    /// input（含任意嵌套）与未知字段一律丢弃；额外拒绝非对象 action。
    pub fn from_agent_card(
        card: &JsonValue,
        run_id: &str,
        trace_id: &str,
        created_at_ms: u64,
        expires_at_ms: u64,
    ) -> Result<Self, String> {
        let raw_approval_id = string_field(card, "approvalId")
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| "approval card 缺少 approvalId".to_string())?
            .to_string();
        // Agent runtime 的 approvalId 是每 run 的 apr-NNNN，跨 run 会重复；Node 的
        // ApprovalRegistry 是全局表，必须把 runId 并入 wire id 才能并发多个 run。
        let approval_id = format!("{raw_approval_id}-{run_id}");
        let action = card
            .lookup("action")
            .and_then(JsonValue::as_object)
            .ok_or_else(|| "approval card 缺少 action 对象".to_string())?;
        // 只复制显式白名单字段；input 以及未来未知字段一律丢弃。
        let action_json = sanitize_agent_action(&JsonValue::Object(action.clone()))
            .ok_or_else(|| "approval card action 无法投影".to_string())?;
        let class = safe_text(string_field(&action_json, "class").unwrap_or("unknown"), 64);
        let capability = action_json.lookup("capability").and_then(|value| {
            let id = string_field(value, "id")?;
            let major = value.lookup("major").and_then(JsonValue::as_integer)?;
            Some(format!("{}@{}", id, major))
        });
        let summary = safe_text(
            string_field(&action_json, "summary")
                .or_else(|| string_field(card, "reason"))
                .unwrap_or(class.as_str()),
            MAX_REASON_CHARS,
        );
        let reason = safe_text(string_field(card, "reason").unwrap_or(""), MAX_REASON_CHARS);
        let mut view = Self {
            approval_id: approval_id.clone(),
            request_id: approval_id,
            source: "agent".to_string(),
            kind: class.clone(),
            status: ApprovalStatus::Pending,
            run_id: run_id.to_string(),
            trace_id: trace_id.to_string(),
            node_id: string_field(&action_json, "node").map(str::to_string),
            capability,
            provider: string_field(&action_json, "provider").map(str::to_string),
            summary,
            reason,
            permissions: strings_field(&action_json, "permissions"),
            effects: string_field(&action_json, "effects").map(str::to_string),
            requires_approval: bool_field(&action_json, "requiresApproval"),
            created_at_ms,
            expires_at_ms,
            resolved_at_ms: None,
            resolution: None,
            card_digest: String::new(),
            action: Some(action_json),
            authorization_scope: None,
            workflow: None,
        };
        view.card_digest = view.compute_digest();
        Ok(view)
    }

    /// Workflow Engine 的 ApprovalRequest → 卡面（本身已只含摘要/资源描述）。
    pub fn from_workflow_request(
        request: &kitx_workflow::ApprovalRequest,
        created_at_ms: u64,
        expires_at_ms: u64,
    ) -> Self {
        let mut view = Self {
            approval_id: request.approval_id.clone(),
            request_id: request.approval_id.clone(),
            source: "workflow".to_string(),
            kind: "workflow_approval".to_string(),
            status: ApprovalStatus::Pending,
            run_id: request.run_id.clone(),
            trace_id: request.trace_id.clone(),
            node_id: Some(request.node_id.clone()),
            capability: request.capability.clone(),
            provider: None,
            summary: safe_text(&request.prompt, MAX_REASON_CHARS),
            reason: String::new(),
            permissions: request.permissions.clone(),
            effects: request.effects.first().cloned(),
            requires_approval: true,
            created_at_ms,
            expires_at_ms,
            resolved_at_ms: None,
            resolution: None,
            card_digest: String::new(),
            action: None,
            authorization_scope: None,
            workflow: sanitize_workflow_card(&request.to_json()),
        };
        view.card_digest = view.compute_digest();
        view
    }

    /// 测试辅助：没有 Agent/Workflow 依赖的合成卡。
    pub fn for_test(
        approval_id: &str,
        run_id: &str,
        request_id: &str,
        created_at_ms: u64,
        expires_at_ms: u64,
    ) -> Self {
        let mut view = Self {
            approval_id: approval_id.to_string(),
            request_id: request_id.to_string(),
            source: "agent".to_string(),
            kind: "test".to_string(),
            status: ApprovalStatus::Pending,
            run_id: run_id.to_string(),
            trace_id: run_id.to_string(),
            node_id: None,
            capability: Some("kitx.test.echo@1".to_string()),
            provider: Some("kitx.test".to_string()),
            summary: "测试审批".to_string(),
            reason: "unit".to_string(),
            permissions: vec!["test.echo".to_string()],
            effects: Some("reads".to_string()),
            requires_approval: true,
            created_at_ms,
            expires_at_ms,
            resolved_at_ms: None,
            resolution: None,
            card_digest: String::new(),
            action: None,
            authorization_scope: None,
            workflow: None,
        };
        view.card_digest = view.compute_digest();
        view
    }

    /// 卡 digest 的稳定材料：不含 status/resolvedAtMs/resolution（这些会变）。
    fn digest_material(&self) -> JsonValue {
        object(vec![
            ("approvalId", text(&self.approval_id)),
            ("source", text(&self.source)),
            ("kind", text(&self.kind)),
            ("runId", text(&self.run_id)),
            ("traceId", text(&self.trace_id)),
            ("nodeId", opt_text(self.node_id.as_deref())),
            ("capability", opt_text(self.capability.as_deref())),
            ("provider", opt_text(self.provider.as_deref())),
            ("summary", text(&self.summary)),
            ("reason", text(&self.reason)),
            ("permissions", string_array(&self.permissions)),
            ("effects", opt_text(self.effects.as_deref())),
            ("requiresApproval", JsonValue::Bool(self.requires_approval)),
            ("createdAtMs", number(self.created_at_ms)),
            ("expiresAtMs", number(self.expires_at_ms)),
            (
                "action",
                self.action
                    .as_ref()
                    .and_then(sanitize_agent_action)
                    .unwrap_or(JsonValue::Null),
            ),
            (
                "workflow",
                self.workflow
                    .as_ref()
                    .and_then(sanitize_workflow_card)
                    .unwrap_or(JsonValue::Null),
            ),
        ])
    }

    fn compute_digest(&self) -> String {
        let bytes = to_json_string(&self.digest_material());
        format!("sha256:{}", sha256_hex(bytes.as_bytes()))
    }

    pub fn to_json(&self) -> JsonValue {
        object(vec![
            ("approvalId", text(&self.approval_id)),
            ("requestId", text(&self.request_id)),
            ("source", text(&self.source)),
            ("kind", text(&self.kind)),
            ("status", text(self.status.as_str())),
            ("runId", text(&self.run_id)),
            ("traceId", text(&self.trace_id)),
            ("nodeId", opt_text(self.node_id.as_deref())),
            ("capability", opt_text(self.capability.as_deref())),
            ("provider", opt_text(self.provider.as_deref())),
            ("summary", text(&self.summary)),
            ("reason", text(&self.reason)),
            ("permissions", string_array(&self.permissions)),
            ("effects", opt_text(self.effects.as_deref())),
            ("requiresApproval", JsonValue::Bool(self.requires_approval)),
            ("createdAtMs", number(self.created_at_ms)),
            ("expiresAtMs", number(self.expires_at_ms)),
            (
                "resolvedAtMs",
                self.resolved_at_ms.map(number).unwrap_or(JsonValue::Null),
            ),
            (
                "resolution",
                self.resolution
                    .as_ref()
                    .map(ApprovalResolutionView::to_json)
                    .unwrap_or(JsonValue::Null),
            ),
            ("cardDigest", text(&self.card_digest)),
            (
                "authorizationScope",
                if self.status == ApprovalStatus::Pending {
                    self.authorization_scope
                        .as_ref()
                        .map(AuthorizationScopeHint::to_json)
                        .unwrap_or(JsonValue::Null)
                } else {
                    JsonValue::Null
                },
            ),
            (
                "action",
                self.action
                    .as_ref()
                    .and_then(sanitize_agent_action)
                    .unwrap_or(JsonValue::Null),
            ),
            (
                "workflow",
                self.workflow
                    .as_ref()
                    .and_then(sanitize_workflow_card)
                    .unwrap_or(JsonValue::Null),
            ),
        ])
    }
}

/// 一次性等待句柄：worker 持有 receiver，server 主循环通过 registry 发送。
pub struct ApprovalWait {
    pub approval_id: String,
    receiver: Receiver<WaitDecision>,
}

impl ApprovalWait {
    pub fn recv_timeout(&self, timeout: Duration) -> Result<WaitDecision, RecvTimeoutError> {
        self.receiver.recv_timeout(timeout)
    }

    pub fn try_recv(&self) -> Result<WaitDecision, TryRecvError> {
        self.receiver.try_recv()
    }
}

/// 列表查询。
#[derive(Clone, Debug)]
pub struct ApprovalListQuery {
    pub status: Option<ApprovalStatus>,
    pub run_id: Option<String>,
    pub source: Option<String>,
    pub include_resolved: bool,
    pub limit: usize,
    pub offset: usize,
}

impl Default for ApprovalListQuery {
    fn default() -> Self {
        Self::new()
    }
}

impl ApprovalListQuery {
    pub fn new() -> Self {
        Self {
            status: None,
            run_id: None,
            source: None,
            include_resolved: false,
            limit: DEFAULT_LIST_LIMIT,
            offset: 0,
        }
    }
}

/// 列表结果（协议层可直接序列化）。
pub struct ApprovalPage {
    pub approvals: Vec<ApprovalView>,
    pub total: usize,
    pub pending: usize,
    pub now_ms: u64,
    pub has_more: bool,
}

impl ApprovalPage {
    pub fn to_json(&self) -> JsonValue {
        object(vec![
            (
                "approvals",
                JsonValue::Array(self.approvals.iter().map(ApprovalView::to_json).collect()),
            ),
            ("total", number(self.total as u64)),
            ("pending", number(self.pending as u64)),
            ("nowUnixMs", number(self.now_ms)),
            ("hasMore", JsonValue::Bool(self.has_more)),
            (
                "retention",
                object(vec![
                    ("terminal", number(MAX_TERMINAL_APPROVALS as u64)),
                    ("maxPending", number(MAX_PENDING_APPROVALS as u64)),
                ]),
            ),
        ])
    }
}

/// `authorize_pending` 的结果（不表示 Ask 已批准）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovalAuthorization {
    pub approval_id: String,
    pub grant_id: String,
    pub reused: bool,
}

/// 结构化错误；server 映射成 ErrorFrame（details.reason 使用 `code()`）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApprovalError {
    NotFound,
    AmbiguousRequestId { matches: usize },
    NotPending { status: ApprovalStatus },
    Expired,
    AlreadyResolved { status: ApprovalStatus },
    Stale,
    LimitExceeded { reason: &'static str },
    Duplicate,
    Invalid { message: String },
}

impl ApprovalError {
    pub fn code(&self) -> &'static str {
        match self {
            ApprovalError::NotFound => "approval.not_found",
            ApprovalError::AmbiguousRequestId { .. } => "approval.ambiguous_request_id",
            ApprovalError::NotPending { .. } => "approval.not_pending",
            ApprovalError::Expired => "approval.expired",
            ApprovalError::AlreadyResolved { .. } => "approval.already_resolved",
            ApprovalError::Stale => "approval.stale",
            ApprovalError::LimitExceeded { .. } => "approval.limit_exceeded",
            ApprovalError::Duplicate => "approval.duplicate",
            ApprovalError::Invalid { .. } => "approval.invalid",
        }
    }

    pub fn message(&self) -> String {
        match self {
            ApprovalError::NotFound => "审批卡不存在或已清理".to_string(),
            ApprovalError::AmbiguousRequestId { matches } => {
                format!("requestId 匹配到 {matches} 张 pending 卡，无法确定目标")
            }
            ApprovalError::NotPending { status } => {
                format!("审批卡已不是 pending（{}）", status.as_str())
            }
            ApprovalError::Expired => "审批卡已过期".to_string(),
            ApprovalError::AlreadyResolved { status } => {
                format!("审批卡已决议（{}）", status.as_str())
            }
            ApprovalError::Stale => "审批卡摘要已变化，请刷新".to_string(),
            ApprovalError::LimitExceeded { reason } => {
                format!("审批 pending 超过限制：{reason}")
            }
            ApprovalError::Duplicate => "approvalId 已存在".to_string(),
            ApprovalError::Invalid { message } => message.clone(),
        }
    }
}

struct PendingEntry {
    view: ApprovalView,
    sender: mpsc::Sender<WaitDecision>,
    expires_at_ms: u64,
    run_id: String,
    authorized_grant_id: Option<String>,
}

#[derive(Default)]
struct RegistryInner {
    pending: HashMap<String, PendingEntry>,
    terminal: VecDeque<ApprovalView>,
}

/// 线程安全 registry：所有方法只短暂持锁，不在锁内等待。
pub struct ApprovalRegistry {
    inner: Mutex<RegistryInner>,
}

impl ApprovalRegistry {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(RegistryInner::default()),
        })
    }

    pub fn register(&self, view: ApprovalView, now_ms: u64) -> Result<ApprovalWait, ApprovalError> {
        if view.approval_id.trim().is_empty() {
            return Err(ApprovalError::Invalid {
                message: "approvalId 不能为空".to_string(),
            });
        }
        if view.expires_at_ms <= now_ms {
            return Err(ApprovalError::Expired);
        }
        let card_bytes = to_json_string(&view.to_json()).len();
        if card_bytes > MAX_APPROVAL_CARD_BYTES {
            return Err(ApprovalError::LimitExceeded {
                reason: "card too large",
            });
        }
        let mut inner = self.inner.lock().map_err(|_| ApprovalError::Invalid {
            message: "approval registry lock poisoned".to_string(),
        })?;
        if inner.pending.contains_key(&view.approval_id)
            || inner
                .terminal
                .iter()
                .any(|item| item.approval_id == view.approval_id)
        {
            return Err(ApprovalError::Duplicate);
        }
        if inner.pending.len() >= MAX_PENDING_APPROVALS {
            return Err(ApprovalError::LimitExceeded {
                reason: "too many pending approvals",
            });
        }
        let run_pending = inner
            .pending
            .values()
            .filter(|entry| entry.run_id == view.run_id)
            .count();
        if run_pending >= MAX_PENDING_PER_RUN {
            return Err(ApprovalError::LimitExceeded {
                reason: "too many pending approvals for this run",
            });
        }
        let (sender, receiver) = mpsc::channel();
        let approval_id = view.approval_id.clone();
        let expires_at_ms = view.expires_at_ms;
        let run_id = view.run_id.clone();
        inner.pending.insert(
            approval_id.clone(),
            PendingEntry {
                view,
                sender,
                expires_at_ms,
                run_id,
                authorized_grant_id: None,
            },
        );
        Ok(ApprovalWait {
            approval_id,
            receiver,
        })
    }

    pub fn list(&self, query: &ApprovalListQuery, now_ms: u64) -> ApprovalPage {
        let mut inner = match self.inner.lock() {
            Ok(inner) => inner,
            Err(_) => {
                return ApprovalPage {
                    approvals: Vec::new(),
                    total: 0,
                    pending: 0,
                    now_ms,
                    has_more: false,
                };
            }
        };
        expire_locked(&mut inner, now_ms, None);
        let pending_total = inner
            .pending
            .values()
            .filter(|entry| {
                query
                    .run_id
                    .as_ref()
                    .map(|run_id| &entry.run_id == run_id)
                    .unwrap_or(true)
            })
            .filter(|entry| {
                query
                    .source
                    .as_ref()
                    .map(|source| &entry.view.source == source)
                    .unwrap_or(true)
            })
            .count();
        let include_pending = query
            .status
            .map(|status| status == ApprovalStatus::Pending)
            .unwrap_or(true);
        let include_terminal = query
            .status
            .map(ApprovalStatus::is_terminal)
            .unwrap_or(query.include_resolved);
        let mut items: Vec<ApprovalView> = Vec::new();
        if include_pending {
            items.extend(inner.pending.values().filter_map(|entry| {
                let status_ok = query
                    .status
                    .map(|status| status == ApprovalStatus::Pending)
                    .unwrap_or(true);
                let run_ok = query
                    .run_id
                    .as_ref()
                    .map(|run_id| &entry.run_id == run_id)
                    .unwrap_or(true);
                let source_ok = query
                    .source
                    .as_ref()
                    .map(|source| &entry.view.source == source)
                    .unwrap_or(true);
                (status_ok && run_ok && source_ok).then(|| entry.view.clone())
            }));
        }
        if include_terminal {
            items.extend(inner.terminal.iter().filter_map(|view| {
                let status_ok = query
                    .status
                    .map(|status| view.status == status)
                    .unwrap_or(true);
                let run_ok = query
                    .run_id
                    .as_ref()
                    .map(|run_id| &view.run_id == run_id)
                    .unwrap_or(true);
                let source_ok = query
                    .source
                    .as_ref()
                    .map(|source| &view.source == source)
                    .unwrap_or(true);
                (status_ok && run_ok && source_ok).then(|| view.clone())
            }));
        }
        items.sort_by(|left, right| {
            let left_pending = left.status == ApprovalStatus::Pending;
            let right_pending = right.status == ApprovalStatus::Pending;
            if left_pending != right_pending {
                return right_pending.cmp(&left_pending);
            }
            if left_pending {
                left.expires_at_ms
                    .cmp(&right.expires_at_ms)
                    .then_with(|| left.created_at_ms.cmp(&right.created_at_ms))
                    .then_with(|| left.approval_id.cmp(&right.approval_id))
            } else {
                right
                    .resolved_at_ms
                    .cmp(&left.resolved_at_ms)
                    .then_with(|| left.approval_id.cmp(&right.approval_id))
            }
        });
        let total = items.len();
        let offset = query.offset.min(total);
        let limit = query.limit.max(1).min(MAX_LIST_LIMIT);
        let approvals: Vec<ApprovalView> = items.into_iter().skip(offset).take(limit).collect();
        ApprovalPage {
            has_more: offset + approvals.len() < total,
            approvals,
            total,
            pending: pending_total,
            now_ms,
        }
    }

    pub fn resolve(
        &self,
        approval_id: &str,
        decision: ApprovalDecision,
        reason: Option<&str>,
        expected_card_digest: Option<&str>,
        now_ms: u64,
    ) -> Result<ApprovalResolutionView, ApprovalError> {
        let reason = sanitize_reason(reason)?;
        let mut inner = self.inner.lock().map_err(|_| ApprovalError::Invalid {
            message: "approval registry lock poisoned".to_string(),
        })?;
        if !inner.pending.contains_key(approval_id) {
            if let Some(view) = inner
                .terminal
                .iter()
                .find(|view| view.approval_id == approval_id)
            {
                if view.status == ApprovalStatus::Expired {
                    return Err(ApprovalError::Expired);
                }
                if let Some(resolution) = &view.resolution {
                    if resolution.decision == Some(decision) {
                        let mut same = resolution.clone();
                        same.already_resolved = true;
                        return Ok(same);
                    }
                }
                return Err(ApprovalError::AlreadyResolved {
                    status: view.status,
                });
            }
            return Err(ApprovalError::NotFound);
        }
        let due = inner
            .pending
            .get(approval_id)
            .map(|entry| entry.expires_at_ms <= now_ms)
            .unwrap_or(false);
        if due {
            let view =
                expire_one_locked(&mut inner, approval_id, now_ms).ok_or(ApprovalError::Expired)?;
            push_terminal(&mut inner, view);
            return Err(ApprovalError::Expired);
        }
        if let Some(expected) = expected_card_digest {
            let actual = inner
                .pending
                .get(approval_id)
                .map(|entry| entry.view.card_digest.as_str())
                .unwrap_or("");
            if expected != actual {
                return Err(ApprovalError::Stale);
            }
        }
        let entry = match inner.pending.remove(approval_id) {
            Some(entry) => entry,
            None => return Err(ApprovalError::NotFound),
        };
        let status = match decision {
            ApprovalDecision::Approve => ApprovalStatus::Approved,
            ApprovalDecision::Deny => ApprovalStatus::Denied,
        };
        let resolution = ApprovalResolutionView {
            approval_id: approval_id.to_string(),
            status,
            decision: Some(decision),
            scope: "once".to_string(),
            resolved_at_ms: now_ms,
            resolved_by: "local-stdio".to_string(),
            reason: reason.clone(),
            already_resolved: false,
        };
        let mut view = entry.view;
        view.status = status;
        view.resolved_at_ms = Some(now_ms);
        view.resolution = Some(resolution.clone());
        push_terminal(&mut inner, view);
        let wait = match decision {
            ApprovalDecision::Approve => WaitDecision::Approved,
            ApprovalDecision::Deny => WaitDecision::Denied {
                reason: reason.unwrap_or_else(|| "user_denied".to_string()),
            },
        };
        let _ = entry.sender.send(wait);
        Ok(resolution)
    }

    /// 旧 `resolve_approval` 的兼容入口：先 exact approvalId，再唯一 requestId。
    pub fn resolve_legacy(
        &self,
        request_id: &str,
        approved: bool,
        now_ms: u64,
    ) -> Result<ApprovalResolutionView, ApprovalError> {
        let exact = self
            .inner
            .lock()
            .map(|inner| {
                inner.pending.contains_key(request_id)
                    || inner
                        .terminal
                        .iter()
                        .any(|view| view.approval_id == request_id)
            })
            .unwrap_or(false);
        if exact {
            return self.resolve(
                request_id,
                if approved {
                    ApprovalDecision::Approve
                } else {
                    ApprovalDecision::Deny
                },
                None,
                None,
                now_ms,
            );
        }
        let matches: Vec<String> = {
            let inner = self.inner.lock().map_err(|_| ApprovalError::Invalid {
                message: "approval registry lock poisoned".to_string(),
            })?;
            inner
                .pending
                .values()
                .filter(|entry| entry.view.request_id == request_id)
                .map(|entry| entry.view.approval_id.clone())
                .collect()
        };
        match matches.as_slice() {
            [approval_id] => self.resolve(
                approval_id,
                if approved {
                    ApprovalDecision::Approve
                } else {
                    ApprovalDecision::Deny
                },
                None,
                None,
                now_ms,
            ),
            [] => Err(ApprovalError::NotFound),
            _ => Err(ApprovalError::AmbiguousRequestId {
                matches: matches.len(),
            }),
        }
    }

    pub fn cancel_run(&self, run_id: &str, reason: &str, now_ms: u64) -> usize {
        let mut inner = match self.inner.lock() {
            Ok(inner) => inner,
            Err(_) => return 0,
        };
        let ids: Vec<String> = inner
            .pending
            .values()
            .filter(|entry| entry.run_id == run_id)
            .map(|entry| entry.view.approval_id.clone())
            .collect();
        let mut count = 0;
        for id in ids {
            if let Some(entry) = inner.pending.remove(&id) {
                let mut view = entry.view;
                view.status = ApprovalStatus::Cancelled;
                view.resolved_at_ms = Some(now_ms);
                view.resolution = Some(ApprovalResolutionView {
                    approval_id: id.clone(),
                    status: ApprovalStatus::Cancelled,
                    decision: None,
                    scope: "once".to_string(),
                    resolved_at_ms: now_ms,
                    resolved_by: "system".to_string(),
                    reason: Some(reason.to_string()),
                    already_resolved: false,
                });
                push_terminal(&mut inner, view);
                let _ = entry.sender.send(WaitDecision::Cancelled {
                    reason: reason.to_string(),
                });
                count += 1;
            }
        }
        count
    }

    pub fn cancel_all(&self, reason: &str, now_ms: u64) -> usize {
        let run_ids: Vec<String> = {
            let inner = match self.inner.lock() {
                Ok(inner) => inner,
                Err(_) => return 0,
            };
            inner
                .pending
                .values()
                .map(|entry| entry.run_id.clone())
                .collect()
        };
        let mut total = 0;
        for run_id in run_ids {
            total += self.cancel_run(&run_id, reason, now_ms);
        }
        total
    }

    /// 让 worker 在 TTL 到点时进行一次原子过期；返回 true 表示本次把卡置为 expired。
    pub fn expire(&self, approval_id: &str, now_ms: u64) -> bool {
        let mut inner = match self.inner.lock() {
            Ok(inner) => inner,
            Err(_) => return false,
        };
        let due = inner
            .pending
            .get(approval_id)
            .map(|entry| entry.expires_at_ms <= now_ms)
            .unwrap_or(false);
        if !due {
            return false;
        }
        match expire_one_locked(&mut inner, approval_id, now_ms) {
            Some(view) => {
                push_terminal(&mut inner, view);
                true
            }
            None => false,
        }
    }

    /// 带 expiry 判定的 pending 快照；terminal 返回 NotPending/Expired，供 authorize 预推导 scope。
    pub fn pending_view_checked(
        &self,
        approval_id: &str,
        now_ms: u64,
    ) -> Result<ApprovalView, ApprovalError> {
        let mut inner = self.inner.lock().map_err(|_| ApprovalError::Invalid {
            message: "approval registry lock poisoned".to_string(),
        })?;
        if !inner.pending.contains_key(approval_id) {
            if let Some(view) = inner
                .terminal
                .iter()
                .find(|view| view.approval_id == approval_id)
            {
                if view.status == ApprovalStatus::Expired {
                    return Err(ApprovalError::Expired);
                }
                return Err(ApprovalError::NotPending {
                    status: view.status,
                });
            }
            return Err(ApprovalError::NotFound);
        }
        let due = inner
            .pending
            .get(approval_id)
            .map(|entry| entry.expires_at_ms <= now_ms)
            .unwrap_or(false);
        if due {
            let view =
                expire_one_locked(&mut inner, approval_id, now_ms).ok_or(ApprovalError::Expired)?;
            push_terminal(&mut inner, view);
            return Err(ApprovalError::Expired);
        }
        inner
            .pending
            .get(approval_id)
            .map(|entry| entry.view.clone())
            .ok_or(ApprovalError::NotFound)
    }

    /// 只读 pending 卡快照（含 UI hint）；授权/决议仍必须走对应方法，不能用它绕过状态机。
    pub fn pending_view(&self, approval_id: &str) -> Option<ApprovalView> {
        self.inner
            .lock()
            .ok()?
            .pending
            .get(approval_id)
            .map(|entry| entry.view.clone())
    }

    /// 在 registry 锁内原子完成：pending/digest/expiry 复核 → issue（通常 GrantStore insert）→ 记录 grantId。
    /// 同一 pending card 已授权时直接返回原 grantId（reused=true），不重复 issue；
    /// terminal/expired 不返回 reused，而是 NotPending/Expired。`issue` 必须只做内存操作，不得回调本 registry。
    pub fn authorize_pending<F>(
        &self,
        approval_id: &str,
        expected_card_digest: &str,
        now_ms: u64,
        issue: F,
    ) -> Result<ApprovalAuthorization, ApprovalError>
    where
        F: FnOnce(&ApprovalView) -> Result<String, ApprovalError>,
    {
        let mut inner = self.inner.lock().map_err(|_| ApprovalError::Invalid {
            message: "approval registry lock poisoned".to_string(),
        })?;
        if !inner.pending.contains_key(approval_id) {
            if let Some(view) = inner
                .terminal
                .iter()
                .find(|view| view.approval_id == approval_id)
            {
                if view.status == ApprovalStatus::Expired {
                    return Err(ApprovalError::Expired);
                }
                return Err(ApprovalError::NotPending {
                    status: view.status,
                });
            }
            return Err(ApprovalError::NotFound);
        }
        let due = inner
            .pending
            .get(approval_id)
            .map(|entry| entry.expires_at_ms <= now_ms)
            .unwrap_or(false);
        if due {
            let view =
                expire_one_locked(&mut inner, approval_id, now_ms).ok_or(ApprovalError::Expired)?;
            push_terminal(&mut inner, view);
            return Err(ApprovalError::Expired);
        }
        let actual_digest = inner
            .pending
            .get(approval_id)
            .map(|entry| entry.view.card_digest.clone())
            .unwrap_or_default();
        if expected_card_digest != actual_digest {
            return Err(ApprovalError::Stale);
        }
        if let Some(grant_id) = inner
            .pending
            .get(approval_id)
            .and_then(|entry| entry.authorized_grant_id.clone())
        {
            return Ok(ApprovalAuthorization {
                approval_id: approval_id.to_string(),
                grant_id,
                reused: true,
            });
        }
        let view = inner
            .pending
            .get(approval_id)
            .map(|entry| entry.view.clone())
            .ok_or(ApprovalError::NotFound)?;
        let grant_id = issue(&view)?;
        if grant_id.trim().is_empty() {
            return Err(ApprovalError::Invalid {
                message: "authorize issue returned empty grantId".to_string(),
            });
        }
        if let Some(entry) = inner.pending.get_mut(approval_id) {
            entry.authorized_grant_id = Some(grant_id.clone());
        } else {
            return Err(ApprovalError::NotFound);
        }
        Ok(ApprovalAuthorization {
            approval_id: approval_id.to_string(),
            grant_id,
            reused: false,
        })
    }

    pub fn pending_count(&self) -> usize {
        self.inner
            .lock()
            .map(|inner| inner.pending.len())
            .unwrap_or(0)
    }

    pub fn pending_count_for_run(&self, run_id: &str) -> usize {
        self.inner
            .lock()
            .map(|inner| {
                inner
                    .pending
                    .values()
                    .filter(|entry| entry.run_id == run_id)
                    .count()
            })
            .unwrap_or(0)
    }
}

fn sanitize_reason(reason: Option<&str>) -> Result<Option<String>, ApprovalError> {
    let Some(reason) = reason else {
        return Ok(None);
    };
    let trimmed = reason.trim();
    if trimmed.chars().count() > MAX_REASON_CHARS {
        return Err(ApprovalError::Invalid {
            message: format!("reason 超过 {MAX_REASON_CHARS} 字符"),
        });
    }
    if trimmed.chars().any(char::is_control) {
        return Err(ApprovalError::Invalid {
            message: "reason 含控制字符".to_string(),
        });
    }
    Ok((!trimmed.is_empty()).then(|| trimmed.to_string()))
}

fn push_terminal(inner: &mut RegistryInner, view: ApprovalView) {
    inner.terminal.push_front(view);
    while inner.terminal.len() > MAX_TERMINAL_APPROVALS {
        inner.terminal.pop_back();
    }
}

/// 过期一个 pending；必须先确认 due。返回已置为 expired 的 view。
fn expire_one_locked(
    inner: &mut RegistryInner,
    approval_id: &str,
    now_ms: u64,
) -> Option<ApprovalView> {
    let entry = inner.pending.remove(approval_id)?;
    let mut view = entry.view;
    view.status = ApprovalStatus::Expired;
    view.resolved_at_ms = Some(now_ms);
    view.resolution = Some(ApprovalResolutionView {
        approval_id: approval_id.to_string(),
        status: ApprovalStatus::Expired,
        decision: None,
        scope: "once".to_string(),
        resolved_at_ms: now_ms,
        resolved_by: "system".to_string(),
        reason: Some("approval_expired".to_string()),
        already_resolved: false,
    });
    let _ = entry.sender.send(WaitDecision::Expired);
    Some(view)
}

fn expire_locked(inner: &mut RegistryInner, now_ms: u64, only_run: Option<&str>) {
    let ids: Vec<String> = inner
        .pending
        .values()
        .filter(|entry| {
            entry.expires_at_ms <= now_ms
                && only_run
                    .map(|run_id| entry.run_id == run_id)
                    .unwrap_or(true)
        })
        .map(|entry| entry.view.approval_id.clone())
        .collect();
    for id in ids {
        if let Some(view) = expire_one_locked(inner, &id, now_ms) {
            push_terminal(inner, view);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(id: &str, run: &str, request: &str, created: u64, expires: u64) -> ApprovalView {
        ApprovalView::for_test(id, run, request, created, expires)
    }

    #[test]
    fn agent_card_projection_drops_input_plaintext_and_keeps_digest() {
        let card = object(vec![
            ("approvalId", text("apr-1")),
            ("reason", text("设置壁纸需要批准")),
            (
                "action",
                object(vec![
                    ("class", text("side_effect_tool")),
                    ("summary", text("设置桌面壁纸")),
                    (
                        "input",
                        object(vec![(
                            "nested",
                            object(vec![("input", text("SECRET-SENTINEL-INPUT"))]),
                        )]),
                    ),
                    ("inputDigest", text("sha256:inputdigest")),
                    ("futureUnknown", text("SECRET-FUTURE-FIELD")),
                    ("node", text("pc-node")),
                    ("provider", text("kitx.builtin.system@0.1.0-m2")),
                    (
                        "permissions",
                        string_array(&["desktop.wallpaper.write".to_string()]),
                    ),
                    ("effects", text("writes")),
                    ("requiresApproval", JsonValue::Bool(true)),
                    (
                        "capability",
                        object(vec![
                            ("id", text("kitx.desktop.setWallpaper")),
                            ("major", number(1)),
                        ]),
                    ),
                ]),
            ),
        ]);
        let view = ApprovalView::from_agent_card(&card, "run-1", "trace-1", 1_000, 301_000)
            .expect("agent card");
        assert_eq!(view.source, "agent");
        assert_eq!(
            view.capability.as_deref(),
            Some("kitx.desktop.setWallpaper@1")
        );
        let serialized = to_json_string(&view.to_json());
        assert!(!serialized.contains("SECRET-SENTINEL-INPUT"));
        assert!(!serialized.contains("SECRET-FUTURE-FIELD"));
        assert!(serialized.contains("inputDigest"));
        let action = view.action.as_ref().expect("action");
        assert!(action.lookup("input").is_none());
        assert!(action.lookup("futureUnknown").is_none());
        assert_eq!(
            action.lookup("inputDigest").and_then(JsonValue::as_str),
            Some("sha256:inputdigest")
        );
        let debug = format!("{:?}", view);
        assert!(!debug.contains("SECRET-SENTINEL-INPUT"));
        assert!(!debug.contains("SECRET-FUTURE-FIELD"));

        // 防御纵深：ApprovalView 字段 pub，外部若塞回 raw action/workflow，to_json/Debug 也不得带出。
        let mut mutated = view;
        mutated.action = Some(object(vec![
            ("input", text("SECRET-MUTATED-INPUT")),
            ("futureUnknown", text("SECRET-MUTATED-FUTURE")),
        ]));
        mutated.workflow = Some(object(vec![
            ("approvalId", text("wf-1")),
            ("input", text("SECRET-WORKFLOW-INPUT")),
            ("futureUnknown", text("SECRET-WORKFLOW-FUTURE")),
        ]));
        let serialized = to_json_string(&mutated.to_json());
        assert!(!serialized.contains("SECRET-MUTATED-INPUT"));
        assert!(!serialized.contains("SECRET-MUTATED-FUTURE"));
        assert!(!serialized.contains("SECRET-WORKFLOW-INPUT"));
        assert!(!serialized.contains("SECRET-WORKFLOW-FUTURE"));
        let debug = format!("{:?}", mutated);
        assert!(!debug.contains("SECRET-MUTATED-INPUT"));
        assert!(!debug.contains("SECRET-WORKFLOW-INPUT"));
    }

    #[test]
    fn real_action_request_nested_input_never_reaches_wire_or_debug() {
        use kitx_agent_runtime::{ActionRequest, ApprovalRequest, CapabilityRef};
        use kitx_kernel::Effects;

        let input = object(vec![
            (
                "nested",
                object(vec![("input", text("NESTED-ACTION-INPUT-SENTINEL"))]),
            ),
            ("token", text("NESTED-ACTION-TOKEN-SENTINEL")),
        ]);
        let action = ActionRequest::for_tool(
            CapabilityRef::new("kitx.test.echo", 1),
            "测试嵌套输入脱敏",
            Effects::Reads,
            false,
        )
        .with_input(input)
        .with_permissions(vec!["test.echo".to_string()]);
        let request = ApprovalRequest {
            approval_id: "apr-nested-input".to_string(),
            action,
            reason: "嵌套 input 不得泄漏".to_string(),
            requested_at_ms: 1_000,
        };
        let raw_card = request.to_json();
        let raw = to_json_string(&raw_card);
        assert!(raw.contains("NESTED-ACTION-INPUT-SENTINEL"));
        assert!(raw.contains("NESTED-ACTION-TOKEN-SENTINEL"));

        let view =
            ApprovalView::from_agent_card(&raw_card, "run-nested", "trace-nested", 1_000, 301_000)
                .expect("agent card");
        let serialized = to_json_string(&view.to_json());
        assert!(!serialized.contains("NESTED-ACTION-INPUT-SENTINEL"));
        assert!(!serialized.contains("NESTED-ACTION-TOKEN-SENTINEL"));
        assert!(serialized.contains("inputDigest"));
        let debug = format!("{:?}", view);
        assert!(!debug.contains("NESTED-ACTION-INPUT-SENTINEL"));
        assert!(!debug.contains("NESTED-ACTION-TOKEN-SENTINEL"));
    }

    #[test]
    fn register_list_resolve_approve_and_wake_worker_once() {
        let registry = ApprovalRegistry::new();
        let wait = registry
            .register(view("apr-1", "run-1", "req-1", 1_000, 10_000), 1_000)
            .expect("register");
        assert_eq!(registry.pending_count(), 1);
        let page = registry.list(&ApprovalListQuery::new(), 1_000);
        assert_eq!(page.approvals.len(), 1);
        assert_eq!(page.approvals[0].status, ApprovalStatus::Pending);
        let digest = page.approvals[0].card_digest.clone();
        let resolution = registry
            .resolve(
                "apr-1",
                ApprovalDecision::Approve,
                Some("ok"),
                Some(&digest),
                2_000,
            )
            .expect("resolve");
        assert_eq!(resolution.status, ApprovalStatus::Approved);
        assert_eq!(resolution.scope, "once");
        assert!(matches!(
            wait.recv_timeout(Duration::from_millis(50)),
            Ok(WaitDecision::Approved)
        ));
        assert_eq!(registry.pending_count(), 0);
        assert!(matches!(
            registry.register(view("apr-1", "run-1", "req-1", 1_000, 10_000), 3_000),
            Err(ApprovalError::Duplicate)
        ));
        let again = registry
            .resolve("apr-1", ApprovalDecision::Approve, None, None, 3_000)
            .expect("idempotent");
        assert!(again.already_resolved);
        assert!(matches!(
            registry.resolve("apr-1", ApprovalDecision::Deny, None, None, 3_000),
            Err(ApprovalError::AlreadyResolved { .. })
        ));
    }

    #[test]
    fn expired_pending_is_settled_before_list_and_resolve() {
        let registry = ApprovalRegistry::new();
        let wait = registry
            .register(view("apr-2", "run-2", "req-2", 1_000, 2_000), 1_000)
            .expect("register");
        let page = registry.list(&ApprovalListQuery::new(), 3_000);
        assert_eq!(page.approvals.len(), 0);
        let mut include = ApprovalListQuery::new();
        include.include_resolved = true;
        let page = registry.list(&include, 3_000);
        assert_eq!(page.approvals.len(), 1);
        assert_eq!(page.approvals[0].status, ApprovalStatus::Expired);
        assert!(matches!(
            wait.recv_timeout(Duration::from_millis(50)),
            Ok(WaitDecision::Expired)
        ));
        assert!(matches!(
            registry.resolve("apr-2", ApprovalDecision::Approve, None, None, 3_000),
            Err(ApprovalError::Expired)
        ));
    }

    #[test]
    fn stale_digest_does_not_change_state() {
        let registry = ApprovalRegistry::new();
        registry
            .register(view("apr-3", "run-3", "req-3", 1_000, 10_000), 1_000)
            .expect("register");
        assert!(matches!(
            registry.resolve(
                "apr-3",
                ApprovalDecision::Approve,
                None,
                Some("sha256:not-the-card"),
                2_000
            ),
            Err(ApprovalError::Stale)
        ));
        assert_eq!(registry.pending_count(), 1);
        let resolution = registry
            .resolve("apr-3", ApprovalDecision::Deny, Some("no"), None, 2_000)
            .expect("resolve after stale");
        assert_eq!(resolution.status, ApprovalStatus::Denied);
    }

    #[test]
    fn legacy_request_id_requires_an_exact_or_unique_match() {
        let registry = ApprovalRegistry::new();
        registry
            .register(view("apr-4", "run-4", "req-4", 1_000, 10_000), 1_000)
            .expect("register");
        assert!(matches!(
            registry.resolve_legacy("missing", true, 2_000),
            Err(ApprovalError::NotFound)
        ));
        let resolution = registry
            .resolve_legacy("apr-4", true, 2_000)
            .expect("exact approvalId compatibility");
        assert_eq!(resolution.status, ApprovalStatus::Approved);
        let registry = ApprovalRegistry::new();
        let mut first = view("apr-5", "run-5", "shared", 1_000, 10_000);
        let mut second = view("apr-6", "run-6", "shared", 1_000, 10_000);
        first.request_id = "shared".to_string();
        second.request_id = "shared".to_string();
        registry.register(first, 1_000).expect("first");
        registry.register(second, 1_000).expect("second");
        assert!(matches!(
            registry.resolve_legacy("shared", true, 2_000),
            Err(ApprovalError::AmbiguousRequestId { matches: 2 })
        ));
        assert_eq!(registry.pending_count(), 2);
    }

    #[test]
    fn cancel_run_only_cancels_that_run() {
        let registry = ApprovalRegistry::new();
        let wait_a = registry
            .register(view("apr-a", "run-a", "req-a", 1_000, 10_000), 1_000)
            .expect("a");
        let wait_b = registry
            .register(view("apr-b", "run-b", "req-b", 1_000, 10_000), 1_000)
            .expect("b");
        assert_eq!(registry.cancel_run("run-a", "run_cancelled", 2_000), 1);
        assert!(matches!(
            wait_a.recv_timeout(Duration::from_millis(50)),
            Ok(WaitDecision::Cancelled { reason }) if reason == "run_cancelled"
        ));
        assert!(wait_b.try_recv().is_err());
        assert_eq!(registry.pending_count_for_run("run-b"), 1);
        assert_eq!(registry.cancel_all("node_shutdown", 3_000), 1);
        assert!(matches!(
            wait_b.recv_timeout(Duration::from_millis(50)),
            Ok(WaitDecision::Cancelled { reason }) if reason == "node_shutdown"
        ));
    }

    #[test]
    fn pending_and_terminal_listing_is_paginated_and_filtered() {
        let registry = ApprovalRegistry::new();
        for (id, run, expires) in [
            ("apr-p1", "run-p", 5_000),
            ("apr-p2", "run-p", 4_000),
            ("apr-p3", "run-p", 6_000),
        ] {
            registry
                .register(view(id, run, id, 1_000, expires), 1_000)
                .expect("register");
        }
        let mut query = ApprovalListQuery::new();
        query.limit = 2;
        let page = registry.list(&query, 1_000);
        assert_eq!(page.approvals.len(), 2);
        assert_eq!(page.approvals[0].approval_id, "apr-p2");
        assert_eq!(page.approvals[1].approval_id, "apr-p1");
        assert!(page.has_more);
        assert_eq!(page.pending, 3);
        registry
            .resolve("apr-p3", ApprovalDecision::Approve, None, None, 2_000)
            .expect("resolve");
        let mut approved = ApprovalListQuery::new();
        approved.status = Some(ApprovalStatus::Approved);
        let page = registry.list(&approved, 3_000);
        assert_eq!(page.approvals.len(), 1);
        assert_eq!(page.approvals[0].approval_id, "apr-p3");
    }

    #[test]
    fn per_run_pending_limit_fails_closed() {
        let registry = ApprovalRegistry::new();
        for index in 0..MAX_PENDING_PER_RUN {
            let id = format!("apr-limit-{index}");
            registry
                .register(view(&id, "run-limit", &id, 1_000, 10_000), 1_000)
                .expect("under limit");
        }
        assert!(matches!(
            registry.register(
                view(
                    "apr-limit-over",
                    "run-limit",
                    "apr-limit-over",
                    1_000,
                    10_000
                ),
                1_000
            ),
            Err(ApprovalError::LimitExceeded { .. })
        ));
        assert!(registry
            .register(
                view("apr-other-run", "run-other", "apr-other-run", 1_000, 10_000),
                1_000
            )
            .is_ok());
    }

    #[test]
    fn authorization_scope_hint_is_not_part_of_card_digest() {
        let mut view = view("apr-scope", "run-scope", "apr-scope", 1_000, 301_000);
        let digest = view.card_digest.clone();
        let digest_before = view.compute_digest();
        view.authorization_scope = Some(AuthorizationScopeHint {
            eligible: true,
            reason: None,
            subject: Some(object(vec![
                ("kind", text("agent_session")),
                ("id", text("run-scope")),
            ])),
            capabilities: vec!["kitx.test.echo@1".to_string()],
            resources: vec![object(vec![("spec", text("SECRET-HINT-RESOURCE"))])],
            max_calls: 1,
            expires_at_ms: 301_000,
        });
        assert_eq!(view.card_digest, digest);
        assert_eq!(view.compute_digest(), digest_before);
        let json = to_json_string(&view.to_json());
        assert!(json.contains("authorizationScope"));
        assert!(json.contains("kitx.test.echo@1"));
        assert!(!format!("{:?}", view).contains("SECRET-HINT-RESOURCE"));
    }

    #[test]
    fn authorize_pending_is_idempotent_and_terminal_not_reused() {
        let registry = ApprovalRegistry::new();
        let _wait = registry
            .register(
                view("apr-auth", "run-auth", "apr-auth", 1_000, 301_000),
                1_000,
            )
            .expect("register");
        let card = registry.pending_view("apr-auth").expect("pending view");
        let first = registry
            .authorize_pending("apr-auth", &card.card_digest, 1_000, |_| {
                Ok("grant-auth-1".to_string())
            })
            .expect("first authorize");
        assert!(!first.reused);
        assert_eq!(first.grant_id, "grant-auth-1");
        let second = registry
            .authorize_pending("apr-auth", &card.card_digest, 1_001, |_| {
                panic!("reused authorize must not issue a second grant")
            })
            .expect("idempotent authorize");
        assert!(second.reused);
        assert_eq!(second.grant_id, first.grant_id);
        registry
            .resolve(
                "apr-auth",
                ApprovalDecision::Approve,
                None,
                Some(&card.card_digest),
                1_002,
            )
            .expect("resolve");
        let error = registry
            .authorize_pending("apr-auth", &card.card_digest, 1_003, |_| {
                Ok("grant-should-not-exist".to_string())
            })
            .expect_err("terminal card must not be reused");
        assert!(matches!(
            error,
            ApprovalError::NotPending {
                status: ApprovalStatus::Approved
            }
        ));
    }

    #[test]
    fn authorize_pending_rejects_stale_and_expired_cards() {
        let registry = ApprovalRegistry::new();
        let _wait = registry
            .register(
                view("apr-stale", "run-stale", "apr-stale", 1_000, 301_000),
                1_000,
            )
            .expect("register");
        let error = registry
            .authorize_pending("apr-stale", "sha256:wrong", 1_001, |_| {
                Ok("grant-stale".to_string())
            })
            .expect_err("digest mismatch");
        assert_eq!(error, ApprovalError::Stale);

        let _wait = registry
            .register(
                view(
                    "apr-expired-auth",
                    "run-exp",
                    "apr-expired-auth",
                    1_000,
                    1_100,
                ),
                1_000,
            )
            .expect("register");
        let card = registry
            .pending_view("apr-expired-auth")
            .expect("pending view");
        let error = registry
            .authorize_pending("apr-expired-auth", &card.card_digest, 1_200, |_| {
                Ok("grant-expired".to_string())
            })
            .expect_err("expired card");
        assert_eq!(error, ApprovalError::Expired);
    }
}
