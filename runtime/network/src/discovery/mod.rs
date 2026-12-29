//! 自发现：签名 Announce 的组装、验证、合并与 TTL 维护。
//!
//! 发现只回答「谁可能在哪个地址」，**不回答「我信不信它」**：
//! - 公告必须验签（NodeId 必须是签名公钥指纹），并做时间窗 + seq 单调防重放；
//! - 收到公告只把对端标为 Discovered；账户归属与 Verified 由握手 + 证书验证产生；
//! - 发现表按 NodeId 合并；IP/端口变化只是地址更新；
//! - 公告不含 issuer/account 等账户信息，避免发现阶段泄露隐私。
//!
//! Node 侧建议：独立线程按固定间隔（如 5s）广播 + 轮询接收，再调用 [DiscoveryService::tick]。

pub mod announce;
pub mod runner;
pub mod socket;
mod table;

pub use announce::{
    Announce, ANNOUNCE_MAX_BYTES, ANNOUNCE_PROTOCOL_VERSION, ANNOUNCE_TIMESTAMP_WINDOW_MS,
    MAX_ANNOUNCE_ENDPOINTS,
};
pub use runner::{
    spawn_discovery_runner, DiscoveryNotice, DiscoveryRunner, DiscoveryRunnerConfig, DiscoveryView,
    PeerSnapshot,
};
pub use socket::{DiscoverySocket, UdpDiscoverySocket};
pub use table::{DiscoveryTable, PeerRecord};

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;

use crate::crypto::CryptoSuite;
use crate::error::{ErrorCode, NetworkError, Result};
use crate::identity::{AccountKey, DeviceTrustState, IdentityProvider, LocalIdentity, NodeId};

/// 一条公告的处理结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiscoveryOutcome {
    /// 首次见到该 NodeId。
    Discovered(NodeId),
    /// 已知 NodeId 的地址/序号更新。
    Updated(NodeId),
    /// 合法但不采信。
    Ignored(IgnoreReason),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IgnoreReason {
    /// 序号不前进（旧公告重放）。
    DuplicateSequence,
    /// 自己的公告（多播回环）。
    SelfAnnounce,
    /// 已被上层标记为 Blocked/Revoked。
    BlockedPeer,
}

/// 发现服务：持有本地身份、发现表与防重放状态。
pub struct DiscoveryService {
    local: LocalIdentity,
    identity: Arc<dyn IdentityProvider>,
    crypto: Arc<dyn CryptoSuite>,
    table: DiscoveryTable,
    window_ms: i64,
    last_seq: BTreeMap<NodeId, u64>,
    local_seq: u64,
}

impl DiscoveryService {
    pub fn new(
        table_ttl_ms: i64,
        crypto: Arc<dyn CryptoSuite>,
        identity: Arc<dyn IdentityProvider>,
    ) -> Result<Self> {
        let local = identity.local_identity()?;
        Ok(DiscoveryService {
            local,
            identity,
            crypto,
            table: DiscoveryTable::new(table_ttl_ms),
            window_ms: ANNOUNCE_TIMESTAMP_WINDOW_MS,
            last_seq: BTreeMap::new(),
            local_seq: 0,
        })
    }

    pub fn table(&self) -> &DiscoveryTable {
        &self.table
    }

    pub fn table_mut(&mut self) -> &mut DiscoveryTable {
        &mut self.table
    }

    pub fn local_node_id(&self) -> NodeId {
        self.local.view.node_id
    }

    /// 生成一条本机公告的数据报（seq 自增、时间戳取 now）。
    pub fn build_announce(
        &mut self,
        endpoints: Vec<SocketAddr>,
        now_unix_ms: i64,
    ) -> Result<Vec<u8>> {
        self.local_seq = self.local_seq.saturating_add(1);
        let announce = Announce::sign(
            self.identity.as_ref(),
            self.local.view.node_id,
            self.local.view.signing_public_key,
            endpoints,
            self.local_seq,
            now_unix_ms,
        )?;
        announce.encode()
    }

