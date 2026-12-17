//! DeviceCertificate：账户 issuer 签发的设备证书模型、签名、验证与吊销检查。
//!
//! ## 签名覆盖的字节（v1）
//!
//! `payload = u16be(1) || lp(certId) || lp(issuerId) || lp(accountId) || lp(nodeId)`
//! `       || lp(signingPublicKey) || lp(keyAgreementPublicKey) || i64be(issuedAt) || i64be(expiresAt)`
//!
//! - `lp(x) = u32be(len(x)) || UTF-8(x)`；
//! - `nodeId` / 公钥文本均为 canonical 无填充 base64url 的 ASCII 字节；
//! - 签名输入 = `kitx-signature-v1\0 || u16be(domain.len) || domain || payload`，
//!   `domain = kitx.device-certificate.v1`；
//! - 签名 = issuer 根 Ed25519 私钥对上述输入的 64 字节签名。
//!
//! JSON 只是传输外壳：验签从解码后的字段重建上述 payload，不依赖 JSON 序列化顺序；
//! 但 JSON 必须是封闭对象（10 个字段，未知字段拒绝）。

use std::collections::BTreeMap;

use serde_json::{Map, Value};

use crate::account::{AccountId, AccountScope, CertId, IssuerId, IssuerSigningKey, TrustedIssuer};
use crate::domain::DOMAIN_DEVICE_CERTIFICATE;
use crate::encoding::{push_length_prefixed, signature_input};
use crate::error::{IdentityError, IdentityErrorKind};
use crate::keys::{DevicePublicKeys, Ed25519PublicKey, Ed25519Signature, KeyAgreementPublicKey};
use crate::node_id::NodeId;
use crate::wire;

/// 当前 DeviceCertificate 的 schema 版本（写进 JSON 的 `version` 并受签名覆盖）。
pub const CERTIFICATE_VERSION: u16 = 1;

const CERTIFICATE_FIELDS: [&'static str; 10] = [
    "version",
    "certId",
    "issuerId",
    "accountId",
    "nodeId",
    "signingPublicKey",
    "keyAgreementPublicKey",
    "issuedAt",
    "expiresAt",
    "signature",
];

fn encode_certificate_body(
    cert_id: &str,
    issuer_id: &str,
    account_id: &str,
    node_id: &str,
    signing_public_key: &str,
    key_agreement_public_key: &str,
    issued_at_ms: i64,
    expires_at_ms: i64,
) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend_from_slice(&CERTIFICATE_VERSION.to_be_bytes());
    push_length_prefixed(&mut payload, cert_id.as_bytes());
    push_length_prefixed(&mut payload, issuer_id.as_bytes());
    push_length_prefixed(&mut payload, account_id.as_bytes());
    push_length_prefixed(&mut payload, node_id.as_bytes());
    push_length_prefixed(&mut payload, signing_public_key.as_bytes());
    push_length_prefixed(&mut payload, key_agreement_public_key.as_bytes());
    payload.extend_from_slice(&issued_at_ms.to_be_bytes());
    payload.extend_from_slice(&expires_at_ms.to_be_bytes());
    payload
}

/// 待签发的证书正文（尚无 signature）。字段公开以便构造与测试；签名前 `sign` 会校验。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceCertificateDraft {
    pub cert_id: CertId,
    pub issuer_id: IssuerId,
    pub account_id: AccountId,
    pub node_id: NodeId,
    pub signing_public_key: Ed25519PublicKey,
    pub key_agreement_public_key: KeyAgreementPublicKey,
    pub issued_at_ms: i64,
    pub expires_at_ms: i64,
}

impl DeviceCertificateDraft {
    /// 由公钥推定 nodeId，避免调用方手工填错。
    pub fn new(
        cert_id: CertId,
        issuer_id: IssuerId,
        account_id: AccountId,
        keys: &DevicePublicKeys,
        issued_at_ms: i64,
        expires_at_ms: i64,
    ) -> Self {
        Self {
            cert_id,
            issuer_id,
            account_id,
            node_id: keys.node_id(),
            signing_public_key: keys.signing,
            key_agreement_public_key: keys.agreement,
            issued_at_ms,
            expires_at_ms,
        }
    }

