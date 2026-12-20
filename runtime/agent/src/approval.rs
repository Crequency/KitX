//! 动作事实与审批请求（06 §4 审批卡：动作、插件/能力、节点、权限、副作用、费用）。
//!
//! 审批结果是**用户的选择**；它不签发 Grant、也不安装包。批准后 Runtime 才把动作交给宿主，
//! 由宿主在自己的权限模型内执行。

use kitx_kernel::{Effects, Principal};
use kitx_standard::json::JsonValue;

use crate::autonomy::ActionClass;
use crate::baseline::BaselineReport;
use crate::capability::{CapabilityRef, GrantRequest, InstallRequest};
use crate::json::{digest, strings, Obj};

/// 审批 / 自主判断 / Trace 共用的动作事实。
#[derive(Clone, PartialEq)]
pub struct ActionRequest {
    pub class: ActionClass,
    /// 用户可读的一句话动作描述。
    pub summary: String,
    pub capability: Option<CapabilityRef>,
    pub node: Option<String>,
    pub provider: Option<String>,
    pub permissions: Vec<String>,
    pub effects: Option<Effects>,
    /// 工具调用的具体输入（审批卡展示 + 审批键的一部分；同一能力不同参数不可复用批准）。
    pub input: Option<JsonValue>,
    /// 契约 `approval=required`：无论自主性档位如何都必须问人。
    pub requires_approval: bool,
    pub cost_units: u64,
    pub install: Option<InstallRequest>,
    pub grant: Option<GrantRequest>,
    pub baseline: Option<BaselineReport>,
}

impl std::fmt::Debug for ActionRequest {
    /// 动作事实的 Debug 不含 `input` 原文（只含摘要与 inputDigest），避免日志泄漏。
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let input_digest = self.input.as_ref().map(digest);
        formatter
            .debug_struct("ActionRequest")
            .field("class", &self.class)
            .field("summary_chars", &self.summary.chars().count())
            .field("capability", &self.capability)
            .field("node", &self.node)
            .field("provider", &self.provider)
            .field("permissions", &self.permissions)
            .field("effects", &self.effects)
            .field("input_digest", &input_digest)
            .field("requires_approval", &self.requires_approval)
            .field("cost_units", &self.cost_units)
            .finish_non_exhaustive()
    }
}

impl ActionRequest {
    pub fn new(class: ActionClass, summary: impl Into<String>) -> Self {
        Self {
            class,
            summary: summary.into(),
            capability: None,
            node: None,
            provider: None,
            permissions: Vec::new(),
            effects: None,
            input: None,
            requires_approval: false,
            cost_units: 0,
            install: None,
            grant: None,
            baseline: None,
        }
    }

    pub fn for_tool(
        capability: CapabilityRef,
        summary: impl Into<String>,
        effects: Effects,
        requires_approval: bool,
    ) -> Self {
        let class = match effects {
            Effects::Pure | Effects::Reads => ActionClass::ReadOnlyTool,
            Effects::Writes | Effects::External | Effects::Destructive => {
                ActionClass::SideEffectTool
            }
        };
        Self {
            class,
            summary: summary.into(),
            capability: Some(capability),
            node: None,
            provider: None,
            permissions: Vec::new(),
            effects: Some(effects),
            input: None,
            requires_approval,
            cost_units: 0,
            install: None,
            grant: None,
            baseline: None,
        }
    }

    pub fn for_install(request: InstallRequest, summary: impl Into<String>) -> Self {
        let mut action = Self::new(ActionClass::ProviderInstall, summary);
        action.provider = Some(request.provider_id.clone());
        action.install = Some(request);
        action
    }

    pub fn for_grant(request: GrantRequest, summary: impl Into<String>) -> Self {
        let mut action = Self::new(ActionClass::GrantRequest, summary);
        action.grant = Some(request);
        action
    }

    pub fn with_node(mut self, node: impl Into<String>) -> Self {
        self.node = Some(node.into());
        self
    }

    pub fn with_provider(mut self, provider: impl Into<String>) -> Self {
        self.provider = Some(provider.into());
        self
    }

    pub fn with_permissions(mut self, permissions: Vec<String>) -> Self {
        self.permissions = permissions;
        self
    }

    pub fn with_baseline(mut self, baseline: BaselineReport) -> Self {
        self.baseline = Some(baseline);
        self
    }

    pub fn with_cost_units(mut self, cost_units: u64) -> Self {
        self.cost_units = cost_units;
        self
    }

