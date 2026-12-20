//! P1 round38：真正 build_assembled 的 Console approval → Kernel tool success e2e。
//!
//! 这里不绕过 assembly：build_assembled 同一条 wiring 会创建真实的
//! RecorderRegistry + RecorderGovernanceApproval（dispatcher）+ AgentRunHost + ApprovalRegistry。
//! 测试从 Node 的 approvals.list/resolve/run.status 驱动；审批通过后，per-run RuntimeApprovalRecorder
//! 必须让 governance 的 ApprovalRequired 走 Allowed，Provider 才可能执行、run 才是 exit 0/completed。
//!
//! 说明：Console 没有 grants.create（人工审批并不能凭空签发 Grant）。所以测试在 pending 卡出现后，
//! 为该 run 的 agent_session 主体插入一条窄范围 Grant（等价于宿主已有授权），然后才 approve 工具卡；
//! 这正验证「authorize 需要逐次人工 approval → per-run recorder ↗ dispatcher」而不是跳过 governance。

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use kitx_cli::assembly::{build_assembled, HeadlessOptions};
use kitx_governance::{
    AuditDecision, Authorizer, Constraints, Grant, GrantStore, IsolatedIdentity,
    Principal as GovernancePrincipal,
};
use kitx_node::protocol::{ApprovalsListWire, ApprovalsResolveWire, RunStartWire};
use kitx_node::Node;
use kitx_standard::json::{parse_json, JsonValue};

const SYSTEM_INFO: &str = "kitx.system.info";
const SYSTEM_INFO_PATTERN: &str = "kitx.system.info@1";
const INPUT_SENTINEL: &str = "CONSOLE-APPROVAL-E2E-INPUT-SENTINEL-7c91";

const ONE_CALL_SCRIPT: &str = r#"[
  {"kind":"search_capabilities","query":"system info 系统信息","reason":"find system info"},
  {"kind":"call_tool","capability":"kitx.system.info","major":1,
   "input":{"includeProcess":true},
   "reason":"console approval e2e"},
  {"kind":"finish","summary":"approval e2e done","result":{"ok":true}}
]"#;

// deny/cancel 后第二次同一 action 会被拒绝记忆阻断 → blocked_by_policy（不依赖它必须这样，只用于收尾）。
const CALL_TWICE_SCRIPT: &str = r#"[
  {"kind":"search_capabilities","query":"system info 系统信息","reason":"find system info"},
  {"kind":"call_tool","capability":"kitx.system.info","major":1,
   "input":{"includeProcess":true,"token":"CONSOLE-APPROVAL-E2E-INPUT-SENTINEL-7c91"},
   "reason":"console approval e2e first attempt"},
  {"kind":"call_tool","capability":"kitx.system.info","major":1,
   "input":{"includeProcess":true,"token":"CONSOLE-APPROVAL-E2E-INPUT-SENTINEL-7c91"},
   "reason":"console approval e2e second attempt (remembered denial)"},
  {"kind":"finish","summary":"should not execute","result":{"ok":false}}
]"#;

struct Harness {
    node: Node,
    governance: Arc<Authorizer>,
    store: Arc<GrantStore>,
    identity: GovernancePrincipal,
    state_dir: PathBuf,
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = self.node.shutdown(Duration::from_millis(500));
        let _ = fs::remove_dir_all(&self.state_dir);
    }
}

fn harness(label: &str) -> Harness {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let state_dir = std::env::temp_dir().join(format!(
        "kitx-cli-console-approval-e2e-{}-{label}-{stamp}",
        std::process::id()
    ));
    fs::create_dir_all(&state_dir).expect("create isolated state dir");

    let mut options = HeadlessOptions::default();
    options.identity = Some(label.to_string());
    // 不给默认 identity wildcard Grant：这个 run 的唯一 Grant 是 pending 后测试按 run 主体插入的窄 grant。
    options.grant_patterns = vec!["none".to_string()];
    options.state_dir = Some(state_dir.clone());

    let assembled = build_assembled(&options).expect("build_assembled (real Console wiring)");
    let governance = Arc::clone(&assembled.governance);
    let store = Arc::clone(governance.store());
    let identity = IsolatedIdentity::new(label).principal().clone();
    let node = assembled.node;
    node.start().expect("start assembled node");
    Harness {
        node,
        governance,
        store,
        identity,
        state_dir,
    }
}

