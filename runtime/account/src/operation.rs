//! 账户操作信封（07 §5.1）与 `kitx-account-sync/v1` 的签名载荷布局。
//!
//! 与 m3-account-service 的契约（`KitX-Cloud/docs/03-sync-contract.md`）：
//! - JSON 字段顺序固定：`operationId, issuerId, accountId, actorNodeId, sequence, type, target,
//!   payload, baseRevision, signature`；
//! - `sequence` / `baseRevision` 是 **十进制字符串**（KitX Standard 的 UInt64 编码），解析侧不接受数字；
//! - `payload` 必须是对象且不含浮点字面量（由 CAP 校验）；
//! - `signature` 是 Ed25519 64 字节的无填充 base64url；签名域 `kitx.account.operation.v1`，
//!   签名输入为 identity 的统一域前缀 + 本模块的 `signing_payload()` 字节。
//!
//! 本库 **不做密码学**：不验签、不造签；只提供被签名的规范化字节、摘要与指纹。
//! 验签由 CAP 与 identity / session 层负责（部署适配器在调用 `AccountAuthority` 前完成）。

use kitx_standard::json::JsonValue;
use kitx_standard::{kcj, sha256};

use crate::error::ReplicaError;
use crate::ids::{validate_identifier, AccountScope};

/// 账户操作签名域（m3-identity `DOMAIN_ACCOUNT_OPERATION` 的同名字符串）。
pub const OPERATION_SIGNATURE_DOMAIN: &str = "kitx.account.operation.v1";
/// identity 的统一签名上下文前缀（含结尾 NUL）。
pub const SIGNATURE_CONTEXT: &[u8] = b"kitx-signature-v1\0";
/// 账户操作签名载荷布局版本（`u16be(1)`）。
pub const OPERATION_SIGNING_VERSION: u16 = 1;

pub const KIND_DEVICE_RENAME: &str = "Device.Rename";
pub const KIND_DEVICE_PREFERENCE_SET: &str = "Device.Preference.Set";
pub const KIND_ACCOUNT_PREFERENCE_SET: &str = "Account.Preference.Set";
pub const KIND_FAVORITE_ADD: &str = "Favorite.Add";
pub const KIND_FAVORITE_REMOVE: &str = "Favorite.Remove";
pub const KIND_GRANT_CREATE: &str = "Grant.Create";
pub const KIND_GRANT_REVOKE: &str = "Grant.Revoke";
/// CAP 管理面产生的非操作变更 kind：`Device.Revoked`（吊销墓碑）。
pub const KIND_DEVICE_REVOKE: &str = "Device.Revoked";
/// CAP 管理面产生的非操作变更 kind：新设备入账（只出现在 changes，不是可提交操作类型）。
pub const KIND_DEVICE_REGISTERED: &str = "Device.Registered";
/// CAP 管理面产生的非操作变更 kind：证书签发（副本只推进 revision，不改 `AccountSnapshot`）。
pub const KIND_DEVICE_CERTIFICATE_ISSUED: &str = "Device.CertificateIssued";

/// `kitx-account-sync/v1` CAP 本轮接受的操作类型。其余类型 CAP 会回 `rejected/unsupported_type`。
pub const CAP_V1_ACCEPTED_KINDS: [&str; 3] = [
    KIND_DEVICE_RENAME,
    KIND_DEVICE_PREFERENCE_SET,
    KIND_ACCOUNT_PREFERENCE_SET,
];

/// 复制层（副本 / LAP）看到的全部已知操作类型。Favorites / Grant / Device.Revoke 用于按领域合并
/// 与 LAP 待同步日志；CAP v1 尚未接受它们（见 `CAP_V1_ACCEPTED_KINDS`）。
pub const KNOWN_KINDS: [&str; 8] = [
    KIND_DEVICE_RENAME,
    KIND_DEVICE_PREFERENCE_SET,
    KIND_ACCOUNT_PREFERENCE_SET,
    KIND_FAVORITE_ADD,
    KIND_FAVORITE_REMOVE,
    KIND_GRANT_CREATE,
    KIND_GRANT_REVOKE,
    KIND_DEVICE_REVOKE,
];

/// 07 §4：按具体操作确定离线行为。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OfflineClass {
    /// 可本地生效、最终一致：立即叠加到乐观视图，标记 PendingSync。
    Optimistic,
    /// 等待权威确认：离线副本不得把它当已授权的事实（改密、入账、扩权等）。
    AuthorityOnly,
}

pub fn is_known_kind(kind: &str) -> bool {
    KNOWN_KINDS.iter().any(|known| *known == kind)
}

