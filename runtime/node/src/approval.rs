//! Node workflow 的审批 broker（P1-R4-C）。
//!
//! 默认仍是 kitx_workflow::DenyAllBroker（fail-closed）：不显式 opt-in 时任何 Approval 节点都被拒绝。
//! 本模块只放 CLI 可显式选择的 broker：
//! - NodeAllowlistBroker：只批准列出的 Approval 节点 id（其余拒绝），给自动化测试的显式白名单；
//! - ScriptedApprovalBroker：从 JSON 文档（文件或环境变量）读取每个节点 id 的决定，默认拒绝；
//! - InteractiveApprovalBroker：每个审批节点在 stderr 打印审批卡，读 stdin 一行（y/yes 才批准）。
//!
//! 这些 broker 都不是「全局静默批准」：必须由 CLI 显式给出对应 flag 才会被构造；
//! 审批结论仍由引擎写进 record.trace 的 approval.decided 事件。

use std::collections::BTreeMap;
use std::io::{self, Write};
use std::sync::{Arc, Mutex};

use kitx_standard::json::JsonValue;
use kitx_workflow::{
    ApprovalBroker, ApprovalDecision, ApprovalReport, ApprovalRequest, InvokeContext,
};

/// 只批准明确列出的 Approval 节点；其余（包括未知节点）一律拒绝。
#[derive(Clone, Debug, Default)]
pub struct NodeAllowlistBroker {
    allowed_nodes: Vec<String>,
}

impl NodeAllowlistBroker {
    pub fn new(allowed_nodes: Vec<String>) -> Self {
        Self { allowed_nodes }
    }

    pub fn allowed_nodes(&self) -> &[String] {
        &self.allowed_nodes
    }

    fn is_allowed(&self, node_id: &str) -> bool {
        self.allowed_nodes.iter().any(|allowed| allowed == node_id)
    }
}

impl ApprovalBroker for NodeAllowlistBroker {
    fn decide(&self, request: &ApprovalRequest, _ctx: &InvokeContext<'_>) -> ApprovalDecision {
        if self.is_allowed(&request.node_id) {
            ApprovalDecision::Approved
        } else {
            ApprovalDecision::Denied
        }
    }

    fn report(
        &self,
        request: &ApprovalRequest,
        _ctx: &InvokeContext<'_>,
        decision: ApprovalDecision,
    ) -> ApprovalReport {
        let reason = if self.is_allowed(&request.node_id) {
            format!(
                "explicit CLI allowlist approved node {} (once)",
                request.node_id
            )
        } else {
            format!(
                "explicit CLI allowlist does not include node {}",
                request.node_id
            )
        };
        ApprovalReport::new(decision).with_reason(reason)
    }
}

/// 逐节点读取审批决定的脚本化 broker。
///
/// 文档形状（未知键会被拒绝，避免拼写错误静默变默认）：
///   { "default": "deny", "nodes": { "approve": "approve" } }
/// 决定值兼容 true/false 与 approve/deny 等词；没有列出的节点用 default（缺省 deny）。
#[derive(Clone, Debug, Default)]
pub struct ScriptedApprovalBroker {
    default: bool,
    decisions: BTreeMap<String, bool>,
}

impl ScriptedApprovalBroker {
    pub fn new(default: bool, decisions: BTreeMap<String, bool>) -> Self {
        Self { default, decisions }
    }

    pub fn from_json(document: &JsonValue) -> Result<Self, String> {
        let object = document
            .as_object()
            .ok_or_else(|| "approval script must be a JSON object".to_string())?;
        let mut default = false;
        let mut decisions = BTreeMap::new();
        for (key, value) in object.iter() {
            match key.as_str() {
                "default" => default = parse_decision(value, "default")?,
                "nodes" => {
                    let nodes = value.as_object().ok_or_else(|| {
                        "approval script .nodes must be a JSON object".to_string()
                    })?;
                    for (node_id, decision) in nodes.iter() {
                        let parsed = parse_decision(decision, node_id)?;
                        decisions.insert(node_id.clone(), parsed);
                    }
                }
                other => {
                    return Err(format!(
                        "approval script has unknown key {other:?} (expected 'default' and 'nodes')"
                    ))
                }
            }
        }
        Ok(Self { default, decisions })
    }