fn script(source: &str) -> JsonValue {
    parse_json(source).expect("script is valid JSON array")
}

fn run_start(node: &Node, trace_id: &str, source: &str) -> String {
    let started = node
        .run_start(&RunStartWire {
            kind: "agent".to_string(),
            goal: Some("console approval e2e".to_string()),
            goal_id: None,
            trace_id: Some(trace_id.to_string()),
            script: Some(script(source)),
        })
        .expect("run.start should accept the script");
    assert_eq!(
        started.lookup("status").and_then(JsonValue::as_str),
        Some("running")
    );
    started
        .lookup("runId")
        .and_then(JsonValue::as_str)
        .expect("run.start runId")
        .to_string()
}

fn pending_query(run_id: &str) -> ApprovalsListWire {
    ApprovalsListWire {
        limit: 50,
        offset: 0,
        status: None,
        include_resolved: false,
        run_id: Some(run_id.to_string()),
        source: None,
    }
}

fn wait_for_pending(node: &Node, run_id: &str) -> JsonValue {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let page = node
            .approvals_list(&pending_query(run_id))
            .expect("approvals.list while waiting for pending");
        if let Some(card) = page
            .lookup("approvals")
            .and_then(JsonValue::as_array)
            .and_then(|items| items.first())
            .cloned()
        {
            return card;
        }
        if let Ok(status) = node.run_status(run_id) {
            let state = status
                .lookup("status")
                .and_then(JsonValue::as_str)
                .unwrap_or("unknown");
            if state != "running" {
                panic!("run {run_id} ended as {state} before any pending approval: {status:?}");
            }
        }
        if Instant::now() >= deadline {
            panic!("timeout waiting for pending approval of {run_id}: {page:?}");
        }
        sleep(Duration::from_millis(20));
    }
}

fn wait_for_run_terminal(node: &Node, run_id: &str) -> JsonValue {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let status = node.run_status(run_id).expect("run.status");
        let state = status
            .lookup("status")
            .and_then(JsonValue::as_str)
            .unwrap_or("unknown");
        let exit_code = status.lookup("exitCode").and_then(JsonValue::as_integer);
        if state != "running" || exit_code.is_some() {
            return status;
        }
        if Instant::now() >= deadline {
            panic!("timeout waiting for run {run_id} terminal: {status:?}");
        }
        sleep(Duration::from_millis(20));
    }
}

fn all_approvals_for_run(node: &Node, run_id: &str) -> Vec<JsonValue> {
    let page = node
        .approvals_list(&ApprovalsListWire {
            limit: 200,
            offset: 0,
            status: Some("all".to_string()),
            include_resolved: false,
            run_id: Some(run_id.to_string()),
            source: None,
        })
        .expect("approvals.list status=all");
    page.lookup("approvals")
        .and_then(JsonValue::as_array)
        .cloned()
        .unwrap_or_default()
}

fn find_approval<'a>(items: &'a [JsonValue], approval_id: &str) -> &'a JsonValue {
    items
        .iter()
        .find(|item| item.lookup("approvalId").and_then(JsonValue::as_str) == Some(approval_id))
        .expect("approvalId in approvals.list")
}

fn audit_records_for_system_info(governance: &Authorizer) -> Vec<kitx_governance::AuditRecord> {
    governance
        .audit_records()
        .into_iter()
        .filter(|record| record.capability.as_str() == SYSTEM_INFO)
        .collect()
}

