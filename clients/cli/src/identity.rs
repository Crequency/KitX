//! CLI 的监听身份装载：identity bundle JSON 或仅 loopback 的临时测试身份。
//!
//! identity bundle 形状（CLI 自用，非 standard）：
//! {
//!   "issuerId": "issuer.kitx.test",
//!   "issuerRootPublicKey": "<base64url 32B>",
//!   "keyMaterial": "<base64url 64B DeviceKeyMaterial>",
//!   "certificate": { ...DeviceCertificate JSON... },
//!   "clockSkewMs": 5000,
//!   "maxRevocationAgeMs": 300000
//! }
//!
//! M3 第三轮起唯一 IdentityProvider 是 kitx_network::IdentityAdapter；
//! 信封签名器 / 会话期信任检查（SessionTrustCheck）都复用同一个 adapter 与同一个 revocation oracle。
//! M3 第四轮（R3P1-01）：oracle 是 RefreshableRevocationOracle（CAP /v1/revocations 刷新），
//! 非 loopback 的 identity-file 必须显式提供 RevocationSource；loopback 临时身份保持 local-fresh。

use std::path::Path;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use kitx_identity::{
    issue_device_certificate, verify_device_certificate, AccountId, CertId, DeviceCertificate,
    DeviceKeyMaterial, DeviceSecretKeys, Ed25519PublicKey, IssuerId, IssuerSigningKey,
    RevocationOracle, TrustedIssuer,
};
use kitx_network::{
    IdentityAdapter, IdentityAdapterConfig, IdentityProvider, LocalIdentity, PeerIdentity,
    PeerPolicy,
};
use kitx_standard::json::{parse_json, JsonValue};

use crate::revocation::{RefreshableRevocationOracle, RevocationSource};

pub struct ListenerIdentity {
    /// 本机 NodeId（43 字符 base64url）。
    pub node_id: String,
    /// 唯一网络身份（KSH-1 握手 IdentityProvider + 信封签名器来源）。
    pub adapter: Arc<IdentityAdapter>,
    /// 可刷新吊销 oracle（与 IdentityAdapter / IdentityAdapterTrustCheck 共用同一个 Arc）。
    pub oracle: Arc<RefreshableRevocationOracle>,
    pub max_revocation_age_ms: i64,
}

/// 把 IdentityAdapter 的 verify_peer_certificate 包一层：**仅在签发者验签 / 有效期 /
/// NodeId 绑定全部通过（verify_device_certificate 成功）后**才学习 certId→nodeId/account
/// 映射，让 CAP 的 kind=device / account 吊销条目也能命中 oracle.status(issuer, certId)。
///
/// P0 回归（R4）：不得用未认证的 parsed 字段学习——否则攻击者可用同 issuerId+certId 的
/// 垃圾证书覆盖映射，让被吊销设备绕过后续 Call 的 IdentityAdapterTrustCheck。
pub struct LearningIdentityProvider {
    adapter: Arc<IdentityAdapter>,
    oracle: Arc<RefreshableRevocationOracle>,
}

impl LearningIdentityProvider {
    pub fn new(adapter: Arc<IdentityAdapter>, oracle: Arc<RefreshableRevocationOracle>) -> Self {
        Self { adapter, oracle }
    }
}

impl IdentityProvider for LearningIdentityProvider {
    fn local_identity(&self) -> kitx_network::Result<LocalIdentity> {
        self.adapter.local_identity()
    }

    fn sign(&self, domain: &str, payload: &[u8]) -> kitx_network::Result<Vec<u8>> {
        self.adapter.sign(domain, payload)
    }

    fn verify_peer_certificate(
        &self,
        certificate: &[u8],
        now_unix_ms: i64,
    ) -> kitx_network::Result<PeerIdentity> {
        if let Ok(parsed) = DeviceCertificate::from_json_slice(certificate) {
            // P0：先 Cryptographic verify（issuer 根签名、有效期、nodeId==公钥指纹），
            // 成功拿到 VerifiedDevice 之后才写共享 cert→node/account 映射；
            // 伪造/过期/篡改的证书在 verify_device_certificate 就失败，不触碰 oracle。
            // 之后 adapter.verify_peer_certificate 会再次验证并调用 check_revocation，
            // 此时刚学的映射已生效，被吊销设备的握手会被直接拒绝。
            if verify_device_certificate(
                &parsed,
                self.adapter.trusted_issuer(),
                now_unix_ms,
                self.adapter.clock_skew_ms(),
            )
            .is_ok()
            {
                self.oracle.learn_certificate(
                    parsed.issuer_id.as_str(),
                    parsed.cert_id.as_str(),
                    parsed.node_id.as_str(),
                    parsed.account_id.as_str(),
                );
            }
        }
        self.adapter
            .verify_peer_certificate(certificate, now_unix_ms)
    }
}

