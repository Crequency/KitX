//! Node 接线层测试：approvals.list/resolve + 旧 alias 走真实 ApprovalRegistry/AgentRunHost；
//! 无 run host 时严格 unsupported；不把任何 input 原文放上 wire。

use std::sync::Arc;

use kitx_kernel::{Kernel, Principal as KernelPrincipal};
use kitx_node::agent::RunLimits;
use kitx_node::agent_run::{AgentRunHost, AgentRunHostConfig, NoopRecorderRoute};
use kitx_node::approvals::{ApprovalRegistry, ApprovalView, WaitDecision};
use kitx_node::protocol::{
    ApprovalsListWire, ApprovalsResolveWire, RunStartWire, RunTraceWire, WorkflowValidateWire,
};
use kitx_node::{Node, NodeConfig};
use kitx_standard::json::JsonValue;

fn node_with_registry() -> (Node, Arc<ApprovalRegistry>) {
    let registry = ApprovalRegistry::new();
    let kernel = Arc::new(Kernel::new("node-approvals-wire-test"));
    let host = AgentRunHost::new(AgentRunHostConfig {
        kernel: Arc::clone(&kernel),
        provider_manifests: Vec::new(),
        default_principal: KernelPrincipal::local_user("u-local"),
        grant_store: None,
        grant_issuer: None,
        registry: Arc::clone(&registry),
        recorder_route: Arc::new(NoopRecorderRoute),
        limits: RunLimits::default(),
        include_test_only: false,
        approval_ttl_ms: 300_000,
    });
    let node = Node::new(kernel, NodeConfig::default());
    node.set_agent_run_host(Arc::new(host), Arc::clone(&registry));
    (node, registry)
}

fn pending_query() -> ApprovalsListWire {
    ApprovalsListWire {
        limit: 50,
        offset: 0,
        status: None,
        include_resolved: false,
        run_id: None,
        source: None,
    }
}

