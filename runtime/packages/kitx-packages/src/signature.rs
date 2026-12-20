//! KXP v2 包签名：真实 Ed25519 验证（Wave9 / M4 非 AI 方向）。
//!
//! 密码学原语复用 `kitx-identity`（ed25519-dalek 的 `verify_strict`，统一域分离前缀）。
//! 本模块不生成私钥、不提供签名 oracle；只做“显式信任密钥集合 → 验证 manifest 签名”的判定。
//!
//! # Wave9 签名模型（与 M2 结构草案的修正）
//!
//! - `manifest.signatures[]` 只放 `{algorithm:"ed25519", keyId, path}`：**不再**放 `signedDigest`
//!   （放进 manifest 会造成 `digest` 覆盖 `signedDigest` 的自指环）。
//! - 签名 artifact（`path` 指向 `signatures/` 下的 JSON 文件）是 **detached** 的，**不列入 `files[]`**：
//!   `manifestDigest` 覆盖 manifest 全部字段（含签名元数据），但不覆盖签名 artifact 的字节；
//!   否则 `manifestDigest` 覆盖 artifact 哈希、artifact 又包含对 `manifestDigest` 的签名 → 无解自指。
//! - 归档条目集合恰好是 `manifest.json` ∪ `files[]` ∪ `signatures[].path`。
//! - 被签 payload = `manifestDigest` 的 ASCII 文本字节（`sha256:<64 lowercase hex>`）。
//!   签名输入由 `kitx-identity` 套上统一前缀：
//!   `b"kitx-signature-v1\0" || u16be(domain.len()) || domain || manifestDigest`，
//!   其中 `domain = "kitx.package-manifest.v1"`（`KXP_SIGNATURE_DOMAIN`）。
//!
//! # Artifact 结构（`schema = "kitx.package-signature/1"`）
//!
//! ```json
//! {
//!   "schema": "kitx.package-signature/1",
//!   "algorithm": "ed25519",
//!   "keyId": "<same as manifest.signatures[].keyId>",
//!   "signedDigest": "sha256:<same as manifest digest>",
//!   "signature": "<unpadded base64url, exactly 64 bytes>"
//! }
//! ```
//!
//! # 状态（`SignatureReport.status`）
//!
//! - `absent`：没有 `manifest.signatures[]`。
//! - `verified`：至少一条签名由显式受信任 key 验证通过，且**所有**已声明签名都没有 invalid
//!   （其余可以是 unknown key）。`verified=true` 只在这个状态出现。
//! - `invalid`：签名 artifact 结构/元数据不符，或匹配到的受信任 key 验签失败。即使另有一条有效签名，
//!   只要存在 invalid 签名就整体报 invalid（严格）。
//! - `present-unverified`：签名存在但无法确认（没有提供 trusted keys，或所有 keyId 都不在 trusted set）。
//!
//! 信任根**只能由调用方显式传入**（`TrustedKeySet` / `PackageStore::with_trusted_keys` / CLI `--trusted-keys`）。
//! 默认空集 → 任何带签包都是 `present-unverified`，不存在“默认信任所有 key”。

use std::fs;
use std::path::Path;

use kitx_identity::{Ed25519PublicKey, Ed25519Signature};
use kitx_standard::json::{self, JsonValue};

use crate::archive::ArchiveEntry;
use crate::error::PackageError;
use crate::jsonutil::{bool_value, object, string, string_array};
use crate::manifest::PackageManifest;

pub const STATUS_ABSENT: &str = "absent";
pub const STATUS_PRESENT_UNVERIFIED: &str = "present-unverified";
pub const STATUS_INVALID: &str = "invalid";
pub const STATUS_VERIFIED: &str = "verified";

/// `kitx-identity` 的统一签名域（该 crate 的 `signature_input` 会再套 `kitx-signature-v1\0` 前缀）。
pub const KXP_SIGNATURE_DOMAIN: &str = "kitx.package-manifest.v1";

/// 签名 artifact JSON 的 schema。
pub const SIGNATURE_ARTIFACT_SCHEMA: &str = "kitx.package-signature/1";