    pub fn with_input(mut self, input: JsonValue) -> Self {
        self.input = Some(input);
        self
    }

    /// 审批记忆的键：动作类别 + 目标 + **完整动作事实摘要**（输入、节点、权限、effects、费用、
    /// 安装版本/包摘要、Grant 的资源范围与 subject 等）。同一能力换输入、同 id 安装换版本、
    /// 或 Grant 扩大资源范围都不能复用之前的批准。
    pub fn key(&self) -> ActionKey {
        let target = if let Some(capability) = &self.capability {
            capability.target()
        } else if let Some(install) = &self.install {
            format!("install:{}", install.provider_id)
        } else if let Some(grant) = &self.grant {
            format!("grant:{}", grant.capabilities.join("+"))
        } else {
            self.summary.clone()
        };
        ActionKey {
            class: self.class,
            target,
            digest: digest(&self.to_json()),
        }
    }

    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .str("class", self.class.as_str())
            .str("summary", self.summary.clone())
            .opt_value(
                "capability",
                self.capability.as_ref().map(CapabilityRef::to_json),
            )
            .opt_str("node", self.node.clone())
            .opt_str("provider", self.provider.clone())
            .value("permissions", strings(&self.permissions))
            .opt_str(
                "effects",
                self.effects.map(|effects| effects.as_str().to_string()),
            )
            .opt_value("input", self.input.clone())
            .opt_str("inputDigest", self.input.as_ref().map(digest))
            .bool("requiresApproval", self.requires_approval)
            .u64("costUnits", self.cost_units)
            .opt_value(
                "install",
                self.install.as_ref().map(InstallRequest::to_json),
            )
            .opt_value("grant", self.grant.as_ref().map(GrantRequest::to_json))
            .opt_value(
                "baseline",
                self.baseline.as_ref().map(BaselineReport::to_json),
            )
            .build()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ActionKey {
    pub class: ActionClass,
    pub target: String,
    /// 动作事实的 KCJ 摘要（含 input、node/provider/permissions、effects、cost、安装/授权细节）。
    pub digest: String,
}

impl ActionKey {
    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .str("class", self.class.as_str())
            .str("target", self.target.clone())
            .str("digest", self.digest.clone())
            .build()
    }
}

/// 审批结果的作用域（06 §4：一次 / 本会话 / 始终）。
/// `Always` 的持久化由宿主负责；Runtime 只在本进程内记住。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApprovalScope {
    Once,
    Session,
    Always,
}

impl ApprovalScope {
    pub fn as_str(self) -> &'static str {
        match self {
            ApprovalScope::Once => "once",
            ApprovalScope::Session => "session",
            ApprovalScope::Always => "always",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApprovalResolution {
    Approved { scope: ApprovalScope },
    Denied { reason: String },
}

impl ApprovalResolution {
    pub fn approved_once() -> Self {
        Self::Approved {
            scope: ApprovalScope::Once,
        }
    }

    pub fn approved_for_session() -> Self {
        Self::Approved {
            scope: ApprovalScope::Session,
        }
    }

    pub fn approved_always() -> Self {
        Self::Approved {
            scope: ApprovalScope::Always,
        }
    }

    pub fn denied(reason: impl Into<String>) -> Self {
        Self::Denied {
            reason: reason.into(),
        }
    }

    pub fn is_approved(&self) -> bool {
        matches!(self, ApprovalResolution::Approved { .. })
    }

    pub fn scope(&self) -> Option<ApprovalScope> {
        match self {
            ApprovalResolution::Approved { scope } => Some(*scope),
            ApprovalResolution::Denied { .. } => None,
        }
    }

    pub fn reason_text(&self) -> String {
        match self {
            ApprovalResolution::Approved { .. } => "用户批准".to_string(),
            ApprovalResolution::Denied { reason } => reason.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ApprovalRequest {
    pub approval_id: String,
    pub action: ActionRequest,
    /// 为什么需要审批（策略 / 契约 / 模型判断的理由）。
    pub reason: String,
    pub requested_at_ms: u64,
}

impl ApprovalRequest {
    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .str("approvalId", self.approval_id.clone())
            .value("action", self.action.to_json())
            .str("reason", self.reason.clone())
            .u64("requestedAtMs", self.requested_at_ms)
            .build()
    }
}

/// 模型主动反问用户时的待回答问题（与审批分开：问题不是授权）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingQuestion {
    pub question_id: String,
    pub question: String,
    pub asked_at_ms: u64,
}

impl PendingQuestion {
    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .str("questionId", self.question_id.clone())
            .str("question", self.question.clone())
            .u64("askedAtMs", self.asked_at_ms)
            .build()
    }
}

/// 一次 Grant 申请的**用户批准凭证**。
///
/// 字段全私有、没有公开构造器：只有 `AgentRuntime::resolve_approval` 在用户批准后构造；
/// 宿主（`HostBridge::request_grant`）只能读取与校验，不能伪造。凭证绑定 `GrantRequest`
/// 的 KCJ 摘要，且作用域恒为 `Once`（Grant 不允许 Session/Always 复用）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GrantApproval {
    approval_id: String,
    grant_request_digest: String,
    approved_for: Principal,
    approved_at_ms: u64,
    scope: ApprovalScope,
}

impl GrantApproval {
    pub(crate) fn new(
        approval_id: String,
        request: &GrantRequest,
        approved_for: Principal,
        approved_at_ms: u64,
    ) -> Self {
        Self {
            approval_id,
            grant_request_digest: digest(&request.to_json()),
            approved_for,
            approved_at_ms,
            scope: ApprovalScope::Once,
        }
    }

