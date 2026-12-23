//! Console 本地 API 的 Node 级测试（无网络/无 UI）：真实 GrantStore/Authorizer 的
//! grants.list/grants.revoke/audit.list 与 Node 内存 invocations.list。

use std::sync::{Arc, Barrier};
use std::thread;

use kitx_governance::{
    AuthorizeRequest, Authorizer, Constraints, Grant, GrantStore, Principal, ResourceKind,
    ResourcePattern,
};
use kitx_kernel::Kernel;
use kitx_node::protocol::{AuditListWire, InvocationsListWire, InvokeWire};
use kitx_node::{Node, NodeConfig};
use kitx_standard::json::JsonValue;

fn now_ms() -> i64 {
    kitx_node::ulid::now_unix_ms() as i64
}

fn find_grant<'a>(payload: &'a JsonValue, grant_id: &str) -> &'a JsonValue {
    payload
        .lookup("grants")
        .and_then(JsonValue::as_array)
        .and_then(|grants| {
            grants
                .iter()
                .find(|grant| grant.lookup("grantId").and_then(JsonValue::as_str) == Some(grant_id))
        })
        .expect("grant in grants.list")
}

#[test]
fn grants_list_revoke_and_audit_list_use_real_authorizer() {
    let now = now_ms();
    let store = Arc::new(GrantStore::new());
    let subject = Principal::device("node-console-test")
        .with_account_id("issuer.test/acct-console")
        .with_device_id("node-console-test");
    let grant = Grant::new(
        "grant-console-api-test",
        Principal::account("issuer.test/acct-console"),
        subject.clone(),
        vec!["kitx.system.info@1".to_string()],
        vec![ResourcePattern::new(ResourceKind::Device, "camera").unwrap()],
    )
    .with_constraints(Constraints {
        expires_at: Some(now + 3_600_000),
        max_calls: Some(3),
        max_bytes: Some(4096),
        ..Default::default()
    });
    store.insert(grant).expect("insert sample grant");

    let authorizer = Arc::new(Authorizer::new(Arc::clone(&store)));
    // 触发两条真实 audit（无匹配 grant → deny），capability 不同以验证 newest-first。
    let _ = authorizer.authorize(
        &AuthorizeRequest::new(subject.clone(), "kitx.console.probe.one", 1),
        now,
    );
    let _ = authorizer.authorize(
        &AuthorizeRequest::new(subject.clone(), "kitx.console.probe.two", 1),
        now + 1,
    );

    let kernel = Arc::new(Kernel::new("node-console-test"));
    let node = Node::new(kernel, NodeConfig::default());
    node.start().expect("start node");
    node.set_governance_authorizer(Arc::clone(&authorizer));

    // grants.list: 合法 grant + usage/remaining/constraints/resources。
    let listed = node.grants_list().expect("grants.list");
    assert_eq!(
        listed.lookup("total").and_then(JsonValue::as_integer),
        Some(1)
    );
    let item = find_grant(&listed, "grant-console-api-test");
    assert_eq!(
        item.lookup("issuer")
            .and_then(|v| v.lookup("kind"))
            .and_then(JsonValue::as_str),
        Some("account")
    );
    assert_eq!(
        item.lookup("issuer")
            .and_then(|v| v.lookup("id"))
            .and_then(JsonValue::as_str),
        Some("issuer.test/acct-console")
    );
    assert_eq!(
        item.lookup("subject")
            .and_then(|v| v.lookup("kind"))
            .and_then(JsonValue::as_str),
        Some("device")
    );
    assert_eq!(
        item.lookup("subject")
            .and_then(|v| v.lookup("id"))
            .and_then(JsonValue::as_str),
        Some("node-console-test")
    );
    assert_eq!(
        item.lookup("capabilities")
            .and_then(JsonValue::as_array)
            .and_then(|v| v.first())
            .and_then(JsonValue::as_str),
        Some("kitx.system.info@1")
    );
    assert_eq!(
        item.lookup("resources")
            .and_then(JsonValue::as_array)
            .and_then(|v| v.first())
            .and_then(|v| v.lookup("spec"))
            .and_then(JsonValue::as_str),
        Some("device:camera")
    );
    assert_eq!(
        item.lookup("constraints")
            .and_then(|c| c.lookup("maxCalls"))
            .and_then(JsonValue::as_integer),
        Some(3)
    );
    assert_eq!(
        item.lookup("remaining")
            .and_then(|r| r.lookup("calls"))
            .and_then(JsonValue::as_integer),
        Some(3)
    );
    assert_eq!(
        item.lookup("remaining")
            .and_then(|r| r.lookup("bytes"))
            .and_then(JsonValue::as_integer),
        Some(4096)
    );
    assert_eq!(
        item.lookup("usage")
            .and_then(|u| u.lookup("callsUsed"))
            .and_then(JsonValue::as_integer),
        Some(0)
    );
    assert_eq!(item.lookup("revokedAt"), Some(&JsonValue::Null));

    // audit.list: newest first, 字段只读摘要（无 input/output 原文）。
    let audit = node
        .audit_list(&AuditListWire {
            limit: 1,
            offset: 0,
        })
        .expect("audit.list");
    assert_eq!(
        audit.lookup("total").and_then(JsonValue::as_integer),
        Some(2)
    );
    assert_eq!(
        audit.lookup("hasMore").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        audit.lookup("newestFirst").and_then(JsonValue::as_bool),
        Some(true)
    );
    let records = audit
        .lookup("records")
        .and_then(JsonValue::as_array)
        .expect("audit records");
    assert_eq!(records.len(), 1);
    assert_eq!(
        records[0].lookup("capability").and_then(JsonValue::as_str),
        Some("kitx.console.probe.two")
    );
    assert_eq!(
        records[0].lookup("decision").and_then(JsonValue::as_str),
        Some("deny")
    );
    assert_eq!(
        records[0]
            .lookup("principal")
            .and_then(|v| v.lookup("id"))
            .and_then(JsonValue::as_str),
        Some("node-console-test")
    );
    assert!(records[0].lookup("input").is_none() && records[0].lookup("output").is_none());

    // grants.revoke: GrantStore::revoke 立即生效（立刻能从 grants.list 读取 revokedAt）。
    let revoked = node
        .grants_revoke("grant-console-api-test")
        .expect("grants.revoke");
    assert_eq!(
        revoked.lookup("revoked").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        revoked
            .lookup("alreadyRevoked")
            .and_then(JsonValue::as_bool),
        Some(false)
    );
    let revoked_at = revoked
        .lookup("revokedAt")
        .and_then(JsonValue::as_integer)
        .expect("revokedAt ms");
    let after = node.grants_list().expect("grants.list after revoke");
    let after_item = find_grant(&after, "grant-console-api-test");
    assert_eq!(
        after_item
            .lookup("revokedAt")
            .and_then(JsonValue::as_integer),
        Some(revoked_at)
    );
    // 再次撤销幂等：alreadyRevoked=true，revokedAt 不变。
    let again = node
        .grants_revoke("grant-console-api-test")
        .expect("grants.revoke again");
    assert_eq!(
        again.lookup("alreadyRevoked").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        again.lookup("revokedAt").and_then(JsonValue::as_integer),
        Some(revoked_at)
    );

    // 撤销审计：首次真实 revoke 成功写一条 operator revocation record（不是 authorize 判定）；
    // 重复幂等 revoke 不重复写（expect total 仍是 3 = 两条 deny + 一条 revoked）。
    let after_audit = node
        .audit_list(&AuditListWire {
            limit: 10,
            offset: 0,
        })
        .expect("audit.list after revoke");
    assert_eq!(
        after_audit.lookup("total").and_then(JsonValue::as_integer),
        Some(3)
    );
    let after_records = after_audit
        .lookup("records")
        .and_then(JsonValue::as_array)
        .expect("audit records after revoke");
    assert_eq!(after_records.len(), 3);
    let revoke_record = &after_records[0];
    assert_eq!(
        revoke_record.lookup("decision").and_then(JsonValue::as_str),
        Some("revoked")
    );
    assert_eq!(
        revoke_record
            .lookup("capability")
            .and_then(JsonValue::as_str),
        Some("grants.revoke")
    );
    assert_eq!(
        revoke_record
            .lookup("major")
            .and_then(JsonValue::as_integer),
        Some(0)
    );
    assert_eq!(
        revoke_record.lookup("grantId").and_then(JsonValue::as_str),
        Some("grant-console-api-test")
    );
    assert_eq!(
        revoke_record
            .lookup("capabilityPattern")
            .and_then(JsonValue::as_str),
        Some("kitx.system.info@1")
    );
    assert_eq!(
        revoke_record
            .lookup("matchedResources")
            .and_then(JsonValue::as_array)
            .and_then(|values| values.first())
            .and_then(JsonValue::as_str),
        Some("device:camera")
    );
    assert_eq!(
        revoke_record.lookup("reason").and_then(JsonValue::as_str),
        Some("operator_revoked")
    );
    assert_eq!(
        revoke_record.lookup("binding").and_then(JsonValue::as_str),
        Some("local-stdio")
    );
    assert_eq!(
        revoke_record
            .lookup("principal")
            .and_then(|v| v.lookup("kind"))
            .and_then(JsonValue::as_str),
        Some("local_user")
    );
    assert_eq!(
        revoke_record
            .lookup("principal")
            .and_then(|v| v.lookup("id"))
            .and_then(JsonValue::as_str),
        Some("local-stdio")
    );
    assert!(revoke_record.lookup("inputDigest").is_some());
    assert_eq!(revoke_record.lookup("inputDigest"), Some(&JsonValue::Null));
    assert!(revoke_record.lookup("input").is_none() && revoke_record.lookup("output").is_none());

    // 未知 grant：结构化错误 invalid_argument，不伪装成功。
    let missing = node
        .grants_revoke("grant-does-not-exist")
        .expect_err("unknown grant");
    assert_eq!(missing.code, "invalid_argument");
    assert_eq!(
        missing
            .details
            .as_ref()
            .and_then(|d| d.lookup("reason"))
            .and_then(JsonValue::as_str),
        Some("grant_not_found")
    );

    // 没有注入 governance authorizer 时必须是 unsupported，不伪造空列表。
    let bare = Node::new(
        Arc::new(Kernel::new("node-no-governance")),
        NodeConfig::default(),
    );
    let error = bare
        .grants_list()
        .expect_err("grants.list without governance");
    assert_eq!(error.code, "lifecycle.unsupported_operation");
    let error = bare
        .audit_list(&AuditListWire {
            limit: 10,
            offset: 0,
        })
        .expect_err("audit.list without governance");
    assert_eq!(error.code, "lifecycle.unsupported_operation");
    // invocations.list 是 Node 内存历史，不依赖 governance：无 authorizer 时仍可用（真实空列表，不是 unsupported）。
    let bare_invocations = bare.invocations_list(&invocation_query(50, 0, None, None, None));
    assert_eq!(
        bare_invocations
            .lookup("available")
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        bare_invocations
            .lookup("total")
            .and_then(JsonValue::as_integer),
        Some(0)
    );
    assert_eq!(
        bare_invocations
            .lookup("invocations")
            .and_then(JsonValue::as_array)
            .map(|items| items.len()),
        Some(0)
    );
}

