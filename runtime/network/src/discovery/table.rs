//! 发现表：按 NodeId 合并（IP/端口变化只是地址更新），TTL 只反映最后发现时间。
//!
//! 信任状态与发现分离：收到公告只产生 Discovered；握手验证后由会话层调用
//! mark_session_verified 才会变成 Verified/Shared。Blocked/Revoked 由上层显式标记。

use std::collections::BTreeMap;
use std::net::SocketAddr;

use crate::error::{ErrorCode, NetworkError, Result};
use crate::identity::{AccountKey, DeviceTrustState, NodeId};

use super::announce::Announce;

/// 一条发现记录。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerRecord {
    pub node_id: NodeId,
    pub endpoints: Vec<SocketAddr>,
    /// 最后一个公告数据报的源地址（可能来自 NAT/中继，仅供参考）。
    pub last_source: SocketAddr,
    pub seq: u64,
    pub last_announced_unix_ms: i64,
    pub trust: DeviceTrustState,
    pub account: Option<AccountKey>,
    pub certificate_expires_at_unix_ms: Option<i64>,
}

impl PeerRecord {
    pub fn is_fresh(&self, now_unix_ms: i64, ttl_ms: i64) -> bool {
        now_unix_ms.saturating_sub(self.last_announced_unix_ms) < ttl_ms
    }

    /// 是否已通过会话层验证（Verified/Shared）。
    pub fn is_verified(&self) -> bool {
        self.trust.is_acceptable()
    }
}

#[derive(Clone, Debug)]
pub struct DiscoveryTable {
    ttl_ms: i64,
    records: BTreeMap<NodeId, PeerRecord>,
}

impl DiscoveryTable {
    pub fn new(ttl_ms: i64) -> Self {
        DiscoveryTable {
            ttl_ms: ttl_ms.max(1),
            records: BTreeMap::new(),
        }
    }

    pub fn ttl_ms(&self) -> i64 {
        self.ttl_ms
    }

    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    pub fn get(&self, node_id: &NodeId) -> Option<&PeerRecord> {
        self.records.get(node_id)
    }

    pub fn records(&self) -> impl Iterator<Item = &PeerRecord> {
        self.records.values()
    }

    /// 合并一条公告。返回 (记录, 是否为新对端)。
    pub fn upsert(&mut self, announce: &Announce, source: SocketAddr) -> (PeerRecord, bool) {
        let is_new = !self.records.contains_key(&announce.node_id);
        let record = match self.records.get(&announce.node_id) {
            Some(existing) => {
                // 后续公告不得降级既有信任：Verified/Shared/Blocked/Revoked 均保持原状。
                let trust = existing.trust;
                PeerRecord {
                    node_id: announce.node_id,
                    endpoints: announce.endpoints.clone(),
                    last_source: source,
                    seq: announce.seq,
                    last_announced_unix_ms: announce.timestamp_unix_ms,
                    trust,
                    account: existing.account.clone(),
                    certificate_expires_at_unix_ms: existing.certificate_expires_at_unix_ms,
                }
            }
            None => PeerRecord {
                node_id: announce.node_id,
                endpoints: announce.endpoints.clone(),
                last_source: source,
                seq: announce.seq,
                last_announced_unix_ms: announce.timestamp_unix_ms,
                trust: DeviceTrustState::Discovered,
                account: None,
                certificate_expires_at_unix_ms: None,
            },
        };
        self.records.insert(announce.node_id, record.clone());
        (record, is_new)
    }

    /// 会话层（握手成功）回写：把 Discovered 提升为 Verified，并记录账户与证书到期。
    ///
    /// **信任单调**：Blocked / Revoked 绝不能被握手成功升回 Verified——返回
    /// `net.handshake.peer_policy` 且记录保持原状（调用方应同时拒绝对端会话）。
    pub fn mark_session_verified(
        &mut self,
        node_id: NodeId,
        account: AccountKey,
        certificate_expires_at_unix_ms: i64,
        now_unix_ms: i64,
    ) -> Result<()> {
        let record = self.records.get_mut(&node_id);
        match record {
            Some(record) => {
                if matches!(
                    record.trust,
                    DeviceTrustState::Blocked | DeviceTrustState::Revoked
                ) {
                    return Err(NetworkError::new(
                        ErrorCode::HandshakePeerPolicy,
                        format!(
                            "refusing to upgrade a {} peer to verified",
                            record.trust.as_str()
                        ),
                    ));
                }
                record.trust = DeviceTrustState::Verified;
                record.account = Some(account);
                record.certificate_expires_at_unix_ms = Some(certificate_expires_at_unix_ms);
                record.last_announced_unix_ms = now_unix_ms;
            }
            None => {
                // 没有公告也可以直接连接（例如手工输入地址）；建立一条已验证记录。
                let unset = SocketAddr::from((std::net::Ipv4Addr::UNSPECIFIED, 0));
                self.records.insert(
                    node_id,
                    PeerRecord {
                        node_id,
                        endpoints: Vec::new(),
                        last_source: unset,
                        seq: 0,
                        last_announced_unix_ms: now_unix_ms,
                        trust: DeviceTrustState::Verified,
                        account: Some(account),
                        certificate_expires_at_unix_ms: Some(certificate_expires_at_unix_ms),
                    },
                );
            }
        }
        Ok(())
    }

