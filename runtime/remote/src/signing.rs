//! 调用信封签名的抽象与（仅测试/内存模拟用的）**非密码学** 模拟实现。
//!
//! 生产路径：由 m3-identity 的 Ed25519 设备签名密钥实现 `EnvelopeSigner`，
//! 由会话层/证书层按已验证的 `signingPublicKey` 实现 `EnvelopeVerifier`。
//! 签名输入 = `"kitx.remote.envelope.v1\n" || KCJ(unsigned envelope JSON)`；
//! 覆盖 sessionId、transcriptDigest、nonce、deadline、capability、input 等全部字段。
//!
//! ⚠️ `SimulatedSigner` / `SimulatedVerifier` 使用共享密钥的 SHA-256 拼接（不是 HMAC，
//! 更不是签名），仅用于本 crate 的内存双设备模拟与单测；**禁止用于生产**。

use std::collections::HashMap;

use kitx_standard::json::JsonValue;

use crate::error::RemoteError;
use crate::util::{hex_decode, hex_encode, obj, req_str};

pub const ENVELOPE_SIGNING_DOMAIN: &str = "kitx.remote.envelope.v1";
pub const ALGORITHM_SIMULATED: &str = "sim-sha256-mac-insecure";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnvelopeSignature {
    pub algorithm: String,
    pub signer: String,
    pub value: String,
}

impl EnvelopeSignature {
    pub fn to_json(&self) -> JsonValue {
        obj(vec![
            ("algorithm", JsonValue::String(self.algorithm.clone())),
            ("signer", JsonValue::String(self.signer.clone())),
            ("value", JsonValue::String(self.value.clone())),
        ])
    }

    pub fn from_json(value: &JsonValue) -> Result<Self, RemoteError> {
        Ok(Self {
            algorithm: req_str(value, "algorithm")?,
            signer: req_str(value, "signer")?,
            value: req_str(value, "value")?,
        })
    }
}

/// 设备签名密钥（生产由 m3-identity 的 Ed25519 密钥适配；node_id 必须等于设备 NodeId）。
pub trait EnvelopeSigner: Send + Sync {
    fn node_id(&self) -> &str;
    fn algorithm(&self) -> &str;
    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, RemoteError>;
}

/// 依据**会话层已验证**的设备公钥验证信封签名。
///
/// `signing_public_key` 必须来自 `SessionView.peer.signing_public_key`（握手 transcript 已认证），
/// 绝不能来自信封。真实实现见 `identity_bridge::Ed25519EnvelopeVerifier`；
/// `SimulatedVerifier` 仅用于内存模拟（忽略公钥，用预置 secret）。
pub trait EnvelopeVerifier: Send + Sync {
    fn verify(
        &self,
        signer_node_id: &str,
        signing_public_key: &[u8; 32],
        algorithm: &str,
        message: &[u8],
        signature: &[u8],
    ) -> Result<(), RemoteError>;
}

/// 信封签名输入：域分离前缀 + LF + KCJ(去掉 signature 字段的信封)。
pub fn signing_bytes(unsigned: &JsonValue) -> Result<Vec<u8>, RemoteError> {
    let canonical = kitx_standard::kcj::canonicalize(unsigned).map_err(RemoteError::from)?;
    let mut out = Vec::with_capacity(ENVELOPE_SIGNING_DOMAIN.len() + 1 + canonical.len());
    out.extend_from_slice(ENVELOPE_SIGNING_DOMAIN.as_bytes());
    out.push(b'\n');
    out.extend_from_slice(canonical.as_bytes());
    Ok(out)
}

pub fn sign_unsigned(
    signer: &dyn EnvelopeSigner,
    unsigned: &JsonValue,
) -> Result<EnvelopeSignature, RemoteError> {
    let message = signing_bytes(unsigned)?;
    let raw = signer.sign(&message)?;
    Ok(EnvelopeSignature {
        algorithm: signer.algorithm().to_string(),
        signer: signer.node_id().to_string(),
        value: hex_encode(&raw),
    })
}