pub fn load_identity_file(
    path: &Path,
    revocation_source: Option<Arc<dyn RevocationSource>>,
) -> Result<ListenerIdentity, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| format!("cannot read identity file: {error}"))?;
    let value =
        parse_json(&text).map_err(|error| format!("identity file is not valid JSON: {error}"))?;
    let issuer_id_text = required_str(&value, "issuerId")?;
    let issuer_id =
        IssuerId::parse(issuer_id_text).map_err(|error| format!("issuerId: {error}"))?;
    let root_text = required_str(&value, "issuerRootPublicKey")?;
    let root_key = Ed25519PublicKey::from_base64url(root_text)
        .map_err(|error| format!("issuerRootPublicKey: {error}"))?;
    let trusted = TrustedIssuer::new(issuer_id, root_key);

    let material_text = required_str(&value, "keyMaterial")?;
    let material_bytes = kitx_network::b64::decode(material_text)
        .map_err(|error| format!("keyMaterial is not base64url: {error}"))?;
    let material = DeviceKeyMaterial::try_from_slice(&material_bytes)
        .map_err(|error| format!("keyMaterial: {error}"))?;
    let keys = DeviceSecretKeys::from_key_material(&material);

    let certificate_value = value
        .lookup("certificate")
        .ok_or_else(|| "identity file missing certificate".to_string())?;
    let certificate_bytes = kitx_standard::json::to_json_string(certificate_value).into_bytes();
    let certificate = DeviceCertificate::from_json_slice(&certificate_bytes)
        .map_err(|error| format!("certificate: {error}"))?;

    let clock_skew_ms = value
        .lookup("clockSkewMs")
        .and_then(JsonValue::as_integer)
        .unwrap_or(5_000) as i64;
    let max_revocation_age_ms = value
        .lookup("maxRevocationAgeMs")
        .and_then(JsonValue::as_integer)
        .unwrap_or(300_000) as i64;
    let now = now_unix_ms();
    build_listener_identity(
        trusted,
        keys,
        certificate,
        clock_skew_ms,
        max_revocation_age_ms,
        revocation_source,
        now,
    )
}

/// 仅装载**离线账户操作签名**所需材料（不构建网络 adapter、不刷新吊销、不联网）。
pub struct AccountOperationSigner {
    pub issuer_id: String,
    pub account_id: String,
    pub node_id: String,
    pub keys: DeviceSecretKeys,
}

impl AccountOperationSigner {
    /// 用设备 Ed25519 私钥签 `kitx.account.operation.v1` 载荷（返回无填充 base64url 签名）。
    pub fn sign_operation(
        &self,
        envelope: &kitx_account::OperationEnvelope,
    ) -> Result<String, String> {
        let payload = envelope
            .signing_payload()
            .map_err(|error| format!("operation signing payload: {error}"))?;
        let signature = self
            .keys
            .sign(kitx_identity::DOMAIN_ACCOUNT_OPERATION, &payload)
            .map_err(|error| format!("sign account operation: {error}"))?;
        Ok(signature.to_base64url())
    }
}

/// 从 identity bundle（与 `--identity-file` 同格式）读取 keyMaterial + certificate，
/// 供 `kitx account rename` 离线签名使用。不联网、不检查吊销（CAP 在 sync 时验签 + 吊销）。
pub fn load_account_operation_signer(path: &Path) -> Result<AccountOperationSigner, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| format!("cannot read identity file: {error}"))?;
    let value =
        parse_json(&text).map_err(|error| format!("identity file is not valid JSON: {error}"))?;
    let issuer_id = required_str(&value, "issuerId")?.to_string();
    let material_text = required_str(&value, "keyMaterial")?;
    let material_bytes = kitx_network::b64::decode(material_text)
        .map_err(|error| format!("keyMaterial is not base64url: {error}"))?;
    let material = DeviceKeyMaterial::try_from_slice(&material_bytes)
        .map_err(|error| format!("keyMaterial: {error}"))?;
    let keys = DeviceSecretKeys::from_key_material(&material);
    let certificate_value = value
        .lookup("certificate")
        .ok_or_else(|| "identity file missing certificate".to_string())?;
    let certificate_bytes = kitx_standard::json::to_json_string(certificate_value).into_bytes();
    let certificate = DeviceCertificate::from_json_slice(&certificate_bytes)
        .map_err(|error| format!("certificate: {error}"))?;
    let node_id = keys.node_id().as_str().to_string();
    if certificate.node_id.as_str() != node_id {
        return Err("identity certificate nodeId does not match keyMaterial".to_string());
    }
    Ok(AccountOperationSigner {
        issuer_id,
        account_id: certificate.account_id.as_str().to_string(),
        node_id,
        keys,
    })
}