    /// 处理一条收到的数据报。
    pub fn handle_datagram(
        &mut self,
        datagram: &[u8],
        source: SocketAddr,
        now_unix_ms: i64,
    ) -> Result<DiscoveryOutcome> {
        let announce = Announce::decode(datagram)?;
        announce.verify_signature(self.crypto.as_ref())?;

        if announce.node_id == self.local.view.node_id {
            return Ok(DiscoveryOutcome::Ignored(IgnoreReason::SelfAnnounce));
        }
        // R10P2-01：不能做 i64 减法再 abs —— timestamp = i64::MIN 时溢出（debug panic / release 回绕）。
        // 用 i128 求差，任意 i64 组合都安全。
        let skew_ms = i128::from(now_unix_ms) - i128::from(announce.timestamp_unix_ms);
        if skew_ms.abs() > i128::from(self.window_ms) {
            return Err(NetworkError::new(
                ErrorCode::AnnounceStale,
                format!(
                    "announce timestamp is outside the {} ms window",
                    self.window_ms
                ),
            ));
        }
        if let Some(previous) = self.last_seq.get(&announce.node_id) {
            if announce.seq <= *previous {
                return Ok(DiscoveryOutcome::Ignored(IgnoreReason::DuplicateSequence));
            }
        }
        if let Some(existing) = self.table.get(&announce.node_id) {
            if existing.trust == DeviceTrustState::Blocked
                || existing.trust == DeviceTrustState::Revoked
            {
                return Ok(DiscoveryOutcome::Ignored(IgnoreReason::BlockedPeer));
            }
        }

        let (record, is_new) = self.table.upsert(&announce, source);
        self.last_seq.insert(announce.node_id, announce.seq);
        Ok(if is_new {
            DiscoveryOutcome::Discovered(record.node_id)
        } else {
            DiscoveryOutcome::Updated(record.node_id)
        })
    }

    /// 会话层回调：握手成功后把对端提升为 Verified。
    pub fn mark_session_verified(
        &mut self,
        peer: &crate::identity::PeerIdentity,
        now_unix_ms: i64,
    ) -> Result<()> {
        let account: AccountKey = peer.account();
        self.table.mark_session_verified(
            peer.node_id,
            account,
            peer.expires_at_unix_ms,
            now_unix_ms,
        )
    }

    /// 标记对端已吊销（例如 identity 的吊销 oracle 报告），不可再被握手回升为 Verified。
    pub fn mark_revoked(&mut self, node_id: NodeId) -> bool {
        self.table.mark_revoked(node_id)
    }