    /// 语义校验：`nodeId == fingerprint(signingPublicKey)` 且 `issuedAt < expiresAt`。
    pub fn validate(&self) -> Result<(), IdentityError> {
        if NodeId::from_public_key(&self.signing_public_key) != self.node_id {
            return Err(IdentityError::new(
                IdentityErrorKind::NodeIdMismatch,
                "certificate nodeId is not the fingerprint of signingPublicKey",
            ));
        }
        if self.issued_at_ms >= self.expires_at_ms {
            return Err(IdentityError::new(
                IdentityErrorKind::InvalidValidityWindow,
                "certificate requires issuedAt < expiresAt",
            ));
        }
        Ok(())
    }

    /// 证书签名 payload（尚未套 `kitx-signature-v1` 前缀）。
    pub fn signing_payload(&self) -> Vec<u8> {
        encode_certificate_body(
            self.cert_id.as_str(),
            self.issuer_id.as_str(),
            self.account_id.as_str(),
            self.node_id.as_str(),
            &self.signing_public_key.to_base64url(),
            &self.key_agreement_public_key.to_base64url(),
            self.issued_at_ms,
            self.expires_at_ms,
        )
    }

    /// 完整签名输入（含域前缀）。
    pub fn signature_input(&self) -> Result<Vec<u8>, IdentityError> {
        signature_input(DOMAIN_DEVICE_CERTIFICATE, &self.signing_payload())
    }

    /// 用 issuer 根密钥签名。要求 `issuer.issuer_id() == self.issuer_id`；否则 `IssuerMismatch`。
    pub fn sign(self, issuer: &IssuerSigningKey) -> Result<DeviceCertificate, IdentityError> {
        if issuer.issuer_id() != &self.issuer_id {
            return Err(IdentityError::new(
                IdentityErrorKind::IssuerMismatch,
                "issuer signing key belongs to a different issuerId than the certificate",
            ));
        }
        self.validate()?;
        let payload = self.signing_payload();
        let signature = issuer.sign(DOMAIN_DEVICE_CERTIFICATE, &payload)?;
        Ok(DeviceCertificate {
            cert_id: self.cert_id,
            issuer_id: self.issuer_id,
            account_id: self.account_id,
            node_id: self.node_id,
            signing_public_key: self.signing_public_key,
            key_agreement_public_key: self.key_agreement_public_key,
            issued_at_ms: self.issued_at_ms,
            expires_at_ms: self.expires_at_ms,
            signature,
        })
    }
}

/// 账户 issuer 针对一台设备签发的证书（含 issuer 签名）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceCertificate {
    pub cert_id: CertId,
    pub issuer_id: IssuerId,
    pub account_id: AccountId,
    pub node_id: NodeId,
    pub signing_public_key: Ed25519PublicKey,
    pub key_agreement_public_key: KeyAgreementPublicKey,
    pub issued_at_ms: i64,
    pub expires_at_ms: i64,
    pub signature: Ed25519Signature,
}

impl DeviceCertificate {
    /// `(issuerId, accountId)`，accountId 只在 issuer 内有意义。
    pub fn scope(&self) -> AccountScope {
        AccountScope::new(self.issuer_id.clone(), self.account_id.clone())
    }

    /// 同账户判定：issuer 与 account 两个字段都必须相等。
    pub fn belongs_to_scope(&self, scope: &AccountScope) -> bool {
        self.issuer_id == scope.issuer_id && self.account_id == scope.account_id
    }

    pub fn validate_node_id(&self) -> Result<(), IdentityError> {
        if NodeId::from_public_key(&self.signing_public_key) != self.node_id {
            return Err(IdentityError::new(
                IdentityErrorKind::NodeIdMismatch,
                "certificate nodeId is not the fingerprint of signingPublicKey",
            ));
        }
        Ok(())
    }

    pub fn validate_times(&self) -> Result<(), IdentityError> {
        if self.issued_at_ms >= self.expires_at_ms {
            return Err(IdentityError::new(
                IdentityErrorKind::InvalidValidityWindow,
                "certificate requires issuedAt < expiresAt",
            ));
        }
        Ok(())
    }

    pub fn signing_payload(&self) -> Vec<u8> {
        encode_certificate_body(
            self.cert_id.as_str(),
            self.issuer_id.as_str(),
            self.account_id.as_str(),
            self.node_id.as_str(),
            &self.signing_public_key.to_base64url(),
            &self.key_agreement_public_key.to_base64url(),
            self.issued_at_ms,
            self.expires_at_ms,
        )
    }

    pub fn signature_input(&self) -> Result<Vec<u8>, IdentityError> {
        signature_input(DOMAIN_DEVICE_CERTIFICATE, &self.signing_payload())
    }

