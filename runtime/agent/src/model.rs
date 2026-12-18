//! 模型网关的 Agent 侧接口（06 §2、§7）。
//!
//! 本 crate 不持有模型密钥、不发 HTTP：`ModelClient` 由模型网关实现（本地模型或账户服务内的
//! AI Gateway），Agent 只声明 `ModelRequirement` 并读取实际执行位置 `ModelLocation`。
//!
//! 模型不输出私有思维链：`ModelDecision` 是结构化决定，附带可展示的 `reason`。

use kitx_standard::json::JsonValue;

use crate::approval::ActionRequest;
use crate::budget::BudgetSnapshot;
use crate::capability::{CapabilityCard, CapabilityGap, GrantRequest, InstallRequest};
use crate::error::AgentResult;
use crate::goal::Goal;
use crate::json::{digest, Obj};

pub use kitx_model_gateway::{LocationEvidence, LocationEvidenceSource, ModelLocality};

/// 模型需求（06 §2 的 `ModelRequirement` 最小子集）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelRequirement {
    /// 模型家族偏好（如 `qwen` / `llama`）；`None` 表示不限。
    pub family: Option<String>,
    pub requires_tool_calling: bool,
    /// 隐私要求：只允许在本地设备上运行（原图/原 Prompt 不出设备）。
    pub local_only: bool,
    pub max_cost_units: Option<u64>,
}

impl Default for ModelRequirement {
    fn default() -> Self {
        Self {
            family: None,
            requires_tool_calling: true,
            local_only: false,
            max_cost_units: None,
        }
    }
}

impl ModelRequirement {
    pub fn local() -> Self {
        Self {
            local_only: true,
            ..Self::default()
        }
    }

    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .opt_str("family", self.family.clone())
            .bool("requiresToolCalling", self.requires_tool_calling)
            .bool("localOnly", self.local_only)
            .opt_value(
                "maxCostUnits",
                self.max_cost_units
                    .map(|v| JsonValue::Number(kitx_standard::json::Number::new(v.to_string()))),
            )
            .build()
    }
}

/// 实际执行本次推理的位置；验收要核对「模型位置」。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelLocation {
    /// AI Gateway 标识（本地节点网关或账户服务网关）。
    pub gateway: String,
    /// 实际推理节点。
    pub node: String,
    /// 模型标识。
    pub model: String,
    /// 适配器声明的「是否在本地设备运行」。**仅为声明**，不得作为验收证据；
    /// 判定请用 `effective_locality()`（无证据或来源不可信 → "unknown"）。
    pub local: bool,
    /// 执行端位置证据（gateway 绑定快照 / 已落盘 Trace）。`None` → locality = "unknown"。
    pub evidence: Option<LocationEvidence>,
}

impl ModelLocation {
    pub fn new(
        gateway: impl Into<String>,
        node: impl Into<String>,
        model: impl Into<String>,
        local: bool,
    ) -> Self {
        Self {
            gateway: gateway.into(),
            node: node.into(),
            model: model.into(),
            local,
            evidence: None,
        }
    }

    /// 附上执行端证据（gateway 的 `ModelResponse.location_evidence` 等）。
    pub fn with_evidence(mut self, evidence: LocationEvidence) -> Self {
        self.evidence = Some(evidence);
        self
    }

    pub fn is_complete(&self) -> bool {
        !self.gateway.trim().is_empty()
            && !self.node.trim().is_empty()
            && !self.model.trim().is_empty()
    }

    /// 位置判定：只有来源可信（execution / trace）、带 locality 且与声明字段不冲突时才返回
    /// 证据位置；否则一律 "unknown"，绝不回退到自报的 `local`。
    pub fn effective_locality(&self) -> &'static str {
        match &self.evidence {
            Some(evidence) => match evidence.verified_locality() {
                Some(locality) if !self.evidence_conflicts(evidence) => locality.as_str(),
                _ => "unknown",
            },
            None => "unknown",
        }
    }

    fn evidence_conflicts(&self, evidence: &LocationEvidence) -> bool {
        if let Some(model) = &evidence.model {
            if !model.trim().is_empty() && model != &self.model {
                return true;
            }
        }
        if let Some(gateway) = &evidence.gateway {
            if !gateway.trim().is_empty() && gateway != &self.gateway {
                return true;
            }
        }
        if let Some(node) = &evidence.node {
            if !node.trim().is_empty() && node != &self.node {
                return true;
            }
        }
        false
    }

    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .str("gateway", self.gateway.clone())
            .str("node", self.node.clone())
            .str("model", self.model.clone())
            .bool("local", self.local)
            .str("locality", self.effective_locality().to_string())
            .value(
                "evidence",
                match &self.evidence {
                    Some(evidence) => evidence.to_json(),
                    None => JsonValue::Null,
                },
            )
            .build()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ModelUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cost_units: u64,
}