    /// 定期维护：清掉过期记录，返回被移除的 NodeId。
    ///
    /// 高水位 seq 与记录同生命周期：被 TTL 驱逐的 NodeId 同时清掉 `last_seq`，
    /// 这样对端重启（seq 归零）后仍能被重新发现。重放仍受公告时间窗约束（默认 ±120s），
    /// 且公告只产生 Discovered 线索，不会凭空得到信任。
    /// （持久化高水位不在本轮范围：进程重启后 `last_seq` 为空，同样重新接受公告。）
    pub fn tick(&mut self, now_unix_ms: i64) -> Vec<NodeId> {
        let evicted = self.table.evict_expired(now_unix_ms);
        for node_id in evicted.iter() {
            self.last_seq.remove(node_id);
        }
        evicted
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::test_support::{InsecureTestCrypto, TestIdentity};
    use std::net::Ipv4Addr;

    fn identity(seed: u8) -> TestIdentity {
        TestIdentity::from_byte(seed, "issuer.test", "account-1", 0, 9_999_999_999_999)
    }

    fn service(seed: u8) -> (DiscoveryService, Arc<TestIdentity>) {
        let identity = Arc::new(identity(seed));
        let service =
            DiscoveryService::new(7_000, Arc::new(InsecureTestCrypto::new()), identity.clone())
                .unwrap();
        (service, identity)
    }

    fn endpoint(seed: u8) -> SocketAddr {
        SocketAddr::from((Ipv4Addr::new(10, 0, 0, seed), 24_040))
    }

    #[test]
    fn announces_are_merged_and_never_trusted_implicitly() {
        let (mut receiver, _) = service(1);
        let (mut sender, _sender_identity) = service(2);
        let datagram = sender.build_announce(vec![endpoint(2)], 1_000_000).unwrap();

        let outcome = receiver
            .handle_datagram(&datagram, endpoint(2), 1_000_010)
            .unwrap();
        assert!(matches!(outcome, DiscoveryOutcome::Discovered(_)));
        let record = receiver
            .table()
            .get(&sender.local_node_id())
            .expect("peer recorded");
        assert_eq!(record.trust, DeviceTrustState::Discovered);
        assert_eq!(record.endpoints[0], endpoint(2));

        // 第二条公告：seq 增加 -> Updated，仍不是 Verified。
        let datagram = sender.build_announce(vec![endpoint(2)], 1_000_020).unwrap();
        let outcome = receiver
            .handle_datagram(&datagram, endpoint(2), 1_000_030)
            .unwrap();
        assert!(matches!(outcome, DiscoveryOutcome::Updated(_)));
        assert_eq!(
            receiver.table().get(&sender.local_node_id()).unwrap().trust,
            DeviceTrustState::Discovered
        );
    }

    #[test]
    fn replayed_announce_is_ignored() {
        let (mut receiver, _) = service(1);
        let (mut sender, _) = service(2);
        let datagram = sender.build_announce(vec![endpoint(2)], 1_000_000).unwrap();
        receiver
            .handle_datagram(&datagram, endpoint(2), 1_000_010)
            .unwrap();
        let outcome = receiver
            .handle_datagram(&datagram, endpoint(2), 1_000_020)
            .unwrap();
        assert_eq!(
            outcome,
            DiscoveryOutcome::Ignored(IgnoreReason::DuplicateSequence)
        );
    }

    #[test]
    fn stale_timestamp_is_rejected() {
        let (mut receiver, _) = service(1);
        let (mut sender, _) = service(2);
        let datagram = sender.build_announce(vec![endpoint(2)], 1_000_000).unwrap();
        let err = receiver
            .handle_datagram(
                &datagram,
                endpoint(2),
                1_000_000 + ANNOUNCE_TIMESTAMP_WINDOW_MS + 1,
            )
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::AnnounceStale);
    }

    #[test]
    fn own_announce_is_ignored() {
        let (mut service, _) = service(1);
        let datagram = service
            .build_announce(vec![endpoint(1)], 1_000_000)
            .unwrap();
        let outcome = service
            .handle_datagram(&datagram, endpoint(1), 1_000_000)
            .unwrap();
        assert_eq!(
            outcome,
            DiscoveryOutcome::Ignored(IgnoreReason::SelfAnnounce)
        );
    }

    #[test]
    fn tampered_announce_is_rejected() {
        let (mut receiver, _) = service(1);
        let (mut sender, _) = service(2);
        let mut datagram = sender.build_announce(vec![endpoint(2)], 1_000_000).unwrap();
        // 改动任意一个字节都会破坏 KCJ/签名。
        let last = datagram.len() - 2;
        datagram[last] = if datagram[last] == b'A' { b'B' } else { b'A' };
        let err = receiver
            .handle_datagram(&datagram, endpoint(2), 1_000_000)
            .unwrap_err();
        assert!(matches!(
            err.code(),
            ErrorCode::AnnounceSignature | ErrorCode::AnnounceMalformed
        ));
    }

    #[test]
    fn tick_evicts_expired_peers() {
        let (mut receiver, _) = service(1);
        let (mut sender, _) = service(2);
        let datagram = sender.build_announce(vec![endpoint(2)], 1_000_000).unwrap();
        receiver
            .handle_datagram(&datagram, endpoint(2), 1_000_000)
            .unwrap();
        assert_eq!(receiver.tick(1_003_000).len(), 0);
        let evicted = receiver.tick(1_100_000);
        assert_eq!(evicted.len(), 1);
        assert!(receiver.table().is_empty());
    }

