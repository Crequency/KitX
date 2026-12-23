//! 自主性与审批策略（06 §4）。
//!
//! 三档 `AutonomyLevel` 按**动作类别**设置，默认全部 `Ask`：
//! - `Forbidden`：Agent Runtime 直接阻断，连尝试都不发生；
//! - `Ask`：挂起并生成审批卡（动作、能力、节点、权限、副作用、费用）；
//! - `ModelDecides`：不弹窗，模型拿预置提示词 + 事实自行判断；每次自动决定写审计。
//!
//! 三件事必须分开，本模块只管第二件：
//! 1. Permission / Grant：这个主体有没有资格做（Node / governance 判定，AI 不能给自己发 Grant）；
//! 2. AutonomyLevel：已有资格下，要不要先问人（本模块）；
//! 3. 系统底线：签名、来源吊销、平台兼容、权限清单可解析（`BaselineGuard` 判定）。

use std::collections::BTreeMap;

use kitx_standard::json::JsonValue;

use crate::error::{AgentError, AgentResult};
use crate::json::Obj;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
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
            AutonomyLevel::ModelDecides => "model_decides",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "forbidden" => AutonomyLevel::Forbidden,
            "ask" => AutonomyLevel::Ask,
            "model_decides" => AutonomyLevel::ModelDecides,
            _ => return None,
        })
    }
}

/// 动作类别：UI 只需为每类给一个三选一。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ActionClass {
    /// 只读能力调用（纯计算 / 读资源）。
    ReadOnlyTool,
    /// 有副作用的能力调用（写、外部调用、破坏性操作）。
    SideEffectTool,
    /// 安装缺失的 Provider（KXP 包）。
    ProviderInstall,
    /// 向用户申请新的 Grant（签发由宿主完成，Agent 只提出请求）。
    GrantRequest,
    /// 把 Trace 提炼的 Workflow 草稿保存为常驻自动化。
    WorkflowSave,
}

impl ActionClass {
    pub const ALL: [ActionClass; 5] = [
        ActionClass::ReadOnlyTool,
        ActionClass::SideEffectTool,
        ActionClass::ProviderInstall,
        ActionClass::GrantRequest,
        ActionClass::WorkflowSave,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            ActionClass::ReadOnlyTool => "read_only_tool",
            ActionClass::SideEffectTool => "side_effect_tool",
            ActionClass::ProviderInstall => "provider_install",
            ActionClass::GrantRequest => "grant_request",
            ActionClass::WorkflowSave => "workflow_save",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "read_only_tool" => ActionClass::ReadOnlyTool,
            "side_effect_tool" => ActionClass::SideEffectTool,
            "provider_install" => ActionClass::ProviderInstall,
            "grant_request" => ActionClass::GrantRequest,
            "workflow_save" => ActionClass::WorkflowSave,
            _ => return None,
        })
    }

    /// 会改变宿主状态、或涉及外部信任的动作类别。
    pub fn is_privileged(self) -> bool {
        matches!(
            self,
            ActionClass::ProviderInstall | ActionClass::GrantRequest | ActionClass::WorkflowSave
        )
    }
}

/// 策略判定结果（写 Trace 的 `verdict`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PolicyVerdict {
    Permitted,
    AwaitApproval,
    DelegatedToModel,
    Blocked,
}

impl PolicyVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            PolicyVerdict::Permitted => "permitted",
            PolicyVerdict::AwaitApproval => "await_approval",
            PolicyVerdict::DelegatedToModel => "delegated_to_model",
            PolicyVerdict::Blocked => "blocked",
        }
    }
}

/// 判定依据（写 Trace 的 `source`），用于区分「策略放行」「契约要求」「用户曾批准」「模型判断」
/// 与「系统底线」。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PolicySource {
    Policy,
    Contract,
    RememberedApproval,
    Model,
    Baseline,
    UserDenial,
}

impl PolicySource {
    pub fn as_str(self) -> &'static str {
        match self {
            PolicySource::Policy => "policy",
            PolicySource::Contract => "contract",
            PolicySource::RememberedApproval => "remembered_approval",
            PolicySource::Model => "model",
            PolicySource::Baseline => "baseline",
            PolicySource::UserDenial => "user_denial",
        }
    }
}

/// 按动作类别的自主性策略；默认每一类都是 `Ask`（06 §4）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutonomyPolicy {
    levels: BTreeMap<ActionClass, AutonomyLevel>,
    prompts: BTreeMap<ActionClass, String>,
}

impl Default for AutonomyPolicy {
    fn default() -> Self {
        let mut levels = BTreeMap::new();
        for class in ActionClass::ALL {
            levels.insert(class, AutonomyLevel::Ask);
        }
        Self {
            levels,
            prompts: BTreeMap::new(),
        }
    }
}

impl AutonomyPolicy {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn level(&self, class: ActionClass) -> AutonomyLevel {
        self.levels
            .get(&class)
            .copied()
            .unwrap_or(AutonomyLevel::Ask)
    }

    pub fn with_level(mut self, class: ActionClass, level: AutonomyLevel) -> Self {
        self.levels.insert(class, level);
        self
    }

    pub fn set_level(&mut self, class: ActionClass, level: AutonomyLevel) {
        self.levels.insert(class, level);
    }

