//! WorkflowDraft：草稿态工作流。
//!
//! 依据 pandecta 06 §6 与 08 §7：从结构化 Trace 提炼出的图是**草稿**，
//! 必须经过类型检查与用户确认才能成为可复用的自动化；自动生成不得绕过授权直接常驻。
//!
//! 本类型刻意保留三件事：
//! 1. 来源（origin）：这张图是哪个 run / trace / 会话来的，便于回看与追责；
//! 2. 假设（assumptions）：提取器不确定的部分（例如「风格强度取 0.6」），要用户确认；
//! 3. 校验结果：未校验的草稿不允许 accept。

use kitx_standard::json::JsonValue;

use crate::error::IrError;
use crate::ir::{BindingPolicy, Provenance, Workflow};
use crate::json_util::{get_str, string_array, Obj};
use crate::ports::CapabilityCatalog;
use crate::run::RunResult;
use crate::validate::{validate, ValidationReport};

/// 草稿来源。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DraftOrigin {
    /// trace / agent / manual。
    pub kind: String,
    pub trace_id: Option<String>,
    pub run_id: Option<String>,
    pub session_id: Option<String>,
}

impl DraftOrigin {
    pub fn manual() -> Self {
        DraftOrigin {
            kind: "manual".to_string(),
            ..DraftOrigin::default()
        }
    }

    pub fn from_trace(trace_id: impl Into<String>, run_id: impl Into<String>) -> Self {
        DraftOrigin {
            kind: "trace".to_string(),
            trace_id: Some(trace_id.into()),
            run_id: Some(run_id.into()),
            session_id: None,
        }
    }

    pub fn from_agent(session_id: impl Into<String>) -> Self {
        DraftOrigin {
            kind: "agent".to_string(),
            trace_id: None,
            run_id: None,
            session_id: Some(session_id.into()),
        }
    }

    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .str("kind", self.kind.clone())
            .opt_str("traceId", self.trace_id.clone())
            .opt_str("runId", self.run_id.clone())
            .opt_str("sessionId", self.session_id.clone())
            .build()
    }

    pub fn from_json(value: &JsonValue) -> Result<Self, IrError> {
        Ok(DraftOrigin {
            kind: get_str(value, "kind").unwrap_or_else(|| "manual".to_string()),
            trace_id: get_str(value, "traceId"),
            run_id: get_str(value, "runId"),
            session_id: get_str(value, "sessionId"),
        })
    }
}

/// 候选 Workflow（未确认）。m4-trace-harness 产出的就是这个类型。
#[derive(Debug, Clone, PartialEq)]
pub struct WorkflowDraft {
    pub draft_id: String,
    pub workflow: Workflow,
    pub origin: DraftOrigin,
    /// 提取器的说明（为什么这么拆图）。
    pub notes: Vec<String>,
    /// 需要用户确认的假设（缺省值、绑定、风格强度之类）。
    pub assumptions: Vec<String>,
    /// 试运行用的输入样例。
    pub preview_inputs: Vec<(String, JsonValue)>,
    /// 最近一次校验结果。
    pub validation: ValidationReport,
    /// 是否至少校验过一次。未校验的草稿不允许 accept。
    pub validated: bool,
}

impl WorkflowDraft {
    pub fn new(draft_id: impl Into<String>, workflow: Workflow, origin: DraftOrigin) -> Self {
        WorkflowDraft {
            draft_id: draft_id.into(),
            workflow,
            origin,
            notes: Vec::new(),
            assumptions: Vec::new(),
            preview_inputs: Vec::new(),
            validation: ValidationReport::new(),
            validated: false,
        }
    }

    pub fn from_trace(
        trace_id: impl Into<String>,
        run_id: impl Into<String>,
        workflow: Workflow,
    ) -> Self {
        let trace_text = trace_id.into();
        let run_text = run_id.into();
        WorkflowDraft::new(
            format!("draft-{}-{}", run_text, trace_text),
            workflow,
            DraftOrigin::from_trace(trace_text, run_text),
        )
    }