    /// 只校验 issuer 根 Ed25519 签名（不查有效期、不查吊销）。
    pub fn verify_signature(
        &self,
        issuer_public_key: &Ed25519PublicKey,
    ) -> Result<(), IdentityError> {
        let payload = self.signing_payload();
        crate::signing::verify_signature(
            issuer_public_key,
            DOMAIN_DEVICE_CERTIFICATE,
            &payload,
            &self.signature,
        )
    }

    /// 等价于 [`verify_device_certificate`]。
    pub fn verify(
        &self,
        trusted_issuer: &TrustedIssuer,
        now_ms: i64,
        clock_skew_ms: i64,
    ) -> Result<VerifiedDevice, IdentityError> {
        verify_device_certificate(self, trusted_issuer, now_ms, clock_skew_ms)
    }

    /// wire JSON：封闭 10 字段、camelCase；`issuedAt` / `expiresAt` 为 i64 epoch 毫秒数字。
    pub fn to_json(&self) -> Value {
        let mut object = Map::new();
        object.insert(
            "version".to_owned(),
            Value::from(CERTIFICATE_VERSION as u64),
        );
        object.insert("certId".to_owned(), Value::from(self.cert_id.as_str()));
        object.insert("issuerId".to_owned(), Value::from(self.issuer_id.as_str()));
        object.insert(
            "accountId".to_owned(),
            Value::from(self.account_id.as_str()),
        );
        object.insert("nodeId".to_owned(), Value::from(self.node_id.as_str()));
        object.insert(
            "signingPublicKey".to_owned(),
            Value::from(self.signing_public_key.to_base64url()),
        );
        object.insert(
            "keyAgreementPublicKey".to_owned(),
            Value::from(self.key_agreement_public_key.to_base64url()),
        );
        object.insert("issuedAt".to_owned(), Value::from(self.issued_at_ms));
        object.insert("expiresAt".to_owned(), Value::from(self.expires_at_ms));
        object.insert(
            "signature".to_owned(),
            Value::from(self.signature.to_base64url()),
        );
        Value::Object(object)
    }

    /// 从 JSON 值解码字段（不验签；之后必须调用 [`verify_device_certificate`]）。
    pub fn from_json(value: &Value) -> Result<Self, IdentityError> {
        let object = wire::object(value, "device certificate")?;
        wire::reject_unknown_fields(object, &CERTIFICATE_FIELDS, "device certificate")?;
        let version = wire::required_u64(object, "version", "device certificate")?;
        if version != u64::from(CERTIFICATE_VERSION) {
            return Err(IdentityError::new(
                IdentityErrorKind::InvalidCertificateVersion,
                "device certificate version is not supported",
            ));
        }
        let cert_id = CertId::parse(wire::required_str(object, "certId", "device certificate")?)?;
        let issuer_id = IssuerId::parse(wire::required_str(
            object,
            "issuerId",
            "device certificate",
        )?)?;
        let account_id = AccountId::parse(wire::required_str(
            object,
            "accountId",
            "device certificate",
        )?)?;
        let node_id = NodeId::parse(wire::required_str(object, "nodeId", "device certificate")?)?;
        let signing_public_key = Ed25519PublicKey::from_base64url(wire::required_str(
            object,
            "signingPublicKey",
            "device certificate",
        )?)?;
        let key_agreement_public_key = KeyAgreementPublicKey::from_base64url(wire::required_str(
            object,
            "keyAgreementPublicKey",
            "device certificate",
        )?)?;
        let issued_at_ms = wire::required_i64(object, "issuedAt", "device certificate")?;
        let expires_at_ms = wire::required_i64(object, "expiresAt", "device certificate")?;
        let signature = Ed25519Signature::from_base64url(wire::required_str(
            object,
            "signature",
            "device certificate",
        )?)?;
        Ok(Self {
            cert_id,
            issuer_id,
            account_id,
            node_id,
            signing_public_key,
            key_agreement_public_key,
            issued_at_ms,
            expires_at_ms,
            signature,
        })
    }

    pub fn from_json_slice(bytes: &[u8]) -> Result<Self, IdentityError> {
        let value: Value = serde_json::from_slice(bytes).map_err(|_| {
            IdentityError::new(
                IdentityErrorKind::InvalidField,
                "device certificate is not valid UTF-8 JSON",
            )
        })?;
        Self::from_json(&value)
    }

