//! kitx-identity ↔ kitx-network 的真实 [IdentityProvider] 适配器（M3 评审 P1-02 / P1-06 接线）。
//!
//! 这是**生产路径**的 IdentityProvider：设备证书、签名与吊销判断都来自 `kitx-identity`，
//! 不是 `crypto::test_support::TestIdentity`（后者仅供协议逻辑测试，默认构建不启用 test-support）。
//!
//! 信任状态由本适配器**推导**，不让调用方/provider 随便填：
//!
//! | 条件 | trust |
//! |---|---|
//! | 本地 blocked 名单包含该 NodeId | Blocked |
//! | 吊销 oracle 报 Revoked | Revoked |
//! | 吊销 oracle 报 Unknown / 观察过期 | 拒绝（错误） |
//! | 其余（证书、有效期、skew 通过 + 新鲜 NotRevoked） | Verified（账户在共享名单内则 Shared） |
//!
//! 与 kitx-identity 的口径一致：有效期半开区间 `[issuedAt, expiresAt)`，
//! `now + clock_skew >= issuedAt` 容忍时钟稍慢，到期严格 `now < expiresAt`（skew 不延长到期）。
//! [crate::identity::PeerIdentity::is_valid_at] 带同一个 `clock_skew_ms` 字段复现该口径。

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, MutexGuard};

use kitx_identity::{
    check_revocation, verify_device_certificate, DeviceCertificate, DeviceSecretKeys,
    IdentityError, IdentityErrorKind, RevocationOracle, TrustedIssuer, VerifiedDevice,
};

use crate::error::{ErrorCode, NetworkError, Result};
use crate::identity::{
    AccountKey, DeviceTrustState, IdentityProvider, LocalIdentity, NodeId, PeerIdentity,
};

/// 适配器配置。`trusted_issuer` 是首次配置账户实例时 pin 的信任锚。
#[derive(Clone, Debug)]
pub struct IdentityAdapterConfig {
    pub trusted_issuer: TrustedIssuer,
    pub clock_skew_ms: i64,
    pub max_revocation_age_ms: i64,
}

/// 生产用 IdentityProvider：本地设备密钥 + 本设备证书 + issuer pin + 吊销 oracle。
pub struct IdentityAdapter {
    keys: DeviceSecretKeys,
    certificate_bytes: Vec<u8>,
    local_view: PeerIdentity,
    config: IdentityAdapterConfig,
    revocation: Arc<dyn RevocationOracle + Send + Sync>,
    blocked: Mutex<BTreeSet<NodeId>>,
    shared_accounts: Mutex<BTreeSet<AccountKey>>,
}

impl IdentityAdapter {
    /// 构造时用同一验证器校验**本机证书**（不能只信证书自称）并核对与本地密钥的 NodeId 一致。
    pub fn new(
        keys: DeviceSecretKeys,
        certificate: DeviceCertificate,
        config: IdentityAdapterConfig,
        revocation: Arc<dyn RevocationOracle + Send + Sync>,
        now_unix_ms: i64,
    ) -> Result<Self> {
        if config.clock_skew_ms < 0 || config.max_revocation_age_ms < 0 {
            return Err(NetworkError::new(
                ErrorCode::HandshakeCertificate,
                "identity adapter config: clock_skew_ms and max_revocation_age_ms must not be negative",
            ));
        }
        let verified = verify_device_certificate(
            &certificate,
            &config.trusted_issuer,
            now_unix_ms,
            config.clock_skew_ms,
        )
        .map_err(map_identity_error)?;
        if verified.node_id().as_str() != keys.node_id().as_str() {
            return Err(NetworkError::new(
                ErrorCode::HandshakeCertificate,
                "local device keys do not match the local certificate",
            ));
        }
        let local_view =
            view_from_verified(&verified, DeviceTrustState::Verified, config.clock_skew_ms)?;
        let certificate_bytes = certificate.to_json_bytes().map_err(map_identity_error)?;
        Ok(IdentityAdapter {
            keys,
            certificate_bytes,
            local_view,
            config,
            revocation,
            blocked: Mutex::new(BTreeSet::new()),
            shared_accounts: Mutex::new(BTreeSet::new()),
        })
    }

    pub fn local_account(&self) -> AccountKey {
        self.local_view.account()
    }