    #[test]
    fn blocked_or_revoked_peer_is_never_upgraded_by_a_successful_session() {
        let (mut receiver, _) = service(1);
        let (mut sender, sender_identity) = service(2);
        let peer_id = sender.local_node_id();
        let datagram = sender.build_announce(vec![endpoint(2)], 1_000_000).unwrap();
        receiver
            .handle_datagram(&datagram, endpoint(2), 1_000_000)
            .unwrap();
        receiver.table_mut().mark_blocked(peer_id);

        // 握手成功也不能把 Blocked 洗回 Verified。
        let err = receiver
            .mark_session_verified(sender_identity.view(), 1_000_100)
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::HandshakePeerPolicy);
        assert_eq!(
            receiver.table().get(&peer_id).unwrap().trust,
            DeviceTrustState::Blocked
        );

        // 新公告（seq 增大，不是重复包）也不能把 Blocked 降级成 Discovered。
        let fresh = sender.build_announce(vec![endpoint(2)], 1_000_010).unwrap();
        let outcome = receiver
            .handle_datagram(&fresh, endpoint(2), 1_000_020)
            .unwrap();
        assert_eq!(
            outcome,
            DiscoveryOutcome::Ignored(IgnoreReason::BlockedPeer)
        );

        // 吊销同理：不可被握手升回。
        assert!(receiver.mark_revoked(peer_id));
        let err = receiver
            .mark_session_verified(sender_identity.view(), 1_000_100)
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::HandshakePeerPolicy);
        assert_eq!(
            receiver.table().get(&peer_id).unwrap().trust,
            DeviceTrustState::Revoked
        );
    }

    #[test]
    fn seq_high_water_is_dropped_with_the_record_so_a_restarted_peer_is_found_again() {
        let (mut receiver, _) = service(1);
        let (mut sender, _) = service(2);
        let first = sender.build_announce(vec![endpoint(2)], 1_000_000).unwrap();
        assert!(matches!(
            receiver
                .handle_datagram(&first, endpoint(2), 1_000_000)
                .unwrap(),
            DiscoveryOutcome::Discovered(_)
        ));
        let second = sender.build_announce(vec![endpoint(2)], 1_000_010).unwrap();
        assert!(matches!(
            receiver
                .handle_datagram(&second, endpoint(2), 1_000_010)
                .unwrap(),
            DiscoveryOutcome::Updated(_)
        ));

        // TTL 驱逐后，seq 高水位与该记录一起清除。
        assert_eq!(receiver.tick(1_100_000).len(), 1);
        assert!(receiver.table().is_empty());

        // 同一 NodeId 重启（新的服务实例 => seq 回到 1）：必须能重新被发现。
        let (mut restarted_sender, _) = service(2);
        let restarted = restarted_sender
            .build_announce(vec![endpoint(2)], 1_000_030)
            .unwrap();
        let outcome = receiver
            .handle_datagram(&restarted, endpoint(2), 1_000_030)
            .unwrap();
        assert!(
            matches!(outcome, DiscoveryOutcome::Discovered(_)),
            "restarted peer must be discovered again, got {:?}",
            outcome
        );
    }

    #[test]
    fn extreme_timestamps_are_rejected_without_overflow() {
        // R10P2-01：timestamp = i64::MIN / i64::MAX 时，(now - timestamp).abs() 会溢出。
        // 攻击者可用自签 key 构造合法签名的极端时间公告；必须得到 AnnounceStale 而不是 panic。
        let (mut receiver, _) = service(1);
        let (mut sender, _) = service(2);

        let min_datagram = sender.build_announce(vec![endpoint(2)], i64::MIN).unwrap();
        let err = receiver
            .handle_datagram(&min_datagram, endpoint(2), 0)
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::AnnounceStale);

        let max_datagram = sender.build_announce(vec![endpoint(2)], i64::MAX).unwrap();
        let err = receiver
            .handle_datagram(&max_datagram, endpoint(2), 0)
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::AnnounceStale);

        // now 取极端值同样不能溢出（合法时间戳的公告在极端 now 下只是 stale）。
        let normal = sender.build_announce(vec![endpoint(2)], 1_000_000).unwrap();
        let err = receiver
            .handle_datagram(&normal, endpoint(2), i64::MIN)
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::AnnounceStale);
        let err = receiver
            .handle_datagram(&normal, endpoint(2), i64::MAX)
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::AnnounceStale);

        // 确认没有被上面的拒绝污染发现表。
        assert!(receiver.table().is_empty());
    }
}