/// 判断某操作类型能否在离线副本上乐观提交。未知类型返回 `None`。
pub fn offline_class(kind: &str) -> Option<OfflineClass> {
    match kind {
        KIND_DEVICE_RENAME
        | KIND_DEVICE_PREFERENCE_SET
        | KIND_ACCOUNT_PREFERENCE_SET
        | KIND_FAVORITE_ADD
        | KIND_FAVORITE_REMOVE
        | KIND_GRANT_REVOKE
        | KIND_DEVICE_REVOKE => Some(OfflineClass::Optimistic),
        // 扩大全局权限（新 Grant）必须由 CAP 权威确认；离线不缓存为已授权。
        KIND_GRANT_CREATE => Some(OfflineClass::AuthorityOnly),
        _ => None,
    }
}

/// 07 §5.1 的账户操作信封。Rust 字段 `kind` 对应 wire 字段 `type`。
#[derive(Clone, Debug, PartialEq)]
pub struct OperationEnvelope {
    pub operation_id: String,
    pub issuer_id: String,
    pub account_id: String,
    pub actor_node_id: String,
    pub sequence: u64,
    pub kind: String,
    pub target: String,
    pub payload: JsonValue,
    pub base_revision: u64,
    pub signature: String,
}

impl OperationEnvelope {
    /// 按字段顺序构造信封（`signature` 由调用方在签名后填入）。
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        scope: &AccountScope,
        operation_id: impl Into<String>,
        actor_node_id: impl Into<String>,
        sequence: u64,
        kind: impl Into<String>,
        target: impl Into<String>,
        payload: JsonValue,
        base_revision: u64,
        signature: impl Into<String>,
    ) -> Self {
        Self {
            operation_id: operation_id.into(),
            issuer_id: scope.issuer_id.clone(),
            account_id: scope.account_id.clone(),
            actor_node_id: actor_node_id.into(),
            sequence,
            kind: kind.into(),
            target: target.into(),
            payload,
            base_revision,
            signature: signature.into(),
        }
    }

    pub fn scope(&self) -> AccountScope {
        AccountScope::new(self.issuer_id.clone(), self.account_id.clone())
    }

    pub fn with_signature(mut self, signature: impl Into<String>) -> Self {
        self.signature = signature.into();
        self
    }

    /// 结构校验：标识非空合法、scope 一致、sequence ≥ 1、payload 是对象。
    /// **不**验证签名（见模块文档的信任边界）。
    pub fn validate_structure(&self, scope: &AccountScope) -> Result<(), ReplicaError> {
        if self.operation_id.is_empty() {
            return Err(ReplicaError::InvalidEnvelope {
                detail: "operationId must not be empty".into(),
            });
        }
        validate_identifier("operationId", &self.operation_id)?;
        validate_identifier("actorNodeId", &self.actor_node_id)?;
        validate_identifier("target", &self.target)?;
        if self.kind.is_empty() {
            return Err(ReplicaError::InvalidEnvelope {
                detail: "type must not be empty".into(),
            });
        }
        if self.sequence == 0 {
            return Err(ReplicaError::InvalidEnvelope {
                detail: "sequence must be >= 1".into(),
            });
        }
        if !self.payload.is_object() {
            return Err(ReplicaError::InvalidPayload {
                detail: "payload must be a JSON object".into(),
            });
        }
        if !scope.matches(&self.issuer_id, &self.account_id) {
            return Err(ReplicaError::ScopeMismatch {
                expected: scope.key(),
                found: self.scope().key(),
            });
        }
        Ok(())
    }

    /// `kitx-account-sync/v1` 规定的被签名字节（不含 identity 的统一域前缀）：
    /// `u16be(1) || lp(operationId) || lp(issuerId) || lp(accountId) || lp(actorNodeId) ||
    ///  u64be(sequence) || lp(type) || lp(target) || u64be(baseRevision) ||
    ///  u32be(len(KCJ(payload-bytes))) || UTF8(KCJ(payload))`
    /// 其中 `lp(s) = u32be(len(UTF8(s))) || UTF8(s)`。
    pub fn signing_payload(&self) -> Result<Vec<u8>, ReplicaError> {
        let canonical_payload =
            kcj::canonicalize(&self.payload).map_err(|error| ReplicaError::InvalidPayload {
                detail: format!("payload is not canonicalizable: {error}"),
            })?;
        let mut out = Vec::new();
        out.extend_from_slice(&OPERATION_SIGNING_VERSION.to_be_bytes());
        push_lp(&mut out, self.operation_id.as_bytes());
        push_lp(&mut out, self.issuer_id.as_bytes());
        push_lp(&mut out, self.account_id.as_bytes());
        push_lp(&mut out, self.actor_node_id.as_bytes());
        out.extend_from_slice(&self.sequence.to_be_bytes());
        push_lp(&mut out, self.kind.as_bytes());
        push_lp(&mut out, self.target.as_bytes());
        out.extend_from_slice(&self.base_revision.to_be_bytes());
        push_lp(&mut out, canonical_payload.as_bytes());
        Ok(out)
    }

    /// identity 的统一签名输入：`b"kitx-signature-v1\0" || u16be(domain.len) || domain || payload`。
    /// 与 `kitx_identity::signing::verify_signature` 的输入一致（本 crate 不依赖 identity）。
    pub fn signing_input(&self) -> Result<Vec<u8>, ReplicaError> {
        let payload = self.signing_payload()?;
        let domain = OPERATION_SIGNATURE_DOMAIN.as_bytes();
        let mut out =
            Vec::with_capacity(SIGNATURE_CONTEXT.len() + 2 + domain.len() + payload.len());
        out.extend_from_slice(SIGNATURE_CONTEXT);
        out.extend_from_slice(&(domain.len() as u16).to_be_bytes());
        out.extend_from_slice(domain);
        out.extend_from_slice(&payload);
        Ok(out)
    }

    /// 内容指纹（hex SHA-256 of `signing_payload()`）：用于同 operationId 异内容检测与去重。
    /// 指纹不含 `signature` 字段：同一操作体换一种签名不应变成另一条操作。
    pub fn fingerprint_hex(&self) -> Result<String, ReplicaError> {
        Ok(sha256::sha256_hex(&self.signing_payload()?))
    }

    /// 固定字段顺序的 JSON 视图（UInt64 编为十进制字符串）。
    pub fn to_json_value(&self) -> JsonValue {
        JsonValue::Object(vec![
            (
                "operationId".to_string(),
                JsonValue::string(self.operation_id.clone()),
            ),
            (
                "issuerId".to_string(),
                JsonValue::string(self.issuer_id.clone()),
            ),
            (
                "accountId".to_string(),
                JsonValue::string(self.account_id.clone()),
            ),
            (
                "actorNodeId".to_string(),
                JsonValue::string(self.actor_node_id.clone()),
            ),
            (
                "sequence".to_string(),
                JsonValue::string(self.sequence.to_string()),
            ),
            ("type".to_string(), JsonValue::string(self.kind.clone())),
            ("target".to_string(), JsonValue::string(self.target.clone())),
            ("payload".to_string(), self.payload.clone()),
            (
                "baseRevision".to_string(),
                JsonValue::string(self.base_revision.to_string()),
            ),
            (
                "signature".to_string(),
                JsonValue::string(self.signature.clone()),
            ),
        ])
    }

    /// 严格解析 wire JSON：UInt64 必须是十进制字符串（不接受数字形态）。
    pub fn from_json_value(value: &JsonValue) -> Result<Self, ReplicaError> {
        let text = |field: &str| -> Result<String, ReplicaError> {
            value
                .lookup(field)
                .and_then(JsonValue::as_str)
                .map(str::to_string)
                .ok_or_else(|| ReplicaError::InvalidEnvelope {
                    detail: format!("field `{field}` must be a string"),
                })
        };
        let payload =
            value
                .lookup("payload")
                .cloned()
                .ok_or_else(|| ReplicaError::InvalidEnvelope {
                    detail: "missing field `payload`".into(),
                })?;
        if !payload.is_object() {
            return Err(ReplicaError::InvalidPayload {
                detail: "payload must be a JSON object".into(),
            });
        }
        Ok(Self {
            operation_id: text("operationId")?,
            issuer_id: text("issuerId")?,
            account_id: text("accountId")?,
            actor_node_id: text("actorNodeId")?,
            sequence: parse_u64_string("sequence", &text("sequence")?)?,
            kind: text("type")?,
            target: text("target")?,
            payload,
            base_revision: parse_u64_string("baseRevision", &text("baseRevision")?)?,
            signature: text("signature")?,
        })
    }
}