    /// 确定性紧凑 JSON 字节（字段顺序稳定，便于放进握手 transcript 做哈希）。
    pub fn to_json_bytes(&self) -> Result<Vec<u8>, IdentityError> {
        serde_json::to_vec(&self.to_json()).map_err(|_| {
            IdentityError::new(
                IdentityErrorKind::InvalidField,
                "failed to serialize device certificate",
            )
        })
    }

    /// 吊销表键：`(issuerId, certId)`，issuer 限定避免跨实例同名 certId 冲突。
    pub fn revocation_key(&self) -> RevocationKey {
        RevocationKey {
            issuer_id: self.issuer_id.clone(),
            cert_id: self.cert_id.clone(),
        }
    }
}

/// 验证通过后的设备视图。字段私有：只能由 [`verify_device_certificate`] 产生。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedDevice {
    cert_id: CertId,
    scope: AccountScope,
    node_id: NodeId,
    signing_public_key: Ed25519PublicKey,
    key_agreement_public_key: KeyAgreementPublicKey,
    issued_at_ms: i64,
    expires_at_ms: i64,
    verified_at_ms: i64,
}

impl VerifiedDevice {
    pub fn cert_id(&self) -> &CertId {
        &self.cert_id
    }
    pub fn scope(&self) -> &AccountScope {
        &self.scope
    }
    pub fn issuer_id(&self) -> &IssuerId {
        &self.scope.issuer_id
    }
    pub fn account_id(&self) -> &AccountId {
        &self.scope.account_id
    }
    pub fn node_id(&self) -> &NodeId {
        &self.node_id
    }
    pub fn signing_public_key(&self) -> &Ed25519PublicKey {
        &self.signing_public_key
    }
    pub fn key_agreement_public_key(&self) -> &KeyAgreementPublicKey {
        &self.key_agreement_public_key
    }
    pub fn public_keys(&self) -> DevicePublicKeys {
        DevicePublicKeys::new(self.signing_public_key, self.key_agreement_public_key)
    }
    pub fn issued_at_ms(&self) -> i64 {
        self.issued_at_ms
    }
    pub fn expires_at_ms(&self) -> i64 {
        self.expires_at_ms
    }
    pub fn verified_at_ms(&self) -> i64 {
        self.verified_at_ms
    }
    pub fn is_same_account(&self, scope: &AccountScope) -> bool {
        &self.scope == scope
    }
    pub fn is_expired_at(&self, now_ms: i64) -> bool {
        now_ms >= self.expires_at_ms
    }
}

/// 校验证书并返回已验证视图。
///
/// 顺序：clock_skew 参数合法性 → issuerId 与 pin 的 `TrustedIssuer` 一致 →
/// `nodeId == fingerprint(signingPublicKey)` → `issuedAt < expiresAt` → issuer 根签名 → 有效期。
///
/// 有效期是半开区间 `[issuedAt, expiresAt)`：
/// - 允许 `now_ms + clock_skew_ms >= issuedAt`（容忍设备时钟略慢）；
/// - 到期严格 `now_ms < expiresAt`（clock_skew **不延长**到期）；
/// - `clock_skew_ms < 0` 返回 `InvalidField`。
///
/// 本函数**不做吊销检查**；需要时调用 [`check_revocation`] 或
/// [`verify_device_certificate_with_revocation`]。
pub fn verify_device_certificate(
    cert: &DeviceCertificate,
    trusted_issuer: &TrustedIssuer,
    now_ms: i64,
    clock_skew_ms: i64,
) -> Result<VerifiedDevice, IdentityError> {
    if clock_skew_ms < 0 {
        return Err(IdentityError::new(
            IdentityErrorKind::InvalidField,
            "clock_skew_ms must not be negative",
        ));
    }
    if cert.issuer_id != trusted_issuer.issuer_id {
        return Err(IdentityError::new(
            IdentityErrorKind::IssuerMismatch,
            "device certificate issuerId is not the pinned issuer",
        ));
    }
    cert.validate_node_id()?;
    cert.validate_times()?;
    cert.verify_signature(&trusted_issuer.root_public_key)?;
    let now = i128::from(now_ms);
    let skew = i128::from(clock_skew_ms);
    let issued = i128::from(cert.issued_at_ms);
    let expires = i128::from(cert.expires_at_ms);
    if now + skew < issued {
        return Err(IdentityError::new(
            IdentityErrorKind::CertificateNotYetValid,
            "device certificate is not valid yet",
        ));
    }
    if now >= expires {
        return Err(IdentityError::new(
            IdentityErrorKind::CertificateExpired,
            "device certificate has expired",
        ));
    }
    Ok(VerifiedDevice {
        cert_id: cert.cert_id.clone(),
        scope: cert.scope(),
        node_id: cert.node_id.clone(),
        signing_public_key: cert.signing_public_key,
        key_agreement_public_key: cert.key_agreement_public_key,
        issued_at_ms: cert.issued_at_ms,
        expires_at_ms: cert.expires_at_ms,
        verified_at_ms: now_ms,
    })
}