    pub fn from_text(text: &str) -> Result<Self, String> {
        let document = kitx_standard::json::parse_json(text)
            .map_err(|error| format!("approval script is not valid JSON: {error}"))?;
        Self::from_json(&document)
    }

    /// 只有显式调用（CLI 的 --approval-env VAR）才会读环境变量；没有隐式 env 自动批准。
    pub fn from_env(variable: &str) -> Result<Self, String> {
        let text = std::env::var(variable)
            .map_err(|_| format!("approval environment variable {variable} is not set"))?;
        if text.trim().is_empty() {
            return Err(format!("approval environment variable {variable} is empty"));
        }
        Self::from_text(&text)
    }

    fn decision_for(&self, node_id: &str) -> bool {
        self.decisions.get(node_id).copied().unwrap_or(self.default)
    }
}

fn parse_decision(value: &JsonValue, context: &str) -> Result<bool, String> {
    if let Some(flag) = value.as_bool() {
        return Ok(flag);
    }
    if let Some(text) = value.as_str() {
        match text.trim().to_ascii_lowercase().as_str() {
            "approve" | "approved" | "allow" | "allowed" | "true" | "yes" => return Ok(true),
            "deny" | "denied" | "reject" | "rejected" | "false" | "no" => return Ok(false),
            _ => {}
        }
    }
    Err(format!(
        "approval script entry {context:?} must be true/false or approve/deny"
    ))
}

impl ApprovalBroker for ScriptedApprovalBroker {
    fn decide(&self, request: &ApprovalRequest, _ctx: &InvokeContext<'_>) -> ApprovalDecision {
        if self.decision_for(&request.node_id) {
            ApprovalDecision::Approved
        } else {
            ApprovalDecision::Denied
        }
    }

    fn report(
        &self,
        request: &ApprovalRequest,
        _ctx: &InvokeContext<'_>,
        decision: ApprovalDecision,
    ) -> ApprovalReport {
        let reason = format!(
            "scripted approval decision for node {}: {}",
            request.node_id,
            if self.decision_for(&request.node_id) {
                "approve"
            } else {
                "deny"
            }
        );
        ApprovalReport::new(decision).with_reason(reason)
    }
}

/// 交互式审批：每个 Approval 节点在 stderr 打印审批卡并读 stdin 一行；只有 y/yes 才批准。
///
/// 只应在用户真的在终端前时使用（CLI --approval-interactive 显式选择）。不可与 --input-file -
/// 同时用（stdin 已被输入 JSON 占用）。EOF / 读取失败 / 其它输入都拒绝。
#[derive(Clone, Copy, Debug, Default)]
pub struct InteractiveApprovalBroker;

impl ApprovalBroker for InteractiveApprovalBroker {
    fn decide(&self, request: &ApprovalRequest, _ctx: &InvokeContext<'_>) -> ApprovalDecision {
        let mut err = io::stderr();
        let _ = writeln!(
            err,
            "[kitx-workflow] approval required: approvalId={} node={} capability={}",
            request.approval_id,
            request.node_id,
            request.capability.as_deref().unwrap_or("-")
        );
        let _ = writeln!(err, "  prompt: {}", request.prompt);
        if !request.gates.is_empty() {
            let _ = writeln!(err, "  gates: {}", request.gates.join(", "));
        }
        if !request.effects.is_empty() {
            let _ = writeln!(err, "  effects: {}", request.effects.join(", "));
        }
        if !request.permissions.is_empty() {
            let _ = writeln!(err, "  permissions: {}", request.permissions.join(", "));
        }
        for input in &request.inputs {
            let digest = input.digest.as_deref().unwrap_or("-");
            let resolved = if input.resolved {
                "resolved"
            } else {
                "unresolved"
            };
            let _ = writeln!(
                err,
                "  input {}.{}: {} ({}) from {} digest={} - {}",
                input.node,
                input.port,
                input.type_name,
                resolved,
                input.source,
                digest,
                input.description
            );
        }
        for resource in &request.resources {
            let _ = writeln!(
                err,
                "  resource {}.{}: fileId={} mediaType={} size={} revision={} digest={}",
                resource.node,
                resource.port,
                resource.file_id.as_deref().unwrap_or("-"),
                resource.media_type.as_deref().unwrap_or("-"),
                resource.size.as_deref().unwrap_or("-"),
                resource.revision.as_deref().unwrap_or("-"),
                resource.digest.as_deref().unwrap_or("-"),
            );
        }
        if let Some(material) = &request.material_digest {
            let _ = writeln!(err, "  materialDigest: {material}");
        }
        let _ = write!(err, "approve? [y/N]: ");
        let _ = err.flush();
        let mut line = String::new();
        match io::stdin().read_line(&mut line) {
            Ok(0) | Err(_) => ApprovalDecision::Denied,
            Ok(_) => {
                let answer = line.trim().to_ascii_lowercase();
                if answer == "y" || answer == "yes" {
                    ApprovalDecision::Approved
                } else {
                    ApprovalDecision::Denied
                }
            }
        }
    }