impl ModelUsage {
    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .u64("inputTokens", self.input_tokens)
            .u64("outputTokens", self.output_tokens)
            .u64("costUnits", self.cost_units)
            .build()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelPurpose {
    /// 规划 / 下一步决定。
    Plan,
    /// `ModelDecides` 档位的自主判断。
    AutonomyDecision,
}

impl ModelPurpose {
    pub fn as_str(self) -> &'static str {
        match self {
            ModelPurpose::Plan => "plan",
            ModelPurpose::AutonomyDecision => "autonomy_decision",
        }
    }
}

/// 交给模型的对话记录（结构化，不含隐藏推理）。
#[derive(Clone, Debug, PartialEq)]
pub enum TranscriptEntry {
    Observation {
        step: u32,
        succeeded: bool,
        summary: String,
        detail: Option<JsonValue>,
    },
    Decision {
        step: u32,
        summary: String,
        reason: String,
    },
    /// 审批结果、能力缺口、预算提示等系统注记。
    PolicyNote { step: u32, text: String },
}

impl TranscriptEntry {
    pub fn to_json(&self) -> JsonValue {
        match self {
            TranscriptEntry::Observation {
                step,
                succeeded,
                summary,
                detail,
            } => Obj::new()
                .str("kind", "observation")
                .u64("step", *step as u64)
                .bool("succeeded", *succeeded)
                .str("summary", summary.clone())
                .opt_value("detail", detail.clone())
                .build(),
            TranscriptEntry::Decision {
                step,
                summary,
                reason,
            } => Obj::new()
                .str("kind", "decision")
                .u64("step", *step as u64)
                .str("summary", summary.clone())
                .str("reason", reason.clone())
                .build(),
            TranscriptEntry::PolicyNote { step, text } => Obj::new()
                .str("kind", "policy_note")
                .u64("step", *step as u64)
                .str("text", text.clone())
                .build(),
        }
    }
}

pub struct ModelRequest<'a> {
    pub purpose: ModelPurpose,
    pub goal: &'a Goal,
    pub requirements: &'a ModelRequirement,
    /// 当前可见的能力短卡片（先检索、后按需取 schema）。
    pub cards: &'a [CapabilityCard],
    pub transcript: &'a [TranscriptEntry],
    pub budget: &'a BudgetSnapshot,
}

pub struct AutonomyRequest<'a> {
    pub action: &'a ActionRequest,
    /// 用户在 UI 为 `ModelDecides` 档位写的预置提示词。
    pub preset_prompt: Option<&'a str>,
    pub requirements: &'a ModelRequirement,
}

/// 模型的结构化决定。
#[derive(Clone, Debug, PartialEq)]
pub enum ModelDecision {
    SearchCapabilities {
        query: String,
        reason: String,
    },
    CallTool {
        capability: String,
        major: u32,
        input: JsonValue,
        reason: String,
    },
    RequestInstall {
        request: InstallRequest,
        /// 若模型是从一次 `capability_unavailable` 观察中意识到缺口，可一并说明。
        gap: Option<CapabilityGap>,
        reason: String,
    },
    RequestGrant {
        request: GrantRequest,
        reason: String,
    },
    /// 明确报告能力缺口（注册表没有该契约，或本机缺实现）。
    ReportGap {
        gap: CapabilityGap,
        reason: String,
    },
    /// 模型不确定时反问用户；这是对话，不是授权。
    AskUser {
        question: String,
    },
    Finish {
        summary: String,
        result: JsonValue,
    },
}

