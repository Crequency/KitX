//! Node `run.trace` 对 Agent run 的只读脱敏视图测试：
//! 真实 AgentRunHost 运行 → run.trace 返回脱敏 `kitx.trace/v1` 事件页，
//! 支持 afterSeq/limit 分页，不含 raw 敏感输入，未知 runId 仍 returns run.not_found。

use std::sync::Arc;
use std::time::{Duration, Instant};

use kitx_governance::{GrantStore, Principal as GovernancePrincipal};
use kitx_kernel::{
    CapabilityClaim, Kernel, KernelError, Principal as KernelPrincipal, Provider, ProviderCall,
    ProviderDescriptor,
};
use kitx_model_gateway::observability::REDACTED;
use kitx_node::agent::RunLimits;
use kitx_node::agent_run::{AgentRunHost, AgentRunHostConfig, NoopRecorderRoute};
use kitx_node::approvals::ApprovalRegistry;
use kitx_node::protocol::{ApprovalsListWire, ApprovalsResolveWire, RunStartWire, RunTraceWire};
use kitx_node::{Node, NodeConfig};
use kitx_standard::contract::Standard;
use kitx_standard::json::{parse_json, to_json_string, JsonValue, Number};
use std::path::PathBuf;

fn text(value: &str) -> JsonValue {
    JsonValue::String(value.to_string())
}

fn number(value: u64) -> JsonValue {
    JsonValue::Number(Number::new(value.to_string()))
}

fn object(pairs: Vec<(&str, JsonValue)>) -> JsonValue {
    JsonValue::Object(
        pairs
            .into_iter()
            .map(|(key, value)| (key.to_string(), value))
            .collect(),
    )
}

struct SystemInfoProvider {
    digest: String,
}

impl Provider for SystemInfoProvider {
    fn descriptor(&self) -> ProviderDescriptor {
        ProviderDescriptor::new(
            "kitx.builtin.system",
            "0.1.0-m2",
            vec![CapabilityClaim::new(
                "kitx.system.info",
                1,
                self.digest.clone(),
            )],
        )
    }

    fn invoke(&self, _call: ProviderCall<'_>) -> Result<JsonValue, KernelError> {
        Ok(object(vec![("os", text("test"))]))
    }
}

fn node_with_agent_host() -> Node {
    node_with_agent_host_and(|_| {})
}