    fn report(
        &self,
        request: &ApprovalRequest,
        _ctx: &InvokeContext<'_>,
        decision: ApprovalDecision,
    ) -> ApprovalReport {
        ApprovalReport::new(decision).with_reason(format!(
            "interactive stdin prompt for node {}",
            request.node_id
        ))
    }
}

// ---------------------------------------------------------------------------
// R5-A / 第四波：逐卡实际批准 → 治理 challenge 上下文绑定
// ---------------------------------------------------------------------------

/// 一次「broker 真正 Approved」的事实（第四波：带完整审批上下文）。
///
/// 旧 R5-A 只按 capability 查询；第四波在 governance ApprovalChallenge.context 落地后，
/// 这里保存 run/trace/principal/capability/request_id/effects 以便 handler 逐项比对。
/// request_id 是本次被批准门禁节点将要使用的 Kernel request id（workflow: run.gate；
/// agent: agent-<trace>-<seq>），因此批准不会跨节点、跨 run 或跨主体复用。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovedCapability {
    /// 来源审批类型：workflow 的 Approval 节点，或 agent 的逐卡审批。
    pub origin: String,
    /// 来源宿主审批卡的 approval id（workflow approvalId 或 agent apr-NNNN）。
    pub approval_id: String,
    pub run_id: String,
    pub trace_id: String,
    pub principal_kind: String,
    pub principal_id: String,
    /// 能力目标 capability@major。
    pub capability: String,
    pub effects: Vec<String>,
    /// workflow 被这张审批卡门禁的节点 id；agent 直接调用时为 None。
    pub gate_node: Option<String>,
    /// 该批准所预期的一次 Kernel 调用 request id（精确匹配 challenge.context.request_id）。
    pub request_id: String,
}

#[derive(Debug, Default)]
struct RecorderState {
    approved: Vec<ApprovedCapability>,
}

/// 审批上下文视图：由 CLI 的 GovernanceApproval 从 ApprovalChallenge 取出（node 不直接依赖
/// governance crate）。所有字段都来自 governance 挑战上下文，缺一不可。
pub struct ApprovalChallengeView<'a> {
    pub run_id: Option<&'a str>,
    pub trace_id: Option<&'a str>,
    pub principal_kind: &'a str,
    pub principal_id: &'a str,
    pub capability: &'a str,
    pub request_id: Option<&'a str>,
    pub effects: &'a str,
}

/// 本次运行（每次 CLI workflow/agent run 新建一个）的逐卡实际批准记录。
///
/// 只有 RecordingApprovalBroker 的 decide 返回 Approved，或 run_agent 在逐卡审批回调返回
/// ApproveOnce 时才会写。未执行（when=false）/被拒绝/未单独批准的卡不会留下记录。
/// GovernanceApproval handler 用 approve_challenge 做上下文全匹配，绝不按 capability 单独放行。
#[derive(Debug, Default)]
pub struct RuntimeApprovalRecorder {
    state: Mutex<RecorderState>,
}

impl RuntimeApprovalRecorder {
    pub fn new() -> Self {
        Self::default()
    }

    /// 记录一次实际批准；同一完整上下文去重。
    pub fn record_approved(&self, approved: ApprovedCapability) {
        if let Ok(mut state) = self.state.lock() {
            if !state.approved.iter().any(|entry| entry == &approved) {
                state.approved.push(approved);
            }
        }
    }

