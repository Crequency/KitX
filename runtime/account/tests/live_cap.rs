//! 环境门控的真实 CAP 集成测试（默认 `#[ignore]`；不依赖 mock）。
//!
//! 前置：一个运行中的 KitX-Cloud CAP（dev 或 identity 签名器均可——本测试只读 sync/snapshot，
//! 不提交签名操作），以及一个已登记的 actor 设备的 access token（scope 含 `sync`）。
//!
//! 需要这些环境变量（缺任何一个 → 打印 SKIP 并返回，不失败）：
//! - `KITX_ACCOUNT_LIVE_URL`：如 `http://127.0.0.1:56896`
//! - `KITX_ACCOUNT_LIVE_ISSUER_ID`：如 `e2e.kitx.local`（= `/v1/issuer` 的 issuerId）
//! - `KITX_ACCOUNT_LIVE_ACCOUNT_ID`：`POST /v1/accounts` 返回的 `account.accountId`
//! - `KITX_ACCOUNT_LIVE_ACTOR_NODE_ID`：已登记设备的 nodeId（`POST /v1/devices/register` 的 nodeId）
//! - `KITX_ACCOUNT_LIVE_TOKEN`：`tokens.accessToken`（scope=sync）
//!
//! 运行：
//! ```powershell
//! cargo test -p kitx-account -j 4 --locked --test live_cap -- --ignored --test-threads=1 --nocapture
//! ```
//!
//! 完整流程（create account → challenge → register → sync → snapshot → 签名改名 → duplicate）
//! 由 `examples/live_cap_e2e.rs` + `scripts/live-cap-e2e.ps1` 自动完成（dev HMAC signer）。

use kitx_account::{
    AccountAuthority, AccountScope, HttpAccountAuthority, SnapshotRequest, StdHttpTransport,
    SyncRequest, SYNC_PROTOCOL_VERSION,
};

fn env_value(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

#[test]
#[ignore = "live CAP: needs a running KitX-Cloud CAP and KITX_ACCOUNT_LIVE_* env; see scripts/live-cap-e2e.ps1"]
fn live_cap_sync_and_snapshot_via_http_authority() {
    let required = [
        "KITX_ACCOUNT_LIVE_URL",
        "KITX_ACCOUNT_LIVE_ISSUER_ID",
        "KITX_ACCOUNT_LIVE_ACCOUNT_ID",
        "KITX_ACCOUNT_LIVE_ACTOR_NODE_ID",
        "KITX_ACCOUNT_LIVE_TOKEN",
    ];
    let missing: Vec<&str> = required
        .iter()
        .filter(|name| env_value(name).is_none())
        .copied()
        .collect();
    if !missing.is_empty() {
        eprintln!(
            "SKIP live_cap (ignored by default / env-gated): missing {}",
            missing.join(", ")
        );
        eprintln!(
            "  start KitX-Cloud CAP → register a device → export these env vars (see scripts/live-cap-e2e.ps1)"
        );
        return;
    }

    let base_url = env_value("KITX_ACCOUNT_LIVE_URL").unwrap();
    let issuer_id = env_value("KITX_ACCOUNT_LIVE_ISSUER_ID").unwrap();
    let account_id = env_value("KITX_ACCOUNT_LIVE_ACCOUNT_ID").unwrap();
    let actor_node_id = env_value("KITX_ACCOUNT_LIVE_ACTOR_NODE_ID").unwrap();
    let access_token = env_value("KITX_ACCOUNT_LIVE_TOKEN").unwrap();

    let scope = AccountScope::new(issuer_id.clone(), account_id.clone());
    let mut authority = HttpAccountAuthority::new(
        StdHttpTransport::default(),
        base_url,
        scope,
        actor_node_id.clone(),
        access_token,
    );

    // 1) sync：cursor=None（从头）。新账户会拿到登记产生的 changes；若 CAP 要求快照，则按 snapshotRequired 取。
    let first = authority
        .sync(SyncRequest::new(
            &issuer_id,
            &account_id,
            &actor_node_id,
            None,
            0,
        ))
        .expect("live sync");
    assert_eq!(first.protocol_version, SYNC_PROTOCOL_VERSION);
    assert_eq!(first.issuer_id, issuer_id);
    assert_eq!(first.account_id, account_id);
    let revision = if let Some(required) = &first.snapshot_required {
        let snapshot = authority
            .fetch_snapshot(SnapshotRequest {
                issuer_id: issuer_id.clone(),
                account_id: account_id.clone(),
                actor_node_id: actor_node_id.clone(),
                revision: Some(required.snapshot_revision),
            })
            .expect("snapshot after snapshotRequired");
        snapshot.revision
    } else {
        first.revision
    };
    assert!(!first.cursor.is_empty(), "CAP cursor must be non-empty");

    // 2) snapshot：真实 CAP 的 snapshot JSON 必须能映射成 AccountSnapshot，且包含已登记的 actor。
    let snapshot = authority
        .fetch_snapshot(SnapshotRequest {
            issuer_id: issuer_id.clone(),
            account_id: account_id.clone(),
            actor_node_id: actor_node_id.clone(),
            revision: None,
        })
        .expect("live snapshot");
    assert_eq!(snapshot.issuer_id, issuer_id);
    assert_eq!(snapshot.account_id, account_id);
    assert!(snapshot.revision >= revision);
    assert!(!snapshot.cursor.is_empty());
    assert!(
        snapshot.snapshot.devices.contains_key(&actor_node_id),
        "snapshot should contain the registered actor node {actor_node_id}"
    );
    assert!(
        snapshot
            .snapshot
            .device_display_name(&actor_node_id)
            .is_some(),
        "snapshot should carry the actor display name"
    );

    // 3) 从快照 cursor 续拉：在 scope 内成功。
    let follow = authority
        .sync(SyncRequest::new(
            &issuer_id,
            &account_id,
            &actor_node_id,
            Some(snapshot.cursor.clone()),
            snapshot.revision,
        ))
        .expect("follow-up sync from snapshot cursor");
    assert_eq!(follow.issuer_id, issuer_id);
    assert_eq!(follow.account_id, account_id);

    eprintln!(
        "live_cap OK: issuer={issuer_id} account={account_id} actor={actor_node_id} revision={} devices={} changes={}",
        snapshot.revision,
        snapshot.snapshot.devices.len(),
        first.changes.len()
    );
}
