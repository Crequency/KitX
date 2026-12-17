//! 设备注册 / 续期的持有证明（Proof of Possession）。
//!
//! 设备向账户服务提交公钥与持有证明；账户服务验证后再签发 [`crate::DeviceCertificate`]。
//! 这份证明绑定 NodeId、签名公钥、密钥协商公钥与 issuer 给的一次性 challenge。
//!
//! 签名输入（domain = `kitx.device-registration.v1`）：
//! `u16be(1) || lp(nodeId) || lp(signingPublicKey) || lp(keyAgreementPublicKey) || lp(challenge)`，
//! `lp(x) = u32be(len) || bytes`；公钥 / nodeId 用 canonical base64url 的文本字节；
//! `challenge` 是 issuer 提供的原始字节（JSON 里用 base64url 无填充表示）。
//! 外层仍由 crate 套 `kitx-signature-v1\0 || u16be(domain.len) || domain` 前缀。

use serde_json::{Map, Value};

use crate::domain::DOMAIN_DEVICE_REGISTRATION;
use crate::encoding::{base64url_decode, base64url_encode, push_length_prefixed};
use crate::error::{IdentityError, IdentityErrorKind};
use crate::keys::{DeviceSecretKeys, Ed25519PublicKey, Ed25519Signature, KeyAgreementPublicKey};
use crate::node_id::NodeId;
use crate::wire;

/// 持有证明的 schema 版本（写进 payload 的 `u16be` 与 JSON `version`）。
pub const REGISTRATION_PROOF_VERSION: u16 = 1;
/// challenge 的最大长度（字节）；issuer 建议至少 16 字节随机数并一次性使用。
pub const MAX_REGISTRATION_CHALLENGE_LEN: usize = 256;

const REGISTRATION_FIELDS: [&'static str; 6] = [
    "version",
    "nodeId",
    "signingPublicKey",
    "keyAgreementPublicKey",
    "challenge",
    "signature",
];

fn validate_challenge(challenge: &[u8]) -> Result<(), IdentityError> {
    if challenge.is_empty() || challenge.len() > MAX_REGISTRATION_CHALLENGE_LEN {
        return Err(IdentityError::new(
            IdentityErrorKind::InvalidField,
            "registration challenge length must be in 1..=256 bytes",
        ));
    }
    Ok(())
}

/// 设备对 issuer challenge 的持有证明。JSON 里是封闭 6 字段（version + 5 个）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceRegistrationProof {
    pub node_id: NodeId,
    pub signing_public_key: Ed25519PublicKey,
    pub key_agreement_public_key: KeyAgreementPublicKey,
    pub challenge: Vec<u8>,
    pub signature: Ed25519Signature,
}

impl DeviceRegistrationProof {
    /// 由本设备的长期密钥对 issuer challenge 签名，生成持有证明。
    pub fn create(keys: &DeviceSecretKeys, challenge: &[u8]) -> Result<Self, IdentityError> {
        validate_challenge(challenge)?;
        let public = keys.public_keys();
        let mut proof = Self {
            node_id: public.node_id(),
            signing_public_key: public.signing,
            key_agreement_public_key: public.agreement,
            challenge: challenge.to_vec(),
            signature: Ed25519Signature::from_bytes([0u8; 64]),
        };
        let payload = proof.signing_payload()?;
        proof.signature = keys.sign(DOMAIN_DEVICE_REGISTRATION, &payload)?;
        Ok(proof)
    }

    /// 未套域前缀的签名 payload（布局见模块文档）。
    pub fn signing_payload(&self) -> Result<Vec<u8>, IdentityError> {
        validate_challenge(&self.challenge)?;
        let mut payload = Vec::new();
        payload.extend_from_slice(&REGISTRATION_PROOF_VERSION.to_be_bytes());
        push_length_prefixed(&mut payload, self.node_id.as_str().as_bytes());
        push_length_prefixed(
            &mut payload,
            self.signing_public_key.to_base64url().as_bytes(),
        );
        push_length_prefixed(
            &mut payload,
            self.key_agreement_public_key.to_base64url().as_bytes(),
        );
        push_length_prefixed(&mut payload, &self.challenge);
        Ok(payload)
    }

    pub fn signature_input(&self) -> Result<Vec<u8>, IdentityError> {
        crate::encoding::signature_input(DOMAIN_DEVICE_REGISTRATION, &self.signing_payload()?)
    }