#[test]
fn approvals_list_and_resolve_use_registry_with_one_shot_resolution() {
    let (node, registry) = node_with_registry();
    let now = kitx_node::ulid::now_unix_ms();
    let wait = registry
        .register(
            ApprovalView::for_test("apr-wire-1", "run-wire-1", "apr-wire-1", now, now + 300_000),
            now,
        )
        .expect("register test approval");

    let list = node
        .approvals_list(&ApprovalsListWire {
            run_id: Some("run-wire-1".to_string()),
            source: Some("agent".to_string()),
            ..pending_query()
        })
        .expect("approvals.list");
    assert_eq!(
        list.lookup("total").and_then(JsonValue::as_integer),
        Some(1)
    );
    let approvals = list
        .lookup("approvals")
        .and_then(JsonValue::as_array)
        .expect("approvals array");
    let card = &approvals[0];
    assert_eq!(
        card.lookup("approvalId").and_then(JsonValue::as_str),
        Some("apr-wire-1")
    );
    assert_eq!(
        card.lookup("requestId").and_then(JsonValue::as_str),
        Some("apr-wire-1")
    );
    assert_eq!(
        card.lookup("status").and_then(JsonValue::as_str),
        Some("pending")
    );
    assert!(card.lookup("input").is_none());
    assert!(card
        .lookup("action")
        .and_then(|action| action.lookup("input"))
        .is_none());
    let digest = card
        .lookup("cardDigest")
        .and_then(JsonValue::as_str)
        .expect("cardDigest")
        .to_string();

    let resolved = node
        .approvals_resolve(&ApprovalsResolveWire {
            approval_id: "apr-wire-1".to_string(),
            decision: "approve".to_string(),
            reason: Some("test approve".to_string()),
            expected_card_digest: Some(digest.clone()),
        })
        .expect("approvals.resolve");
    assert_eq!(
        resolved.lookup("status").and_then(JsonValue::as_str),
        Some("approved")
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
    assert_eq!(
        wait.try_recv().expect("worker signal"),
        WaitDecision::Approved
    );

    // 同一 decision 的重复 resolve：幂等读回 alreadyResolved=true（registry 语义），不再发信号。
    let again = node
        .approvals_resolve(&ApprovalsResolveWire {
            approval_id: "apr-wire-1".to_string(),
            decision: "approve".to_string(),
            reason: None,
            expected_card_digest: None,
        })
        .expect("duplicate same decision");
    assert_eq!(
        again.lookup("alreadyResolved").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        node.approvals_list(&pending_query())
            .expect("pending after resolve")
            .lookup("total")
            .and_then(JsonValue::as_integer),
        Some(0)
    );
    let all = node
        .approvals_list(&ApprovalsListWire {
            status: Some("all".to_string()),
            ..pending_query()
        })
        .expect("all approvals");
    assert_eq!(all.lookup("total").and_then(JsonValue::as_integer), Some(1));
    assert_eq!(
        all.lookup("approvals")
            .and_then(JsonValue::as_array)
            .and_then(|items| items[0].lookup("status"))
            .and_then(JsonValue::as_str),
        Some("approved")
    );
}

#[test]
fn legacy_resolve_approval_uses_unique_request_id_alias_and_denies_once() {
    let (node, registry) = node_with_registry();
    let now = kitx_node::ulid::now_unix_ms();
    let wait = registry
        .register(
            ApprovalView::for_test(
                "apr-wire-legacy",
                "run-wire-legacy",
                "legacy-request-1",
                now,
                now + 300_000,
            ),
            now,
        )
        .expect("register legacy approval");
    let resolved = node
        .approvals_resolve_legacy("legacy-request-1", false)
        .expect("legacy resolve by requestId alias");
    assert_eq!(
        resolved.lookup("status").and_then(JsonValue::as_str),
        Some("denied")
    );
    assert_eq!(
        resolved.lookup("decision").and_then(JsonValue::as_str),
        Some("deny")
    );
    assert!(matches!(wait.try_recv(), Ok(WaitDecision::Denied { .. })));
}

#[test]
fn without_agent_run_host_approvals_and_runs_are_unsupported() {
    let node = Node::new(
        Arc::new(Kernel::new("node-approvals-wire-unavailable")),
        NodeConfig::default(),
    );
    let error = node
        .approvals_list(&pending_query())
        .expect_err("approvals.list");
    assert_eq!(error.code, "lifecycle.unsupported_operation");
    let error = node
        .approvals_resolve(&ApprovalsResolveWire {
            approval_id: "apr-x".to_string(),
            decision: "approve".to_string(),
            reason: None,
            expected_card_digest: None,
        })
        .expect_err("approvals.resolve");
    assert_eq!(error.code, "lifecycle.unsupported_operation");
    // 未注入 WorkflowRunHost 时 kind=workflow 仍 fail closed：lifecycle.unsupported_operation。
    let error = node
        .run_start(&RunStartWire {
            kind: "workflow".to_string(),
            goal: None,
            goal_id: None,
            trace_id: None,
            script: None,
            workflow: None,
            inputs: None,
            run_id: None,
            deadline_ms: None,
            authorization_plan_digest: None,
        })
        .expect_err("workflow kind without workflow host");
    assert_eq!(error.code, "lifecycle.unsupported_operation");
    let error = node.run_status("run-x").expect_err("run.status");
    assert_eq!(error.code, "lifecycle.unsupported_operation");
    let error = node.run_cancel("run-x").expect_err("run.cancel");
    assert_eq!(error.code, "lifecycle.unsupported_operation");
    let error = node
        .workflow_validate(&WorkflowValidateWire {
            workflow: JsonValue::Object(Vec::new()),
        })
        .expect_err("workflow.validate without workflow host");
    assert_eq!(error.code, "lifecycle.unsupported_operation");
    let error = node
        .run_trace(&RunTraceWire {
            run_id: "run-x".to_string(),
            after_seq: None,
            limit: None,
        })
        .expect_err("run.trace without workflow host");
    assert_eq!(error.code, "lifecycle.unsupported_operation");
}