fn insert_narrow_agent_grant(harness: &Harness, run_id: &str) -> String {
    // 与 AgentRunHost worker 里的 principal 完全一致：agent_session(runId).with_on_behalf_of(default)。
    let subject = GovernancePrincipal::agent_session(run_id.to_string())
        .with_on_behalf_of(harness.identity.clone());
    let grant_id = format!("grant-console-approval-e2e-{run_id}");
    let now_ms = kitx_node::ulid::now_unix_ms() as i64;
    let grant = Grant::new(
        grant_id.clone(),
        harness.identity.clone(),
        subject,
        vec![SYSTEM_INFO_PATTERN.to_string()],
        Vec::new(),
    )
    .with_constraints(Constraints {
        expires_at: Some(now_ms + 120_000),
        // 关键：让 governance 也返回 ApprovalRequired，从而真正走到 RecorderGovernanceApproval
        // 按 runId/traceId 查 per-run RuntimeApprovalRecorder 的 dispatcher 路径。
        require_approval: true,
        ..Default::default()
    });
    harness
        .store
        .insert(grant)
        .expect("insert per-run narrow agent grant");
    grant_id
}

#[test]
fn console_agent_run_approval_through_real_assembly_executes_tool_success() {
    let h = harness("approval-success");
    let run_id = run_start(&h.node, "trace-console-approval-success", ONE_CALL_SCRIPT);
    let card = wait_for_pending(&h.node, &run_id);

    let approval_id = card
        .lookup("approvalId")
        .and_then(JsonValue::as_str)
        .expect("approvalId")
        .to_string();
    assert!(approval_id.starts_with("apr-"), "approvalId: {approval_id}");
    assert_eq!(
        card.lookup("requestId").and_then(JsonValue::as_str),
        Some(approval_id.as_str())
    );
    assert_eq!(
        card.lookup("runId").and_then(JsonValue::as_str),
        Some(run_id.as_str())
    );
    assert_eq!(
        card.lookup("status").and_then(JsonValue::as_str),
        Some("pending")
    );
    let digest = card
        .lookup("cardDigest")
        .and_then(JsonValue::as_str)
        .expect("cardDigest")
        .to_string();
    assert!(digest.starts_with("sha256:"), "cardDigest: {digest}");
    // 卡面只允许摘要：原始 ActionRequest.input（sentinel）绝不在 wire 上。
    assert!(card.lookup("input").is_none());
    assert!(card
        .lookup("action")
        .and_then(|action| action.lookup("input"))
        .is_none());

    // 同 assembly 的 governance 使用同一 GrantStore；该 run 的 agent_session 主体在此获得窄授权。
    let grant_id = insert_narrow_agent_grant(&h, &run_id);
    let resolved = h
        .node
        .approvals_resolve(&ApprovalsResolveWire {
            approval_id: approval_id.clone(),
            decision: "approve".to_string(),
            reason: Some("round38 approval success e2e".to_string()),
            expected_card_digest: Some(digest.clone()),
        })
        .expect("approvals.resolve approve");
    assert_eq!(
        resolved.lookup("status").and_then(JsonValue::as_str),
        Some("approved")
    );
    assert_eq!(
        resolved.lookup("decision").and_then(JsonValue::as_str),
        Some("approve")
    );
    assert_eq!(
        resolved.lookup("scope").and_then(JsonValue::as_str),
        Some("once")
    );
    assert_eq!(
        resolved.lookup("resolvedBy").and_then(JsonValue::as_str),
        Some("local-stdio")
    );
    assert_eq!(
        resolved
            .lookup("alreadyResolved")
            .and_then(JsonValue::as_bool),
        Some(false)
    );

    let terminal = wait_for_run_terminal(&h.node, &run_id);
    assert_eq!(
        terminal.lookup("status").and_then(JsonValue::as_str),
        Some("completed"),
        "run.status after approved tool: {terminal:?}"
    );
    assert_eq!(
        terminal.lookup("exitCode").and_then(JsonValue::as_integer),
        Some(0),
        "exit 0 means no completedWithFailures; run.status: {terminal:?}"
    );
    assert_eq!(terminal.lookup("error"), Some(&JsonValue::Null));
    assert_eq!(
        terminal
            .lookup("pendingApprovals")
            .and_then(JsonValue::as_integer),
        Some(0)
    );
    assert_eq!(
        terminal
            .lookup("cancelRequested")
            .and_then(JsonValue::as_bool),
        Some(false)
    );

    // 真正经过 governance 的 allow：grantId 指向 this-run 的窄 Grant（不是 NoopRecorderRoute 的 exit2）。
    let audits = audit_records_for_system_info(&h.governance);
    let allowed: Vec<&kitx_governance::AuditRecord> = audits
        .iter()
        .filter(|record| record.decision == AuditDecision::Allow)
        .collect();
    assert_eq!(allowed.len(), 1, "audit records: {audits:?}");
    assert_eq!(allowed[0].grant_id.as_deref(), Some(grant_id.as_str()));
    let usage = h.store.usage(&grant_id).expect("grant usage after success");
    assert!(
        usage.calls_used >= 1,
        "governance must consume the grant: {usage:?}"
    );

    // 审批终态/审计：status approved、scope once、resolvedBy local-stdio，digest 不变，无 input 原文。
    let all = all_approvals_for_run(&h.node, &run_id);
    assert_eq!(all.len(), 1);
    let view = find_approval(&all, &approval_id);
    assert_eq!(
        view.lookup("status").and_then(JsonValue::as_str),
        Some("approved")
    );
    assert_eq!(
        view.lookup("cardDigest").and_then(JsonValue::as_str),
        Some(digest.as_str())
    );
    let resolution = view.lookup("resolution").expect("resolution view");
    assert_eq!(
        resolution.lookup("resolvedBy").and_then(JsonValue::as_str),
        Some("local-stdio")
    );
    assert_eq!(
        resolution.lookup("decision").and_then(JsonValue::as_str),
        Some("approve")
    );
    assert_eq!(
        resolution.lookup("scope").and_then(JsonValue::as_str),
        Some("once")
    );
    assert!(
        !format!("{view:?}").contains(INPUT_SENTINEL),
        "resolved approval view must not contain input sentinel"
    );
    assert_eq!(
        h.node
            .approvals_list(&pending_query(&run_id))
            .expect("pending list after success")
            .lookup("total")
            .and_then(JsonValue::as_integer),
        Some(0)
    );
}

