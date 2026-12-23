mod common;

use std::sync::Arc;

use common::{catalog, text, Behaviour, FakeInvoker, ManualClock};
use kitx_workflow::{
    ActorRef, Budget, CancelToken, CapabilityRef, DenyAllBroker, Engine, Node, NodeStatus,
    RunOptions, RunPolicy, RunStatus, Source, TraceEventKind, Workflow,
};

static DENY: DenyAllBroker = DenyAllBroker;

fn actor() -> ActorRef {
    ActorRef::local_user("tester")
}

fn two_step() -> Workflow {
    Workflow::new("wf-two", "两步")
        .with_node(Node::capability(
            "info",
            CapabilityRef::new("kitx.system.info", 1),
        ))
        .with_node(
            Node::capability("greet", CapabilityRef::new("kitx.example.greet", 1))
                .with_binding("name", Source::reference("info", "os")),
        )
}

#[test]
fn cancel_before_the_run_stops_before_any_call() {
    let invoker = FakeInvoker::new(Behaviour::Default);
    let registry = catalog();
    let engine = Engine::with_defaults(&invoker, &registry);
    let cancel = CancelToken::new();
    cancel.cancel();

    let run = engine.run(&two_step(), &RunOptions::new(actor()).with_cancel(cancel));

    assert_eq!(run.status, RunStatus::Cancelled);
    assert_eq!(invoker.call_count(), 0);
    assert!(run
        .record
        .nodes
        .iter()
        .all(|record| record.status == NodeStatus::Cancelled));
}

#[test]
fn cancel_after_the_first_node_stops_the_rest() {
    let cancel = CancelToken::new();
    let invoker = FakeInvoker::new(Behaviour::CancelAfterFirstCall).with_cancel(cancel.clone());
    let registry = catalog();
    let engine = Engine::with_defaults(&invoker, &registry);

    let run = engine.run(&two_step(), &RunOptions::new(actor()).with_cancel(cancel));

    assert_eq!(run.status, RunStatus::Cancelled);
    assert_eq!(
        run.node("info").expect("info").status,
        NodeStatus::Succeeded
    );
    assert_eq!(
        run.node("greet").expect("greet").status,
        NodeStatus::Cancelled
    );
    assert_eq!(invoker.call_count(), 1);
}

#[test]
fn invoker_confirmed_cancel_is_reported_as_cancelled() {
    let invoker = FakeInvoker::new(Behaviour::AlwaysCancel);
    let registry = catalog();
    let engine = Engine::with_defaults(&invoker, &registry);

    let run = engine.run(&two_step(), &RunOptions::new(actor()));

    assert_eq!(run.status, RunStatus::Cancelled);
    assert_eq!(
        run.node("info").expect("info").status,
        NodeStatus::Cancelled
    );
    assert!(run
        .trace()
        .iter()
        .any(|event| event.kind == TraceEventKind::NodeCancelled));
}

#[test]
fn call_budget_is_enforced_per_invocation() {
    let invoker = FakeInvoker::new(Behaviour::Default);
    let registry = catalog();
    let engine = Engine::with_defaults(&invoker, &registry);

    let workflow = two_step().with_policy(RunPolicy {
        budget: Budget::new(0, 1, 0, 0),
        ..RunPolicy::default()
    });

    let run = engine.run(&workflow, &RunOptions::new(actor()));

    assert_eq!(run.status, RunStatus::BudgetExceeded);
    assert_eq!(
        run.node("info").expect("info").status,
        NodeStatus::Succeeded
    );
    assert_eq!(
        run.node("greet").expect("greet").status,
        NodeStatus::BudgetExceeded
    );
    assert_eq!(invoker.call_count(), 1);
    assert_eq!(run.record.usage.calls, 1);
}

#[test]
fn node_budget_is_enforced_per_node() {
    let invoker = FakeInvoker::new(Behaviour::Default);
    let registry = catalog();
    let engine = Engine::with_defaults(&invoker, &registry);

    let workflow = two_step().with_policy(RunPolicy {
        budget: Budget::new(1, 0, 0, 0),
        ..RunPolicy::default()
    });

    let run = engine.run(&workflow, &RunOptions::new(actor()));

    assert_eq!(run.status, RunStatus::BudgetExceeded);
    assert_eq!(
        run.node("greet").expect("greet").status,
        NodeStatus::BudgetExceeded
    );
}