fn build_listener_identity(
    trusted: TrustedIssuer,
    keys: DeviceSecretKeys,
    certificate: DeviceCertificate,
    clock_skew_ms: i64,
    max_revocation_age_ms: i64,
    revocation_source: Option<Arc<dyn RevocationSource>>,
    now: i64,
) -> Result<ListenerIdentity, String> {
    let oracle = match revocation_source {
        Some(source) => {
            // P1：HttpRevocationSource 用同一个 pinned TrustedIssuer 验签 + 校 issuerId。
            let oracle = RefreshableRevocationOracle::with_source_and_trust(
                source,
                max_revocation_age_ms,
                now,
                trusted.clone(),
            );
            oracle
                .refresh(now)
                .map_err(|error| format!("revocation refresh failed: {error}"))?;
            oracle
        }
        None => RefreshableRevocationOracle::local_fresh(now),
    };
    let revocation: Arc<dyn RevocationOracle + Send + Sync> = oracle.clone();
    let config = IdentityAdapterConfig {
        trusted_issuer: trusted,
        clock_skew_ms,
        max_revocation_age_ms,
    };
    let adapter = IdentityAdapter::new(keys, certificate, config, revocation, now)
        .map_err(|error| format!("identity adapter: {error}"))?;
    let adapter = Arc::new(adapter);
    let local = adapter
        .local_identity()
        .map_err(|error| format!("identity local view: {error}"))?;
    let node_id = local.view.node_id.to_text();
    Ok(ListenerIdentity {
        node_id,
        adapter,
        oracle,
        max_revocation_age_ms,
    })
}

fn required_str<'a>(value: &'a JsonValue, key: &str) -> Result<&'a str, String> {
    value
        .lookup(key)
        .and_then(JsonValue::as_str)
        .ok_or_else(|| format!("identity file missing string field {key}"))
}

/// **仅限 loopback 测试**：进程内临时签发一个自用的 issuer 与设备证书。
/// 不是生产身份；重启即变；issuer 种子只用于本机 smoke。无外部吊销源（local-fresh）。
pub fn ephemeral_loopback_identity(label: &str) -> Result<ListenerIdentity, String> {
    let now = now_unix_ms();
    let issuer_id =
        IssuerId::parse("kitx.local.test").map_err(|error| format!("ephemeral issuer: {error}"))?;
    let issuer = IssuerSigningKey::from_seed(issuer_id.clone(), &ephemeral_seed(label));
    let trusted = issuer.trusted_issuer();
    let account_id = AccountId::parse("acct-local-test")
        .map_err(|error| format!("ephemeral account: {error}"))?;
    let keys = DeviceSecretKeys::generate().map_err(|error| format!("ephemeral keys: {error}"))?;
    let cert_id = CertId::parse(&format!("cert-ephemeral-{now}"))
        .map_err(|error| format!("ephemeral cert id: {error}"))?;
    let certificate = issue_device_certificate(
        &issuer,
        cert_id,
        account_id,
        &keys.public_keys(),
        now - 60_000,
        now + 3_600_000,
    )
    .map_err(|error| format!("ephemeral certificate: {error}"))?;
    build_listener_identity(trusted, keys, certificate, 5_000, 300_000, None, now)
}