#[test]
fn console_agent_run_denied_approval_does_not_execute_tool() {
    let h = harness("approval-deny");
    let run_id = run_start(&h.node, "trace-console-approval-deny", CALL_TWICE_SCRIPT);
    let card = wait_for_pending(&h.node, &run_id);
    let approval_id = card
        .lookup("approvalId")
        .and_then(JsonValue::as_str)
        .expect("approvalId")
        .to_string();
    let digest = card
        .lookup("cardDigest")
        .and_then(JsonValue::as_str)
        .expect("cardDigest")
        .to_string();
    // 这张卡来自含 sentinel 的非法 input；卡面仍只能有摘要，不能出现 input 原文。
    assert!(card.lookup("input").is_none());
    assert!(
        !format!("{card:?}").contains(INPUT_SENTINEL),
        "approval card debug must not contain input sentinel"
    );

    let resolved = h
        .node
        .approvals_resolve(&ApprovalsResolveWire {
            approval_id: approval_id.clone(),
            decision: "deny".to_string(),
            reason: Some("round38 deny e2e".to_string()),
            expected_card_digest: Some(digest),
        })
        .expect("approvals.resolve deny");
    assert_eq!(
        resolved.lookup("status").and_then(JsonValue::as_str),
        Some("denied")
    );
    assert_eq!(
        resolved.lookup("decision").and_then(JsonValue::as_str),
        Some("deny")
    );
    assert_eq!(
        resolved.lookup("scope").and_then(JsonValue::as_str),
        Some("once")
    );
    assert_eq!(
        resolved.lookup("resolvedBy").and_then(JsonValue::as_str),
        Some("local-stdio")
    );

    let terminal = wait_for_run_terminal(&h.node, &run_id);
    let state = terminal.lookup("status").and_then(JsonValue::as_str);
    assert!(
        state != Some("completed"),
        "denied run must not complete successfully: {terminal:?}"
    );
    assert_ne!(
        terminal.lookup("exitCode").and_then(JsonValue::as_integer),
        Some(0),
        "denied run must not exit 0: {terminal:?}"
    );

    // 绝没有经过 governance 的 allow；若工具被误执行，无 Grant 时会留下 Deny audit（同样不允许）。
    let audits = audit_records_for_system_info(&h.governance);
    assert!(
        audits
            .iter()
            .all(|record| record.decision != AuditDecision::Allow),
        "denied approval must not authorize the tool: {audits:?}"
    );
    assert!(
        audits.is_empty(),
        "denied before kernel invoke must not produce governance audit: {audits:?}"
    );
    assert!(
        h.store.list().is_empty(),
        "deny path must not issue a Grant"
    );

    let all = all_approvals_for_run(&h.node, &run_id);
    let view = find_approval(&all, &approval_id);
    assert_eq!(
        view.lookup("status").and_then(JsonValue::as_str),
        Some("denied")
    );
    let resolution = view.lookup("resolution").expect("deny resolution");
    assert_eq!(
        resolution.lookup("decision").and_then(JsonValue::as_str),
        Some("deny")
    );
    assert_eq!(
        resolution.lookup("resolvedBy").and_then(JsonValue::as_str),
        Some("local-stdio")
    );
    assert_eq!(
        h.node
            .approvals_list(&pending_query(&run_id))
            .expect("pending list after deny")
            .lookup("total")
            .and_then(JsonValue::as_integer),
        Some(0)
    );
}