/// 验证签名，并强制 `signature.signer == expected_signer`（不能凭签名自己“认领”身份）。
pub fn verify_unsigned(
    verifier: &dyn EnvelopeVerifier,
    expected_signer: &str,
    signing_public_key: &[u8; 32],
    unsigned: &JsonValue,
    signature: &Option<EnvelopeSignature>,
) -> Result<(), RemoteError> {
    let Some(signature) = signature.as_ref() else {
        return Err(RemoteError::permission_denied(
            "envelope_signature_missing",
            "remote envelope is missing its signature",
        ));
    };
    if signature.signer != expected_signer {
        return Err(RemoteError::permission_denied(
            "envelope_signer_mismatch",
            "envelope signature signer does not match the authenticated peer",
        ));
    }
    let raw = hex_decode(&signature.value).ok_or_else(|| {
        RemoteError::protocol(
            "invalid_signature_encoding",
            "envelope signature must be lowercase hex",
        )
    })?;
    let message = signing_bytes(unsigned)?;
    verifier.verify(
        expected_signer,
        signing_public_key,
        &signature.algorithm,
        &message,
        &raw,
    )
}

/// ⚠️ 仅内存模拟/单测：共享密钥 + SHA-256 的拼接 MAC 形状，不是密码学签名。
pub struct SimulatedSigner {
    node_id: String,
    secret: Vec<u8>,
}

impl SimulatedSigner {
    pub fn new(node_id: impl Into<String>, secret: impl Into<Vec<u8>>) -> Self {
        Self {
            node_id: node_id.into(),
            secret: secret.into(),
        }
    }
}

impl EnvelopeSigner for SimulatedSigner {
    fn node_id(&self) -> &str {
        &self.node_id
    }

    fn algorithm(&self) -> &str {
        ALGORITHM_SIMULATED
    }

    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, RemoteError> {
        let mut input = Vec::with_capacity(self.secret.len() + message.len());
        input.extend_from_slice(&self.secret);
        input.extend_from_slice(message);
        Ok(kitx_standard::sha256::sha256(&input).to_vec())
    }
}

/// ⚠️ 仅内存模拟/单测：与 `SimulatedSigner` 配套的验证器。
pub struct SimulatedVerifier {
    keys: HashMap<String, Vec<u8>>,
}

impl Default for SimulatedVerifier {
    fn default() -> Self {
        Self::new()
    }
}

impl SimulatedVerifier {
    pub fn new() -> Self {
        Self {
            keys: HashMap::new(),
        }
    }

    pub fn with_key(mut self, node_id: impl Into<String>, secret: impl Into<Vec<u8>>) -> Self {
        self.keys.insert(node_id.into(), secret.into());
        self
    }
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut difference = 0u8;
    for (a, b) in left.iter().zip(right.iter()) {
        difference |= a ^ b;
    }
    difference == 0
}

impl EnvelopeVerifier for SimulatedVerifier {
    fn verify(
        &self,
        signer_node_id: &str,
        _signing_public_key: &[u8; 32],
        algorithm: &str,
        message: &[u8],
        signature: &[u8],
    ) -> Result<(), RemoteError> {
        if algorithm != ALGORITHM_SIMULATED {
            return Err(RemoteError::permission_denied(
                "unsupported_signature_algorithm",
                "the envelope uses an unknown signature algorithm",
            ));
        }
        let Some(secret) = self.keys.get(signer_node_id) else {
            return Err(RemoteError::permission_denied(
                "unknown_signer",
                "no verified signing key is registered for the envelope signer",
            ));
        };
        let mut input = Vec::with_capacity(secret.len() + message.len());
        input.extend_from_slice(secret);
        input.extend_from_slice(message);
        let expected = kitx_standard::sha256::sha256(&input);
        if signature.len() != expected.len() || !constant_time_eq(&expected, signature) {
            return Err(RemoteError::permission_denied(
                "envelope_signature_invalid",
                "remote envelope signature verification failed",
            ));
        }
        Ok(())
    }
}