    pub fn mark_blocked(&mut self, node_id: NodeId) {
        if let Some(record) = self.records.get_mut(&node_id) {
            record.trust = DeviceTrustState::Blocked;
        }
    }

    /// 标记为已吊销（例如 identity 的吊销 oracle 报告）。同样不可被 mark_session_verified 升回。
    pub fn mark_revoked(&mut self, node_id: NodeId) -> bool {
        if let Some(record) = self.records.get_mut(&node_id) {
            record.trust = DeviceTrustState::Revoked;
            true
        } else {
            false
        }
    }

    /// 移除过期记录，返回被移除的 NodeId（调用方可据此关闭会话/通知 UI）。
    pub fn evict_expired(&mut self, now_unix_ms: i64) -> Vec<NodeId> {
        let ttl = self.ttl_ms;
        let expired: Vec<NodeId> = self
            .records
            .values()
            .filter(|record| !record.is_fresh(now_unix_ms, ttl))
            .map(|record| record.node_id)
            .collect();
        for node_id in expired.iter() {
            self.records.remove(node_id);
        }
        expired
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::test_support::TestIdentity;
    use crate::discovery::announce::Announce;
    use std::net::Ipv4Addr;

    fn announce_for(seed: u8, seq: u64, timestamp: i64, port: u16) -> Announce {
        let identity =
            TestIdentity::from_byte(seed, "issuer.test", "account-1", 0, 9_999_999_999_999);
        let view = identity.view();
        Announce::sign(
            &identity,
            view.node_id,
            view.signing_public_key,
            vec![SocketAddr::from((Ipv4Addr::new(10, 0, 0, seed), port))],
            seq,
            timestamp,
        )
        .unwrap()
    }

    #[test]
    fn same_node_updates_endpoints_instead_of_duplicating() {
        let mut table = DiscoveryTable::new(7_000);
        let first = announce_for(5, 1, 1_000, 24_040);
        let source = SocketAddr::from((Ipv4Addr::new(10, 0, 0, 5), 55_555));
        let (record, is_new) = table.upsert(&first, source);
        assert!(is_new);
        assert_eq!(record.trust, DeviceTrustState::Discovered);
        assert_eq!(table.len(), 1);

        let second = announce_for(5, 2, 2_000, 24_041);
        let (record, is_new) = table.upsert(&second, source);
        assert!(!is_new);
        assert_eq!(table.len(), 1);
        assert_eq!(record.seq, 2);
        assert_eq!(record.endpoints[0].port(), 24_041);
        assert_eq!(record.last_announced_unix_ms, 2_000);
    }

    #[test]
    fn verification_upgrades_trust_and_keeps_it_across_announces() {
        let mut table = DiscoveryTable::new(7_000);
        let announce = announce_for(6, 1, 1_000, 24_040);
        table.upsert(&announce, SocketAddr::from((Ipv4Addr::new(10, 0, 0, 6), 1)));
        table
            .mark_session_verified(
                announce.node_id,
                AccountKey::new("issuer.test", "account-1"),
                9_000,
                1_500,
            )
            .unwrap();
        let record = table.get(&announce.node_id).unwrap();
        assert_eq!(record.trust, DeviceTrustState::Verified);
        assert!(record.is_verified());

        // 后续公告不应把已验证状态降级成 Discovered。
        table.upsert(
            &announce_for(6, 2, 2_000, 24_042),
            SocketAddr::from((Ipv4Addr::new(10, 0, 0, 6), 1)),
        );
        assert_eq!(
            table.get(&announce.node_id).unwrap().trust,
            DeviceTrustState::Verified
        );
    }

    #[test]
    fn ttl_eviction_returns_removed_peers() {
        let mut table = DiscoveryTable::new(5_000);
        let a = announce_for(1, 1, 1_000, 24_040);
        let b = announce_for(2, 1, 8_000, 24_040);
        table.upsert(&a, SocketAddr::from((Ipv4Addr::new(10, 0, 0, 1), 1)));
        table.upsert(&b, SocketAddr::from((Ipv4Addr::new(10, 0, 0, 2), 1)));

        let evicted = table.evict_expired(9_000);
        assert_eq!(evicted.len(), 1);
        assert_eq!(evicted[0], a.node_id);
        assert_eq!(table.len(), 1);
        assert!(table.get(&b.node_id).is_some());
        assert!(table.get(&b.node_id).unwrap().is_fresh(9_000, 5_000));
    }

    #[test]
    fn blocked_peer_stays_blocked() {
        let mut table = DiscoveryTable::new(5_000);
        let announce = announce_for(3, 1, 1_000, 24_040);
        table.upsert(&announce, SocketAddr::from((Ipv4Addr::new(10, 0, 0, 3), 1)));
        table.mark_blocked(announce.node_id);
        table.upsert(
            &announce_for(3, 2, 2_000, 24_041),
            SocketAddr::from((Ipv4Addr::new(10, 0, 0, 3), 1)),
        );
        assert_eq!(
            table.get(&announce.node_id).unwrap().trust,
            DeviceTrustState::Blocked
        );
    }
}