/// 解析 wire 上的十进制 u64 字符串；数字形态、正负号、空白一律拒绝。
pub fn parse_u64_string(field: &str, raw: &str) -> Result<u64, ReplicaError> {
    if raw.is_empty() || raw.len() > 20 || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(ReplicaError::InvalidEnvelope {
            detail: format!("field `{field}` must be a decimal u64 string"),
        });
    }
    raw.parse::<u64>()
        .map_err(|_| ReplicaError::InvalidEnvelope {
            detail: format!("field `{field}` is out of u64 range"),
        })
}

fn push_lp(out: &mut Vec<u8>, bytes: &[u8]) {
    // 长度前缀为 u32be；调用方的标识字段都有上界（≤ 256 字符，≤ 1024 字节），不会溢出。
    let len = bytes.len() as u32;
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(bytes);
}

/// 领域标签（wire `changes[].domain` 的可读值）。合并逻辑按 `kind` 分派，不依赖该标签。
pub fn domain_for_kind(kind: &str) -> &'static str {
    match kind {
        KIND_DEVICE_RENAME | KIND_DEVICE_PREFERENCE_SET => "devices",
        KIND_ACCOUNT_PREFERENCE_SET => "account",
        KIND_FAVORITE_ADD | KIND_FAVORITE_REMOVE => "favorites",
        KIND_GRANT_CREATE | KIND_GRANT_REVOKE => "grants",
        KIND_DEVICE_REVOKE | KIND_DEVICE_REGISTERED | KIND_DEVICE_CERTIFICATE_ISSUED => "devices",
        _ => "unknown",
    }
}