    /// 验证：`nodeId == fingerprint(signingPublicKey)` 且签名为该公钥对 payload 的有效 Ed25519 签名。
    /// issuer 侧还必须验证 challenge 未过期、未重用，并把它绑定到目标 accountId。
    pub fn verify(&self) -> Result<(), IdentityError> {
        if !self.node_id.verify_public_key(&self.signing_public_key) {
            return Err(IdentityError::new(
                IdentityErrorKind::NodeIdMismatch,
                "registration proof nodeId is not the fingerprint of signingPublicKey",
            ));
        }
        let payload = self.signing_payload()?;
        crate::signing::verify_signature(
            &self.signing_public_key,
            DOMAIN_DEVICE_REGISTRATION,
            &payload,
            &self.signature,
        )
    }

    pub fn to_json(&self) -> Value {
        let mut object = Map::new();
        object.insert(
            "version".to_owned(),
            Value::from(REGISTRATION_PROOF_VERSION as u64),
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
        object.insert(
            "challenge".to_owned(),
            Value::from(base64url_encode(&self.challenge)),
        );
        object.insert(
            "signature".to_owned(),
            Value::from(self.signature.to_base64url()),
        );
        Value::Object(object)
    }

    pub fn from_json(value: &Value) -> Result<Self, IdentityError> {
        let object = wire::object(value, "device registration proof")?;
        wire::reject_unknown_fields(object, &REGISTRATION_FIELDS, "device registration proof")?;
        let version = wire::required_u64(object, "version", "device registration proof")?;
        if version != u64::from(REGISTRATION_PROOF_VERSION) {
            return Err(IdentityError::new(
                IdentityErrorKind::InvalidField,
                "device registration proof version is not supported",
            ));
        }
        let node_id = NodeId::parse(wire::required_str(
            object,
            "nodeId",
            "device registration proof",
        )?)?;
        let signing_public_key = Ed25519PublicKey::from_base64url(wire::required_str(
            object,
            "signingPublicKey",
            "device registration proof",
        )?)?;
        let key_agreement_public_key = KeyAgreementPublicKey::from_base64url(wire::required_str(
            object,
            "keyAgreementPublicKey",
            "device registration proof",
        )?)?;
        let challenge = base64url_decode(
            wire::required_str(object, "challenge", "device registration proof")?,
            IdentityErrorKind::InvalidField,
            "challenge",
        )?;
        validate_challenge(&challenge)?;
        let signature = Ed25519Signature::from_base64url(wire::required_str(
            object,
            "signature",
            "device registration proof",
        )?)?;
        Ok(Self {
            node_id,
            signing_public_key,
            key_agreement_public_key,
            challenge,
            signature,
        })
    }

    pub fn from_json_slice(bytes: &[u8]) -> Result<Self, IdentityError> {
        let value: Value = serde_json::from_slice(bytes).map_err(|_| {
            IdentityError::new(
                IdentityErrorKind::InvalidField,
                "device registration proof is not valid UTF-8 JSON",
            )
        })?;
        Self::from_json(&value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::DeviceKeyMaterial;

    fn device(fill: u8) -> DeviceSecretKeys {
        DeviceSecretKeys::from_key_material(&DeviceKeyMaterial::from_bytes([fill; 64]))
    }

    #[test]
    fn registration_proof_roundtrips_and_binds_the_challenge() {
        let keys = device(3);
        let proof = DeviceRegistrationProof::create(&keys, b"issuer-challenge-0123456789").unwrap();
        proof.verify().unwrap();
        let value = proof.to_json();
        let parsed = DeviceRegistrationProof::from_json(&value).unwrap();
        assert_eq!(parsed, proof);
        parsed.verify().unwrap();
        assert_eq!(parsed.node_id, keys.node_id());

        let mut changed = proof.clone();
        changed.challenge = b"another-challenge".to_vec();
        assert!(changed.verify().is_err());

        let mut wrong_node = proof.clone();
        wrong_node.node_id = device(4).node_id();
        assert_eq!(
            wrong_node.verify().unwrap_err().kind(),
            IdentityErrorKind::NodeIdMismatch
        );

        assert!(DeviceRegistrationProof::create(&keys, b"").is_err());
        assert!(DeviceRegistrationProof::create(&keys, &[1u8; 257]).is_err());
    }
}
