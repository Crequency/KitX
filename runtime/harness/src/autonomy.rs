//! 自主性与审批（06 §4）：三档 AutonomyLevel、动作类别、审批请求/决定。
//!
//! 三件事分开：Permission/Grant（有没有资格）、AutonomyLevel（要不要先问人）、系统底线。
//! `ModelDecides` 的自动决定必须留痕：`ApprovalDecision.auto = true` 且带理由。

use std::collections::BTreeMap;

use crate::capability::IsolationLevel;
use crate::json::Json;
use crate::model::ModelLocation;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutonomyLevel {
    Forbidden,
    Ask,
    ModelDecides,
}

impl AutonomyLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            AutonomyLevel::Forbidden => "forbidden",
            AutonomyLevel::Ask => "ask",
            AutonomyLevel::ModelDecides => "model-decides",
        }
    }
}

/// 按动作类别设置（06 §4）：每类默认 `Ask`。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ActionClass {
    InstallPackage,
    GrantPermission,
    SideEffectCall,
    ReadPersonalData,
    ModelInvocation,
}

impl ActionClass {
    pub fn as_str(self) -> &'static str {
        match self {
            ActionClass::InstallPackage => "install-package",
            ActionClass::GrantPermission => "grant-permission",
            ActionClass::SideEffectCall => "side-effect-call",
            ActionClass::ReadPersonalData => "read-personal-data",
            ActionClass::ModelInvocation => "model-invocation",
        }
    }
}

/// 审批卡要展示的事实（06 §4：动作、插件/能力、节点、权限、副作用、费用）。
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ActionFacts {
    pub capability: Option<String>,
    pub device_id: Option<String>,
    pub device_label: Option<String>,
    pub permissions: Vec<String>,
    pub effects: Vec<String>,
    pub cost_units: u64,
    pub trust: Option<IsolationLevel>,
    pub model_location: Option<ModelLocation>,
    pub detail: Vec<(String, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PolicyOutcome {
    Forbidden { reason: String },
    Ask,
    AutoAllow { reason: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionRequest {
    pub class: ActionClass,
    pub title: String,
    pub facts: ActionFacts,
}

impl ActionRequest {
    pub fn new(class: ActionClass, title: impl Into<String>) -> Self {
        Self {
            class,
            title: title.into(),
            facts: ActionFacts::default(),
        }
    }

    pub fn with_facts(mut self, facts: ActionFacts) -> Self {
        self.facts = facts;
        self
    }

    pub fn to_json(&self) -> Json {
        Json::obj(vec![
            ("class", Json::str(self.class.as_str())),
            ("title", Json::str(self.title.clone())),
            (
                "capability",
                Json::str(self.facts.capability.clone().unwrap_or_default()),
            ),
            (
                "device",
                Json::str(self.facts.device_label.clone().unwrap_or_default()),
            ),
            (
                "permissions",
                Json::arr(
                    self.facts
                        .permissions
                        .iter()
                        .map(|permission| Json::str(permission.clone()))
                        .collect(),
                ),
            ),
            (
                "effects",
                Json::arr(
                    self.facts
                        .effects
                        .iter()
                        .map(|effect| Json::str(effect.clone()))
                        .collect(),
                ),
            ),
            ("costUnits", Json::int(self.facts.cost_units as i64)),
        ])
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApprovalKind {
    Install,
    Permission,
    SideEffect,
    ModelInvocation,
}

impl ApprovalKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ApprovalKind::Install => "install",
            ApprovalKind::Permission => "permission",
            ApprovalKind::SideEffect => "side-effect",
            ApprovalKind::ModelInvocation => "model-invocation",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApprovalOutcome {
    Approved,
    Denied,
    Blocked,
}

impl ApprovalOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            ApprovalOutcome::Approved => "approved",
            ApprovalOutcome::Denied => "denied",
            ApprovalOutcome::Blocked => "blocked",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovalRequest {
    pub approval_id: String,
    pub action: ActionRequest,
    pub level: AutonomyLevel,
    pub requested_at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovalDecision {
    pub approval_id: String,
    pub approved: bool,
    pub scope: ApprovalScope,
    pub auto: bool,
    pub decided_at_ms: u64,
    pub reason: String,
}

impl ApprovalDecision {
    pub fn manual(
        approval_id: impl Into<String>,
        approved: bool,
        scope: ApprovalScope,
        decided_at_ms: u64,
    ) -> Self {
        Self {
            approval_id: approval_id.into(),
            approved,
            scope,
            auto: false,
            decided_at_ms,
            reason: if approved {
                "用户批准".to_string()
            } else {
                "用户拒绝".to_string()
            },
        }
    }

    pub fn auto_allow(
        approval_id: impl Into<String>,
        scope: ApprovalScope,
        decided_at_ms: u64,
        reason: impl Into<String>,
    ) -> Self {
        Self {
            approval_id: approval_id.into(),
            approved: true,
            scope,
            auto: true,
            decided_at_ms,
            reason: reason.into(),
        }
    }

    pub fn outcome(&self) -> ApprovalOutcome {
        if self.approved {
            ApprovalOutcome::Approved
        } else {
            ApprovalOutcome::Denied
        }
    }
}

/// 类别 → 档位。默认全部 `Ask`（06 §4）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutonomyPolicySet {
    levels: BTreeMap<ActionClass, AutonomyLevel>,
}

impl Default for AutonomyPolicySet {
    fn default() -> Self {
        Self {
            levels: BTreeMap::new(),
        }
    }
}

impl AutonomyPolicySet {
    pub fn with(mut self, class: ActionClass, level: AutonomyLevel) -> Self {
        self.levels.insert(class, level);
        self
    }

    pub fn level(&self, class: ActionClass) -> AutonomyLevel {
        *self.levels.get(&class).unwrap_or(&AutonomyLevel::Ask)
    }

    pub fn to_json(&self) -> Json {
        Json::object(
            self.levels
                .iter()
                .map(|(class, level)| (class.as_str().to_string(), Json::str(level.as_str())))
                .collect(),
        )
    }
}
