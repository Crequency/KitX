//! P1 round38：真正 build_assembled 的 Console approval → Kernel tool success e2e。
//!
//! 这里不绕过 assembly：build_assembled 同一条 wiring 会创建真实的
//! RecorderRegistry + RecorderGovernanceApproval（dispatcher）+ AgentRunHost + ApprovalRegistry。
//! 测试从 Node 的 approvals.list/resolve/run.status 驱动；审批通过后，per-run RuntimeApprovalRecorder
//! 必须让 governance 的 ApprovalRequired 走 Allowed，Provider 才可能执行、run 才是 exit 0/completed。
//!
//! 说明：不再 test-only 直接 insert Grant；pending 卡出现后走真实 run.authorize（host 从 pending card
//! + kernel contract 派生 run 绑定一次性窄 Grant），再 approvals.resolve(approve)。这验证
//!「governance 需要逐次人工 approval → per-run recorder ↗ dispatcher」的完整宿主授权链。

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use kitx_cli::assembly::{build_assembled, HeadlessOptions};
use kitx_governance::{
    AuditDecision, Authorizer, GrantStore, IsolatedIdentity, Principal as GovernancePrincipal,
};
use kitx_node::protocol::{
    ApprovalsListWire, ApprovalsResolveWire, InvocationsListWire, RunAuthorizeWire, RunStartWire,
};
use kitx_node::Node;
use kitx_standard::json::{parse_json, to_json_string, JsonValue};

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

const SET_WALLPAPER: &str = "kitx.desktop.set-wallpaper";
const SET_WALLPAPER_PATTERN: &str = "kitx.desktop.set-wallpaper@1";
const SET_WALLPAPER_RESOURCE_SPEC: &str = "media:image/*";

// round23：testOnly scenario provider 的 side_effect_tool + contract permission resource。
// input 为合法 ResourceRef（contract samples 的结构）；simulated provider 只返回 applied=true，不碰真实桌面。
const SET_WALLPAPER_SCRIPT: &str = r#"[{"kind":"search_capabilities","query":"kitx.desktop.set-wallpaper","reason":"find desktop wallpaper capability"},{"kind":"call_tool","capability":"kitx.desktop.set-wallpaper","major":1,"input":{"image":{"owner":{"account":"acct-console-e2e","device":"dev-console-e2e"},"fileId":"6f0c6f8e-2b6e-4b61-9e0a-2f4a4f5c0002","revision":"1","digest":"sha256:17d494241bfc964d5d1961cb16978959475714f53f078dd1c152b78fd2443d8c","size":"49152","mediaType":"image/png","immutable":true,"uploadedAt":"2030-01-01T00:00:05Z","expiresAt":"2030-01-01T00:10:05Z"}},"reason":"console side-effect approval e2e"},{"kind":"finish","summary":"side effect e2e done","result":{"ok":true}}]"#;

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
    harness_with_scenario_providers(label, false)
}

fn scenario_harness(label: &str) -> Harness {
    harness_with_scenario_providers(label, true)
}

fn harness_with_scenario_providers(label: &str, with_scenario_providers: bool) -> Harness {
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
    // 仅本测试显式 opt-in testOnly scenario provider（set-wallpaper 的确定性模拟实现，不改真实桌面）。
    options.with_scenario_providers = with_scenario_providers;
    // 不给默认 identity wildcard Grant：这个 run 的唯一 Grant 是 pending 后由真实 run.authorize 从 card+contract 派生的窄 grant。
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
            workflow: None,
            inputs: None,
            run_id: None,
            deadline_ms: None,
            authorization_plan_digest: None,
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

fn find_grant<'a>(grants_list: &'a JsonValue, grant_id: &str) -> &'a JsonValue {
    grants_list
        .lookup("grants")
        .and_then(JsonValue::as_array)
        .and_then(|grants| {
            grants
                .iter()
                .find(|grant| grant.lookup("grantId").and_then(JsonValue::as_str) == Some(grant_id))
        })
        .expect("grantId in grants.list")
}