fn node_with_agent_host_and(configure: impl FnOnce(&AgentRunHost)) -> Node {
    let standard = Standard::new(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../standard"));
    let kernel = Arc::new(Kernel::new("node-agent-trace-test"));
    kernel
        .load_standard_contracts(&standard)
        .expect("standard contracts");
    let digest = kernel
        .contract("kitx.system.info", 1)
        .expect("system.info contract")
        .digest
        .clone();
    kernel
        .register_provider(Arc::new(SystemInfoProvider { digest }))
        .expect("register provider");
    kernel.allow_all_authorizer();
    let manifest = parse_json(include_str!(
        "../../providers/manifests/kitx.builtin.system.provider.json"
    ))
    .expect("builtin manifest");
    let registry = ApprovalRegistry::new();
    let host = AgentRunHost::new(AgentRunHostConfig {
        kernel: Arc::clone(&kernel),
        provider_manifests: vec![manifest],
        default_principal: KernelPrincipal::local_user("u-test"),
        grant_store: Some(Arc::new(GrantStore::new())),
        grant_issuer: Some(GovernancePrincipal::local_user("u-test")),
        registry: Arc::clone(&registry),
        recorder_route: Arc::new(NoopRecorderRoute),
        limits: RunLimits::default(),
        include_test_only: false,
        approval_ttl_ms: 300_000,
    });
    let host = Arc::new(host);
    configure(host.as_ref());
    let node = Node::new(kernel, NodeConfig::default());
    node.set_agent_run_host(host, registry);
    node
}

fn run_until_finished(node: &Node, run_id: &str) -> JsonValue {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let status = node.run_status(run_id).expect("run.status");
        if status.lookup("status").and_then(JsonValue::as_str) != Some("running") {
            return status;
        }
        assert!(
            Instant::now() < deadline,
            "agent run did not finish: {status:?}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn agent_run_trace_is_redacted_paginated_and_unknown_is_not_found() {
    let node = node_with_agent_host();
    let raw_secret = "raw-api-key-value-should-not-leak";
    let started = node
        .run_start(&RunStartWire {
            kind: "agent".to_string(),
            goal: Some("读取系统信息".to_string()),
            goal_id: None,
            trace_id: Some("tr-agent-node-trace".to_string()),
            script: Some(JsonValue::Array(vec![
                object(vec![
                    ("kind", text("call_tool")),
                    ("capability", text("kitx.system.info")),
                    ("major", number(1)),
                    (
                        "input",
                        object(vec![
                            ("includeProcess", JsonValue::Bool(true)),
                            ("apiKey", text(raw_secret)),
                        ]),
                    ),
                ]),
                object(vec![
                    ("kind", text("finish")),
                    ("summary", text("done")),
                    ("result", JsonValue::Null),
                ]),
            ])),
            workflow: None,
            inputs: None,
            run_id: None,
            deadline_ms: None,
            authorization_plan_digest: None,
        })
        .expect("run.start");
    let run_id = started
        .lookup("runId")
        .and_then(JsonValue::as_str)
        .expect("runId")
        .to_string();

    // 运行中（等待审批）时 trace 视图存在但不可用，返回 run_running，不泄漏任何内容。
    let running_trace = node
        .run_trace(&RunTraceWire {
            run_id: run_id.clone(),
            after_seq: None,
            limit: None,
        })
        .expect("running run.trace");
    assert_eq!(
        running_trace
            .lookup("available")
            .and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        running_trace.lookup("reason").and_then(JsonValue::as_str),
        Some("run_running")
    );

    // 等待 pending approval 并批准，让真实 Agent run 完整结束。
    let deadline = Instant::now() + Duration::from_secs(5);
    let card = loop {
        let page = node
            .approvals_list(&ApprovalsListWire {
                limit: 50,
                offset: 0,
                status: None,
                include_resolved: false,
                run_id: Some(run_id.clone()),
                source: None,
            })
            .expect("approvals.list");
        if let Some(card) = page
            .lookup("approvals")
            .and_then(JsonValue::as_array)
            .and_then(|items| items.first())
            .cloned()
        {
            break card;
        }
        assert!(
            Instant::now() < deadline,
            "agent run did not reach approval"
        );
        std::thread::sleep(Duration::from_millis(10));
    };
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
    node.approvals_resolve(&ApprovalsResolveWire {
        approval_id,
        decision: "approve".to_string(),
        reason: Some("test approve".to_string()),
        expected_card_digest: Some(digest),
    })
    .expect("approvals.resolve");

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let status = node.run_status(&run_id).expect("run.status");
        let value = status.lookup("status").and_then(JsonValue::as_str);
        if value != Some("running") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "agent run did not finish after approval"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    let full = node
        .run_trace(&RunTraceWire {
            run_id: run_id.clone(),
            after_seq: None,
            limit: None,
        })
        .expect("finished run.trace");
    assert_eq!(
        full.lookup("available").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        full.lookup("traceId").and_then(JsonValue::as_str),
        Some("tr-agent-node-trace")
    );
    assert_eq!(
        full.lookup("truncated").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        full.lookup("hasMore").and_then(JsonValue::as_bool),
        Some(false)
    );
    let events = full
        .lookup("events")
        .and_then(JsonValue::as_array)
        .expect("events");
    assert!(
        !events.is_empty(),
        "agent run must retain redacted trace events"
    );
    let total = full
        .lookup("total")
        .and_then(JsonValue::as_integer)
        .expect("total") as usize;
    assert_eq!(total, events.len());
    assert!(full.lookup("redaction").is_some());

    let full_text = to_json_string(&full);
    assert!(
        !full_text.contains(raw_secret),
        "raw sensitive input must never leak into run.trace: {full_text}"
    );
    assert!(full_text.contains(REDACTED), "redaction marker expected");
    assert!(full_text.contains("tool_call_started"));
    assert!(full_text.contains("run_finished"));
    let first = &events[0];
    assert_eq!(
        first.lookup("schema").and_then(JsonValue::as_str),
        Some("kitx.trace/v1")
    );
    assert_eq!(first.lookup("seq").and_then(JsonValue::as_integer), Some(1));
    let tool_started = events
        .iter()
        .find(|event| event.lookup("kind").and_then(JsonValue::as_str) == Some("tool_call_started"))
        .expect("tool_call_started envelope");
    let api_key = tool_started
        .lookup("payload")
        .and_then(|payload| payload.lookup("input"))
        .and_then(|input| input.lookup("apiKey"))
        .and_then(JsonValue::as_str)
        .unwrap_or("");
    assert!(
        api_key.starts_with("[REDACTED"),
        "sensitive input key must be redacted: {api_key}"
    );

    // 分页：limit=1 返回第一页并标 truncated；afterSeq=1 返回下一页。
    let page1 = node
        .run_trace(&RunTraceWire {
            run_id: run_id.clone(),
            after_seq: None,
            limit: Some(1),
        })
        .expect("page1");
    assert_eq!(
        page1.lookup("returned").and_then(JsonValue::as_integer),
        Some(1)
    );
    assert_eq!(
        page1.lookup("truncated").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        page1.lookup("hasMore").and_then(JsonValue::as_bool),
        Some(true)
    );
    let page1_events = page1
        .lookup("events")
        .and_then(JsonValue::as_array)
        .expect("page1 events");
    assert_eq!(page1_events.len(), 1);
    assert_eq!(
        page1_events[0]
            .lookup("seq")
            .and_then(JsonValue::as_integer),
        Some(1)
    );

    let page2 = node
        .run_trace(&RunTraceWire {
            run_id: run_id.clone(),
            after_seq: Some(1),
            limit: Some(1),
        })
        .expect("page2");
    assert_eq!(
        page2.lookup("returned").and_then(JsonValue::as_integer),
        Some(1)
    );
    assert_eq!(
        page2.lookup("afterSeq").and_then(JsonValue::as_integer),
        Some(1)
    );
    let page2_events = page2
        .lookup("events")
        .and_then(JsonValue::as_array)
        .expect("page2 events");
    assert_eq!(
        page2_events[0]
            .lookup("seq")
            .and_then(JsonValue::as_integer),
        Some(2)
    );

    // 未知 runId 仍返回 run.not_found。
    let error = node
        .run_trace(&RunTraceWire {
            run_id: "run-missing".to_string(),
            after_seq: None,
            limit: None,
        })
        .expect_err("unknown runId");
    assert_eq!(error.code, "run.not_found");
}

#[test]
fn agent_run_trace_redacts_free_text_secret_patterns() {
    let node = node_with_agent_host();
    let started = node
        .run_start(&RunStartWire {
            kind: "agent".to_string(),
            goal: Some("读取系统信息 password: hunter2".to_string()),
            goal_id: None,
            trace_id: Some("tr-agent-free-text".to_string()),
            script: Some(JsonValue::Array(vec![
                object(vec![
                    ("kind", text("search_capabilities")),
                    ("query", text("system info")),
                    ("reason", text("Bearer tok_abc")),
                ]),
                object(vec![
                    ("kind", text("finish")),
                    ("summary", text("done api_key: key_987")),
                    ("result", JsonValue::Null),
                ]),
            ])),
            workflow: None,
            inputs: None,
            run_id: None,
            deadline_ms: None,
            authorization_plan_digest: None,
        })
        .expect("run.start");
    let run_id = started
        .lookup("runId")
        .and_then(JsonValue::as_str)
        .expect("runId")
        .to_string();
    run_until_finished(&node, &run_id);

    let trace = node
        .run_trace(&RunTraceWire {
            run_id,
            after_seq: None,
            limit: None,
        })
        .expect("run.trace");
    assert_eq!(
        trace.lookup("available").and_then(JsonValue::as_bool),
        Some(true)
    );
    let rendered = to_json_string(&trace);
    for leaked in ["hunter2", "tok_abc", "key_987"] {
        assert!(
            !rendered.contains(leaked),
            "free-text secret {leaked} leaked into run.trace: {rendered}"
        );
    }
    assert!(
        rendered.contains(REDACTED),
        "free-text redaction marker expected: {rendered}"
    );
}

#[test]
fn agent_run_trace_retention_limits_truncate_and_keep_pagination() {
    // 事件数上限：简单 run 产生 3 个事件，限制 2 后应截断并保留前 2 个。
    let node = node_with_agent_host_and(|host| host.set_trace_retention_limits(2, 1024 * 1024));
    let started = node
        .run_start(&RunStartWire {
            kind: "agent".to_string(),
            goal: Some("读取系统信息".to_string()),
            goal_id: None,
            trace_id: Some("tr-agent-event-cap".to_string()),
            script: Some(JsonValue::Array(vec![object(vec![
                ("kind", text("finish")),
                ("summary", text("done")),
                ("result", JsonValue::Null),
            ])])),
            workflow: None,
            inputs: None,
            run_id: None,
            deadline_ms: None,
            authorization_plan_digest: None,
        })
        .expect("run.start");
    let run_id = started
        .lookup("runId")
        .and_then(JsonValue::as_str)
        .expect("runId")
        .to_string();
    run_until_finished(&node, &run_id);

    let full = node
        .run_trace(&RunTraceWire {
            run_id: run_id.clone(),
            after_seq: None,
            limit: None,
        })
        .expect("truncated run.trace");
    let events = full
        .lookup("events")
        .and_then(JsonValue::as_array)
        .expect("events");
    assert_eq!(events.len(), 2);
    assert_eq!(
        full.lookup("returned").and_then(JsonValue::as_integer),
        Some(2)
    );
    let total = full
        .lookup("total")
        .and_then(JsonValue::as_integer)
        .expect("total") as usize;
    assert!(total > events.len(), "event cap must report original total");
    assert_eq!(
        full.lookup("truncated").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        full.lookup("hasMore").and_then(JsonValue::as_bool),
        Some(false)
    );

    let page1 = node
        .run_trace(&RunTraceWire {
            run_id: run_id.clone(),
            after_seq: None,
            limit: Some(1),
        })
        .expect("page1");
    assert_eq!(
        page1.lookup("returned").and_then(JsonValue::as_integer),
        Some(1)
    );
    assert_eq!(
        page1.lookup("hasMore").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        page1.lookup("truncated").and_then(JsonValue::as_bool),
        Some(true)
    );
    let page2 = node
        .run_trace(&RunTraceWire {
            run_id,
            after_seq: Some(1),
            limit: Some(1),
        })
        .expect("page2");
    assert_eq!(
        page2.lookup("returned").and_then(JsonValue::as_integer),
        Some(1)
    );
    assert_eq!(
        page2.lookup("hasMore").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        page2.lookup("truncated").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        page2
            .lookup("events")
            .and_then(JsonValue::as_array)
            .and_then(|items| items.first())
            .and_then(|event| event.lookup("seq"))
            .and_then(JsonValue::as_integer),
        Some(2)
    );

    // 字节上限：大 output 事件超限被截断，早期小事件保留，truncated 与 hasMore 独立。
    let node = node_with_agent_host_and(|host| host.set_trace_retention_limits(2_000, 1_200));
    let started = node
        .run_start(&RunStartWire {
            kind: "agent".to_string(),
            goal: Some("读取系统信息".to_string()),
            goal_id: None,
            trace_id: Some("tr-agent-byte-cap".to_string()),
            script: Some(JsonValue::Array(vec![object(vec![
                ("kind", text("finish")),
                ("summary", text("done")),
                ("result", object(vec![("blob", text(&"x".repeat(4096)))])),
            ])])),
            workflow: None,
            inputs: None,
            run_id: None,
            deadline_ms: None,
            authorization_plan_digest: None,
        })
        .expect("run.start");
    let run_id = started
        .lookup("runId")
        .and_then(JsonValue::as_str)
        .expect("runId")
        .to_string();
    run_until_finished(&node, &run_id);
    let full = node
        .run_trace(&RunTraceWire {
            run_id: run_id.clone(),
            after_seq: None,
            limit: None,
        })
        .expect("byte-capped run.trace");
    let retained = full
        .lookup("events")
        .and_then(JsonValue::as_array)
        .expect("events")
        .len();
    let total = full
        .lookup("total")
        .and_then(JsonValue::as_integer)
        .expect("total") as usize;
    assert!(retained >= 1, "early small events should be retained");
    assert!(total > retained, "oversized event must be dropped");
    assert_eq!(
        full.lookup("truncated").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        full.lookup("hasMore").and_then(JsonValue::as_bool),
        Some(false)
    );
    let page = node
        .run_trace(&RunTraceWire {
            run_id,
            after_seq: Some(0),
            limit: Some(1),
        })
        .expect("byte-capped page");
    assert_eq!(
        page.lookup("returned").and_then(JsonValue::as_integer),
        Some(1)
    );
    assert_eq!(
        page.lookup("hasMore").and_then(JsonValue::as_bool),
        Some(retained > 1)
    );
    assert_eq!(
        page.lookup("truncated").and_then(JsonValue::as_bool),
        Some(true)
    );
}

#[test]
fn agent_run_trace_redacts_auth_scheme_prefixed_free_text_secrets() {
    let node = node_with_agent_host();
    let started = node
        .run_start(&RunStartWire {
            kind: "agent".to_string(),
            goal: Some("读取系统信息 token=Bearer abc".to_string()),
            goal_id: None,
            trace_id: Some("tr-agent-scheme-redaction".to_string()),
            script: Some(JsonValue::Array(vec![
                object(vec![
                    ("kind", text("search_capabilities")),
                    ("query", text("system info")),
                    ("reason", text("authorization: Bearer xyz123")),
                ]),
                object(vec![
                    ("kind", text("finish")),
                    ("summary", text("done password=Basic dXNlcjpwYXNz")),
                    ("result", JsonValue::Null),
                ]),
            ])),
            workflow: None,
            inputs: None,
            run_id: None,
            deadline_ms: None,
            authorization_plan_digest: None,
        })
        .expect("run.start");
    let run_id = started
        .lookup("runId")
        .and_then(JsonValue::as_str)
        .expect("runId")
        .to_string();
    run_until_finished(&node, &run_id);

    let trace = node
        .run_trace(&RunTraceWire {
            run_id,
            after_seq: None,
            limit: None,
        })
        .expect("run.trace");
    let rendered = to_json_string(&trace);
    for leaked in ["abc", "xyz123", "dXNlcjpwYXNz"] {
        assert!(
            !rendered.contains(leaked),
            "scheme-prefixed secret {leaked} leaked into run.trace: {rendered}"
        );
    }
    assert!(
        rendered.contains(REDACTED),
        "scheme-prefixed redaction marker expected: {rendered}"
    );
    assert!(
        !rendered.contains("Bearer abc")
            && !rendered.contains("Bearer xyz123")
            && !rendered.contains("Basic dXNlcjpwYXNz"),
        "full auth scheme + credential must be redacted: {rendered}"
    );
}

#[test]
fn agent_run_trace_redacts_quoted_credentials_including_unclosed_quotes() {
    let node = node_with_agent_host();
    let started = node
        .run_start(&RunStartWire {
            kind: "agent".to_string(),
            goal: Some(
                "读取系统信息 token=\"Bearer abc\" authorization='Bearer xyz 123' password=\"my secret pass\" token=\"Bearer dangling"
                    .to_string(),
            ),
            goal_id: None,
            trace_id: Some("tr-agent-quoted-redaction".to_string()),
            script: Some(JsonValue::Array(vec![object(vec![
                ("kind", text("finish")),
                ("summary", text("done")),
                ("result", JsonValue::Null),
            ])])),
            workflow: None,
            inputs: None,
            run_id: None,
            deadline_ms: None,
            authorization_plan_digest: None,
        })
        .expect("run.start");
    let run_id = started
        .lookup("runId")
        .and_then(JsonValue::as_str)
        .expect("runId")
        .to_string();
    run_until_finished(&node, &run_id);

    let trace = node
        .run_trace(&RunTraceWire {
            run_id,
            after_seq: None,
            limit: None,
        })
        .expect("run.trace");
    let rendered = to_json_string(&trace);
    for leaked in ["abc", "xyz", "my secret pass", "dangling"] {
        assert!(
            !rendered.contains(leaked),
            "quoted credential fragment {leaked} leaked into run.trace: {rendered}"
        );
    }
    assert!(
        rendered.contains(REDACTED),
        "quoted credential redaction marker expected: {rendered}"
    );
}

#[test]
fn agent_run_trace_byte_budget_drops_event_before_recording_redaction_metadata() {
    let node = node_with_agent_host_and(|host| host.set_trace_retention_limits(2_000, 1_200));
    let started = node
        .run_start(&RunStartWire {
            kind: "agent".to_string(),
            goal: Some("读取系统信息".to_string()),
            goal_id: None,
            trace_id: Some("tr-agent-byte-meta".to_string()),
            script: Some(JsonValue::Array(vec![object(vec![
                ("kind", text("finish")),
                ("summary", text("done")),
                (
                    "result",
                    object(vec![
                        ("token", text("secret-token-value")),
                        ("blob", text(&"x".repeat(4096))),
                    ]),
                ),
            ])])),
            workflow: None,
            inputs: None,
            run_id: None,
            deadline_ms: None,
            authorization_plan_digest: None,
        })
        .expect("run.start");
    let run_id = started
        .lookup("runId")
        .and_then(JsonValue::as_str)
        .expect("runId")
        .to_string();
    run_until_finished(&node, &run_id);
    let full = node
        .run_trace(&RunTraceWire {
            run_id,
            after_seq: None,
            limit: None,
        })
        .expect("byte-capped run.trace");
    let retained = full
        .lookup("events")
        .and_then(JsonValue::as_array)
        .expect("events")
        .len();
    let total = full
        .lookup("total")
        .and_then(JsonValue::as_integer)
        .expect("total") as usize;
    assert!(retained >= 1, "early small events should be retained");
    assert!(total > retained, "oversized event must be dropped");
    assert_eq!(
        full.lookup("truncated").and_then(JsonValue::as_bool),
        Some(true)
    );
    let fields = full
        .lookup("redaction")
        .and_then(|redaction| redaction.lookup("fields"))
        .and_then(JsonValue::as_array)
        .expect("redaction fields");
    for field in fields {
        let text = field.as_str().unwrap_or_default();
        assert!(
            !text.starts_with(&format!("/events/{retained}/")),
            "dropped oversized event must not contribute redaction metadata: {text}"
        );
    }
    assert!(
        fields.is_empty(),
        "oversized event with sensitive field must not push redaction metadata: {fields:?}"
    );
    assert!(!to_json_string(&full).contains("secret-token-value"));
}
