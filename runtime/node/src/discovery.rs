//! `discovery.list` 的只读数据源接缝。
//!
//! NodeCore 不持有 identity / crypto / clock，也不负责启动发现循环；组合根（CLI）在
//! `kitx node --listen ... --discover ...` 里创建 `DiscoveryRunner` 后，把它的只读
//! [DiscoveryView] 作为 `DiscoverySource` 注入 Node。Node 只读 snapshot，不调用
//! mark_session_verified / mark_revoked / stop。
//!
//! 默认 Node 没有注入 source → `discovery.list` 返回成功 ControlResult `available:false`,
//! `unavailableReason:"discovery_not_enabled"`（不是 ErrorFrame，也不伪造空 peer 列表）。

use kitx_network::discovery::{DiscoveryView, PeerSnapshot};

/// Node 只需要的只读发现快照能力。
pub trait DiscoverySource: Send + Sync {
    /// 本机发现身份 NodeId（43 字符 base64url）。
    fn self_node_id(&self) -> String;
    /// 当前发现表的 TTL（毫秒）。
    fn table_ttl_ms(&self) -> i64;
    /// 发现表当前快照（`PeerSnapshot` 的字段语义见 `kitx-network`；`last_announced_unix_ms`
    /// 是发送方时间戳，不是本机观测时间）。
    fn snapshot(&self) -> Vec<PeerSnapshot>;
}

impl DiscoverySource for DiscoveryView {
    fn self_node_id(&self) -> String {
        self.local_node_id().to_text()
    }

    fn table_ttl_ms(&self) -> i64 {
        DiscoveryView::table_ttl_ms(self)
    }

    fn snapshot(&self) -> Vec<PeerSnapshot> {
        DiscoveryView::snapshot(self)
    }
}