/// 显式信任密钥文件 JSON 的 schema（`TrustedKeySet::from_json_*`）。
pub const TRUSTED_KEYS_SCHEMA: &str = "kitx.trusted-keys/1";

/// 被签 payload：manifestDigest 的 ASCII 文本字节（`sha256:<64hex>`）。
pub fn signing_payload(manifest_digest: &str) -> &[u8] {
    manifest_digest.as_bytes()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignatureOutcome {
    Verified,
    Invalid,
    UnknownKey,
}

impl SignatureOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            SignatureOutcome::Verified => "verified",
            SignatureOutcome::Invalid => "invalid",
            SignatureOutcome::UnknownKey => "unknown-key",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "verified" => Some(SignatureOutcome::Verified),
            "invalid" => Some(SignatureOutcome::Invalid),
            "unknown-key" => Some(SignatureOutcome::UnknownKey),
            _ => None,
        }
    }
}

/// 单条签名的验证证据（JSON: keyId / artifact / outcome / reason?）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignatureEvidence {
    pub key_id: String,
    pub artifact: String,
    pub outcome: SignatureOutcome,
    pub reason: Option<String>,
}

impl SignatureEvidence {
    pub fn to_json_value(&self) -> JsonValue {
        let mut fields: Vec<(&str, JsonValue)> = vec![
            ("keyId", string(self.key_id.clone())),
            ("artifact", string(self.artifact.clone())),
            ("outcome", string(self.outcome.as_str())),
        ];
        if let Some(reason) = &self.reason {
            fields.push(("reason", string(reason.clone())));
        }
        object(fields)
    }