fn ephemeral_seed(label: &str) -> [u8; 32] {
    let mut seed = [0x5Au8; 32];
    for (index, byte) in label.bytes().enumerate() {
        seed[index % 32] = seed[index % 32].wrapping_mul(31).wrapping_add(byte);
    }
    seed
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

/// --peer-policy 的取值：same-account（默认） / same-or-shared / any-verified。
pub fn parse_peer_policy(text: &str) -> Option<PeerPolicy> {
    match text {
        "same-account" | "same_account" | "SameAccountOnly" => Some(PeerPolicy::SameAccountOnly),
        "same-or-shared" | "same_or_shared" | "SameOrShared" => Some(PeerPolicy::SameOrShared),
        "any-verified" | "any_verified" | "AnyVerified" => Some(PeerPolicy::AnyVerified),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::revocation::{RevocationEntry, RevocationPage, RevocationSource};
    use kitx_identity::{RevocationKey, RevocationStatus};
    use std::sync::Mutex;

    struct DeviceRevocationSource {
        issuer: String,
        revoked: Mutex<Vec<String>>,
        seq: Mutex<u64>,
        updated_at_ms: Mutex<i64>,
    }

    impl RevocationSource for DeviceRevocationSource {
        fn fetch(
            &self,
            _since: Option<u64>,
            _trust: Option<&TrustedIssuer>,
        ) -> Result<RevocationPage, String> {
            let nodes = self.revoked.lock().unwrap().clone();
            let entries = nodes
                .into_iter()
                .enumerate()
                .map(|(index, node)| RevocationEntry {
                    serial: index as u64 + 1,
                    kind: "device".to_string(),
                    subject_id: node,
                    account_id: "acct-device-test".to_string(),
                    revoked_at_ms: 1_000,
                    reason: "device revoked".to_string(),
                    revoked_by: None,
                })
                .collect();
            Ok(RevocationPage {
                issuer_id: Some(self.issuer.clone()),
                seq: Some(*self.seq.lock().unwrap()),
                updated_at_ms: *self.updated_at_ms.lock().unwrap(),
                entries,
            })
        }
    }

    /// P0 回归（R4）：未认证（签名无效）的证书不得污染 certId→nodeId 映射。
    #[test]
    fn unverified_certificate_cannot_pollute_device_revocation_mapping() {
        let now = now_unix_ms();
        let issuer_id = IssuerId::parse("issuer.kitx.test").unwrap();
        let issuer = IssuerSigningKey::from_seed(issuer_id, &[0x77u8; 32]);
        let account = AccountId::parse("acct-device-test").unwrap();
        let keys = DeviceSecretKeys::generate().unwrap();
        let cert_id = CertId::parse("cert-victim-device").unwrap();
        let certificate = issue_device_certificate(
            &issuer,
            cert_id.clone(),
            account,
            &keys.public_keys(),
            now - 60_000,
            now + 3_600_000,
        )
        .unwrap();
        let source = Arc::new(DeviceRevocationSource {
            issuer: "issuer.kitx.test".to_string(),
            revoked: Mutex::new(Vec::new()),
            seq: Mutex::new(1),
            updated_at_ms: Mutex::new(now),
        });
        let source_dyn: Arc<dyn RevocationSource> = source.clone();
        let identity = build_listener_identity(
            issuer.trusted_issuer(),
            keys,
            certificate.clone(),
            5_000,
            300_000,
            Some(source_dyn),
            now,
        )
        .unwrap();
        let oracle = Arc::clone(&identity.oracle);
        let provider =
            LearningIdentityProvider::new(Arc::clone(&identity.adapter), Arc::clone(&oracle));

        // 1) 合法证书通过验证：此时才学会 certId → nodeId 映射。
        let legit_bytes = certificate.to_json_bytes().unwrap();
        provider
            .verify_peer_certificate(&legit_bytes, now)
            .expect("legit device certificate verifies");

        // 2) CAP 吊销该 device（kind=device，subjectId=nodeId）。
        source
            .revoked
            .lock()
            .unwrap()
            .push(identity.node_id.clone());
        *source.seq.lock().unwrap() = 2;
        oracle.refresh(now).unwrap();
        let key = RevocationKey {
            issuer_id: IssuerId::parse("issuer.kitx.test").unwrap(),
            cert_id: cert_id.clone(),
        };
        assert!(matches!(
            oracle.status_at(&key, now),
            RevocationStatus::Revoked { .. }
        ));

        // 3) 攻击者提交同一 issuerId+certId、不同 nodeId 的垃圾证书（签名不再有效）。
        let attacker_keys = DeviceSecretKeys::generate().unwrap();
        let attacker_node = attacker_keys.node_id();
        let legit_text = String::from_utf8(legit_bytes.clone()).unwrap();
        assert!(legit_text.contains(identity.node_id.as_str()));
        let attacker_text = legit_text.replace(identity.node_id.as_str(), attacker_node.as_str());
        assert_ne!(attacker_text, legit_text);
        let result = provider.verify_peer_certificate(attacker_text.as_bytes(), now);
        assert!(result.is_err(), "forged certificate must not verify");

        // 4) 映射未被污染：D 仍被判 Revoked。
        assert!(
            matches!(
                oracle.status_at(&key, now),
                RevocationStatus::Revoked { .. }
            ),
            "device revocation must survive the unverified-certificate attack"
        );
    }
}