    /// `ModelDecides` 的预置提示词（用户写的信任说明，不是安全边界）。
    pub fn preset_prompt(&self, class: ActionClass) -> Option<&str> {
        self.prompts.get(&class).map(String::as_str)
    }

    pub fn with_preset_prompt(mut self, class: ActionClass, prompt: impl Into<String>) -> Self {
        self.prompts.insert(class, prompt.into());
        self
    }

    pub fn set_preset_prompt(&mut self, class: ActionClass, prompt: impl Into<String>) {
        self.prompts.insert(class, prompt.into());
    }

    pub fn to_json(&self) -> JsonValue {
        let levels: Vec<JsonValue> = self
            .levels
            .iter()
            .map(|(class, level)| {
                Obj::new()
                    .str("action", class.as_str())
                    .str("level", level.as_str())
                    .build()
            })
            .collect();
        let prompts: Vec<JsonValue> = self
            .prompts
            .iter()
            .map(|(class, prompt)| {
                Obj::new()
                    .str("action", class.as_str())
                    .str("prompt", prompt.clone())
                    .build()
            })
            .collect();
        Obj::new()
            .value("levels", JsonValue::Array(levels))
            .value("prompts", JsonValue::Array(prompts))
            .build()
    }

    /// 解析 UI/配置传来的策略；未知动作类别或档位一律拒绝（失败关闭）。
    pub fn from_json(value: &JsonValue) -> AgentResult<Self> {
        if value.as_object().is_none() {
            return Err(AgentError::invalid_goal(
                "autonomy policy must be an object",
            ));
        }
        let mut policy = Self::default();
        if let Some(levels) = value.lookup("levels").and_then(|v| v.as_array()) {
            for entry in levels {
                let class = entry
                    .lookup("action")
                    .and_then(|v| v.as_str())
                    .and_then(ActionClass::parse)
                    .ok_or_else(|| AgentError::invalid_goal("unknown autonomy action class"))?;
                let level = entry
                    .lookup("level")
                    .and_then(|v| v.as_str())
                    .and_then(AutonomyLevel::parse)
                    .ok_or_else(|| AgentError::invalid_goal("unknown autonomy level"))?;
                policy.set_level(class, level);
            }
        }
        if let Some(prompts) = value.lookup("prompts").and_then(|v| v.as_array()) {
            for entry in prompts {
                let class = entry
                    .lookup("action")
                    .and_then(|v| v.as_str())
                    .and_then(ActionClass::parse)
                    .ok_or_else(|| AgentError::invalid_goal("unknown autonomy action class"))?;
                let prompt = entry
                    .lookup("prompt")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| AgentError::invalid_goal("autonomy prompt must be a string"))?;
                policy.set_preset_prompt(class, prompt);
            }
        }
        Ok(policy)
    }
}

/// `ModelDecides` 档位下模型的判断（结构化，不含私有思维链）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutonomyAdvice {
    Proceed,
    AskUser,
    Decline,
}

impl AutonomyAdvice {
    pub fn as_str(self) -> &'static str {
        match self {
            AutonomyAdvice::Proceed => "proceed",
            AutonomyAdvice::AskUser => "ask_user",
            AutonomyAdvice::Decline => "decline",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutonomyJudgment {
    pub advice: AutonomyAdvice,
    /// 可展示给用户的理由（写入审计），不是模型的隐藏推理。
    pub rationale: String,
}

impl AutonomyJudgment {
    pub fn new(advice: AutonomyAdvice, rationale: impl Into<String>) -> Self {
        Self {
            advice,
            rationale: rationale.into(),
        }
    }

    /// 最保守的默认：交回用户确认。
    pub fn ask_user() -> Self {
        Self::new(
            AutonomyAdvice::AskUser,
            "模型未给出自主判断，按默认策略交回用户确认",
        )
    }

    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .str("advice", self.advice.as_str())
            .str("rationale", self.rationale.clone())
            .build()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kitx_standard::json::parse_json;

    #[test]
    fn every_action_defaults_to_ask() {
        let policy = AutonomyPolicy::default();
        for class in ActionClass::ALL {
            assert_eq!(policy.level(class), AutonomyLevel::Ask);
        }
    }

    #[test]
    fn policy_round_trips_through_json() {
        let policy = AutonomyPolicy::new()
            .with_level(ActionClass::ProviderInstall, AutonomyLevel::ModelDecides)
            .with_level(ActionClass::GrantRequest, AutonomyLevel::Forbidden)
            .with_preset_prompt(ActionClass::ProviderInstall, "官方来源才可安装");
        let value = policy.to_json();
        let parsed = AutonomyPolicy::from_json(&value).expect("policy must parse");
        assert_eq!(parsed, policy);
        assert_eq!(
            parsed.preset_prompt(ActionClass::ProviderInstall),
            Some("官方来源才可安装")
        );
    }

    #[test]
    fn unknown_levels_are_rejected() {
        let value = parse_json(r#"{"levels":[{"action":"provider_install","level":"always"}]}"#)
            .expect("json");
        assert!(AutonomyPolicy::from_json(&value).is_err());
    }

    #[test]
    fn privileged_classes_are_marked() {
        assert!(ActionClass::ProviderInstall.is_privileged());
        assert!(ActionClass::GrantRequest.is_privileged());
        assert!(!ActionClass::ReadOnlyTool.is_privileged());
    }
}