    /// 解析安装回执 / JSON 中的 evidence；错误 reason 固定为 receipt_invalid。
    pub fn from_json_value(value: &JsonValue) -> Result<Self, PackageError> {
        let key_id = value
            .lookup("keyId")
            .and_then(|item| item.as_str())
            .ok_or_else(|| {
                PackageError::invalid("receipt_invalid", "signature evidence keyId is missing")
            })?
            .to_string();
        let artifact = value
            .lookup("artifact")
            .and_then(|item| item.as_str())
            .ok_or_else(|| {
                PackageError::invalid("receipt_invalid", "signature evidence artifact is missing")
            })?
            .to_string();
        let outcome_text = value
            .lookup("outcome")
            .and_then(|item| item.as_str())
            .ok_or_else(|| {
                PackageError::invalid("receipt_invalid", "signature evidence outcome is missing")
            })?;
        let outcome = SignatureOutcome::parse(outcome_text).ok_or_else(|| {
            PackageError::invalid("receipt_invalid", "signature evidence outcome is invalid")
        })?;
        let reason = value
            .lookup("reason")
            .and_then(|item| item.as_str())
            .map(|text| text.to_string());
        Ok(SignatureEvidence {
            key_id,
            artifact,
            outcome,
            reason,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedKey {
    pub key_id: String,
    pub public_key: Ed25519PublicKey,
}

/// 显式信任密钥集合。空集 = 不信任任何 key（不会默认信任）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrustedKeySet {
    keys: Vec<TrustedKey>,
}

fn validate_key_id(key_id: &str) -> Result<(), PackageError> {
    let length = key_id.chars().count();
    if length < 1 || length > 128 {
        return Err(PackageError::invalid(
            "trusted_key_invalid",
            "trusted key id length must be in 1..=128",
        ));
    }
    Ok(())
}

impl TrustedKeySet {
    pub fn new() -> Self {
        TrustedKeySet { keys: Vec::new() }
    }

    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    pub fn len(&self) -> usize {
        self.keys.len()
    }

    pub fn keys(&self) -> &[TrustedKey] {
        &self.keys
    }

    pub fn get(&self, key_id: &str) -> Option<&TrustedKey> {
        self.keys.iter().find(|key| key.key_id == key_id)
    }

    /// 添加一个受信任 key；重复 keyId 拒绝（避免同一 keyId 指向两把公钥的歧义）。
    pub fn insert(
        &mut self,
        key_id: impl Into<String>,
        public_key: Ed25519PublicKey,
    ) -> Result<(), PackageError> {
        let key_id = key_id.into();
        validate_key_id(&key_id)?;
        if self.get(&key_id).is_some() {
            return Err(PackageError::invalid(
                "trusted_key_duplicate",
                "trusted key id is duplicated",
            ));
        }
        self.keys.push(TrustedKey { key_id, public_key });
        Ok(())
    }

    pub fn with_key(
        mut self,
        key_id: impl Into<String>,
        public_key: Ed25519PublicKey,
    ) -> Result<Self, PackageError> {
        self.insert(key_id, public_key)?;
        Ok(self)
    }

    /// 解析 `kitx.trusted-keys/1` JSON 文档：
    /// `{ "schema": "kitx.trusted-keys/1", "keys": [{ "keyId": "...", "algorithm": "ed25519",
    ///    "publicKey": "<unpadded base64url 32-byte Ed25519 public key>" }] }`。
    pub fn from_json_value(doc: &JsonValue) -> Result<Self, PackageError> {
        if doc.as_object().is_none() {
            return Err(PackageError::invalid(
                "trusted_keys_invalid",
                "trusted keys document must be a JSON object",
            ));
        }
        let schema = doc
            .lookup("schema")
            .and_then(|item| item.as_str())
            .ok_or_else(|| {
                PackageError::invalid("trusted_keys_invalid", "trusted keys schema is missing")
            })?;
        if schema != TRUSTED_KEYS_SCHEMA {
            return Err(PackageError::invalid(
                "trusted_keys_invalid",
                "trusted keys schema is not kitx.trusted-keys/1",
            ));
        }
        let array = doc
            .lookup("keys")
            .and_then(|item| item.as_array())
            .ok_or_else(|| {
                PackageError::invalid("trusted_keys_invalid", "trusted keys array is missing")
            })?;
        let mut set = TrustedKeySet::new();
        for item in array {
            if item.as_object().is_none() {
                return Err(PackageError::invalid(
                    "trusted_keys_invalid",
                    "trusted key entry must be an object",
                ));
            }
            let key_id = item
                .lookup("keyId")
                .and_then(|value| value.as_str())
                .ok_or_else(|| {
                    PackageError::invalid(
                        "trusted_keys_invalid",
                        "trusted key entry keyId is missing",
                    )
                })?;
            let algorithm = item
                .lookup("algorithm")
                .and_then(|value| value.as_str())
                .ok_or_else(|| {
                    PackageError::invalid(
                        "trusted_keys_invalid",
                        "trusted key entry algorithm is missing",
                    )
                })?;
            if algorithm != "ed25519" {
                return Err(PackageError::invalid(
                    "trusted_keys_invalid",
                    "trusted key algorithm must be ed25519",
                ));
            }
            let public_text = item
                .lookup("publicKey")
                .and_then(|value| value.as_str())
                .ok_or_else(|| {
                    PackageError::invalid(
                        "trusted_keys_invalid",
                        "trusted key entry publicKey is missing",
                    )
                })?;
            let public_key = Ed25519PublicKey::from_base64url(public_text).map_err(|error| {
                PackageError::invalid(
                    "trusted_keys_invalid",
                    format!("invalid trusted public key: {}", error.message()),
                )
            })?;
            set.insert(key_id, public_key)?;
        }
        Ok(set)
    }

    pub fn from_json_str(text: &str) -> Result<Self, PackageError> {
        let doc = json::parse_json(text).map_err(|_| {
            PackageError::invalid(
                "trusted_keys_invalid",
                "trusted keys document is not valid JSON",
            )
        })?;
        Self::from_json_value(&doc)
    }

    pub fn from_file(path: &Path) -> Result<Self, PackageError> {
        let text = fs::read_to_string(path)?;
        Self::from_json_str(&text)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignatureReport {
    /// `absent` | `verified` | `invalid` | `present-unverified`。
    pub status: String,
    /// 只有 `status == "verified"` 才为 true。
    pub verified: bool,
    /// 声明的签名 artifact 路径（相对包根，已排序去重）。
    pub artifacts: Vec<String>,
    /// 验证通过时命中的受信任 keyId（严格模式：有 invalid 签名时整体 invalid，此时为 None）。
    pub key_id: Option<String>,
    /// 每条已声明签名的验证证据。
    pub evidence: Vec<SignatureEvidence>,
    /// 非 verified 状态的机器可读汇总原因（如 `no_trusted_keys` / `signature_invalid`）。
    pub reason: Option<String>,
}

impl SignatureReport {
    pub fn absent() -> Self {
        SignatureReport {
            status: STATUS_ABSENT.to_string(),
            verified: false,
            artifacts: Vec::new(),
            key_id: None,
            evidence: Vec::new(),
            reason: None,
        }
    }

    pub fn is_verified(&self) -> bool {
        self.verified
    }

    pub fn to_json_value(&self) -> JsonValue {
        let mut fields: Vec<(&str, JsonValue)> = vec![
            ("status", string(self.status.clone())),
            ("verified", bool_value(self.verified)),
            ("artifacts", string_array(&self.artifacts)),
            (
                "evidence",
                JsonValue::Array(
                    self.evidence
                        .iter()
                        .map(|item| item.to_json_value())
                        .collect(),
                ),
            ),
        ];
        if let Some(key_id) = &self.key_id {
            fields.push(("keyId", string(key_id.clone())));
        }
        if let Some(reason) = &self.reason {
            fields.push(("reason", string(reason.clone())));
        }
        object(fields)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignaturePolicy {
    /// 默认：未签名 / 未验证 / invalid 的包仍可安装，但签名报告如实记录状态。
    AllowUnsigned,
    /// 要求密码学验签通过（`SignatureReport.verified == true`）；否则 `lifecycle.package_signature_required` 拒装。
    RequireSignature,
}

impl Default for SignaturePolicy {
    fn default() -> Self {
        SignaturePolicy::AllowUnsigned
    }
}

/// Wave9 起 Ed25519 验签已实现（复用 `kitx-identity`）。
pub fn ed25519_verification_implemented() -> bool {
    true
}

struct SignatureArtifact {
    algorithm: String,
    key_id: String,
    signed_digest: String,
    signature: Ed25519Signature,
}

fn parse_signature_artifact(bytes: &[u8]) -> Result<SignatureArtifact, &'static str> {
    let text = std::str::from_utf8(bytes).map_err(|_| "artifact_not_utf8")?;
    let doc = json::parse_json(text).map_err(|_| "artifact_invalid_json")?;
    if doc.as_object().is_none() {
        return Err("artifact_invalid_json");
    }
    let schema = doc
        .lookup("schema")
        .and_then(|value| value.as_str())
        .ok_or("artifact_schema")?;
    if schema != SIGNATURE_ARTIFACT_SCHEMA {
        return Err("artifact_schema");
    }
    let algorithm = doc
        .lookup("algorithm")
        .and_then(|value| value.as_str())
        .ok_or("artifact_algorithm")?;
    if algorithm != "ed25519" {
        return Err("artifact_algorithm");
    }
    let key_id = doc
        .lookup("keyId")
        .and_then(|value| value.as_str())
        .ok_or("artifact_key_id")?;
    if key_id.is_empty() || key_id.chars().count() > 128 {
        return Err("artifact_key_id");
    }
    let signed_digest = doc
        .lookup("signedDigest")
        .and_then(|value| value.as_str())
        .ok_or("artifact_signed_digest")?;
    let signature_text = doc
        .lookup("signature")
        .and_then(|value| value.as_str())
        .ok_or("artifact_signature")?;
    let signature = Ed25519Signature::from_base64url(signature_text)
        .map_err(|_| "artifact_signature_encoding")?;
    Ok(SignatureArtifact {
        algorithm: algorithm.to_string(),
        key_id: key_id.to_string(),
        signed_digest: signed_digest.to_string(),
        signature,
    })
}

fn evidence(
    key_id: &str,
    artifact: &str,
    outcome: SignatureOutcome,
    reason: Option<&str>,
) -> SignatureEvidence {
    SignatureEvidence {
        key_id: key_id.to_string(),
        artifact: artifact.to_string(),
        outcome,
        reason: reason.map(|text| text.to_string()),
    }
}

/// 用显式 trusted key set 验证 `manifest.signatures[]` 指向的 detached artifact。
///
/// 不修改输入、不写盘。返回的报告是纯函数结果；调用方（`PackageStore`）据此执行 SignaturePolicy。
pub fn verify_package_signatures(
    manifest: &PackageManifest,
    entries: &[ArchiveEntry],
    trusted_keys: &TrustedKeySet,
) -> SignatureReport {
    let mut artifacts: Vec<String> = Vec::new();
    for signature in &manifest.signatures {
        if !artifacts.iter().any(|item| item == &signature.path) {
            artifacts.push(signature.path.clone());
        }
    }
    artifacts.sort();

    if manifest.signatures.is_empty() {
        return SignatureReport::absent();
    }

    let mut evidence_items: Vec<SignatureEvidence> = Vec::new();
    let mut first_invalid_reason: Option<String> = None;
    let mut first_verified_key: Option<String> = None;

    for signature in &manifest.signatures {
        let artifact = match entries.iter().find(|entry| entry.path == signature.path) {
            Some(entry) => entry,
            None => {
                evidence_items.push(evidence(
                    &signature.key_id,
                    &signature.path,
                    SignatureOutcome::Invalid,
                    Some("artifact_missing"),
                ));
                if first_invalid_reason.is_none() {
                    first_invalid_reason = Some("artifact_missing".to_string());
                }
                continue;
            }
        };
        let parsed = match parse_signature_artifact(&artifact.bytes) {
            Ok(value) => value,
            Err(reason) => {
                evidence_items.push(evidence(
                    &signature.key_id,
                    &signature.path,
                    SignatureOutcome::Invalid,
                    Some(reason),
                ));
                if first_invalid_reason.is_none() {
                    first_invalid_reason = Some(reason.to_string());
                }
                continue;
            }
        };
        if parsed.algorithm != signature.algorithm
            || parsed.key_id != signature.key_id
            || parsed.signed_digest != manifest.digest
        {
            evidence_items.push(evidence(
                &signature.key_id,
                &signature.path,
                SignatureOutcome::Invalid,
                Some("artifact_metadata_mismatch"),
            ));
            if first_invalid_reason.is_none() {
                first_invalid_reason = Some("artifact_metadata_mismatch".to_string());
            }
            continue;
        }
        let Some(trusted) = trusted_keys.get(&signature.key_id) else {
            evidence_items.push(evidence(
                &signature.key_id,
                &signature.path,
                SignatureOutcome::UnknownKey,
                Some("unknown_key"),
            ));
            continue;
        };
        match trusted.public_key.verify(
            KXP_SIGNATURE_DOMAIN,
            signing_payload(&manifest.digest),
            &parsed.signature,
        ) {
            Ok(()) => {
                evidence_items.push(evidence(
                    &signature.key_id,
                    &signature.path,
                    SignatureOutcome::Verified,
                    None,
                ));
                if first_verified_key.is_none() {
                    first_verified_key = Some(signature.key_id.clone());
                }
            }
            Err(_) => {
                evidence_items.push(evidence(
                    &signature.key_id,
                    &signature.path,
                    SignatureOutcome::Invalid,
                    Some("signature_invalid"),
                ));
                if first_invalid_reason.is_none() {
                    first_invalid_reason = Some("signature_invalid".to_string());
                }
            }
        }
    }

    if let Some(reason) = first_invalid_reason {
        return SignatureReport {
            status: STATUS_INVALID.to_string(),
            verified: false,
            artifacts,
            key_id: None,
            evidence: evidence_items,
            reason: Some(reason),
        };
    }
    if let Some(key_id) = first_verified_key {
        return SignatureReport {
            status: STATUS_VERIFIED.to_string(),
            verified: true,
            artifacts,
            key_id: Some(key_id),
            evidence: evidence_items,
            reason: None,
        };
    }
    let reason = if trusted_keys.is_empty() {
        "no_trusted_keys"
    } else {
        "unknown_key"
    };
    SignatureReport {
        status: STATUS_PRESENT_UNVERIFIED.to_string(),
        verified: false,
        artifacts,
        key_id: None,
        evidence: evidence_items,
        reason: Some(reason.to_string()),
    }
}