    pub fn approval_id(&self) -> &str {
        &self.approval_id
    }

    pub fn grant_request_digest(&self) -> &str {
        &self.grant_request_digest
    }

    pub fn approved_for(&self) -> &Principal {
        &self.approved_for
    }

    pub fn approved_at_ms(&self) -> u64 {
        self.approved_at_ms
    }

    /// Grant 批准的作用域恒为 `Once`。
    pub fn scope(&self) -> ApprovalScope {
        self.scope
    }

    /// 凭证是否绑定到这份 GrantRequest（重新计算 KCJ 摘要）。
    pub fn matches(&self, request: &GrantRequest) -> bool {
        self.grant_request_digest == digest(&request.to_json())
    }

    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .str("approvalId", self.approval_id.clone())
            .str("grantRequestDigest", self.grant_request_digest.clone())
            .value("approvedFor", self.approved_for.to_json())
            .u64("approvedAtMs", self.approved_at_ms)
            .str("scope", self.scope.as_str())
            .build()
    }
}

/// 本次运行内的审批记忆（`Session` / `Always` 生效；`Once` 不记录）。
/// **Grant 永远不写入审批记忆**（即使调用方报 Session/Always）：Grant 必须逐次批准。
fn scope_rank(scope: ApprovalScope) -> u8 {
    match scope {
        ApprovalScope::Once => 0,
        ApprovalScope::Session => 1,
        ApprovalScope::Always => 2,
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ApprovalMemory {
    entries: Vec<(ActionKey, ApprovalScope)>,
}

impl ApprovalMemory {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn remember(&mut self, key: ActionKey, scope: ApprovalScope) {
        // Grant 是逐次授权：任何作用域都不能被记忆复用。
        if key.class == ActionClass::GrantRequest || scope == ApprovalScope::Once {
            return;
        }
        if let Some(existing) = self
            .entries
            .iter_mut()
            .find(|(existing, _)| *existing == key)
        {
            // 只升级、不降级：Always 不会被后来的 Session 覆盖。
            if scope_rank(scope) >= scope_rank(existing.1) {
                existing.1 = scope;
            }
            return;
        }
        self.entries.push((key, scope));
    }

    pub fn allows(&self, key: &ActionKey) -> Option<ApprovalScope> {
        self.entries
            .iter()
            .find(|(existing, _)| existing == key)
            .map(|(_, scope)| *scope)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn to_json(&self) -> JsonValue {
        JsonValue::Array(
            self.entries
                .iter()
                .map(|(key, scope)| {
                    Obj::new()
                        .value("action", key.to_json())
                        .str("scope", scope.as_str())
                        .build()
                })
                .collect(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kitx_kernel::Principal;

    fn install_request() -> InstallRequest {
        InstallRequest::new("example.watercolor", "缺失水彩风格能力")
    }

    #[test]
    fn tool_actions_pick_the_class_from_effects() {
        let read = ActionRequest::for_tool(
            CapabilityRef::new("kitx.gallery.latestImage", 1),
            "读取最新照片",
            Effects::Reads,
            false,
        );
        assert_eq!(read.class, ActionClass::ReadOnlyTool);
        let write = ActionRequest::for_tool(
            CapabilityRef::new("kitx.desktop.setWallpaper", 1),
            "设置壁纸",
            Effects::Writes,
            false,
        );
        assert_eq!(write.class, ActionClass::SideEffectTool);
    }

    #[test]
    fn install_and_grant_actions_carry_structured_requests() {
        let action = ActionRequest::for_install(install_request(), "安装水彩 Provider");
        assert_eq!(action.class, ActionClass::ProviderInstall);
        assert_eq!(action.key().target, "install:example.watercolor");

        let grant = GrantRequest::new(
            Principal::agent_session("as-1"),
            vec!["kitx.gallery.latestImage@1".to_string()],
            "读取照片",
        );
        let action = ActionRequest::for_grant(grant, "申请读取手机照片");
        assert_eq!(action.class, ActionClass::GrantRequest);
        assert!(action.to_json().lookup("grant").is_some());
    }

    #[test]
    fn approval_key_covers_the_concrete_input() {
        let base = ActionRequest::for_tool(
            CapabilityRef::new("kitx.desktop.setWallpaper", 1),
            "设置壁纸",
            Effects::Writes,
            true,
        );
        let first = base.clone().with_input(JsonValue::string("blob://a"));
        let second = base.with_input(JsonValue::string("blob://b"));
        assert_ne!(first.key(), second.key());
        let json = first.to_json();
        assert!(json.lookup("inputDigest").is_some());
        assert_eq!(
            json.lookup("input").and_then(|value| value.as_str()),
            Some("blob://a")
        );
    }

    #[test]
    fn grant_approval_is_bound_to_the_exact_request_and_always_once() {
        let principal = Principal::agent_session("as-1");
        let request = GrantRequest::new(
            principal.clone(),
            vec!["kitx.gallery.latestImage@1".to_string()],
            "读取照片",
        )
        .with_resources(vec!["kitx-fs://phone/photos/**".to_string()]);
        let approval = GrantApproval::new("apr-0001".to_string(), &request, principal, 42);
        assert!(approval.matches(&request));
        assert_eq!(approval.scope(), ApprovalScope::Once);
        assert_eq!(approval.approved_for(), &Principal::agent_session("as-1"));
        assert_eq!(approval.approved_at_ms(), 42);
        let mut widened = request.clone();
        widened.resources = vec!["kitx-fs://**".to_string()];
        assert!(!approval.matches(&widened));
    }

    #[test]
    fn grants_are_never_remembered_even_with_a_wider_scope() {
        let request = GrantRequest::new(
            Principal::agent_session("as-1"),
            vec!["kitx.gallery.latestImage@1".to_string()],
            "读取照片",
        );
        let key = ActionRequest::for_grant(request, "申请授权").key();
        let mut memory = ApprovalMemory::new();
        memory.remember(key.clone(), ApprovalScope::Session);
        memory.remember(key.clone(), ApprovalScope::Always);
        assert!(memory.is_empty());
        assert_eq!(memory.allows(&key), None);
    }

    #[test]
    fn approval_memory_ignores_once_and_keeps_the_widest_scope() {
        let key = ActionRequest::for_install(install_request(), "安装").key();
        let mut memory = ApprovalMemory::new();
        memory.remember(key.clone(), ApprovalScope::Once);
        assert!(memory.is_empty());
        memory.remember(key.clone(), ApprovalScope::Session);
        assert_eq!(memory.allows(&key), Some(ApprovalScope::Session));
        memory.remember(key.clone(), ApprovalScope::Always);
        assert_eq!(memory.allows(&key), Some(ApprovalScope::Always));
        // 后来的更窄作用域不能把 Always 降级。
        memory.remember(key.clone(), ApprovalScope::Session);
        assert_eq!(memory.allows(&key), Some(ApprovalScope::Always));
        assert_eq!(memory.len(), 1);
    }

    #[test]
    fn action_request_debug_omits_input_plaintext() {
        let secret = "ACTION-DEBUG-INPUT-SENTINEL";
        let input = JsonValue::Object(vec![(
            "nested".to_string(),
            JsonValue::Object(vec![(
                "input".to_string(),
                JsonValue::String(secret.to_string()),
            )]),
        )]);
        let action = ActionRequest::for_tool(
            CapabilityRef::new("kitx.test.echo", 1),
            "测试 Debug 脱敏",
            Effects::Reads,
            false,
        )
        .with_input(input);
        let debug = format!("{:?}", action);
        assert!(!debug.contains(secret));
        assert!(debug.contains("input_digest"));
    }
}