/// 验证书 + 吊销新鲜度检查的一站式入口（先用 `verify_device_certificate`，再 `check_revocation`）。
pub fn verify_device_certificate_with_revocation(
    cert: &DeviceCertificate,
    trusted_issuer: &TrustedIssuer,
    now_ms: i64,
    clock_skew_ms: i64,
    oracle: &dyn RevocationOracle,
    max_revocation_age_ms: i64,
) -> Result<VerifiedDevice, IdentityError> {
    let verified = verify_device_certificate(cert, trusted_issuer, now_ms, clock_skew_ms)?;
    check_revocation(cert, oracle, now_ms, max_revocation_age_ms)?;
    Ok(verified)
}

/// 构造并签发一张证书的便捷函数（`issuer_id` 取自 issuer 密钥）。
pub fn issue_device_certificate(
    issuer: &IssuerSigningKey,
    cert_id: CertId,
    account_id: AccountId,
    keys: &DevicePublicKeys,
    issued_at_ms: i64,
    expires_at_ms: i64,
) -> Result<DeviceCertificate, IdentityError> {
    DeviceCertificateDraft::new(
        cert_id,
        issuer.issuer_id().clone(),
        account_id,
        keys,
        issued_at_ms,
        expires_at_ms,
    )
    .sign(issuer)
}

/// 吊销表的 issuer 限定键。
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RevocationKey {
    pub issuer_id: IssuerId,
    pub cert_id: CertId,
}

/// 吊销权威（账户服务 / 其本地缓存 / 测试列表）返回的状态。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RevocationStatus {
    /// 截至 `checked_at_ms`（Unix ms）未见吊销。`checked_at_ms` 太旧会被 `check_revocation` 拒绝。
    NotRevoked { checked_at_ms: i64 },
    /// 已知被吊销；无论 `checked_at_ms` 是否新鲜都不得继续信任（吊销是单调事实）。
    Revoked {
        revoked_at_ms: Option<i64>,
        reason: Option<String>,
    },
    /// 当前无法给出可信结论（网络不可达、缓存未建立等）。
    Unknown { reason: Option<String> },
}

/// 吊销状态来源。实现必须按 `(issuerId, certId)` 查询，不能只按 certId。
pub trait RevocationOracle {
    fn status(&self, key: &RevocationKey) -> RevocationStatus;
}

/// `check_revocation` 成功时的观察结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RevocationObservation {
    pub checked_at_ms: i64,
}

/// 检查证书吊销状态的新鲜度。
///
/// - `NotRevoked { checked_at_ms }`：要求 `checked_at_ms <= now_ms` 且
///   `now_ms - checked_at_ms <= max_revocation_age_ms`，否则 `RevocationStale`；
/// - `Revoked`：任何时间都返回 `CertificateRevoked`；
/// - `Unknown`：返回 `RevocationUnknown`；
/// - `max_revocation_age_ms < 0`：`InvalidField`。
///
/// 离线普通操作可以**不调用**本函数，仅按证书有效期；07 §4 的敏感操作必须调用并要求足够新鲜。
pub fn check_revocation(
    cert: &DeviceCertificate,
    oracle: &dyn RevocationOracle,
    now_ms: i64,
    max_revocation_age_ms: i64,
) -> Result<RevocationObservation, IdentityError> {
    if max_revocation_age_ms < 0 {
        return Err(IdentityError::new(
            IdentityErrorKind::InvalidField,
            "max_revocation_age_ms must not be negative",
        ));
    }
    match oracle.status(&cert.revocation_key()) {
        RevocationStatus::NotRevoked { checked_at_ms } => {
            if checked_at_ms > now_ms {
                return Err(IdentityError::new(
                    IdentityErrorKind::RevocationStale,
                    "revocation observation is from the future",
                ));
            }
            if i128::from(now_ms) - i128::from(checked_at_ms) > i128::from(max_revocation_age_ms) {
                return Err(IdentityError::new(
                    IdentityErrorKind::RevocationStale,
                    "revocation observation is older than max_revocation_age_ms",
                ));
            }
            Ok(RevocationObservation { checked_at_ms })
        }
        RevocationStatus::Revoked {
            revoked_at_ms,
            reason,
        } => {
            let message = match (revoked_at_ms, reason) {
                (Some(at), Some(reason)) => {
                    format!("device certificate was revoked at {at} ms: {reason}")
                }
                (Some(at), None) => format!("device certificate was revoked at {at} ms"),
                (None, Some(reason)) => format!("device certificate is revoked: {reason}"),
                (None, None) => "device certificate is revoked".to_owned(),
            };
            Err(IdentityError::new(
                IdentityErrorKind::CertificateRevoked,
                message,
            ))
        }
        RevocationStatus::Unknown { reason } => {
            let message = reason.unwrap_or_else(|| "revocation status is unknown".to_owned());
            Err(IdentityError::new(
                IdentityErrorKind::RevocationUnknown,
                message,
            ))
        }
    }
}

