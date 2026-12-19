//! Kernel ↔ Governance 适配器集成测试（需要 feature = "kernel-adapter"）。
//! 覆盖 P1-3/P1-4：租约释放并发槽、bytes/costUnits 进入 Grant 配额、父范围衰减、只读重放。
#![cfg(feature = "kernel-adapter")]

use std::path::PathBuf;
use std::sync::Arc;

use kitx_governance::kernel_adapter::GovernanceAuthorizer;
use kitx_governance::*;
use kitx_kernel::kitx_standard::contract::Standard;
use kitx_kernel::kitx_standard::json::parse_json;
use kitx_kernel::{
    Authorizer as KernelAuthorizer, CallControl, CapabilityClaim, ContractCatalog,
    InvocationRequest, InvocationStatus, JsonValue, Kernel, KernelError, ParentAuthorization,
    Principal as KernelPrincipal, Provider, ProviderCall, ProviderDescriptor,
};

fn contract(capability: &str, major: u32) -> kitx_kernel::ContractEntry {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../standard");
    let mut catalog = ContractCatalog::new();
    catalog
        .load_standard(&Standard::new(root))
        .expect("standard contracts load");
    catalog
        .get(capability, major)
        .expect("contract exists")
        .clone()
}

fn request(capability: &str, input: &str, principal: &str) -> InvocationRequest {
    InvocationRequest::new(
        "r-adapter",
        capability,
        1,
        parse_json(input).expect("synthetic input"),
        KernelPrincipal::local_user(principal),
    )
}

fn limit_name(error: &kitx_kernel::KernelError) -> Option<&str> {
    error
        .details()
        .and_then(|details| details.lookup("limit"))
        .and_then(|limit| limit.lookup("name"))
        .and_then(|name| name.as_str())
}

fn adapter_with(
    grant_id: &str,
    capabilities: Vec<&str>,
    constraints: Constraints,
) -> (Arc<GrantStore>, Arc<Authorizer>, GovernanceAuthorizer) {
    let subject = Principal::local_user("u-alice");
    let store = Arc::new(GrantStore::new());
    let grant = Grant::new(
        grant_id,
        subject.clone(),
        subject.clone(),
        capabilities.into_iter().map(str::to_string).collect(),
        Vec::new(),
    )
    .with_constraints(constraints);
    store.insert(grant).expect("valid grant fixture");
    let inner = Arc::new(Authorizer::new(Arc::clone(&store)));
    let adapter = GovernanceAuthorizer::new(Arc::clone(&inner));
    (store, inner, adapter)
}