    /// 用一次运行的结果做来源（Trace 与 runId 直接沿用）。
    pub fn from_run(run: &RunResult, workflow: Workflow) -> Self {
        let mut draft = WorkflowDraft::from_trace(
            run.record.trace_id.clone(),
            run.record.run_id.clone(),
            workflow,
        );
        draft.notes.push(format!(
            "来源运行状态：{}，节点 {} 个",
            run.status.as_str(),
            run.record.nodes.len()
        ));
        draft
    }

    pub fn with_note(mut self, note: impl Into<String>) -> Self {
        self.notes.push(note.into());
        self
    }

    pub fn with_assumption(mut self, assumption: impl Into<String>) -> Self {
        self.assumptions.push(assumption.into());
        self
    }

    pub fn with_preview_input(mut self, name: impl Into<String>, value: JsonValue) -> Self {
        self.preview_inputs.push((name.into(), value));
        self
    }

    /// 校验草稿，返回并可取用结果。
    ///
    /// 顺序与 `Engine::run` 一致：**先校验原始图**（否则 `normalize` 会把重复数据边
    /// 静默去重，`edge.duplicate_input` 在草稿主路径上永远看不到），通过后再规范化。
    /// 校验失败也仍然规范化一次，保证 `accept()` 拒绝时草稿形状与后续一致。
    pub fn validate(&mut self, catalog: &dyn CapabilityCatalog) -> ValidationReport {
        let report = validate(&self.workflow, catalog);
        self.workflow.normalize();
        self.validation = report.clone();
        self.validated = true;
        report
    }

    pub fn is_acceptable(&self) -> bool {
        self.validated && self.validation.is_valid()
    }

    /// 用户确认后转成正式 Workflow：冻结 pinned 绑定、写入 provenance。
    ///
    /// 这里**不做任何自动授权**：绑定冻结只是记录用户已经确认过的选择。
    pub fn accept(mut self) -> Result<Workflow, IrError> {
        if !self.validated {
            return Err(IrError::new(
                "draft.not_validated",
                "草稿还没有校验，不能直接保存为 Workflow",
            ));
        }
        if !self.validation.is_valid() {
            return Err(IrError::new(
                "draft.not_valid",
                self.validation
                    .first_error()
                    .unwrap_or_else(|| "草稿未通过校验".to_string()),
            ));
        }
        self.workflow.normalize();
        self.workflow.provenance = Some(Provenance {
            origin: self.origin.kind.clone(),
            trace_id: self.origin.trace_id.clone(),
            run_id: self.origin.run_id.clone(),
            session_id: self.origin.session_id.clone(),
            created_at: None,
        });
        for binding in self.workflow.bindings.iter_mut() {
            if binding.policy == BindingPolicy::Pinned {
                binding.frozen = true;
            }
        }
        if self.workflow.revision == 0 {
            self.workflow.revision = 1;
        }
        Ok(self.workflow)
    }

    pub fn to_json(&self) -> JsonValue {
        let mut preview = Obj::new();
        for (name, value) in self.preview_inputs.iter() {
            preview = preview.value(name, value.clone());
        }
        Obj::new()
            .str("draftId", self.draft_id.clone())
            .value("origin", self.origin.to_json())
            .value("workflow", self.workflow.to_json())
            .value("notes", string_array(&self.notes))
            .value("assumptions", string_array(&self.assumptions))
            .value("previewInputs", preview.build())
            .bool("validated", self.validated)
            .value("validation", self.validation.to_json())
            .build()
    }

