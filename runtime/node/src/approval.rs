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
            "[kitx-workflow] approval required: node={} capability={}",
            request.node_id,
            request.capability.as_deref().unwrap_or("-")
        );
        let _ = writeln!(err, "  prompt: {}", request.prompt);
        if !request.effects.is_empty() {
            let _ = writeln!(err, "  effects: {}", request.effects.join(", "));
        }
        if !request.permissions.is_empty() {
            let _ = writeln!(err, "  permissions: {}", request.permissions.join(", "));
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
// R5-A：运行时实际批准驱动（审批桥的唯一 allow-list 来源）
// ---------------------------------------------------------------------------

/// 一次「broker 真正 Approved」的事实：本次运行 + Approval 节点 + 该节点声明的 capability@major。
///
/// node_id / run_id 只用于审计与测试；Governance 的 ApprovalChallenge 目前没有 run/node 字段，
/// 所以治理 handler 只能按 capability@major 匹配（见 m4-node-link.md §10 的剩余）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovedCapability {
    pub run_id: String,
    pub node_id: String,
    pub capability: String,
}

#[derive(Debug, Default)]
struct RecorderState {
    approved: Vec<ApprovedCapability>,
}

/// 本次运行（每次 CLI workflow run 新建一个）的 actual-approval 记录。
///
/// 只有 RecordingApprovalBroker 的 decide 返回 Approved 才会写；未执行（不可达 / when=false）、
/// 被拒绝的 Approval 节点不会留下记录。GovernanceApproval handler 只调 approve_capability(key)；
/// 因此 allow-list 不再来自图里 Approval 节点声明的静态集合，也不能被不可达的假节点扩权。
#[derive(Debug, Default)]
pub struct RuntimeApprovalRecorder {
    state: Mutex<RecorderState>,
}

impl RuntimeApprovalRecorder {
    pub fn new() -> Self {
        Self::default()
    }

    /// 记录一次实际批准；同一 (run, node, capability) 去重。
    pub fn record_approved(&self, run_id: &str, node_id: &str, capability: &str) {
        if let Ok(mut state) = self.state.lock() {
            if state.approved.iter().any(|entry| {
                entry.run_id == run_id && entry.node_id == node_id && entry.capability == capability
            }) {
                return;
            }
            state.approved.push(ApprovedCapability {
                run_id: run_id.to_string(),
                node_id: node_id.to_string(),
                capability: capability.to_string(),
            });
        }
    }

    /// 治理审批桥的查询：该 capability@major 是否来自本次运行 broker 的实际批准。
    /// 锁中毒等异常按 false（fail-closed）。
    pub fn approve_capability(&self, capability_key: &str) -> bool {
        self.state
            .lock()
            .map(|state| {
                state
                    .approved
                    .iter()
                    .any(|entry| entry.capability == capability_key)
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

/// 包一层 ApprovalBroker：把真正 Approved 的 (run, approval node, capability@major) 写入 recorder。
///
/// 仅当内层决定为 Approved 才记录；Denied 不记录。report 原样转发内层的审计信息。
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
                self.recorder
                    .record_approved(ctx.run_id, &request.node_id, capability);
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
    use kitx_workflow::{ActorRef, CancelToken};

    #[test]
    fn recorder_only_exposes_actually_recorded_capabilities() {
        let recorder = RuntimeApprovalRecorder::new();
        assert!(!recorder.approve_capability("kitx.desktop.set-wallpaper@1"));
        recorder.record_approved("run-1", "approve", "kitx.desktop.set-wallpaper@1");
        assert!(recorder.approve_capability("kitx.desktop.set-wallpaper@1"));
        assert!(!recorder.approve_capability("kitx.gallery.latest-image@1"));
        // 去重
        recorder.record_approved("run-1", "approve", "kitx.desktop.set-wallpaper@1");
        assert_eq!(recorder.approved().len(), 1);
        assert_eq!(recorder.approved()[0].node_id, "approve");
    }

    #[test]
    fn recording_broker_records_only_approved_decisions() {
        let recorder = Arc::new(RuntimeApprovalRecorder::new());
        let broker = RecordingApprovalBroker::new(
            Box::new(NodeAllowlistBroker::new(vec!["approve".to_string()])),
            Arc::clone(&recorder),
        );
        let actor = ActorRef::local_user("tester");
        let cancel = CancelToken::new();
        let approve_request = ApprovalRequest {
            run_id: "run-1".to_string(),
            trace_id: "trace-1".to_string(),
            node_id: "approve".to_string(),
            prompt: "allow".to_string(),
            capability: Some("kitx.desktop.set-wallpaper@1".to_string()),
            permissions: Vec::new(),
            effects: Vec::new(),
        };
        let deny_request = ApprovalRequest {
            node_id: "fake".to_string(),
            capability: Some("kitx.gallery.latest-image@1".to_string()),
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
        assert!(recorder.approve_capability("kitx.desktop.set-wallpaper@1"));
        assert!(!recorder.approve_capability("kitx.gallery.latest-image@1"));
        assert_eq!(recorder.approved().len(), 1);
        assert_eq!(recorder.approved()[0].node_id, "approve");
    }
}