fn invoke_wire(capability: &str, trace_id: &str) -> InvokeWire {
    InvokeWire {
        capability: capability.to_string(),
        major: 1,
        input: JsonValue::Object(Vec::new()),
        principal: None,
        timeout_ms: Some(500),
        deadline: None,
        budget: None,
        binding: None,
        idempotency_key: None,
        expected_contract_digest: None,
        trace_id: Some(trace_id.to_string()),
        parent_invocation_id: None,
    }
}

fn invocation_query(
    limit: usize,
    offset: usize,
    status: Option<&str>,
    capability: Option<&str>,
    trace_id: Option<&str>,
) -> InvocationsListWire {
    InvocationsListWire {
        limit,
        offset,
        status: status.map(str::to_string),
        capability: capability.map(str::to_string),
        major: None,
        trace_id: trace_id.map(str::to_string),
        agent_run_id: None,
    }
}

#[test]
fn invocations_list_is_newest_first_filtered_and_paginated() {
    let kernel = Arc::new(Kernel::new("node-console-history"));
    let node = Node::new(kernel, NodeConfig::default());
    node.start().expect("start node");

    let first = node
        .invoke_blocking(
            "req-console-1",
            invoke_wire("kitx.console.missing.one", "trace-console-1"),
        )
        .expect("first invoke accepted");
    let first_status = first
        .lookup("status")
        .and_then(JsonValue::as_str)
        .unwrap_or("unknown")
        .to_string();
    let _second = node
        .invoke_blocking(
            "req-console-2",
            invoke_wire("kitx.console.missing.two", "trace-console-2"),
        )
        .expect("second invoke accepted");

    let all = node.invocations_list(&invocation_query(50, 0, None, None, None));
    assert_eq!(
        all.lookup("available").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(all.lookup("total").and_then(JsonValue::as_integer), Some(2));
    let items = all
        .lookup("invocations")
        .and_then(JsonValue::as_array)
        .expect("invocations");
    assert_eq!(items.len(), 2);
    assert_eq!(
        items[0].lookup("requestId").and_then(JsonValue::as_str),
        Some("req-console-2")
    );
    assert_eq!(
        items[1].lookup("requestId").and_then(JsonValue::as_str),
        Some("req-console-1")
    );
    assert_eq!(
        items[1].lookup("capability").and_then(JsonValue::as_str),
        Some("kitx.console.missing.one")
    );
    assert_eq!(
        items[1].lookup("traceId").and_then(JsonValue::as_str),
        Some("trace-console-1")
    );
    assert_eq!(
        items[1].lookup("status").and_then(JsonValue::as_str),
        Some(first_status.as_str())
    );
    assert!(items[1]
        .lookup("invocationId")
        .and_then(JsonValue::as_str)
        .is_some());
    assert!(
        items[1].lookup("timing").is_some(),
        "completed invocation should have timing evidence"
    );
    assert!(
        items[1].lookup("output").is_none(),
        "list is a summary, not a full status payload"
    );

    // 过滤 traceId
    let filtered = node.invocations_list(&invocation_query(
        50,
        0,
        None,
        None,
        Some("trace-console-1"),
    ));
    assert_eq!(
        filtered.lookup("total").and_then(JsonValue::as_integer),
        Some(1)
    );
    assert_eq!(
        filtered
            .lookup("invocations")
            .and_then(JsonValue::as_array)
            .and_then(|v| v.first())
            .and_then(|v| v.lookup("requestId"))
            .and_then(JsonValue::as_str),
        Some("req-console-1")
    );
    // 过滤 capability
    let by_cap = node.invocations_list(&invocation_query(
        50,
        0,
        None,
        Some("kitx.console.missing.two"),
        None,
    ));
    assert_eq!(
        by_cap.lookup("total").and_then(JsonValue::as_integer),
        Some(1)
    );
    // 过滤 status（通常为 failed / capability_unavailable 等，取决于内核）
    let by_status = node.invocations_list(&invocation_query(
        50,
        0,
        Some(first_status.as_str()),
        None,
        None,
    ));
    assert!(
        by_status
            .lookup("total")
            .and_then(JsonValue::as_integer)
            .unwrap_or(0)
            >= 1
    );
    // 分页：limit=1 offset=0 -> 最新；hasMore=true；offset=1 -> 第二条。
    let page_one = node.invocations_list(&invocation_query(1, 0, None, None, None));
    assert_eq!(
        page_one.lookup("hasMore").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        page_one
            .lookup("invocations")
            .and_then(JsonValue::as_array)
            .map(|v| v.len()),
        Some(1)
    );
    let page_two = node.invocations_list(&invocation_query(1, 1, None, None, None));
    assert_eq!(
        page_two.lookup("hasMore").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        page_two
            .lookup("invocations")
            .and_then(JsonValue::as_array)
            .and_then(|v| v.first())
            .and_then(|v| v.lookup("requestId"))
            .and_then(JsonValue::as_str),
        Some("req-console-1")
    );
    let none = node.invocations_list(&invocation_query(50, 0, None, None, Some("trace-no-such")));
    assert_eq!(
        none.lookup("total").and_then(JsonValue::as_integer),
        Some(0)
    );
}

#[test]
fn invocations_list_retains_at_most_200_newest_first() {
    let kernel = Arc::new(Kernel::new("node-console-retention"));
    let node = Node::new(kernel, NodeConfig::default());
    node.start().expect("start node");
    for index in 0..201u32 {
        let request_id = format!("req-retention-{index:03}");
        let trace_id = format!("trace-retention-{index:03}");
        let _ = node
            .invoke_blocking(
                &request_id,
                invoke_wire("kitx.console.missing.retention", &trace_id),
            )
            .expect("invoke accepted");
    }
    let all = node.invocations_list(&invocation_query(200, 0, None, None, None));
    assert_eq!(
        all.lookup("maxRetained").and_then(JsonValue::as_integer),
        Some(200)
    );
    assert_eq!(
        all.lookup("total").and_then(JsonValue::as_integer),
        Some(200)
    );
    let items = all
        .lookup("invocations")
        .and_then(JsonValue::as_array)
        .expect("invocations");
    assert_eq!(items.len(), 200);
    assert_eq!(
        items[0].lookup("requestId").and_then(JsonValue::as_str),
        Some("req-retention-200"),
        "newest invocation must be first"
    );
    assert_eq!(
        items[199].lookup("requestId").and_then(JsonValue::as_str),
        Some("req-retention-001"),
        "201st push must evict the oldest entry (req-retention-000)"
    );
    let evicted = node.invocations_list(&invocation_query(
        50,
        0,
        None,
        None,
        Some("trace-retention-000"),
    ));
    assert_eq!(
        evicted.lookup("total").and_then(JsonValue::as_integer),
        Some(0),
        "evicted oldest invocation must not be listed"
    );
    assert_eq!(
        all.lookup("hasMore").and_then(JsonValue::as_bool),
        Some(false),
        "limit=200 returns the entire retained window"
    );
}

#[test]
fn concurrent_grants_revoke_writes_exactly_one_revoked_audit() {
    let store = Arc::new(GrantStore::new());
    store
        .insert(Grant::new(
            "grant-console-concurrent",
            Principal::local_user("operator"),
            Principal::device("node-console-concurrent"),
            vec!["kitx.system.info@1".to_string()],
            Vec::new(),
        ))
        .expect("insert concurrent grant");
    let authorizer = Arc::new(Authorizer::new(store));
    let node = Arc::new(Node::new(
        Arc::new(Kernel::new("node-console-concurrent")),
        NodeConfig::default(),
    ));
    node.start().expect("start node");
    node.set_governance_authorizer(authorizer);

    let barrier = Arc::new(Barrier::new(2));
    let mut handles = Vec::new();
    for _ in 0..2 {
        let node = Arc::clone(&node);
        let barrier = Arc::clone(&barrier);
        handles.push(thread::spawn(move || {
            barrier.wait();
            node.grants_revoke("grant-console-concurrent")
        }));
    }
    let values: Vec<JsonValue> = handles
        .into_iter()
        .map(|handle| {
            handle
                .join()
                .expect("join revoke worker")
                .expect("grants.revoke should succeed")
        })
        .collect();
    let fresh = values
        .iter()
        .filter(|value| value.lookup("alreadyRevoked").and_then(JsonValue::as_bool) == Some(false))
        .count();
    let already = values
        .iter()
        .filter(|value| value.lookup("alreadyRevoked").and_then(JsonValue::as_bool) == Some(true))
        .count();
    assert_eq!(
        fresh, 1,
        "exactly one concurrent caller must win the None -> Some transition"
    );
    assert_eq!(already, 1);
    let revoked_at = values[0]
        .lookup("revokedAt")
        .and_then(JsonValue::as_integer)
        .expect("revokedAt");
    assert_eq!(
        values[1]
            .lookup("revokedAt")
            .and_then(JsonValue::as_integer),
        Some(revoked_at),
        "loser must observe the winner's revokedAt"
    );

    let audit = node
        .audit_list(&AuditListWire {
            limit: 100,
            offset: 0,
        })
        .expect("audit.list after concurrent revoke");
    let records = audit
        .lookup("records")
        .and_then(JsonValue::as_array)
        .expect("audit records");
    let revoked_records: Vec<&JsonValue> = records
        .iter()
        .filter(|record| record.lookup("decision").and_then(JsonValue::as_str) == Some("revoked"))
        .collect();
    assert_eq!(
        revoked_records.len(),
        1,
        "concurrent grants.revoke must write exactly one revoked audit record"
    );
    assert_eq!(
        revoked_records[0]
            .lookup("grantId")
            .and_then(JsonValue::as_str),
        Some("grant-console-concurrent")
    );
    assert_eq!(
        audit.lookup("total").and_then(JsonValue::as_integer),
        Some(1)
    );

    // 幂等重试不得再写 revoked 审计。
    let retry = node
        .grants_revoke("grant-console-concurrent")
        .expect("idempotent retry");
    assert_eq!(
        retry.lookup("alreadyRevoked").and_then(JsonValue::as_bool),
        Some(true)
    );
    let audit_after = node
        .audit_list(&AuditListWire {
            limit: 100,
            offset: 0,
        })
        .expect("audit.list after retry");
    assert_eq!(
        audit_after.lookup("total").and_then(JsonValue::as_integer),
        Some(1),
        "idempotent retry must not append another revoked audit record"
    );
}