#[test]
fn console_agent_run_cancelled_approval_does_not_execute_tool() {
    let h = harness("approval-cancel");
    let run_id = run_start(&h.node, "trace-console-approval-cancel", CALL_TWICE_SCRIPT);
    let card = wait_for_pending(&h.node, &run_id);
    let approval_id = card
        .lookup("approvalId")
        .and_then(JsonValue::as_str)
        .expect("approvalId")
        .to_string();

    let cancelled = h.node.run_cancel(&run_id).expect("run.cancel");
    assert_eq!(
        cancelled
            .lookup("cancelRequested")
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        cancelled
            .lookup("pendingApprovalsCancelled")
            .and_then(JsonValue::as_integer),
        Some(1)
    );

    let terminal = wait_for_run_terminal(&h.node, &run_id);
    let state = terminal.lookup("status").and_then(JsonValue::as_str);
    assert!(
        state != Some("completed"),
        "cancelled approval run must not complete successfully: {terminal:?}"
    );
    assert_ne!(
        terminal.lookup("exitCode").and_then(JsonValue::as_integer),
        Some(0),
        "cancelled approval run must not exit 0: {terminal:?}"
    );

    let audits = audit_records_for_system_info(&h.governance);
    assert!(
        audits
            .iter()
            .all(|record| record.decision != AuditDecision::Allow),
        "cancelled approval must not authorize the tool: {audits:?}"
    );
    assert!(
        audits.is_empty(),
        "cancelled before kernel invoke must not produce governance audit: {audits:?}"
    );
    assert!(
        h.store.list().is_empty(),
        "cancel path must not issue a Grant"
    );

    let all = all_approvals_for_run(&h.node, &run_id);
    let view = find_approval(&all, &approval_id);
    assert_eq!(
        view.lookup("status").and_then(JsonValue::as_str),
        Some("cancelled")
    );
    let resolution = view.lookup("resolution").expect("cancel resolution");
    assert_eq!(
        resolution.lookup("status").and_then(JsonValue::as_str),
        Some("cancelled")
    );
    assert_eq!(
        resolution.lookup("reason").and_then(JsonValue::as_str),
        Some("run_cancelled")
    );
    assert_eq!(
        h.node
            .approvals_list(&pending_query(&run_id))
            .expect("pending list after cancel")
            .lookup("total")
            .and_then(JsonValue::as_integer),
        Some(0)
    );
}