    /// 治理审批桥的查询：必须同时匹配本次 run/trace/principal/capability/request/effects。
    /// 任一 challenge 上下文字段缺失或错配都返回 false（fail-closed）；锁中毒也 false。
    pub fn approve_challenge(&self, view: &ApprovalChallengeView<'_>) -> bool {
        let (Some(run_id), Some(trace_id), Some(request_id)) =
            (view.run_id, view.trace_id, view.request_id)
        else {
            return false;
        };
        if run_id.is_empty() || trace_id.is_empty() || request_id.is_empty() {
            return false;
        }
        self.state
            .lock()
            .map(|state| {
                state.approved.iter().any(|entry| {
                    entry.run_id == run_id
                        && entry.trace_id == trace_id
                        && entry.principal_kind == view.principal_kind
                        && entry.principal_id == view.principal_id
                        && entry.capability == view.capability
                        && entry.request_id == request_id
                        && entry.effects.iter().any(|effect| effect == view.effects)
                })
            })
            .unwrap_or(false)
    }

    /// 当前记录副本（审计 / 测试）。
    pub fn approved(&self) -> Vec<ApprovedCapability> {
        self.state
            .lock()
            .map(|state| state.approved.clone())
            .unwrap_or_default()
    }

    pub fn is_empty(&self) -> bool {
        self.approved().is_empty()
    }
}

/// 包一层 ApprovalBroker：把真正 Approved 的审批上下文写入 recorder。
///
/// ApprovalRequest.approval_id 已由 workflow 引擎绑定到 runId/nodeId；gates 是被这张卡门禁的
/// 能力节点（用于关联后续 Kernel request_id = run.gate）。没有 gates 或没有 capability 的
/// 通用审批不会写记录（因此不会授权任何治理 challenge，fail-closed）。
pub struct RecordingApprovalBroker {
    inner: Box<dyn ApprovalBroker>,
    recorder: Arc<RuntimeApprovalRecorder>,
}

impl RecordingApprovalBroker {
    pub fn new(inner: Box<dyn ApprovalBroker>, recorder: Arc<RuntimeApprovalRecorder>) -> Self {
        Self { inner, recorder }
    }

    pub fn recorder(&self) -> &Arc<RuntimeApprovalRecorder> {
        &self.recorder
    }
}

impl ApprovalBroker for RecordingApprovalBroker {
    fn decide(&self, request: &ApprovalRequest, ctx: &InvokeContext<'_>) -> ApprovalDecision {
        let decision = self.inner.decide(request, ctx);
        if decision == ApprovalDecision::Approved {
            if let Some(capability) = request.capability.as_deref() {
                for gate in &request.gates {
                    self.recorder.record_approved(ApprovedCapability {
                        origin: "workflow".to_string(),
                        approval_id: request.approval_id.clone(),
                        run_id: ctx.run_id.to_string(),
                        trace_id: ctx.trace_id.to_string(),
                        principal_kind: ctx.actor.kind.clone(),
                        principal_id: ctx.actor.id.clone(),
                        capability: capability.to_string(),
                        effects: request.effects.clone(),
                        gate_node: Some(gate.clone()),
                        request_id: format!("{}.{}", ctx.run_id, gate),
                    });
                }
            }
        }
        decision
    }

    fn report(
        &self,
        request: &ApprovalRequest,
        ctx: &InvokeContext<'_>,
        decision: ApprovalDecision,
    ) -> ApprovalReport {
        self.inner.report(request, ctx, decision)
    }
}

#[cfg(test)]
mod recorder_tests {
    use super::*;
    use kitx_workflow::{ActorRef, ApprovalInputSummary, CancelToken};