    pub fn trusted_issuer(&self) -> &TrustedIssuer {
        &self.config.trusted_issuer
    }

    pub fn clock_skew_ms(&self) -> i64 {
        self.config.clock_skew_ms
    }

    /// 本地阻断名单（由 Node 的权限/管理面写入）：命中后 trust = Blocked。
    pub fn block_node(&self, node_id: NodeId) {
        self.lock_blocked().insert(node_id);
    }

    pub fn unblock_node(&self, node_id: NodeId) -> bool {
        self.lock_blocked().remove(&node_id)
    }

    pub fn is_blocked(&self, node_id: &NodeId) -> bool {
        self.lock_blocked().contains(node_id)
    }

    /// 显式共享的跨账户设备（由账户服务/分享流程落库后由 Node 写入）；命中则 trust = Shared。
    pub fn share_account(&self, account: AccountKey) {
        self.lock_shared().insert(account);
    }

    pub fn unshare_account(&self, account: AccountKey) -> bool {
        self.lock_shared().remove(&account)
    }

    fn lock_blocked(&self) -> MutexGuard<'_, BTreeSet<NodeId>> {
        self.blocked
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn lock_shared(&self) -> MutexGuard<'_, BTreeSet<AccountKey>> {
        self.shared_accounts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl IdentityProvider for IdentityAdapter {
    fn local_identity(&self) -> Result<LocalIdentity> {
        Ok(LocalIdentity {
            certificate: self.certificate_bytes.clone(),
            view: self.local_view.clone(),
        })
    }

    fn sign(&self, domain: &str, payload: &[u8]) -> Result<Vec<u8>> {
        // 域前缀（kitx-signature-v1\0 || ...）由 kitx-identity 的 sign 统一套上。
        let signature = self
            .keys
            .sign(domain, payload)
            .map_err(map_identity_error)?;
        Ok(signature.to_bytes().to_vec())
    }

    fn verify_peer_certificate(
        &self,
        certificate: &[u8],
        now_unix_ms: i64,
    ) -> Result<PeerIdentity> {
        let parsed = DeviceCertificate::from_json_slice(certificate).map_err(map_identity_error)?;

        // 1) 根签名、结构、issuer pin、NodeId 绑定、有效期 + clock_skew。
        let verified = verify_device_certificate(
            &parsed,
            &self.config.trusted_issuer,
            now_unix_ms,
            self.config.clock_skew_ms,
        )
        .map_err(map_identity_error)?;

        let peer_node = NodeId::parse(verified.node_id().as_str()).map_err(|_| {
            NetworkError::new(
                ErrorCode::HandshakeCertificate,
                "identity node id is not canonical base64url",
            )
        })?;

        // 2) 信任状态由真实状态推导：
        //    blocked 名单 > 吊销 oracle（Revoked => Revoked；Unknown / 过期 => 失败）> Verified / Shared。
        let trust = if self.lock_blocked().contains(&peer_node) {
            DeviceTrustState::Blocked
        } else {
            match check_revocation(
                &parsed,
                self.revocation.as_ref(),
                now_unix_ms,
                self.config.max_revocation_age_ms,
            ) {
                Ok(_observation) => {
                    let account = AccountKey::new(
                        verified.issuer_id().as_str(),
                        verified.account_id().as_str(),
                    );
                    if self.lock_shared().contains(&account) {
                        DeviceTrustState::Shared
                    } else {
                        DeviceTrustState::Verified
                    }
                }
                Err(err) if err.kind() == IdentityErrorKind::CertificateRevoked => {
                    DeviceTrustState::Revoked
                }
                Err(err) => return Err(map_identity_error(err)),
            }
        };

        view_from_verified(&verified, trust, self.config.clock_skew_ms)
    }
}

/// VerifiedDevice（kitx-identity）→ PeerIdentity（kitx-network）。
fn view_from_verified(
    verified: &VerifiedDevice,
    trust: DeviceTrustState,
    clock_skew_ms: i64,
) -> Result<PeerIdentity> {
    let node_id = NodeId::parse(verified.node_id().as_str()).map_err(|_| {
        NetworkError::new(
            ErrorCode::HandshakeCertificate,
            "identity node id is not canonical base64url",
        )
    })?;
    let signing_public_key = verified.signing_public_key().to_bytes();
    if !node_id.verify_public_key(&signing_public_key) {
        return Err(NetworkError::new(
            ErrorCode::HandshakeCertificate,
            "verified node id is not the fingerprint of its signing key",
        ));
    }
    Ok(PeerIdentity {
        node_id,
        issuer_id: verified.issuer_id().as_str().to_string(),
        account_id: verified.account_id().as_str().to_string(),
        cert_id: verified.cert_id().as_str().to_string(),
        signing_public_key,
        key_agreement_public_key: verified.key_agreement_public_key().to_bytes(),
        issued_at_unix_ms: verified.issued_at_ms(),
        expires_at_unix_ms: verified.expires_at_ms(),
        trust,
        clock_skew_ms,
    })
}

/// kitx-identity 错误 → 网络错误码（不把私钥/签名原文写进 message）。
fn map_identity_error(err: IdentityError) -> NetworkError {
    let code = match err.kind() {
        IdentityErrorKind::CertificateExpired | IdentityErrorKind::CertificateNotYetValid => {
            ErrorCode::HandshakeExpired
        }
        IdentityErrorKind::CertificateRevoked => ErrorCode::HandshakePeerPolicy,
        _ => ErrorCode::HandshakeCertificate,
    };
    NetworkError::new(code, format!("identity: {}", err.code()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use kitx_identity::{
        issue_device_certificate, verify_signature, AccountId, CertId, DeviceKeyMaterial,
        Ed25519Signature, IssuerId, IssuerSigningKey, RevocationKey, RevocationStatus,
        DOMAIN_SESSION_AUTH,
    };

    const NOW: i64 = 1_700_000_000_000;

    /// 可控吊销状态（可按测试需要切换）。
    struct SwitchOracle {
        status: Mutex<RevocationStatus>,
    }

    impl SwitchOracle {
        fn new(status: RevocationStatus) -> Arc<Self> {
            Arc::new(SwitchOracle {
                status: Mutex::new(status),
            })
        }

        fn set(&self, status: RevocationStatus) {
            *self
                .status
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = status;
        }
    }

    impl RevocationOracle for SwitchOracle {
        fn status(&self, _key: &RevocationKey) -> RevocationStatus {
            self.status
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
        }
    }

    fn issuer() -> IssuerSigningKey {
        IssuerSigningKey::from_seed(IssuerId::parse("issuer.test").unwrap(), &[9u8; 32])
    }

    fn device_keys(seed: u8) -> DeviceSecretKeys {
        DeviceSecretKeys::from_key_material(&DeviceKeyMaterial::from_bytes([seed; 64]))
    }

    fn certificate_for(
        issuer: &IssuerSigningKey,
        keys: &DeviceSecretKeys,
        cert_id: &str,
        account: &str,
        issued_at: i64,
        expires_at: i64,
    ) -> DeviceCertificate {
        issue_device_certificate(
            issuer,
            CertId::parse(cert_id).unwrap(),
            AccountId::parse(account).unwrap(),
            &keys.public_keys(),
            issued_at,
            expires_at,
        )
        .unwrap()
    }

    fn adapter(
        keys: DeviceSecretKeys,
        certificate: DeviceCertificate,
        clock_skew_ms: i64,
        oracle: Arc<SwitchOracle>,
        now: i64,
    ) -> IdentityAdapter {
        IdentityAdapter::new(
            keys,
            certificate,
            IdentityAdapterConfig {
                trusted_issuer: issuer().trusted_issuer(),
                clock_skew_ms,
                max_revocation_age_ms: 60_000,
            },
            oracle,
            now,
        )
        .unwrap()
    }

    fn fresh_oracle() -> Arc<SwitchOracle> {
        SwitchOracle::new(RevocationStatus::NotRevoked { checked_at_ms: NOW })
    }

    #[test]
    fn real_certificate_is_verified_and_mapped_to_peer_identity() {
        let issuer = issuer();
        let local_keys = device_keys(1);
        let local_cert = certificate_for(
            &issuer,
            &local_keys,
            "cert-local",
            "account-1",
            NOW - 10_000,
            NOW + 3_600_000,
        );
        let peer_keys = device_keys(2);
        let peer_cert = certificate_for(
            &issuer,
            &peer_keys,
            "cert-peer",
            "account-1",
            NOW - 10_000,
            NOW + 3_600_000,
        );

        let expected_local_node = NodeId::parse(local_keys.node_id().as_str()).unwrap();
        let local = adapter(local_keys, local_cert, 2_500, fresh_oracle(), NOW);
        let peer_bytes = peer_cert.to_json_bytes().unwrap();
        let view = local.verify_peer_certificate(&peer_bytes, NOW).unwrap();

        assert_eq!(view.node_id.to_text(), peer_keys.node_id().as_str());
        assert_eq!(view.issuer_id, "issuer.test");
        assert_eq!(view.account_id, "account-1");
        assert_eq!(view.cert_id, "cert-peer");
        assert_eq!(
            view.signing_public_key,
            peer_keys.public_keys().signing.to_bytes()
        );
        assert_eq!(view.trust, DeviceTrustState::Verified);
        assert_eq!(view.clock_skew_ms, 2_500);
        assert_eq!(view.expires_at_unix_ms, NOW + 3_600_000);
        assert!(view.node_id_matches_keys());
        let local_view = local.local_identity().unwrap();
        assert!(local_view.view.node_id_matches_keys());
        assert_eq!(local.local_account().to_string(), "issuer.test/account-1");
        assert_eq!(local_view.view.node_id, expected_local_node);
    }

    #[test]
    fn skew_is_honored_like_identity_verifier() {
        let issuer = issuer();
        let peer_keys = device_keys(3);
        // 证书签发在「未来」 10 秒：本机时钟慢 10 秒。
        let peer_cert = certificate_for(
            &issuer,
            &peer_keys,
            "cert-future",
            "account-1",
            NOW + 10_000,
            NOW + 3_600_000,
        );
        let peer_bytes = peer_cert.to_json_bytes().unwrap();

        let strict = adapter(
            device_keys(1),
            certificate_for(
                &issuer,
                &device_keys(1),
                "c-strict",
                "account-1",
                NOW - 1_000,
                NOW + 3_600_000,
            ),
            0,
            fresh_oracle(),
            NOW,
        );
        let err = strict
            .verify_peer_certificate(&peer_bytes, NOW)
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::HandshakeExpired);

        let lenient = adapter(
            device_keys(1),
            certificate_for(
                &issuer,
                &device_keys(1),
                "c-lenient",
                "account-1",
                NOW - 1_000,
                NOW + 3_600_000,
            ),
            20_000,
            fresh_oracle(),
            NOW,
        );
        let view = lenient.verify_peer_certificate(&peer_bytes, NOW).unwrap();
        // 与 identity 同口径：skew 只放宽签发起点，PeerIdentity::is_valid_at 也接受该证书。
        assert!(view.is_valid_at(NOW));
        // 到期仍严格：skew 不延长到期时间。
        assert!(!view.is_valid_at(NOW + 3_600_000));
        assert!(view.is_valid_at(NOW + 3_600_000 - 1));
    }

    #[test]
    fn revoked_unknown_and_stale_revocation_are_handled() {
        let issuer = issuer();
        let local_keys = device_keys(1);
        let local_cert = certificate_for(
            &issuer,
            &local_keys,
            "cert-local",
            "account-1",
            NOW - 10_000,
            NOW + 3_600_000,
        );
        let peer_keys = device_keys(4);
        let peer_cert = certificate_for(
            &issuer,
            &peer_keys,
            "cert-peer",
            "account-1",
            NOW - 10_000,
            NOW + 3_600_000,
        );
        let peer_bytes = peer_cert.to_json_bytes().unwrap();
        let oracle = fresh_oracle();
        let local = adapter(local_keys, local_cert, 0, oracle.clone(), NOW);

        // 1) 正常：Verified，且 PeerPolicy 接受同账户。
        let view = local.verify_peer_certificate(&peer_bytes, NOW).unwrap();
        assert_eq!(view.trust, DeviceTrustState::Verified);
        assert!(crate::identity::PeerPolicy::SameAccountOnly
            .accept(&local.local_account(), &view)
            .is_ok());

        // 2) Revoked：返回 trust=Revoked，PeerPolicy 拒绝。
        oracle.set(RevocationStatus::Revoked {
            revoked_at_ms: Some(NOW - 1_000),
            reason: Some("test".to_string()),
        });
        let view = local.verify_peer_certificate(&peer_bytes, NOW).unwrap();
        assert_eq!(view.trust, DeviceTrustState::Revoked);
        assert_eq!(
            crate::identity::PeerPolicy::SameAccountOnly
                .accept(&local.local_account(), &view)
                .unwrap_err()
                .code(),
            ErrorCode::HandshakePeerPolicy
        );

        // 3) Unknown：必须失败（不能当作未吊销）。
        oracle.set(RevocationStatus::Unknown { reason: None });
        let err = local.verify_peer_certificate(&peer_bytes, NOW).unwrap_err();
        assert_eq!(err.code(), ErrorCode::HandshakeCertificate);

        // 4) 观察过期：必须失败。
        oracle.set(RevocationStatus::NotRevoked {
            checked_at_ms: NOW - 60_001,
        });
        let err = local.verify_peer_certificate(&peer_bytes, NOW).unwrap_err();
        assert_eq!(err.code(), ErrorCode::HandshakeCertificate);
    }

    #[test]
    fn blocked_and_shared_trust_are_derived_by_the_adapter() {
        let issuer = issuer();
        let local_keys = device_keys(1);
        let local_cert = certificate_for(
            &issuer,
            &local_keys,
            "cert-local",
            "account-1",
            NOW - 10_000,
            NOW + 3_600_000,
        );
        let peer_keys = device_keys(5);
        let peer_cert = certificate_for(
            &issuer,
            &peer_keys,
            "cert-peer",
            "account-1",
            NOW - 10_000,
            NOW + 3_600_000,
        );
        let peer_bytes = peer_cert.to_json_bytes().unwrap();
        let local = adapter(local_keys, local_cert, 0, fresh_oracle(), NOW);

        let peer_node = NodeId::parse(peer_keys.node_id().as_str()).unwrap();
        local.block_node(peer_node);
        let view = local.verify_peer_certificate(&peer_bytes, NOW).unwrap();
        assert_eq!(view.trust, DeviceTrustState::Blocked);
        assert!(local.unblock_node(peer_node));

        local.share_account(AccountKey::new("issuer.test", "account-1"));
        let view = local.verify_peer_certificate(&peer_bytes, NOW).unwrap();
        assert_eq!(view.trust, DeviceTrustState::Shared);
        assert!(local.unshare_account(AccountKey::new("issuer.test", "account-1")));
        let view = local.verify_peer_certificate(&peer_bytes, NOW).unwrap();
        assert_eq!(view.trust, DeviceTrustState::Verified);
    }

    #[test]
    fn adapter_signs_with_kitx_identity_verifier_and_verifies() {
        let issuer = issuer();
        let local_keys = device_keys(1);
        let local_cert = certificate_for(
            &issuer,
            &local_keys,
            "cert-local",
            "account-1",
            NOW - 10_000,
            NOW + 3_600_000,
        );
        let local = adapter(local_keys, local_cert, 0, fresh_oracle(), NOW);

        let payload = b"transcript-hash-bytes";
        let signature = local.sign(DOMAIN_SESSION_AUTH, payload).unwrap();
        let parsed = Ed25519Signature::from_slice(&signature).unwrap();
        let public_key = local.local_identity().unwrap().view.signing_public_key;
        // 用 kitx-identity 的域分离验证入口反查 —— 说明域前缀只套了一次。
        verify_signature(
            &kitx_identity::Ed25519PublicKey::from_bytes(public_key).unwrap(),
            DOMAIN_SESSION_AUTH,
            payload,
            &parsed,
        )
        .unwrap();
        // 换 payload 必须失败。
        assert!(verify_signature(
            &kitx_identity::Ed25519PublicKey::from_bytes(public_key).unwrap(),
            DOMAIN_SESSION_AUTH,
            b"other",
            &parsed,
        )
        .is_err());
    }

    #[test]
    fn real_software_crypto_handshake_over_loopback_tcp() {
        use crate::clock::Clock;
        use crate::crypto::software::SoftwareCrypto;
        use crate::handshake::{handshake_as_client, handshake_as_server, HandshakeConfig};
        use crate::identity::PeerPolicy;
        use crate::session::{FrameKind, OutFrame};
        use crate::transport::{accept_tcp, bind_tcp, TcpFrameParts};
        use std::net::{Ipv4Addr, SocketAddr};
        use std::time::Duration;

        let now = crate::clock::SystemClock.now_unix_ms();
        let issuer = issuer();
        let clock: Arc<dyn Clock> = Arc::new(crate::clock::SystemClock);

        // 故意把签发时间放在本机时钟稍前（未来 5s），靠 clock_skew_ms=10_000 容忍：
        // 若 PeerIdentity 的 is_valid_at 仍按旧的「now >= issuedAt」判断，握手会误拒合法证书（P1-06）。
        let a_keys = device_keys(11);
        let a_cert = certificate_for(
            &issuer,
            &a_keys,
            "cert-a",
            "account-1",
            now + 5_000,
            now + 3_600_000,
        );
        let b_keys = device_keys(12);
        let b_cert = certificate_for(
            &issuer,
            &b_keys,
            "cert-b",
            "account-1",
            now + 5_000,
            now + 3_600_000,
        );

        // Oracle 的观察时间 = now（两适配器都读完再构造）。
        let oracle: Arc<dyn RevocationOracle + Send + Sync> =
            Arc::new(kitx_identity::MemoryRevocationOracle::new(now));
        let a = IdentityAdapter::new(
            a_keys,
            a_cert,
            IdentityAdapterConfig {
                trusted_issuer: issuer.trusted_issuer(),
                clock_skew_ms: 10_000,
                max_revocation_age_ms: 60_000,
            },
            oracle.clone(),
            now,
        )
        .unwrap();
        let b = IdentityAdapter::new(
            b_keys,
            b_cert,
            IdentityAdapterConfig {
                trusted_issuer: issuer.trusted_issuer(),
                clock_skew_ms: 10_000,
                max_revocation_age_ms: 60_000,
            },
            oracle,
            now,
        )
        .unwrap();

        let crypto: Arc<dyn crate::crypto::CryptoSuite> = Arc::new(SoftwareCrypto::new());
        let config = HandshakeConfig {
            peer_policy: PeerPolicy::SameAccountOnly,
            ..HandshakeConfig::default()
        };

        let listener = bind_tcp(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).unwrap();
        let addr = listener.local_addr().unwrap();
        let server_clock = clock.clone();
        let server_crypto = crypto.clone();
        let server_config = config.clone();
        let server = std::thread::spawn(move || {
            let (connection, _peer) = accept_tcp(&listener, 8192).unwrap();
            handshake_as_server(connection, &b, server_crypto, server_clock, &server_config)
        });

        let parts = TcpFrameParts::connect(addr, Duration::from_secs(5), 8192).unwrap();
        let client =
            handshake_as_client(parts.into_connection(), &a, crypto, clock, &config).unwrap();
        let server = server.join().unwrap().unwrap();
        let mut client_session = client.session;
        let mut server_session = server.session;

        assert_eq!(
            client_session.info().session_id,
            server_session.info().session_id
        );
        assert_eq!(
            client_session.info().transcript_digest,
            server_session.info().transcript_digest
        );
        assert_eq!(
            client_session.info().suite,
            crate::crypto::SuiteId::X25519_CHACHA20POLY1305_SHA256
        );
        assert_eq!(
            client_session.info().peer.node_id,
            server_session.info().local_node_id
        );
        assert_eq!(
            server_session.info().peer.node_id,
            client_session.info().local_node_id
        );
        assert_eq!(client_session.info().peer.trust, DeviceTrustState::Verified);

        // 真实 AEAD 帧往返 + rekey 跨 epoch。
        client_session
            .send(OutFrame::new(
                1,
                FrameKind::Request,
                b"real-handshake".to_vec(),
            ))
            .unwrap();
        let received = server_session.recv().unwrap().unwrap();
        assert_eq!(received.payload, b"real-handshake");
        assert_eq!(client_session.rekey().unwrap(), 1);
        client_session
            .send(OutFrame::new(
                2,
                FrameKind::Response,
                b"after-rekey".to_vec(),
            ))
            .unwrap();
        let received = server_session.recv().unwrap().unwrap();
        assert_eq!(received.payload, b"after-rekey");
    }
}
