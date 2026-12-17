//! M2 Kernel 基础测试（本轮未运行；供后续排期 `cargo test -j 4 -p kitx-kernel` 执行）。

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use kitx_kernel::*;
use kitx_standard::contract::Standard;
use kitx_standard::json::{parse_json, JsonValue};

const GREET_DIGEST: &str =
    "sha256:9ce5af44123010a52228c7ec0d94ec74e918ebaea501be4a930d8eec2cce8f81";

fn standard() -> Standard {
    Standard::new(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../standard"))
}

struct GreetProvider {
    calls: Arc<AtomicUsize>,
}

impl Provider for GreetProvider {
    fn descriptor(&self) -> ProviderDescriptor {
        ProviderDescriptor::new(
            "kitx.example.hello-kitx",
            "0.1.0-m1",
            vec![CapabilityClaim::new("kitx.example.greet", 1, GREET_DIGEST)],
        )
    }

    fn invoke(&self, call: ProviderCall<'_>) -> Result<JsonValue, KernelError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let name = call
            .input()
            .lookup("name")
            .and_then(|v| v.as_str())
            .unwrap_or("?");
        Ok(parse_json(&format!(r#"{{"message":"Hello, {}!"}}"#, name))
            .expect("synthetic output parses"))
    }
}

fn kernel_with(provider: Arc<dyn Provider>) -> Arc<Kernel> {
    kernel_with_authorizer(provider, Arc::new(AllowAllAuthorizer))
}

fn kernel_with_authorizer(
    provider: Arc<dyn Provider>,
    authorizer: Arc<dyn Authorizer>,
) -> Arc<Kernel> {
    let kernel = Arc::new(Kernel::new("node-test"));
    let loaded = kernel
        .load_standard_contracts(&standard())
        .expect("standard contracts load");
    assert!(
        loaded >= 2,
        "expected greet and resize contracts, loaded {}",
        loaded
    );
    kernel.set_authorizer(authorizer);
    kernel
        .register_provider(provider)
        .expect("provider registers");
    kernel
}

/// 记录授权路径/租约完成，并可模拟 Grant 撤销；用于 P1-1 与租约 lifecycle 测试。
struct RecordingAuthorizer {
    revoked: Arc<std::sync::atomic::AtomicBool>,
    authorizations: Arc<AtomicUsize>,
    completions: Arc<AtomicUsize>,
    replays: Arc<AtomicUsize>,
    parents: Arc<Mutex<Vec<Option<ParentAuthorization>>>>,
    budgets: Arc<Mutex<Vec<(u64, u64)>>>,
}

impl RecordingAuthorizer {
    fn new() -> Self {
        Self {
            revoked: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            authorizations: Arc::new(AtomicUsize::new(0)),
            completions: Arc::new(AtomicUsize::new(0)),
            replays: Arc::new(AtomicUsize::new(0)),
            parents: Arc::new(Mutex::new(Vec::new())),
            budgets: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn revoke(&self) {
        self.revoked.store(true, Ordering::SeqCst);
    }
}

impl Authorizer for RecordingAuthorizer {
    fn authorize_replay(
        &self,
        _request: &InvocationRequest,
        _contract: &ContractEntry,
        _parent: Option<&ParentAuthorization>,
    ) -> Result<(), KernelError> {
        self.replays.fetch_add(1, Ordering::SeqCst);
        if self.revoked.load(Ordering::SeqCst) {
            return Err(KernelError::new(
                ErrorCode::PERMISSION_REVOKED,
                "grant was revoked",
            ));
        }
        Ok(())
    }

    fn authorize(
        &self,
        _request: &InvocationRequest,
        _contract: &ContractEntry,
        parent: Option<&ParentAuthorization>,
        bytes: u64,
        cost_units: u64,
    ) -> Result<AuthorizationLease, KernelError> {
        self.authorizations.fetch_add(1, Ordering::SeqCst);
        self.parents.lock().unwrap().push(parent.cloned());
        self.budgets.lock().unwrap().push((bytes, cost_units));
        if self.revoked.load(Ordering::SeqCst) {
            return Err(KernelError::new(
                ErrorCode::PERMISSION_REVOKED,
                "grant was revoked",
            ));
        }
        let completions = Arc::clone(&self.completions);
        Ok(AuthorizationLease::new().on_complete(move || {
            completions.fetch_add(1, Ordering::SeqCst);
        }))
    }
}

fn greet_provider(calls: Arc<AtomicUsize>) -> Arc<dyn Provider> {
    Arc::new(GreetProvider { calls })
}

fn greet_request(input: &str) -> InvocationRequest {
    InvocationRequest::new(
        "r-1",
        "kitx.example.greet",
        1,
        parse_json(input).expect("synthetic request parses"),
        Principal::local_user("u-test"),
    )
}

#[test]
fn catalogue_exposes_contract_metadata_and_availability() {
    let kernel = kernel_with(greet_provider(Arc::new(AtomicUsize::new(0))));
    let entries = kernel.catalogue();
    let greet = entries
        .iter()
        .find(|e| e.capability == "kitx.example.greet" && e.major == 1)
        .expect("greet entry");
    assert!(greet.available);
    assert_eq!(
        greet.provider_id.as_deref(),
        Some("kitx.example.hello-kitx")
    );
    assert_eq!(greet.contract_digest, GREET_DIGEST);
    assert_eq!(greet.idempotency, Idempotency::Natural);
    assert_eq!(greet.cancellation, Cancellation::Cooperative);
    assert_eq!(greet.default_deadline_ms, 5000);
    let resize = entries
        .iter()
        .find(|e| e.capability == "kitx.image.resize" && e.major == 1)
        .expect("resize entry");
    assert!(!resize.available);
    assert_eq!(
        resize.unavailable_reason.as_deref(),
        Some("no_registered_provider")
    );
    let json = greet.to_json();
    assert_eq!(
        json.lookup("capability").and_then(|v| v.as_str()),
        Some("kitx.example.greet")
    );
    assert!(json.lookup("permissions").is_some());
    assert_eq!(
        kernel.provider_ids(),
        vec!["kitx.example.hello-kitx".to_string()]
    );
}

#[test]
fn invoke_greet_succeeds_and_matches_the_m1_result_envelope() {
    let calls = Arc::new(AtomicUsize::new(0));
    let kernel = kernel_with(greet_provider(calls.clone()));
    let control = CallControl::new();
    let request = greet_request(r#"{"name":"Alice"}"#).with_timeout_ms(5000);
    let result = kernel.invoke(request, &control);
    assert!(result.is_success());
    assert_eq!(result.status, InvocationStatus::Succeeded);
    assert_eq!(
        result
            .output
            .as_ref()
            .and_then(|o| o.lookup("message"))
            .and_then(|v| v.as_str()),
        Some("Hello, Alice!")
    );
    assert!(result.error.is_none());
    assert_eq!(result.exit_code(), 0);
    assert!(!result.replayed);
    assert_eq!(result.binding.provider_id, "kitx.example.hello-kitx");
    assert_eq!(result.binding.node, "node-test");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(is_valid_invocation_id(&result.invocation_id));
    let wire = result.to_wire_json();
    assert_eq!(
        wire.lookup("protocol").and_then(|v| v.as_integer()),
        Some(1)
    );
    assert_eq!(wire.lookup("id").and_then(|v| v.as_str()), Some("r-1"));
    assert_eq!(
        wire.lookup("invocationId").and_then(|v| v.as_str()),
        Some(result.invocation_id.as_str())
    );
    assert_eq!(
        wire.lookup("replayed").and_then(|v| v.as_bool()),
        Some(false)
    );
    kitx_standard::invocation::validate_invocation_result(&wire, &standard())
        .expect("result envelope satisfies M1 validation");
    assert!(control.is_finished());
}

#[test]
fn failures_use_the_unified_error_model() {
    let kernel = kernel_with(greet_provider(Arc::new(AtomicUsize::new(0))));
    let result = kernel.invoke(greet_request("{}"), &CallControl::new());
    assert_eq!(result.status, InvocationStatus::Failed);
    let error = result.error.as_ref().expect("error object");
    assert_eq!(error.code, ErrorCode::INVALID_ARGUMENT);
    assert_eq!(error.layer, ErrorLayer::Contract);
    assert!(!error.retryable);
    assert_eq!(result.exit_code(), 2);
    let details = error.details.as_ref().expect("details");
    assert_eq!(
        details.lookup("reason").and_then(|v| v.as_str()),
        Some("missing")
    );
    kitx_standard::error_object::validate_error_object(&error.to_json()).unwrap();
    kitx_standard::invocation::validate_invocation_result(&result.to_wire_json(), &standard())
        .expect("contract-known failure result validates");

    let unknown = kernel.invoke(
        InvocationRequest::new(
            "r-2",
            "kitx.example.absent",
            1,
            parse_json("{}").unwrap(),
            Principal::local_user("u-test"),
        ),
        &CallControl::new(),
    );
    assert_eq!(unknown.status, InvocationStatus::Failed);
    assert_eq!(
        unknown.error.as_ref().unwrap().code,
        ErrorCode::CAPABILITY_UNAVAILABLE
    );
    assert_eq!(unknown.exit_code(), 3);
    assert_eq!(unknown.binding.provider_id, UNBOUND_PROVIDER_ID);
    assert_eq!(unknown.binding.contract_digest, ZERO_DIGEST);

    let wrong_major = kernel.invoke(
        InvocationRequest::new(
            "r-3",
            "kitx.example.greet",
            2,
            parse_json(r#"{"name":"Alice"}"#).unwrap(),
            Principal::local_user("u-test"),
        ),
        &CallControl::new(),
    );
    let err = wrong_major.error.as_ref().unwrap();
    assert_eq!(err.code, ErrorCode::VERSION_NOT_SUPPORTED);
    assert_eq!(
        err.details
            .as_ref()
            .and_then(|d| d.lookup("reason"))
            .and_then(|v| v.as_str()),
        Some("major_not_supported")
    );
    assert_eq!(wrong_major.exit_code(), 4);

    let expected = format!("sha256:{}", "f".repeat(64));
    let mismatch = kernel.invoke(
        greet_request(r#"{"name":"Alice"}"#).with_expected_contract_digest(expected),
        &CallControl::new(),
    );
    assert_eq!(
        mismatch.error.as_ref().unwrap().code,
        ErrorCode::CONTRACT_MISMATCH
    );
    assert_eq!(mismatch.exit_code(), 4);

    let both = kernel.invoke(
        greet_request(r#"{"name":"Alice"}"#)
            .with_timeout_ms(100)
            .with_deadline_unix_ms(9_999_999_999_999),
        &CallControl::new(),
    );
    assert_eq!(
        both.error.as_ref().unwrap().code,
        ErrorCode::INVALID_ARGUMENT
    );
}

#[test]
fn idempotency_replays_and_conflicts() {
    let calls = Arc::new(AtomicUsize::new(0));
    let kernel = kernel_with(greet_provider(calls.clone()));
    let principal = Principal::local_user("u-idem");
    let make = |name: &str| {
        InvocationRequest::new(
            "r-idem",
            "kitx.example.greet",
            1,
            parse_json(&format!(r#"{{"name":"{}"}}"#, name)).unwrap(),
            principal.clone(),
        )
        .with_idempotency_key("greet-key-1")
    };
    let first = kernel.invoke(make("Alice"), &CallControl::new());
    assert!(first.is_success() && !first.replayed, "{:?}", first.error);
    let second = kernel.invoke(make("Alice"), &CallControl::new());
    assert!(second.is_success());
    assert!(second.replayed);
    assert_eq!(second.invocation_id, first.invocation_id);
    assert_eq!(second.output, first.output);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let snapshot = kernel
        .status_by_idempotency(&principal, "kitx.example.greet", 1, "greet-key-1")
        .expect("idempotency status");
    assert_eq!(snapshot.status, InvocationStatus::Succeeded);
    assert_eq!(snapshot.output, first.output);
    let conflict = kernel.invoke(make("Bob"), &CallControl::new());
    assert_eq!(
        conflict.error.as_ref().unwrap().code,
        ErrorCode::IDEMPOTENCY_CONFLICT
    );
    assert_eq!(conflict.exit_code(), 12);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(kernel.status(&first.invocation_id).is_some());
    assert!(kernel.status("inv-00000000000000000000000000").is_none());
}

#[test]
fn cancel_before_start_and_already_completed() {
    let kernel = kernel_with(greet_provider(Arc::new(AtomicUsize::new(0))));
    let control = CallControl::new();
    assert!(control.request_cancel());
    let cancelled = kernel.invoke(greet_request(r#"{"name":"Alice"}"#), &control);
    assert_eq!(cancelled.status, InvocationStatus::Cancelled);
    assert_eq!(cancelled.error.as_ref().unwrap().code, ErrorCode::CANCELLED);
    assert_eq!(cancelled.exit_code(), 6);
    assert_eq!(
        cancelled
            .error
            .as_ref()
            .unwrap()
            .details
            .as_ref()
            .and_then(|d| d.lookup("reason"))
            .and_then(|v| v.as_str()),
        Some("not_started")
    );

    let done = kernel.invoke(greet_request(r#"{"name":"Bob"}"#), &CallControl::new());
    let reply = kernel.cancel(&done.invocation_id);
    assert!(!reply.cancelled);
    assert_eq!(reply.reason, CancelReason::AlreadyCompleted);
    let missing = kernel.cancel("inv-00000000000000000000000000");
    assert!(!missing.cancelled);
    assert_eq!(missing.reason, CancelReason::NotFound);
}

struct SlowProvider {
    entered: Arc<(Mutex<bool>, Condvar)>,
}

impl Provider for SlowProvider {
    fn descriptor(&self) -> ProviderDescriptor {
        ProviderDescriptor::new(
            "kitx.test.slow",
            "0.1.0",
            vec![CapabilityClaim::new("kitx.example.greet", 1, GREET_DIGEST)],
        )
    }

    fn invoke(&self, call: ProviderCall<'_>) -> Result<JsonValue, KernelError> {
        let (lock, cv) = &*self.entered;
        *lock.lock().unwrap() = true;
        cv.notify_all();
        let guard_deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < guard_deadline {
            if call.control.is_cancel_requested() {
                return Err(KernelError::cancelled("cancelled during execution"));
            }
            let _ = call.control.wait_timeout(Duration::from_millis(5));
        }
        Err(KernelError::execution_failed(
            "slow provider timed out inside test",
        ))
    }
}

#[test]
fn running_call_is_cancelled_through_the_control_handle() {
    let entered = Arc::new((Mutex::new(false), Condvar::new()));
    let kernel = kernel_with(Arc::new(SlowProvider {
        entered: entered.clone(),
    }));
    let invocation_id = InvocationId::generate();
    let control = CallControl::new();
    let request = greet_request(r#"{"name":"Alice"}"#).with_invocation_id(invocation_id.clone());
    let worker = {
        let kernel = kernel.clone();
        let control = control.clone();
        std::thread::spawn(move || kernel.invoke(request, &control))
    };
    {
        let (lock, cv) = &*entered;
        let mut started = lock.lock().unwrap();
        let wait_deadline = Instant::now() + Duration::from_secs(5);
        while !*started && Instant::now() < wait_deadline {
            let (guard, _) = cv.wait_timeout(started, Duration::from_millis(50)).unwrap();
            started = guard;
        }
        assert!(*started, "provider did not start");
    }
    let reply = kernel.cancel(&invocation_id);
    assert!(reply.cancelled);
    assert_eq!(reply.reason, CancelReason::CancelledByProvider);
    let result = worker.join().expect("worker thread");
    assert_eq!(result.invocation_id, invocation_id);
    assert_eq!(result.status, InvocationStatus::Cancelled);
    assert_eq!(result.error.as_ref().unwrap().code, ErrorCode::CANCELLED);
    let again = kernel.cancel(&invocation_id);
    assert!(again.cancelled);
    assert_eq!(again.reason, CancelReason::CancelledByProvider);
}

#[test]
fn default_authorizer_denies_everything_until_one_is_installed() {
    let kernel = kernel_with(greet_provider(Arc::new(AtomicUsize::new(0))));
    let contract = kernel.contract("kitx.example.greet", 1).unwrap();
    let request = greet_request(r#"{"name":"Alice"}"#);
    assert!(
        contract.permissions.is_empty(),
        "greet contract has no permissions"
    );

    // P2：默认授权器对 permissions=[] 也不自动放行。
    let err = DenyAllAuthorizer
        .authorize(&request, &contract, None, 0, 0)
        .expect_err("default policy must deny even a permission-free contract");
    assert_eq!(err.code, ErrorCode::PERMISSION_DENIED);
    assert_eq!(err.exit_code(), 8);
    assert!(DenyAllAuthorizer
        .authorize_replay(&request, &contract, None)
        .is_err());

    // 遗留策略仍可显式选择：permissions 非空才拒；AllowAll 仅显式使用。
    let mut with_perm = contract.clone();
    with_perm.permissions = vec![PermissionRequirement {
        scope: "clipboard.read".to_string(),
        resource: None,
    }];
    let err = DenyUnlessNoPermissions
        .authorize(&request, &with_perm, None, 0, 0)
        .expect_err("explicit policy must deny a permissioned contract");
    assert_eq!(err.code, ErrorCode::PERMISSION_DENIED);
    let missing = err
        .details
        .as_ref()
        .and_then(|d| d.lookup("missing"))
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    assert!(missing.iter().any(|v| v.as_str() == Some("clipboard.read")));
    assert!(DenyUnlessNoPermissions
        .authorize(&request, &contract, None, 0, 0)
        .is_ok());
    assert!(AllowAllAuthorizer
        .authorize(&request, &contract, None, 0, 0)
        .is_ok());

    // 未安装任何授权器的 Kernel 默认拒绝，即便契约 permissions=[]。
    let fresh = Kernel::new("node-default");
    fresh.load_standard_contracts(&standard()).unwrap();
    fresh
        .register_provider(greet_provider(Arc::new(AtomicUsize::new(0))))
        .unwrap();
    let result = fresh.invoke(request, &CallControl::new());
    assert_eq!(result.status, InvocationStatus::Failed);
    assert_eq!(
        result.error.as_ref().unwrap().code,
        ErrorCode::PERMISSION_DENIED
    );
    assert_eq!(result.exit_code(), 8);
}

struct ParentProvider {
    children: Arc<Mutex<Vec<InvocationResult>>>,
}

impl Provider for ParentProvider {
    fn descriptor(&self) -> ProviderDescriptor {
        ProviderDescriptor::new(
            "kitx.test.parent",
            "0.1.0",
            vec![CapabilityClaim::new("kitx.example.greet", 1, GREET_DIGEST)],
        )
    }

    fn invoke(&self, call: ProviderCall<'_>) -> Result<JsonValue, KernelError> {
        if call.input().lookup("name").and_then(|v| v.as_str()) != Some("Root") {
            return Ok(parse_json(r#"{"message":"Hello, Child!"}"#).unwrap());
        }
        // 父调用运行中发起两个子调用（预算 maxCalls=1 / maxDepth=2）：第一个成功，第二个撞 maxCalls。
        let principal = call.request.principal.clone();
        let mut results = Vec::new();
        for child_name in ["Child", "Again"] {
            let child = InvocationRequest::new(
                "r-child",
                "kitx.example.greet",
                1,
                parse_json(&format!(r#"{{"name":"{}"}}"#, child_name)).unwrap(),
                principal.clone(),
            )
            .with_budget(Budget::new(0, 1, 0, 0));
            let child_control = CallControl::new();
            results.push(call.invoke_child(child, &child_control));
        }
        *self.children.lock().unwrap() = results;
        Ok(parse_json(r#"{"message":"Hello, Root!"}"#).unwrap())
    }
}

#[test]
fn child_calls_are_limited_by_parent_budget() {
    let children = Arc::new(Mutex::new(Vec::new()));
    let kernel = kernel_with(Arc::new(ParentProvider {
        children: children.clone(),
    }));
    let root_request = greet_request(r#"{"name":"Root"}"#).with_budget(Budget::new(1, 2, 0, 0));
    let root = kernel.invoke(root_request, &CallControl::new());
    assert!(root.is_success(), "{:?}", root.error);
    let results = children.lock().unwrap();
    assert_eq!(results.len(), 2);
    assert!(results[0].is_success(), "{:?}", results[0].error);
    let err = results[1].error.as_ref().expect("second child must fail");
    assert_eq!(err.code, ErrorCode::BUDGET_EXCEEDED);
    assert_eq!(results[1].exit_code(), 5);
    let limit = err
        .details
        .as_ref()
        .and_then(|d| d.lookup("limit"))
        .expect("details.limit");
    assert_eq!(
        limit.lookup("name").and_then(|v| v.as_str()),
        Some("maxCalls")
    );
    drop(results);

    let principal = Principal::local_user("u-budget");
    let orphan = InvocationRequest::new(
        "r-orphan",
        "kitx.example.greet",
        1,
        parse_json(r#"{"name":"X"}"#).unwrap(),
        principal,
    )
    .with_parent_invocation_id("inv-00000000000000000000000000");
    let orphan_result = kernel.invoke(orphan, &CallControl::new());
    let orphan_err = orphan_result.error.as_ref().unwrap();
    assert_eq!(orphan_err.code, ErrorCode::INVALID_ARGUMENT);
    assert_eq!(
        orphan_err
            .details
            .as_ref()
            .and_then(|d| d.lookup("reason"))
            .and_then(|v| v.as_str()),
        Some("missing")
    );
}

struct LateCancelProvider;

impl Provider for LateCancelProvider {
    fn descriptor(&self) -> ProviderDescriptor {
        ProviderDescriptor::new(
            "kitx.test.late",
            "0.1.0",
            vec![CapabilityClaim::new("kitx.example.greet", 1, GREET_DIGEST)],
        )
    }

    fn invoke(&self, _call: ProviderCall<'_>) -> Result<JsonValue, KernelError> {
        std::thread::sleep(Duration::from_millis(30));
        Err(KernelError::cancelled("gave up after the deadline"))
    }
}

#[test]
fn deadline_without_confirmed_cancellation_becomes_unknown() {
    let kernel = kernel_with(Arc::new(LateCancelProvider));
    let result = kernel.invoke(
        greet_request(r#"{"name":"Alice"}"#).with_timeout_ms(1),
        &CallControl::new(),
    );
    assert_eq!(result.status, InvocationStatus::Unknown);
    let error = result.error.as_ref().unwrap();
    assert_eq!(error.code, ErrorCode::OUTCOME_UNKNOWN);
    assert_eq!(result.exit_code(), 13);
    assert_eq!(
        error
            .details
            .as_ref()
            .and_then(|d| d.lookup("reason"))
            .and_then(|v| v.as_str()),
        Some("may_have_executed")
    );
}
// ---------------------------------------------------------------- P1 授权回归

#[test]
fn replay_still_requires_authorization_and_revocation_blocks_it() {
    let calls = Arc::new(AtomicUsize::new(0));
    let auth = Arc::new(RecordingAuthorizer::new());
    let kernel = kernel_with_authorizer(greet_provider(calls.clone()), auth.clone());
    let principal = Principal::local_user("u-replay");
    let make = |name: &str| {
        InvocationRequest::new(
            "r-replay",
            "kitx.example.greet",
            1,
            parse_json(&format!(r#"{{"name":"{}"}}"#, name)).unwrap(),
            principal.clone(),
        )
        .with_idempotency_key("replay-key-1")
    };
    let first = kernel.invoke(make("Alice"), &CallControl::new());
    assert!(first.is_success(), "{:?}", first.error);
    assert_eq!(auth.authorizations.load(Ordering::SeqCst), 1);
    assert_eq!(auth.completions.load(Ordering::SeqCst), 1);

    // Grant 撤销后，同 key 的幂等重放必须经过只读授权并失败——不能绕过。
    auth.revoke();
    let second = kernel.invoke(make("Alice"), &CallControl::new());
    assert_eq!(second.status, InvocationStatus::Failed);
    let error = second.error.as_ref().expect("revoked replay must fail");
    assert_eq!(error.code, ErrorCode::PERMISSION_REVOKED);
    assert_eq!(second.exit_code(), 8);
    assert!(!second.replayed);
    assert_ne!(second.invocation_id, first.invocation_id);
    assert_eq!(
        auth.replays.load(Ordering::SeqCst),
        1,
        "replay must call authorize_replay"
    );
    assert_eq!(
        auth.authorizations.load(Ordering::SeqCst),
        1,
        "replay must not re-authorize/reserve"
    );
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "provider must not re-execute on replay"
    );
}

#[test]
fn authorization_lease_completes_once_on_terminal_result_and_sees_budget() {
    let auth = Arc::new(RecordingAuthorizer::new());
    let calls = Arc::new(AtomicUsize::new(0));
    let kernel = kernel_with_authorizer(greet_provider(calls.clone()), auth.clone());
    let result = kernel.invoke(
        greet_request(r#"{"name":"Alice"}"#).with_budget(Budget::new(0, 1, 77, 0)),
        &CallControl::new(),
    );
    assert!(result.is_success(), "{:?}", result.error);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(auth.authorizations.load(Ordering::SeqCst), 1);
    assert_eq!(
        auth.completions.load(Ordering::SeqCst),
        1,
        "lease must be completed exactly once"
    );
    assert_eq!(auth.budgets.lock().unwrap()[0], (77, 0));
    assert!(auth.parents.lock().unwrap()[0].is_none());

    // 失败终态（超时 → unknown）也必须归还租约。
    let late_auth = Arc::new(RecordingAuthorizer::new());
    let late_kernel = kernel_with_authorizer(Arc::new(LateCancelProvider), late_auth.clone());
    let late = late_kernel.invoke(
        greet_request(r#"{"name":"Alice"}"#).with_timeout_ms(1),
        &CallControl::new(),
    );
    assert_eq!(late.status, InvocationStatus::Unknown);
    assert_eq!(late_auth.completions.load(Ordering::SeqCst), 1);
}

#[test]
fn child_authorization_receives_parent_scope_and_leases_complete() {
    let children = Arc::new(Mutex::new(Vec::new()));
    let auth = Arc::new(RecordingAuthorizer::new());
    let kernel = kernel_with_authorizer(
        Arc::new(ParentProvider {
            children: children.clone(),
        }),
        auth.clone(),
    );
    let root_request = greet_request(r#"{"name":"Root"}"#).with_budget(Budget::new(1, 2, 10, 0));
    let root = kernel.invoke(root_request, &CallControl::new());
    assert!(root.is_success(), "{:?}", root.error);
    let seen = auth.parents.lock().unwrap().clone();
    // root + 第一个子调用被授权；第二个子调用在 reserve 的预算检查即被拒（不再 authorize）。
    assert_eq!(seen.len(), 2);
    assert!(seen[0].is_none(), "root authorization has no parent scope");
    let child_parent = seen[1]
        .as_ref()
        .expect("child authorization must receive parent scope");
    assert_eq!(child_parent.major, 1);
    assert!(child_parent
        .allowed_capabilities
        .iter()
        .any(|pattern| pattern == "kitx.example.greet"));
    assert!(child_parent.remaining_calls >= 1);
    assert!(child_parent.remaining_bytes >= 10);
    assert_eq!(
        auth.completions.load(Ordering::SeqCst),
        2,
        "root + child leases complete"
    );
}
// ---------------------------------------------------------------- P1-R2：子调用期限继承（取 min）

struct ParentDeadlineProvider {
    children: Arc<Mutex<Vec<InvocationResult>>>,
}

impl Provider for ParentDeadlineProvider {
    fn descriptor(&self) -> ProviderDescriptor {
        ProviderDescriptor::new(
            "kitx.test.parent-deadline",
            "0.1.0",
            vec![CapabilityClaim::new("kitx.example.greet", 1, GREET_DIGEST)],
        )
    }

    fn invoke(&self, call: ProviderCall<'_>) -> Result<JsonValue, KernelError> {
        let name = call
            .input()
            .lookup("name")
            .and_then(|value| value.as_str())
            .unwrap_or("");
        if name == "Slow" {
            // 子请求 timeoutMs=5000，但父调用 deadline 只有 10ms：继承后这里已超期。
            std::thread::sleep(Duration::from_millis(30));
            return Err(KernelError::cancelled(
                "provider gave up after the deadline",
            ));
        }
        let child = InvocationRequest::new(
            "r-child-deadline",
            "kitx.example.greet",
            1,
            parse_json(r#"{"name":"Slow"}"#).unwrap(),
            call.request.principal.clone(),
        )
        .with_timeout_ms(5000)
        .with_budget(Budget::new(0, 1, 0, 0));
        let child_control = CallControl::new();
        let child_result = call.invoke_child(child, &child_control);
        *self.children.lock().unwrap() = vec![child_result];
        Ok(parse_json(r#"{"message":"Hello, Root!"}"#).unwrap())
    }
}

#[test]
fn child_deadline_is_truncated_to_the_parent_deadline() {
    let children = Arc::new(Mutex::new(Vec::new()));
    let kernel = kernel_with(Arc::new(ParentDeadlineProvider {
        children: children.clone(),
    }));
    let root = kernel.invoke(
        greet_request(r#"{"name":"Root"}"#)
            .with_timeout_ms(10)
            .with_budget(Budget::new(1, 2, 0, 0)),
        &CallControl::new(),
    );
    // 完成优先：父 Provider 最终返回权威 Ok，期限不覆盖结果；关键是子调用被截断后得到 unknown。
    assert!(root.is_success(), "{:?}", root.error);
    let results = children.lock().unwrap();
    assert_eq!(results.len(), 1);
    let child = &results[0];
    assert_eq!(child.status, InvocationStatus::Unknown, "{:?}", child.error);
    let error = child.error.as_ref().expect("outcome_unknown error");
    assert_eq!(error.code, ErrorCode::OUTCOME_UNKNOWN);
    assert_eq!(
        error
            .details
            .as_ref()
            .and_then(|d| d.lookup("reason"))
            .and_then(|v| v.as_str()),
        Some("may_have_executed")
    );
}