impl ModelDecision {
    pub fn kind(&self) -> &'static str {
        match self {
            ModelDecision::SearchCapabilities { .. } => "search_capabilities",
            ModelDecision::CallTool { .. } => "call_tool",
            ModelDecision::RequestInstall { .. } => "request_install",
            ModelDecision::RequestGrant { .. } => "request_grant",
            ModelDecision::ReportGap { .. } => "report_gap",
            ModelDecision::AskUser { .. } => "ask_user",
            ModelDecision::Finish { .. } => "finish",
        }
    }

    /// 可展示的理由（不是隐藏 COT）。
    pub fn reason(&self) -> &str {
        match self {
            ModelDecision::SearchCapabilities { reason, .. } => reason,
            ModelDecision::CallTool { reason, .. } => reason,
            ModelDecision::RequestInstall { reason, .. } => reason,
            ModelDecision::RequestGrant { reason, .. } => reason,
            ModelDecision::ReportGap { reason, .. } => reason,
            ModelDecision::AskUser { question } => question,
            ModelDecision::Finish { summary, .. } => summary,
        }
    }

    pub fn summary(&self) -> String {
        match self {
            ModelDecision::SearchCapabilities { query, .. } => {
                format!("检索能力：{}", query)
            }
            ModelDecision::CallTool {
                capability, major, ..
            } => format!("调用能力：{}@{}", capability, major),
            ModelDecision::RequestInstall { request, .. } => {
                format!("申请安装：{}", request.provider_id)
            }
            ModelDecision::RequestGrant { request, .. } => {
                format!("申请授权：{}", request.capabilities.join(", "))
            }
            ModelDecision::ReportGap { gap, .. } => {
                format!("能力缺口：{}", gap.requirement)
            }
            ModelDecision::AskUser { question } => format!("询问用户：{}", question),
            ModelDecision::Finish { summary, .. } => format!("完成：{}", summary),
        }
    }

    pub fn to_json(&self) -> JsonValue {
        match self {
            ModelDecision::SearchCapabilities { query, reason } => Obj::new()
                .str("kind", "search_capabilities")
                .str("query", query.clone())
                .str("reason", reason.clone())
                .build(),
            ModelDecision::CallTool {
                capability,
                major,
                input,
                reason,
            } => Obj::new()
                .str("kind", "call_tool")
                .str("capability", capability.clone())
                .u64("major", *major as u64)
                .str("inputDigest", digest(input))
                .str("reason", reason.clone())
                .build(),
            ModelDecision::RequestInstall {
                request,
                gap,
                reason,
            } => Obj::new()
                .str("kind", "request_install")
                .value("install", request.to_json())
                .opt_value("gap", gap.as_ref().map(CapabilityGap::to_json))
                .str("reason", reason.clone())
                .build(),
            ModelDecision::RequestGrant { request, reason } => Obj::new()
                .str("kind", "request_grant")
                .value("grant", request.to_json())
                .str("reason", reason.clone())
                .build(),
            ModelDecision::ReportGap { gap, reason } => Obj::new()
                .str("kind", "report_gap")
                .value("gap", gap.to_json())
                .str("reason", reason.clone())
                .build(),
            ModelDecision::AskUser { question } => Obj::new()
                .str("kind", "ask_user")
                .str("question", question.clone())
                .build(),
            ModelDecision::Finish { summary, result } => Obj::new()
                .str("kind", "finish")
                .str("summary", summary.clone())
                .value("outputDigest", JsonValue::String(digest(result)))
                .build(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ModelTurn {
    pub decision: ModelDecision,
    pub location: ModelLocation,
    pub usage: ModelUsage,
    /// 执行端位置证据（与 `location` 的声明分开存；None → Trace 显示 unknown）。
    pub evidence: Option<LocationEvidence>,
}

impl ModelTurn {
    pub fn new(decision: ModelDecision, location: ModelLocation) -> Self {
        Self {
            decision,
            location,
            usage: ModelUsage::default(),
            evidence: None,
        }
    }

    pub fn with_usage(mut self, usage: ModelUsage) -> Self {
        self.usage = usage;
        self
    }

    /// 附上执行端证据（如 gateway `ModelResponse.location_evidence` 经适配器传入）。
    pub fn with_evidence(mut self, evidence: LocationEvidence) -> Self {
        self.evidence = Some(evidence);
        self
    }
}

pub trait ModelClient {
    fn respond(&mut self, request: ModelRequest<'_>) -> AgentResult<ModelTurn>;

    /// `ModelDecides` 档位的自主判断。默认实现是最保守的「交回用户」，避免实现方遗漏时静默放行。
    fn decide_autonomy(
        &mut self,
        _request: AutonomyRequest<'_>,
    ) -> AgentResult<crate::autonomy::AutonomyJudgment> {
        Ok(crate::autonomy::AutonomyJudgment::ask_user())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locations_require_all_three_fields() {
        assert!(ModelLocation::new("gw", "node", "qwen3", true).is_complete());
        assert!(!ModelLocation::new("", "node", "qwen3", true).is_complete());
    }

    #[test]
    fn decisions_expose_structured_reasons() {
        let decision = ModelDecision::CallTool {
            capability: "kitx.image.styleTransfer".to_string(),
            major: 1,
            input: JsonValue::Null,
            reason: "需要把照片转换为水彩风格".to_string(),
        };
        assert_eq!(decision.kind(), "call_tool");
        assert_eq!(decision.reason(), "需要把照片转换为水彩风格");
        assert!(decision.summary().contains("kitx.image.styleTransfer@1"));
        assert_eq!(
            decision.to_json().lookup("kind").and_then(|v| v.as_str()),
            Some("call_tool")
        );
    }

    #[test]
    fn transcript_entries_serialize_with_kinds() {
        let entry = TranscriptEntry::PolicyNote {
            step: 2,
            text: "用户已批准安装".to_string(),
        };
        assert_eq!(
            entry.to_json().lookup("kind").and_then(|v| v.as_str()),
            Some("policy_note")
        );
    }
}