fn invocations_for_run(node: &Node, run_id: &str) -> Vec<JsonValue> {
    // round22：用 invocations.list 的 agentRunId filter（AND 其它过滤），不再拿全量后客户端再筛。
    let list = node.invocations_list(&InvocationsListWire {
        limit: 200,
        offset: 0,
        status: None,
        capability: None,
        major: None,
        trace_id: None,
        agent_run_id: Some(run_id.to_string()),
    });
    let invocations = list
        .lookup("invocations")
        .and_then(JsonValue::as_array)
        .expect("invocations array");
    assert_eq!(
        list.lookup("total").and_then(JsonValue::as_integer),
        Some(invocations.len() as i128),
        "agentRunId filter total must equal returned count"
    );
    assert!(
        invocations.iter().all(|entry| {
            entry.lookup("agentRunId").and_then(JsonValue::as_str) == Some(run_id)
        }),
        "agentRunId filter must not return another run or a regular invocation"
    );
    invocations.clone()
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

    // 真实 run.authorize：host 从 pending card + kernel contract 派生一次性窄 Grant。
    assert!(h.store.list().is_empty(), "no Grant before run.authorize");
    let scope = card
        .lookup("authorizationScope")
        .expect("pending eligible tool card has authorizationScope hint");
    assert_eq!(
        scope.lookup("eligible").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        scope
            .lookup("capabilities")
            .and_then(JsonValue::as_array)
            .and_then(|items| items.first())
            .and_then(JsonValue::as_str),
        Some(SYSTEM_INFO_PATTERN)
    );
    assert_eq!(
        scope.lookup("maxCalls").and_then(JsonValue::as_integer),
        Some(1)
    );
    assert_eq!(
        scope
            .lookup("resources")
            .and_then(JsonValue::as_array)
            .map(|items| items.len()),
        Some(0),
        "system.info contract has no resource requirement: empty resources allowed"
    );
    let card_expires = card
        .lookup("expiresAtMs")
        .and_then(JsonValue::as_integer)
        .expect("card expiresAtMs");
    let authorized = h
        .node
        .run_authorize(&RunAuthorizeWire {
            run_id: run_id.clone(),
            approval_id: approval_id.clone(),
            expected_card_digest: digest.clone(),
        })
        .expect("run.authorize");
    assert_eq!(
        authorized.lookup("runId").and_then(JsonValue::as_str),
        Some(run_id.as_str())
    );
    assert_eq!(
        authorized.lookup("approvalId").and_then(JsonValue::as_str),
        Some(approval_id.as_str())
    );
    let grant_id = authorized
        .lookup("grantId")
        .and_then(JsonValue::as_str)
        .expect("run.authorize grantId")
        .to_string();
    assert!(grant_id.starts_with("grant-"), "grantId: {grant_id}");
    assert_eq!(
        authorized.lookup("reused").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        authorized
            .lookup("capabilities")
            .and_then(JsonValue::as_array)
            .and_then(|items| items.first())
            .and_then(JsonValue::as_str),
        Some(SYSTEM_INFO_PATTERN)
    );
    assert_eq!(
        authorized
            .lookup("resources")
            .and_then(JsonValue::as_array)
            .map(|items| items.len()),
        Some(0)
    );
    assert_eq!(
        authorized
            .lookup("constraints")
            .and_then(|constraints| constraints.lookup("maxCalls"))
            .and_then(JsonValue::as_integer),
        Some(1)
    );
    assert_eq!(
        authorized
            .lookup("constraints")
            .and_then(|constraints| constraints.lookup("requireApproval"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        authorized
            .lookup("constraints")
            .and_then(|constraints| constraints.lookup("expiresAtMs"))
            .and_then(JsonValue::as_integer),
        Some(card_expires)
    );
    assert_eq!(
        authorized
            .lookup("issuer")
            .and_then(|issuer| issuer.lookup("id"))
            .and_then(JsonValue::as_str),
        Some(h.identity.id.as_str())
    );
    assert_eq!(
        authorized
            .lookup("subject")
            .and_then(|subject| subject.lookup("kind"))
            .and_then(JsonValue::as_str),
        Some("agent_session")
    );
    assert_eq!(
        authorized
            .lookup("subject")
            .and_then(|subject| subject.lookup("id"))
            .and_then(JsonValue::as_str),
        Some(run_id.as_str())
    );
    assert_eq!(
        authorized
            .lookup("subject")
            .and_then(|subject| subject.lookup("onBehalfOf"))
            .and_then(|parent| parent.lookup("id"))
            .and_then(JsonValue::as_str),
        Some(h.identity.id.as_str())
    );

    // 同 pending card + digest 的重复 run.authorize 幂等：reused=true、同 grantId、不新增 Grant。
    let authorized_again = h
        .node
        .run_authorize(&RunAuthorizeWire {
            run_id: run_id.clone(),
            approval_id: approval_id.clone(),
            expected_card_digest: digest.clone(),
        })
        .expect("run.authorize idempotent retry");
    assert_eq!(
        authorized_again
            .lookup("reused")
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        authorized_again
            .lookup("grantId")
            .and_then(JsonValue::as_str),
        Some(grant_id.as_str())
    );
    assert_eq!(h.store.list().len(), 1, "idempotent authorize: one Grant");

    let grants = h
        .node
        .grants_list()
        .expect("grants.list after run.authorize");
    let grant_view = find_grant(&grants, &grant_id);
    assert_eq!(
        grant_view
            .lookup("constraints")
            .and_then(|constraints| constraints.lookup("maxCalls"))
            .and_then(JsonValue::as_integer),
        Some(1)
    );
    assert_eq!(
        grant_view
            .lookup("constraints")
            .and_then(|constraints| constraints.lookup("requireApproval"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        grant_view
            .lookup("usage")
            .and_then(|usage| usage.lookup("callsUsed"))
            .and_then(JsonValue::as_integer),
        Some(0)
    );
    assert_eq!(grant_view.lookup("revokedAt"), Some(&JsonValue::Null));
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

    // round21：AgentRunHost 的 kernel tool call 摘要写回同一 Node invocations ring。
    let agent_invocations = invocations_for_run(&h.node, &run_id);
    assert_eq!(
        agent_invocations.len(),
        1,
        "expected one agent system.info invocation in invocations.list: {agent_invocations:?}"
    );
    let agent_invocation = &agent_invocations[0];
    assert_eq!(
        agent_invocation
            .lookup("agentRunId")
            .and_then(JsonValue::as_str),
        Some(run_id.as_str())
    );
    assert_eq!(
        agent_invocation
            .lookup("capability")
            .and_then(JsonValue::as_str),
        Some(SYSTEM_INFO)
    );
    assert_eq!(
        agent_invocation
            .lookup("major")
            .and_then(JsonValue::as_integer),
        Some(1)
    );
    assert_eq!(
        agent_invocation
            .lookup("status")
            .and_then(JsonValue::as_str),
        Some("succeeded")
    );
    assert_eq!(
        agent_invocation
            .lookup("traceId")
            .and_then(JsonValue::as_str),
        Some("trace-console-approval-success")
    );
    assert!(
        agent_invocation
            .lookup("startedAtUnixMs")
            .and_then(JsonValue::as_integer)
            .map(|started| started > 0)
            .unwrap_or(false),
        "agent invocation must expose startedAtUnixMs: {agent_invocation:?}"
    );
    assert!(
        agent_invocation
            .lookup("timing")
            .and_then(|timing| timing.lookup("durationMs"))
            .and_then(JsonValue::as_integer)
            .is_some(),
        "agent invocation must expose timing.durationMs: {agent_invocation:?}"
    );
    let invocation_principal = agent_invocation
        .lookup("principal")
        .expect("agent invocation principal");
    assert_eq!(
        invocation_principal
            .lookup("kind")
            .and_then(JsonValue::as_str),
        Some("agent_session")
    );
    assert_eq!(
        invocation_principal
            .lookup("id")
            .and_then(JsonValue::as_str),
        Some(run_id.as_str())
    );
    assert_eq!(
        invocation_principal
            .lookup("onBehalfOf")
            .and_then(|parent| parent.lookup("id"))
            .and_then(JsonValue::as_str),
        Some(h.identity.id.as_str())
    );
    assert!(agent_invocation.lookup("errorCode").is_none());
    assert!(agent_invocation.lookup("input").is_none());
    assert!(agent_invocation.lookup("output").is_none());
    let invocation_text = to_json_string(agent_invocation);
    assert!(
        !invocation_text.contains("includeProcess") && !invocation_text.contains(INPUT_SENTINEL),
        "agent invocation summary must not leak input/output: {invocation_text}"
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
    assert_eq!(
        usage.calls_used, 1,
        "run.authorize grant is maxCalls=1 and governance must consume it exactly once: {usage:?}"
    );
    // run 终态自动 revoke 本 run 的 grant；GrantStore 留 revokedAt 墓碑。
    let grants_after = h.node.grants_list().expect("grants.list after completion");
    let revoked_view = find_grant(&grants_after, &grant_id);
    assert!(
        revoked_view
            .lookup("revokedAt")
            .and_then(JsonValue::as_integer)
            .is_some(),
        "run terminal must revoke its run.authorize grant: {revoked_view:?}"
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
    assert!(
        invocations_for_run(&h.node, &run_id).is_empty(),
        "denied before kernel invoke must not produce an agent invocation summary"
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
    assert!(
        invocations_for_run(&h.node, &run_id).is_empty(),
        "cancelled before kernel invoke must not produce an agent invocation summary"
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

#[test]
fn run_authorize_rejects_stale_digest_and_cross_run_approval() {
    let h = harness("authorize-reject");
    let run_a = run_start(&h.node, "trace-authorize-reject-a", ONE_CALL_SCRIPT);
    let card_a = wait_for_pending(&h.node, &run_a);
    let approval_a = card_a
        .lookup("approvalId")
        .and_then(JsonValue::as_str)
        .expect("approvalId A")
        .to_string();
    let digest_a = card_a
        .lookup("cardDigest")
        .and_then(JsonValue::as_str)
        .expect("cardDigest A")
        .to_string();

    // 1) digest 不匹配 → approval.stale，不签发 Grant。
    let stale = h
        .node
        .run_authorize(&RunAuthorizeWire {
            run_id: run_a.clone(),
            approval_id: approval_a.clone(),
            expected_card_digest:
                "sha256:0000000000000000000000000000000000000000000000000000000000000000"
                    .to_string(),
        })
        .expect_err("stale digest must be rejected");
    assert_eq!(stale.code, "approval.stale");
    assert!(
        h.store.list().is_empty(),
        "stale digest must not insert any Grant"
    );

    let unknown_run = h
        .node
        .run_authorize(&RunAuthorizeWire {
            run_id: "run-does-not-exist".to_string(),
            approval_id: approval_a.clone(),
            expected_card_digest: digest_a.clone(),
        })
        .expect_err("unknown run must be rejected");
    assert_eq!(unknown_run.code, "run.not_found");

    // 2) 跨 run：拿 run A 的 approvalId + digest 去授权 run B → invalid_argument / run_id_mismatch。
    let run_b = run_start(&h.node, "trace-authorize-reject-b", ONE_CALL_SCRIPT);
    let card_b = wait_for_pending(&h.node, &run_b);
    let approval_b = card_b
        .lookup("approvalId")
        .and_then(JsonValue::as_str)
        .expect("approvalId B")
        .to_string();
    let digest_b = card_b
        .lookup("cardDigest")
        .and_then(JsonValue::as_str)
        .expect("cardDigest B")
        .to_string();
    assert_ne!(run_a, run_b);
    assert_ne!(approval_a, approval_b);
    assert_ne!(digest_a, digest_b);
    let cross = h
        .node
        .run_authorize(&RunAuthorizeWire {
            run_id: run_b.clone(),
            approval_id: approval_a.clone(),
            expected_card_digest: digest_a.clone(),
        })
        .expect_err("cross-run approval must be rejected");
    assert_eq!(cross.code, "invalid_argument");
    assert_eq!(
        cross
            .details
            .as_ref()
            .and_then(|details| details.lookup("reason"))
            .and_then(JsonValue::as_str),
        Some("run_id_mismatch")
    );
    assert!(
        h.store.list().is_empty(),
        "cross-run authorize must not insert any Grant"
    );

    // 3) 同一 run 的卡，但拿另一个 pending card 的 digest（capability/card 不匹配）→ stale。
    let wrong_digest = h
        .node
        .run_authorize(&RunAuthorizeWire {
            run_id: run_b.clone(),
            approval_id: approval_b.clone(),
            expected_card_digest: digest_a.clone(),
        })
        .expect_err("wrong card digest must be rejected");
    assert_eq!(wrong_digest.code, "approval.stale");
    assert!(h.store.list().is_empty());

    // 4) 正常 authorize run A 后恰好一条 Grant；不会因为失败尝试多出来。
    let authorized_a = h
        .node
        .run_authorize(&RunAuthorizeWire {
            run_id: run_a.clone(),
            approval_id: approval_a.clone(),
            expected_card_digest: digest_a,
        })
        .expect("valid run A authorize");
    assert_eq!(
        authorized_a.lookup("reused").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(h.store.list().len(), 1);
    let _ = h.node.run_cancel(&run_a);
    let _ = h.node.run_cancel(&run_b);
    let _ = wait_for_run_terminal(&h.node, &run_a);
    let _ = wait_for_run_terminal(&h.node, &run_b);
}

#[test]
fn approval_without_run_authorize_is_denied_by_governance() {
    let h = harness("authorize-missing");
    let run_id = run_start(&h.node, "trace-authorize-missing", ONE_CALL_SCRIPT);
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
    assert!(h.store.list().is_empty());

    // 仅批准、不 run.authorize：Ask 被解除，但治理没有 Grant 必须拒绝（高级入口负例）。
    let resolved = h
        .node
        .approvals_resolve(&ApprovalsResolveWire {
            approval_id: approval_id.clone(),
            decision: "approve".to_string(),
            reason: Some("authorize-missing negative e2e".to_string()),
            expected_card_digest: Some(digest.clone()),
        })
        .expect("approvals.resolve approve without authorize");
    assert_eq!(
        resolved.lookup("status").and_then(JsonValue::as_str),
        Some("approved")
    );

    let terminal = wait_for_run_terminal(&h.node, &run_id);
    assert_ne!(
        terminal.lookup("exitCode").and_then(JsonValue::as_integer),
        Some(0),
        "approval without run.authorize must fail governance (exit8 comparison): {terminal:?}"
    );
    let audits = audit_records_for_system_info(&h.governance);
    assert!(
        !audits.is_empty(),
        "no-grant call must hit governance: {audits:?}"
    );
    assert!(
        audits
            .iter()
            .all(|record| record.decision != AuditDecision::Allow),
        "no Grant means no Allow: {audits:?}"
    );
    assert!(
        audits
            .iter()
            .any(|record| record.decision == AuditDecision::Deny),
        "no Grant should produce governance Deny: {audits:?}"
    );
    assert!(
        h.store.list().is_empty(),
        "approve alone must not issue a Grant"
    );

    // round21：approve-only 的调用确实去了 Kernel（governance Deny），observer 只记失败摘要，绝不伪装成功。
    let denied_invocations = invocations_for_run(&h.node, &run_id);
    assert!(
        !denied_invocations.is_empty(),
        "denied kernel call should be observable in invocations.list: {denied_invocations:?}"
    );
    for invocation in &denied_invocations {
        assert_eq!(
            invocation.lookup("agentRunId").and_then(JsonValue::as_str),
            Some(run_id.as_str())
        );
        assert_eq!(
            invocation.lookup("capability").and_then(JsonValue::as_str),
            Some(SYSTEM_INFO)
        );
        assert_eq!(
            invocation.lookup("status").and_then(JsonValue::as_str),
            Some("failed"),
            "no-Grant invocation must be failed, not succeeded: {invocation:?}"
        );
        assert!(
            invocation
                .lookup("errorCode")
                .and_then(JsonValue::as_str)
                .is_some(),
            "failed agent invocation must expose errorCode: {invocation:?}"
        );
        assert!(invocation.lookup("input").is_none());
        assert!(invocation.lookup("output").is_none());
    }

    let all = all_approvals_for_run(&h.node, &run_id);
    let view = find_approval(&all, &approval_id);
    assert_eq!(
        view.lookup("status").and_then(JsonValue::as_str),
        Some("approved")
    );
}

#[test]
fn run_cancel_after_authorize_revokes_grant_and_never_executes_tool() {
    let h = harness("authorize-cancel");
    let run_id = run_start(&h.node, "trace-authorize-cancel", CALL_TWICE_SCRIPT);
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

    let authorized = h
        .node
        .run_authorize(&RunAuthorizeWire {
            run_id: run_id.clone(),
            approval_id: approval_id.clone(),
            expected_card_digest: digest,
        })
        .expect("run.authorize before cancel");
    let grant_id = authorized
        .lookup("grantId")
        .and_then(JsonValue::as_str)
        .expect("grantId")
        .to_string();
    let before = h.node.grants_list().expect("grants.list before cancel");
    assert_eq!(
        find_grant(&before, &grant_id).lookup("revokedAt"),
        Some(&JsonValue::Null)
    );

    let cancelled = h.node.run_cancel(&run_id).expect("run.cancel");
    assert_eq!(
        cancelled
            .lookup("pendingApprovalsCancelled")
            .and_then(JsonValue::as_integer),
        Some(1)
    );
    let after = h.node.grants_list().expect("grants.list after cancel");
    let revoked = find_grant(&after, &grant_id);
    assert!(
        revoked
            .lookup("revokedAt")
            .and_then(JsonValue::as_integer)
            .is_some(),
        "run.cancel must revoke the run.authorize grant: {revoked:?}"
    );
    let usage = h.store.usage(&grant_id).expect("usage after cancel");
    assert_eq!(usage.calls_used, 0, "cancelled before tool call: no use");

    let terminal = wait_for_run_terminal(&h.node, &run_id);
    assert_ne!(
        terminal.lookup("exitCode").and_then(JsonValue::as_integer),
        Some(0),
        "cancelled run must not exit 0: {terminal:?}"
    );
    let audits = audit_records_for_system_info(&h.governance);
    assert!(
        audits
            .iter()
            .all(|record| record.decision != AuditDecision::Allow),
        "after cancel no governance Allow: {audits:?}"
    );
    assert!(
        invocations_for_run(&h.node, &run_id).is_empty(),
        "cancelled after authorize still never reached kernel: no invocation summary"
    );
    let all = all_approvals_for_run(&h.node, &run_id);
    let view = find_approval(&all, &approval_id);
    assert_eq!(
        view.lookup("status").and_then(JsonValue::as_str),
        Some("cancelled")
    );
}

fn audit_records_for_capability(
    governance: &Authorizer,
    capability: &str,
) -> Vec<kitx_governance::AuditRecord> {
    governance
        .audit_records()
        .into_iter()
        .filter(|record| record.capability.as_str() == capability)
        .collect()
}

/// round23：testOnly scenario provider 的真实 side_effect_tool + 非空 contract resource permission。
/// 证明 run.authorize 从 contract 派生窄 resource Grant，approve 后走真实 governance Allow、usage=1。
#[test]
fn console_agent_run_side_effect_tool_authorization_uses_contract_resource_scope() {
    let h = scenario_harness("authorize-side-effect");
    let trace_id = "trace-authorize-side-effect";
    let run_id = run_start(&h.node, trace_id, SET_WALLPAPER_SCRIPT);
    let card = wait_for_pending(&h.node, &run_id);
    assert_eq!(
        card.lookup("kind").and_then(JsonValue::as_str),
        Some("side_effect_tool"),
        "set-wallpaper (effects=writes) must be classified as side_effect_tool: {card:?}"
    );
    assert_eq!(
        card.lookup("capability").and_then(JsonValue::as_str),
        Some(SET_WALLPAPER_PATTERN)
    );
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
    let card_expires = card
        .lookup("expiresAtMs")
        .and_then(JsonValue::as_integer)
        .expect("card expiresAtMs");
    assert!(h.store.list().is_empty(), "no Grant before run.authorize");

    // authorizationScope 的 capabilities/resources 必须来自 kernel.contract（不是客户端或默认 wildcard）。
    let scope = card
        .lookup("authorizationScope")
        .expect("pending eligible side_effect_tool card has authorizationScope hint");
    assert_eq!(
        scope.lookup("eligible").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        scope
            .lookup("capabilities")
            .and_then(JsonValue::as_array)
            .map(|items| items.len()),
        Some(1)
    );
    assert_eq!(
        scope
            .lookup("capabilities")
            .and_then(JsonValue::as_array)
            .and_then(|items| items.first())
            .and_then(JsonValue::as_str),
        Some(SET_WALLPAPER_PATTERN)
    );
    let hint_resources = scope
        .lookup("resources")
        .and_then(JsonValue::as_array)
        .expect("authorizationScope.resources");
    assert_eq!(hint_resources.len(), 1);
    let hint_resource = &hint_resources[0];
    assert_eq!(
        hint_resource.lookup("kind").and_then(JsonValue::as_str),
        Some("media")
    );
    assert_eq!(
        hint_resource.lookup("pattern").and_then(JsonValue::as_str),
        Some("image/*")
    );
    assert_eq!(
        hint_resource.lookup("spec").and_then(JsonValue::as_str),
        Some(SET_WALLPAPER_RESOURCE_SPEC)
    );
    assert_eq!(
        scope.lookup("maxCalls").and_then(JsonValue::as_integer),
        Some(1)
    );
    assert_eq!(
        scope.lookup("expiresAtMs").and_then(JsonValue::as_integer),
        Some(card_expires)
    );

    // run.authorize：scope 由 host 重新从 card+kernel.contract 派生，resources 精确为 media:image/*。
    let authorized = h
        .node
        .run_authorize(&RunAuthorizeWire {
            run_id: run_id.clone(),
            approval_id: approval_id.clone(),
            expected_card_digest: digest.clone(),
        })
        .expect("run.authorize for set-wallpaper");
    let grant_id = authorized
        .lookup("grantId")
        .and_then(JsonValue::as_str)
        .expect("grantId")
        .to_string();
    assert_eq!(
        authorized.lookup("reused").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        authorized
            .lookup("capabilities")
            .and_then(JsonValue::as_array)
            .and_then(|items| items.first())
            .and_then(JsonValue::as_str),
        Some(SET_WALLPAPER_PATTERN)
    );
    assert_eq!(
        authorized.lookup("resources").and_then(JsonValue::as_array),
        Some(hint_resources),
        "authorize result resources must match the authorizationScope hint derived from contract"
    );
    assert_eq!(
        authorized
            .lookup("constraints")
            .and_then(|constraints| constraints.lookup("maxCalls"))
            .and_then(JsonValue::as_integer),
        Some(1)
    );
    assert_eq!(
        authorized
            .lookup("constraints")
            .and_then(|constraints| constraints.lookup("requireApproval"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        authorized
            .lookup("constraints")
            .and_then(|constraints| constraints.lookup("expiresAtMs"))
            .and_then(JsonValue::as_integer),
        Some(card_expires)
    );

    // 直接看共享 GrantStore 里刚签出的那条：窄资源、单次、仍需本次 Ask approval、不可委派。
    let stored = h.store.list();
    assert_eq!(stored.len(), 1, "run.authorize issues exactly one Grant");
    let grant = &stored[0];
    assert_eq!(grant.grant_id, grant_id);
    assert_eq!(grant.capabilities, vec![SET_WALLPAPER_PATTERN.to_string()]);
    assert_eq!(
        grant.resources.len(),
        1,
        "scope-only grants not invented as resources"
    );
    let grant_resource = &grant.resources[0];
    assert_eq!(grant_resource.kind.as_str(), "media");
    assert_eq!(grant_resource.pattern, "image/*");
    assert_eq!(grant_resource.as_spec(), SET_WALLPAPER_RESOURCE_SPEC);
    let constraints = grant.constraints.as_ref().expect("grant constraints");
    assert_eq!(constraints.max_calls, Some(1));
    assert!(constraints.require_approval);
    assert_eq!(constraints.expires_at.map(i128::from), Some(card_expires));
    assert!(!grant.delegable);
    assert_eq!(grant.issuer.id, h.identity.id);
    assert_eq!(grant.subject.id, run_id);
    assert_eq!(grant.subject.kind.as_str(), "agent_session");

    let resolved = h
        .node
        .approvals_resolve(&ApprovalsResolveWire {
            approval_id: approval_id.clone(),
            decision: "approve".to_string(),
            reason: Some("round23 side-effect resource e2e".to_string()),
            expected_card_digest: Some(digest.clone()),
        })
        .expect("approvals.resolve approve for set-wallpaper");
    assert_eq!(
        resolved.lookup("status").and_then(JsonValue::as_str),
        Some("approved")
    );

    let terminal = wait_for_run_terminal(&h.node, &run_id);
    assert_eq!(
        terminal.lookup("status").and_then(JsonValue::as_str),
        Some("completed"),
        "set-wallpaper run.status: {terminal:?}"
    );
    assert_eq!(
        terminal.lookup("exitCode").and_then(JsonValue::as_integer),
        Some(0),
        "set-wallpaper run.status: {terminal:?}"
    );
    assert_eq!(terminal.lookup("error"), Some(&JsonValue::Null));
    assert_eq!(
        terminal
            .lookup("pendingApprovals")
            .and_then(JsonValue::as_integer),
        Some(0)
    );

    // governance 真实 Allow 恰 1 条，grantId 与资源匹配证据来自此 run.authorize 的窄 grant。
    let audits = audit_records_for_capability(&h.governance, SET_WALLPAPER);
    let allowed: Vec<&kitx_governance::AuditRecord> = audits
        .iter()
        .filter(|record| record.decision == AuditDecision::Allow)
        .collect();
    assert_eq!(allowed.len(), 1, "set-wallpaper audit records: {audits:?}");
    assert_eq!(allowed[0].grant_id.as_deref(), Some(grant_id.as_str()));
    assert_eq!(
        allowed[0].matched_resources,
        vec![SET_WALLPAPER_RESOURCE_SPEC.to_string()]
    );
    assert_eq!(
        allowed[0].requested_resources,
        vec![SET_WALLPAPER_RESOURCE_SPEC.to_string()]
    );
    assert!(
        audits
            .iter()
            .all(|record| record.decision != AuditDecision::Deny),
        "set-wallpaper must not produce a governance Deny: {audits:?}"
    );

    let usage = h
        .store
        .usage(&grant_id)
        .expect("set-wallpaper grant usage after success");
    assert_eq!(
        usage.calls_used, 1,
        "one-call run.authorize grant must be consumed exactly once: {usage:?}"
    );
    let grants_after = h.node.grants_list().expect("grants.list after completion");
    let revoked_view = find_grant(&grants_after, &grant_id);
    assert!(
        revoked_view
            .lookup("revokedAt")
            .and_then(JsonValue::as_integer)
            .is_some(),
        "run terminal must revoke the set-wallpaper run.authorize grant: {revoked_view:?}"
    );

    // observer 的 agent tool invocation 摘要也应看到这次 side-effect 调用（真实执行，无 input）。
    let agent_invocations = invocations_for_run(&h.node, &run_id);
    assert_eq!(
        agent_invocations.len(),
        1,
        "expected one set-wallpaper invocation: {agent_invocations:?}"
    );
    assert_eq!(
        agent_invocations[0]
            .lookup("capability")
            .and_then(JsonValue::as_str),
        Some(SET_WALLPAPER)
    );
    assert_eq!(
        agent_invocations[0]
            .lookup("status")
            .and_then(JsonValue::as_str),
        Some("succeeded")
    );
    assert!(agent_invocations[0].lookup("input").is_none());
    assert!(agent_invocations[0].lookup("output").is_none());
}
