//! 会话级身份的 remote 侧只读视图。
//!
//! **信任边界**：`VerifiedPeer` 的全部字段只能由 m3-session 的握手 + 证书验证结果填充
//! （`kitx_network::SessionInfo`）；remote 层绝不从远程信封里取身份。
//! 对应关系（m3-session 2026-12-18 草案）：
//! - `session_id`  = `SessionInfo.session_id.to_string()`（base64url_nopad 16B）
//! - `node_id` / `issuer_id` / `account_id` / `cert_id` / `signing_public_key` = `SessionInfo.peer.*`
//! - `expires_at_ms` = `SessionInfo.expires_at_unix_ms`（min(证书有效期, 会话 TTL)）
//! - `transcript_digest` = `SessionInfo.transcript_digest_text()`（`sha256:<hex>`）
//!
//! `signing_public_key` 是握手 transcript 已认证的设备 Ed25519 公钥（不是信封自称）：
//! 远程层用它对入站信封/应答做真实 Ed25519 验签（见 `identity_bridge`）。

/// 经认证会话确认的对端身份（不可由对端信封自称覆盖）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedPeer {
    pub session_id: String,
    pub node_id: String,
    pub issuer_id: String,
    pub account_id: String,
    pub cert_id: String,
    /// 握手已认证的对端设备 Ed25519 公钥（`PeerIdentity.signing_public_key`）。
    pub signing_public_key: [u8; 32],
    pub expires_at_ms: i64,
    pub transcript_digest: String,
}

impl VerifiedPeer {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        session_id: impl Into<String>,
        node_id: impl Into<String>,
        issuer_id: impl Into<String>,
        account_id: impl Into<String>,
        cert_id: impl Into<String>,
        signing_public_key: [u8; 32],
        expires_at_ms: i64,
        transcript_digest: impl Into<String>,
    ) -> Self {
        Self {
            session_id: session_id.into(),
            node_id: node_id.into(),
            issuer_id: issuer_id.into(),
            account_id: account_id.into(),
            cert_id: cert_id.into(),
            signing_public_key,
            expires_at_ms,
            transcript_digest: transcript_digest.into(),
        }
    }

    /// issuer 限定后的账户标识（network.md §2.1：不同 issuer 的同名账户必须隔离）。
    pub fn scoped_account_id(&self) -> String {
        format!("{}/{}", self.issuer_id, self.account_id)
    }

    /// 用于 governance Grant 判定的主体：设备主体 + issuer 限定 accountId + deviceId。
    pub fn governance_principal(&self) -> kitx_governance::Principal {
        kitx_governance::Principal::device(self.node_id.clone())
            .with_account_id(self.scoped_account_id())
            .with_device_id(self.node_id.clone())
    }

    /// 写入目标 Node Kernel `InvocationRequest.principal` 的主体。
    pub fn kernel_principal(&self) -> kitx_kernel::Principal {
        kitx_kernel::Principal::device(self.node_id.clone())
            .with_account_id(self.scoped_account_id())
            .with_device_id(self.node_id.clone())
    }
}

/// 本端关于一条已认证会话的完整视图（本端 nodeId + 对端身份 + 会话到期）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionView {
    pub local_node_id: String,
    pub peer: VerifiedPeer,
    pub session_expires_at_ms: i64,
}

impl SessionView {
    pub fn new(
        local_node_id: impl Into<String>,
        peer: VerifiedPeer,
        session_expires_at_ms: i64,
    ) -> Self {
        Self {
            local_node_id: local_node_id.into(),
            peer,
            session_expires_at_ms,
        }
    }

    pub fn session_id(&self) -> &str {
        &self.peer.session_id
    }

    /// 会话在 now_ms 是否仍有效：会话到期与证书到期取较早者（`now < expiry`）。
    pub fn is_valid_at(&self, now_ms: i64) -> bool {
        now_ms < self.session_expires_at_ms && now_ms < self.peer.expires_at_ms
    }
}