/// 内存吊销表（测试 / 本地缓存的最简实现）。`checked_at_ms` 是这份快照的观察时间。
#[derive(Clone, Debug)]
pub struct MemoryRevocationOracle {
    checked_at_ms: i64,
    entries: BTreeMap<RevocationKey, (Option<i64>, Option<String>)>,
}

impl MemoryRevocationOracle {
    pub fn new(checked_at_ms: i64) -> Self {
        Self {
            checked_at_ms,
            entries: BTreeMap::new(),
        }
    }

    pub fn checked_at_ms(&self) -> i64 {
        self.checked_at_ms
    }

    pub fn revoke(
        &mut self,
        key: RevocationKey,
        revoked_at_ms: Option<i64>,
        reason: Option<String>,
    ) {
        self.entries.insert(key, (revoked_at_ms, reason));
    }

    pub fn is_revoked(&self, key: &RevocationKey) -> bool {
        self.entries.contains_key(key)
    }
}

impl RevocationOracle for MemoryRevocationOracle {
    fn status(&self, key: &RevocationKey) -> RevocationStatus {
        match self.entries.get(key) {
            Some((revoked_at_ms, reason)) => RevocationStatus::Revoked {
                revoked_at_ms: *revoked_at_ms,
                reason: reason.clone(),
            },
            None => RevocationStatus::NotRevoked {
                checked_at_ms: self.checked_at_ms,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::{DeviceKeyMaterial, DeviceSecretKeys};

    fn device(fill: u8) -> DeviceSecretKeys {
        DeviceSecretKeys::from_key_material(&DeviceKeyMaterial::from_bytes([fill; 64]))
    }

    fn issuer() -> (IssuerSigningKey, IssuerId) {
        let issuer_id = IssuerId::parse("kitx.test.issuer").unwrap();
        let key = IssuerSigningKey::from_seed(issuer_id.clone(), &[9u8; 32]);
        (key, issuer_id)
    }

    fn sample() -> (DeviceCertificate, TrustedIssuer) {
        let (issuer_key, issuer_id) = issuer();
        let keys = device(1).public_keys();
        let cert = issue_device_certificate(
            &issuer_key,
            CertId::parse("cert-1").unwrap(),
            AccountId::parse("account-001").unwrap(),
            &keys,
            1_000,
            2_000,
        )
        .unwrap();
        (cert, issuer_key.trusted_issuer())
    }

    #[test]
    fn certificate_json_roundtrip_and_closed_fields() {
        let (cert, trust) = sample();
        let value = cert.to_json();
        let parsed = DeviceCertificate::from_json(&value).unwrap();
        assert_eq!(parsed, cert);
        let bytes = cert.to_json_bytes().unwrap();
        assert_eq!(DeviceCertificate::from_json_slice(&bytes).unwrap(), cert);
        verify_device_certificate(&parsed, &trust, 1_500, 0).unwrap();

        let mut unknown = value.clone();
        unknown
            .as_object_mut()
            .unwrap()
            .insert("extra".to_owned(), Value::from(true));
        assert!(DeviceCertificate::from_json(&unknown).is_err());
        let mut wrong_version = value.clone();
        wrong_version
            .as_object_mut()
            .unwrap()
            .insert("version".to_owned(), Value::from(2));
        assert_eq!(
            DeviceCertificate::from_json(&wrong_version)
                .unwrap_err()
                .kind(),
            IdentityErrorKind::InvalidCertificateVersion
        );
        let mut missing = value.clone();
        missing.as_object_mut().unwrap().remove("signature");
        assert!(DeviceCertificate::from_json(&missing).is_err());
    }
}