#[test]
fn lease_holds_max_concurrency_until_complete() {
    let (_store, _inner, adapter) = adapter_with(
        "grant-adapter-concurrency",
        vec!["kitx.example.greet@1"],
        Constraints {
            max_concurrency: Some(1),
            ..Constraints::default()
        },
    );
    let greet = contract("kitx.example.greet", 1);
    let req = request("kitx.example.greet", r#"{"name":"Alice"}"#, "u-alice");
    let first = adapter
        .authorize(&req, &greet, None, 0, 0)
        .expect("first call allowed and reserves the only concurrency slot");
    let second = adapter
        .authorize(&req, &greet, None, 0, 0)
        .expect_err("maxConcurrency must hold while the lease is outstanding");
    assert_eq!(second.code().as_str(), "permission.denied");
    assert_eq!(second.exit_code(), 8);
    assert_eq!(limit_name(&second), Some("maxConcurrency"));
    adapter.complete(first);
    let third = adapter
        .authorize(&req, &greet, None, 0, 0)
        .expect("complete must release the concurrency slot");
    adapter.complete(third);
}

#[test]
fn adapter_passes_bytes_and_cost_units_to_grant_quotas() {
    let (_store, _inner, adapter) = adapter_with(
        "grant-adapter-quota",
        vec!["kitx.example.greet@1"],
        Constraints {
            max_bytes: Some(50),
            cost_units: 5,
            ..Constraints::default()
        },
    );
    let greet = contract("kitx.example.greet", 1);
    let req = request("kitx.example.greet", r#"{"name":"Alice"}"#, "u-alice");
    let bytes_err = adapter
        .authorize(&req, &greet, None, 60, 0)
        .expect_err("bytes over grant maxBytes must be denied");
    assert_eq!(bytes_err.code().as_str(), "permission.denied");
    assert_eq!(limit_name(&bytes_err), Some("maxBytes"));
    let ok = adapter
        .authorize(&req, &greet, None, 50, 5)
        .expect("exactly within maxBytes and costUnits");
    adapter.complete(ok);
    let cost_err = adapter
        .authorize(&req, &greet, None, 0, 6)
        .expect_err("costUnits over remaining grant quota must be denied");
    assert_eq!(limit_name(&cost_err), Some("costUnits"));
}

#[test]
fn adapter_forwards_parent_scope_and_denies_scope_exceeded() {
    let (_store, _inner, adapter) =
        adapter_with("grant-adapter-parent", vec!["*"], Constraints::default());
    let info = contract("kitx.system.info", 1);
    let greet = contract("kitx.example.greet", 1);
    let parent = ParentAuthorization::new(vec!["kitx.example.greet".to_string()], 1, Vec::new())
        .with_remaining(2, 100, 10);

    let outside = request("kitx.system.info", "{}", "u-alice");
    // 无父范围时 wildcard Grant 允许 system.info。
    let allowed_without_parent = adapter
        .authorize(&outside, &info, None, 0, 0)
        .expect("wildcard grant allows system.info without a parent scope");
    adapter.complete(allowed_without_parent);
    // 同一请求在父范围下被拒：证明 Kernel 的 parent 被转成了 governance ParentScope。
    let denied = adapter
        .authorize(&outside, &info, Some(&parent), 0, 0)
        .expect_err("child capability outside parent scope must be denied");
    assert_eq!(denied.code().as_str(), "permission.scope_exceeded");
    assert_eq!(denied.exit_code(), 8);
    let missing: Vec<String> = denied
        .details()
        .and_then(|details| details.lookup("missing"))
        .and_then(|value| value.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    assert_eq!(missing, vec!["kitx.system.info@1".to_string()]);

    let inside = request("kitx.example.greet", r#"{"name":"Alice"}"#, "u-alice");
    let allowed = adapter
        .authorize(&inside, &greet, Some(&parent), 0, 0)
        .expect("child capability inside parent scope is allowed");
    adapter.complete(allowed);
}

#[test]
fn replay_checks_grant_read_only_and_revocation_blocks_it() {
    let (store, inner, adapter) = adapter_with(
        "grant-adapter-replay",
        vec!["kitx.example.greet@1"],
        Constraints {
            max_bytes: Some(10),
            ..Constraints::default()
        },
    );
    let greet = contract("kitx.example.greet", 1);
    let req = request("kitx.example.greet", r#"{"name":"Alice"}"#, "u-alice");
    let lease = adapter
        .authorize(&req, &greet, None, 7, 0)
        .expect("first call allowed");
    adapter.complete(lease);
    let before = store.usage("grant-adapter-replay").expect("usage snapshot");
    assert_eq!(before.calls_used, 1);
    assert_eq!(before.bytes_used, 7);

    assert!(
        adapter.authorize_replay(&req, &greet, None).is_ok(),
        "read-only replay must succeed while the grant is valid"
    );
    let after = store.usage("grant-adapter-replay").expect("usage snapshot");
    assert_eq!(
        after.calls_used, before.calls_used,
        "replay must not charge a call"
    );
    assert_eq!(
        after.bytes_used, before.bytes_used,
        "replay must not reserve bytes"
    );
    assert_eq!(
        after.active_calls, 0,
        "replay must not leave a concurrency reservation"
    );

    // 撤销后同请求的只读重放判定必须失败（不能绕过授权）。
    assert!(inner.revoke("grant-adapter-replay", now_unix_ms()));
    let error = adapter
        .authorize_replay(&req, &greet, None)
        .expect_err("revoked grant must block replay authorization");
    assert!(
        error.code().as_str().starts_with("permission."),
        "revocation must yield a permission-layer error, got {}",
        error.code()
    );
    assert_eq!(error.exit_code(), 8);
}
// ---------------------------------------------------------------- P1-R1：maxCalls 用尽仍可重放

const GREET_DIGEST: &str =
    "sha256:9ce5af44123010a52228c7ec0d94ec74e918ebaea501be4a930d8eec2cce8f81";

struct GreetEchoProvider;

impl Provider for GreetEchoProvider {
    fn descriptor(&self) -> ProviderDescriptor {
        ProviderDescriptor::new(
            "kitx.example.hello-kitx",
            "0.1.0-m1",
            vec![CapabilityClaim::new("kitx.example.greet", 1, GREET_DIGEST)],
        )
    }

    fn invoke(&self, call: ProviderCall<'_>) -> Result<JsonValue, KernelError> {
        let name = call
            .input()
            .lookup("name")
            .and_then(|value| value.as_str())
            .unwrap_or("?");
        Ok(parse_json(&format!(r#"{{"message":"Hello, {}!"}}"#, name)).expect("synthetic output"))
    }
}

#[test]
fn kernel_replays_when_grant_max_calls_is_exhausted() {
    let (store, _inner, adapter) = adapter_with(
        "grant-adapter-replay-calls",
        vec!["kitx.example.greet@1"],
        Constraints {
            max_calls: Some(1),
            ..Constraints::default()
        },
    );
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../standard");
    let kernel = Arc::new(Kernel::new("node-replay"));
    kernel
        .load_standard_contracts(&Standard::new(root))
        .expect("contracts load");
    kernel.set_authorizer(Arc::new(adapter));
    kernel
        .register_provider(Arc::new(GreetEchoProvider))
        .expect("provider registers");

    let req = InvocationRequest::new(
        "r-k",
        "kitx.example.greet",
        1,
        parse_json(r#"{"name":"Alice"}"#).expect("input"),
        KernelPrincipal::local_user("u-alice"),
    )
    .with_idempotency_key("replay-maxcalls-k1");
    let first = kernel.invoke(req.clone(), &CallControl::new());
    assert_eq!(
        first.status,
        InvocationStatus::Succeeded,
        "{:?}",
        first.error
    );
    assert!(!first.replayed);
    assert_eq!(
        store
            .usage("grant-adapter-replay-calls")
            .expect("usage")
            .calls_used,
        1
    );

    // maxCalls=1 已用尽：同 key 同摘要的权威终态必须重放（spec/06 §5.2），不能被 preview 的配额拒绝。
    let second = kernel.invoke(req, &CallControl::new());
    assert_eq!(
        second.status,
        InvocationStatus::Succeeded,
        "{:?}",
        second.error
    );
    assert!(
        second.replayed,
        "exhausted maxCalls must not block an authoritative replay"
    );
    assert_eq!(second.invocation_id, first.invocation_id);
    assert_eq!(second.output, first.output);
    let usage = store.usage("grant-adapter-replay-calls").expect("usage");
    assert_eq!(usage.calls_used, 1, "replay must not charge another call");
    assert_eq!(usage.active_calls, 0);
}

// ---------------------------------------------------------------- M4 R7-P2-1：审批上下文透传

#[test]
fn approval_challenge_carries_run_node_trace_and_principal_context() {
    use kitx_governance::kernel_adapter::GovernanceApproval;
    use std::sync::Mutex;

    struct CaptureApproval {
        seen: Mutex<Option<ApprovalChallenge>>,
    }

    impl GovernanceApproval for CaptureApproval {
        fn approve(&self, challenge: &ApprovalChallenge) -> bool {
            *self.seen.lock().expect("capture lock") = Some(challenge.clone());
            true
        }
    }

    let (store, _inner, adapter) = adapter_with(
        "grant-adapter-approval-context",
        vec!["kitx.example.greet@1"],
        Constraints {
            require_approval: true,
            ..Constraints::default()
        },
    );
    let capture = Arc::new(CaptureApproval {
        seen: Mutex::new(None),
    });
    let adapter = adapter
        .with_run_id("run-ctx-1")
        .with_node_id("node-ctx-1")
        .with_approval(capture.clone());
    let greet = contract("kitx.example.greet", 1);
    let req = request("kitx.example.greet", r#"{"name":"Alice"}"#, "u-alice")
        .with_trace_id("tr-ctx-1")
        .with_invocation_id("inv-01ARZ3NDEKTSV4RRFFQ69G5FAV");
    let lease = adapter
        .authorize(&req, &greet, None, 0, 0)
        .expect("capturing handler approves the challenge");
    adapter.complete(lease);

    let challenge = capture
        .seen
        .lock()
        .expect("capture lock")
        .clone()
        .expect("handler saw an approval challenge");
    assert_eq!(challenge.run_id(), Some("run-ctx-1"));
    assert_eq!(challenge.node_id(), Some("node-ctx-1"));
    assert_eq!(challenge.trace_id(), Some("tr-ctx-1"));
    assert_eq!(challenge.request_id(), Some("r-adapter"));
    assert_eq!(
        challenge.invocation_id(),
        Some("inv-01ARZ3NDEKTSV4RRFFQ69G5FAV")
    );
    assert_eq!(challenge.principal_id(), "u-alice");
    assert!(challenge.belongs_to(
        &ApprovalContextFilter::new()
            .with_run_id("run-ctx-1")
            .with_node_id("node-ctx-1")
            .with_principal_id("u-alice")
    ));
    assert!(!challenge.belongs_to(&ApprovalContextFilter::new().with_run_id("run-other")));
    assert_eq!(
        store
            .usage("grant-adapter-approval-context")
            .expect("usage snapshot")
            .calls_used,
        1
    );
}