    fn sample_context(run_id: &str) -> ApprovalChallengeView<'_> {
        // Build via Box::leak only in tests is unnecessary: we want &'static literals.
        ApprovalChallengeView {
            run_id: Some(run_id),
            trace_id: Some("trace-1"),
            principal_kind: "local_user",
            principal_id: "tester",
            capability: "kitx.desktop.set-wallpaper@1",
            request_id: Some("run-1.wallpaper"),
            effects: "writes",
        }
    }

    #[test]
    fn recorder_requires_full_governance_context() {
        let recorder = RuntimeApprovalRecorder::new();
        assert!(!recorder.approve_challenge(&sample_context("run-1")));
        recorder.record_approved(ApprovedCapability {
            origin: "workflow".to_string(),
            approval_id: "run-1/approve".to_string(),
            run_id: "run-1".to_string(),
            trace_id: "trace-1".to_string(),
            principal_kind: "local_user".to_string(),
            principal_id: "tester".to_string(),
            capability: "kitx.desktop.set-wallpaper@1".to_string(),
            effects: vec!["writes".to_string()],
            gate_node: Some("wallpaper".to_string()),
            request_id: "run-1.wallpaper".to_string(),
        });
        assert!(recorder.approve_challenge(&sample_context("run-1")));
        assert_eq!(recorder.approved().len(), 1);
        assert_eq!(
            recorder.approved()[0].gate_node.as_deref(),
            Some("wallpaper")
        );

        // 任一维度不匹配都不能放行，尤其不能因 capability 相同而放行。
        let wrong_run = ApprovalChallengeView {
            run_id: Some("run-2"),
            ..sample_context("run-1")
        };
        assert!(!recorder.approve_challenge(&wrong_run));
        let wrong_trace = ApprovalChallengeView {
            trace_id: Some("trace-2"),
            ..sample_context("run-1")
        };
        assert!(!recorder.approve_challenge(&wrong_trace));
        let wrong_principal = ApprovalChallengeView {
            principal_id: "other",
            ..sample_context("run-1")
        };
        assert!(!recorder.approve_challenge(&wrong_principal));
        let wrong_capability = ApprovalChallengeView {
            capability: "kitx.gallery.latest-image@1",
            ..sample_context("run-1")
        };
        assert!(!recorder.approve_challenge(&wrong_capability));
        let wrong_request = ApprovalChallengeView {
            request_id: Some("run-1.other"),
            ..sample_context("run-1")
        };
        assert!(!recorder.approve_challenge(&wrong_request));
        let wrong_effect = ApprovalChallengeView {
            effects: "reads",
            ..sample_context("run-1")
        };
        assert!(!recorder.approve_challenge(&wrong_effect));
    }

    #[test]
    fn recording_broker_records_only_approved_gates_with_context() {
        let recorder = Arc::new(RuntimeApprovalRecorder::new());
        let broker = RecordingApprovalBroker::new(
            Box::new(NodeAllowlistBroker::new(vec!["approve".to_string()])),
            Arc::clone(&recorder),
        );
        let actor = ActorRef::local_user("tester");
        let cancel = CancelToken::new();
        let approve_request = ApprovalRequest {
            approval_id: "run-1/approve".to_string(),
            run_id: "run-1".to_string(),
            trace_id: "trace-1".to_string(),
            node_id: "approve".to_string(),
            prompt: "allow".to_string(),
            capability: Some("kitx.desktop.set-wallpaper@1".to_string()),
            effects: vec!["writes".to_string()],
            gates: vec!["wallpaper".to_string()],
            inputs: vec![ApprovalInputSummary::default()],
            ..Default::default()
        };
        let deny_request = ApprovalRequest {
            node_id: "fake".to_string(),
            approval_id: "run-1/fake".to_string(),
            capability: Some("kitx.gallery.latest-image@1".to_string()),
            gates: vec!["gallery".to_string()],
            ..approve_request.clone()
        };
        let context = InvokeContext {
            run_id: "run-1",
            trace_id: "trace-1",
            node_id: "approve",
            actor: &actor,
            cancel: &cancel,
            deadline_ms: None,
            now_ms: 0,
            parent_invocation_id: None,
            idempotency_key: None,
        };
        assert_eq!(
            broker.decide(&approve_request, &context),
            ApprovalDecision::Approved
        );
        assert_eq!(
            broker.decide(&deny_request, &context),
            ApprovalDecision::Denied
        );
        assert_eq!(recorder.approved().len(), 1);
        let approved = &recorder.approved()[0];
        assert_eq!(approved.origin, "workflow");
        assert_eq!(approved.approval_id, "run-1/approve");
        assert_eq!(approved.gate_node.as_deref(), Some("wallpaper"));
        assert_eq!(approved.request_id, "run-1.wallpaper");
        assert_eq!(approved.principal_id, "tester");
        assert!(recorder.approve_challenge(&sample_context("run-1")));
        assert!(!recorder.approve_challenge(&sample_context("run-2")));
    }
}