    /// 反序列化后 validated 恒为 false：草稿必须重新校验（缺省不能信任持久化的校验结果）。
    pub fn from_json(value: &JsonValue) -> Result<Self, IrError> {
        let workflow = match value.lookup("workflow") {
            Some(inner) => Workflow::from_json(inner)?,
            None => {
                return Err(IrError::new(
                    "ir.missing",
                    "draft requires a workflow field",
                ))
            }
        };
        let origin = match value.lookup("origin") {
            Some(inner) => DraftOrigin::from_json(inner)?,
            None => DraftOrigin::manual(),
        };
        let mut preview_inputs: Vec<(String, JsonValue)> = Vec::new();
        if let Some(pairs) = value
            .lookup("previewInputs")
            .and_then(|inner| inner.as_object())
        {
            for (name, inner) in pairs.iter() {
                preview_inputs.push((name.clone(), inner.clone()));
            }
        }
        let mut notes: Vec<String> = Vec::new();
        if let Some(items) = value.lookup("notes").and_then(|inner| inner.as_array()) {
            for item in items.iter() {
                if let Some(text) = item.as_str() {
                    notes.push(text.to_string());
                }
            }
        }
        let mut assumptions: Vec<String> = Vec::new();
        if let Some(items) = value
            .lookup("assumptions")
            .and_then(|inner| inner.as_array())
        {
            for item in items.iter() {
                if let Some(text) = item.as_str() {
                    assumptions.push(text.to_string());
                }
            }
        }
        let draft_id =
            get_str(value, "draftId").unwrap_or_else(|| format!("draft-{}", workflow.id));
        Ok(WorkflowDraft {
            draft_id,
            workflow,
            origin,
            notes,
            assumptions,
            preview_inputs,
            validation: ValidationReport::new(),
            validated: false,
        })
    }

    /// 草稿的紧凑 JSON 文本。
    pub fn to_json_text(&self) -> String {
        crate::json_util::to_text(&self.to_json())
    }

    pub fn from_json_text(text: &str) -> Result<Self, IrError> {
        let value = kitx_standard::json::parse_json(text)
            .map_err(|e| IrError::new("ir.parse", e.to_string()))?;
        WorkflowDraft::from_json(&value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{CapabilityRef, Node, OutputDecl, Source};
    use crate::ports::{CapabilitySignature, StaticCatalog};
    use crate::types::{PortType, RecordField};

    fn catalog() -> StaticCatalog {
        StaticCatalog::new().with(
            CapabilitySignature::new(
                "kitx.example.greet",
                1,
                PortType::record(vec![RecordField::new("name", PortType::string())]).unwrap(),
                PortType::record(vec![RecordField::new("message", PortType::string())]).unwrap(),
            )
            // fail-closed：契约没声明 effects 就会被要求审批，这里显式声明纯函数。
            .with_effects(&["pure"]),
        )
    }

    fn draft() -> WorkflowDraft {
        let workflow = Workflow::new("wf", "greet")
            .with_node(
                Node::capability("n1", CapabilityRef::new("kitx.example.greet", 1))
                    .with_binding("name", Source::input("name")),
            )
            .with_input(crate::ir::InputDecl::new("name", PortType::string()))
            .with_output(OutputDecl::new(
                "message",
                PortType::string(),
                "n1",
                "message",
            ));
        WorkflowDraft::new("draft-1", workflow, DraftOrigin::manual())
    }

    #[test]
    fn unvalidated_draft_cannot_be_accepted() {
        let result = draft().accept();
        assert_eq!(result.unwrap_err().code, "draft.not_validated");
    }

    #[test]
    fn validated_draft_becomes_workflow_with_provenance() {
        let mut draft = draft();
        let report = draft.validate(&catalog());
        assert!(report.is_valid(), "issues: {:?}", report.issues);
        assert!(draft.is_acceptable());
        let workflow = draft.accept().expect("accepted");
        assert!(workflow.provenance.is_some());
        let provenance = workflow.provenance.unwrap();
        assert_eq!(provenance.origin, "manual");
    }

    #[test]
    fn invalid_draft_is_rejected_after_validation() {
        let mut draft = draft();
        draft.workflow.nodes[0] =
            Node::capability("n1", CapabilityRef::new("kitx.missing.capability", 1));
        draft.validate(&catalog());
        assert!(!draft.is_acceptable());
        assert_eq!(draft.accept().unwrap_err().code, "draft.not_valid");
    }

    #[test]
    fn draft_round_trips_and_requires_revalidation() {
        let mut draft = draft();
        draft.validate(&catalog());
        draft = draft
            .with_note("从 run-1 提取")
            .with_assumption("风格强度取 0.6");
        let text = draft.to_json_text();
        let parsed = WorkflowDraft::from_json_text(&text).expect("parses");
        assert_eq!(parsed.draft_id, draft.draft_id);
        assert_eq!(parsed.notes, draft.notes);
        assert_eq!(parsed.assumptions, draft.assumptions);
        assert!(!parsed.validated);
        assert!(!parsed.is_acceptable());
    }
}