#[test]
fn deadline_in_the_past_stops_before_any_call() {
    let clock = Arc::new(ManualClock::new(10_000));
    let invoker = FakeInvoker::new(Behaviour::Default).with_clock(clock.clone());
    let registry = catalog();
    let engine = Engine::new(&invoker, &registry, &DENY, clock.as_ref());

    let run = engine.run(
        &two_step(),
        &RunOptions::new(actor()).with_deadline_ms(9_000),
    );

    assert_eq!(run.status, RunStatus::DeadlineExceeded);
    assert_eq!(invoker.call_count(), 0);
}

#[test]
fn invoker_reported_deadline_is_reported_as_deadline_exceeded() {
    let clock = Arc::new(ManualClock::new(1_000));
    let invoker = FakeInvoker::new(Behaviour::DeadlineExceeded).with_clock(clock.clone());
    let registry = catalog();
    let engine = Engine::new(&invoker, &registry, &DENY, clock.as_ref());

    let workflow = Workflow::new("wf-deadline", "节点期限").with_node(
        Node::capability("info", CapabilityRef::new("kitx.system.info", 1)).with_timeout_ms(1_000),
    );

    let run = engine.run(&workflow, &RunOptions::new(actor()));

    assert_eq!(run.status, RunStatus::DeadlineExceeded);
    assert_eq!(
        run.node("info").expect("info").status,
        NodeStatus::DeadlineExceeded
    );
}

#[test]
fn result_kept_when_the_node_overran_its_deadline() {
    let clock = Arc::new(ManualClock::new(1_000));
    let invoker = FakeInvoker::new(Behaviour::Slow).with_clock(clock.clone());
    let registry = catalog();
    let engine = Engine::new(&invoker, &registry, &DENY, clock.as_ref());

    let workflow = Workflow::new("wf-slow", "慢节点").with_node(
        Node::capability("info", CapabilityRef::new("kitx.system.info", 1)).with_timeout_ms(1_000),
    );

    let run = engine.run(&workflow, &RunOptions::new(actor()));

    // 结果已经拿到：不丢弃，但如实标记超期（corresponding to 08 §3 的 Unknown 边界）
    assert_eq!(run.status, RunStatus::Succeeded);
    assert!(run.node("info").expect("info").deadline_overran);
    assert!(run
        .trace()
        .iter()
        .any(|event| event.kind == TraceEventKind::NodeDeadlineOverran));
}

#[test]
fn retryable_failure_is_retried() {
    let invoker = FakeInvoker::new(Behaviour::FailFirstCall);
    let registry = catalog();
    let engine = Engine::with_defaults(&invoker, &registry);

    let workflow = Workflow::new("wf-retry", "重试").with_node(
        Node::capability("greet", CapabilityRef::new("kitx.example.greet", 1))
            .with_binding("name", Source::literal(text("a")))
            .with_retry(2, 10),
    );

    let run = engine.run(&workflow, &RunOptions::new(actor()));

    assert!(run.succeeded(), "error: {:?}", run.error);
    assert_eq!(run.node("greet").expect("greet").attempts, 2);
    assert_eq!(invoker.call_count(), 2);
    assert!(run
        .trace()
        .iter()
        .any(|event| event.kind == TraceEventKind::NodeRetried));
}

#[test]
fn permission_denied_is_never_retried() {
    let invoker = FakeInvoker::new(Behaviour::AlwaysDeny);
    let registry = catalog();
    let engine = Engine::with_defaults(&invoker, &registry);

    let workflow = Workflow::new("wf-deny", "拒绝不重试").with_node(
        Node::capability("greet", CapabilityRef::new("kitx.example.greet", 1))
            .with_binding("name", Source::literal(text("a")))
            .with_retry(3, 0),
    );

    let run = engine.run(&workflow, &RunOptions::new(actor()));

    assert_eq!(run.status, RunStatus::Failed);
    assert_eq!(invoker.call_count(), 1);
    assert_eq!(run.node("greet").expect("greet").attempts, 1);
}
