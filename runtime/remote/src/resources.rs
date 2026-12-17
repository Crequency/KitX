//! 资源（ResourceRef）JSON 适配、owner 端字节存储与分块读取帧。
//!
//! - `ResourceRef` 直接使用 `kitx_governance::ResourceRef`（与 Grant 引擎同一类型）；
//!   wire 形状遵循 standard/spec/08：revision/size 为十进制字符串，时间为 RFC3339 UTC。
//! - `ResourceBytes` 是内存存储：`ResourceStore` 管发布/过期/撤销/租约元数据，
//!   字节在同一个表的旁路；读取前做 governance read_check 并重算 SHA-256。
//! - 分块读取每帧都有独立签名、nonce、deadline，并由目标 Node 的 governance
//!   Authorizer 逐帧授权（`kitx.tmpfs.read@1`，资源模式 `resource:<owner>`），
//!   字节数计入 Grant.maxBytes 与父范围 remaining_bytes。任何一帧失败都不返回半截内容。

use std::collections::HashMap;
use std::sync::RwLock;

use kitx_governance::{
    ResourceKey, ResourceOwner, ResourceRef, ResourceStore, StorageHint, StorageKind,
};
use kitx_standard::json::JsonValue;

use crate::envelope::REMOTE_PROTOCOL_VERSION;
use crate::error::RemoteError;
use crate::signing::{
    sign_unsigned, verify_unsigned, EnvelopeSignature, EnvelopeSigner, EnvelopeVerifier,
};
use crate::util::{
    base64url_decode, base64url_encode, format_rfc3339_utc, obj, opt_str, parse_rfc3339_utc,
    req_bool, req_str, req_u64, sha256_digest, u64_json,
};

/// governance `ResourceRef` → standard/spec/08 wire JSON（camelCase）。
pub fn resource_ref_to_json(reference: &ResourceRef) -> JsonValue {
    let mut pairs: Vec<(&str, JsonValue)> = vec![
        (
            "owner",
            obj(vec![
                (
                    "account",
                    JsonValue::String(reference.owner.account.clone()),
                ),
                ("device", JsonValue::String(reference.owner.device.clone())),
            ]),
        ),
        ("fileId", JsonValue::String(reference.file_id.clone())),
        (
            "revision",
            JsonValue::String(reference.revision.to_string()),
        ),
        ("digest", JsonValue::String(reference.digest.clone())),
        ("size", JsonValue::String(reference.size.to_string())),
        ("mediaType", JsonValue::String(reference.media_type.clone())),
        ("immutable", JsonValue::Bool(reference.immutable)),
        (
            "uploadedAt",
            JsonValue::String(format_rfc3339_utc(reference.uploaded_at)),
        ),
    ];
    if let Some(expires_at) = reference.expires_at {
        pairs.push((
            "expiresAt",
            JsonValue::String(format_rfc3339_utc(expires_at)),
        ));
    }
    if let Some(storage) = &reference.storage {
        pairs.push((
            "storage",
            obj(vec![
                ("kind", JsonValue::String(storage.kind.as_str().to_string())),
                ("id", JsonValue::String(storage.id.clone())),
            ]),
        ));
    }
    obj(pairs)
}

/// standard/spec/08 wire JSON → governance `ResourceRef`（并执行 validate）。
pub fn resource_ref_from_json(value: &JsonValue) -> Result<ResourceRef, RemoteError> {
    let owner_value = value
        .lookup("owner")
        .ok_or_else(|| RemoteError::invalid_argument("resourceRef is missing `owner`"))?;
    let owner = ResourceOwner::new(
        req_str(owner_value, "account")?,
        req_str(owner_value, "device")?,
    );
    let revision_text = req_str(value, "revision")?;
    let revision = revision_text.parse::<u64>().map_err(|_| {
        RemoteError::invalid_argument("resourceRef.revision must be a UInt64 decimal string")
    })?;
    let size_text = req_str(value, "size")?;
    let size = size_text.parse::<u64>().map_err(|_| {
        RemoteError::invalid_argument("resourceRef.size must be a UInt64 decimal string")
    })?;
    let uploaded_text = req_str(value, "uploadedAt")?;
    let uploaded_at = parse_rfc3339_utc(&uploaded_text).ok_or_else(|| {
        RemoteError::invalid_argument("resourceRef.uploadedAt is not RFC3339 UTC")
    })?;
    let expires_at = match opt_str(value, "expiresAt")? {
        Some(text) => Some(parse_rfc3339_utc(&text).ok_or_else(|| {
            RemoteError::invalid_argument("resourceRef.expiresAt is not RFC3339 UTC")
        })?),
        None => None,
    };
    let immutable = match value.lookup("immutable") {
        None | Some(JsonValue::Null) => true,
        Some(item) => item.as_bool().ok_or_else(|| {
            RemoteError::invalid_argument("resourceRef.immutable must be a boolean")
        })?,
    };
    let storage = match value.lookup("storage") {
        None | Some(JsonValue::Null) => None,
        Some(item) => {
            let kind_text = req_str(item, "kind")?;
            let kind = StorageKind::from_str(&kind_text).ok_or_else(|| {
                RemoteError::invalid_argument("resourceRef.storage.kind is unknown")
            })?;
            Some(StorageHint::new(kind, req_str(item, "id")?))
        }
    };
    let reference = ResourceRef {
        owner,
        file_id: req_str(value, "fileId")?,
        revision,
        digest: req_str(value, "digest")?,
        size,
        media_type: req_str(value, "mediaType")?,
        immutable,
        uploaded_at,
        expires_at,
        storage,
    };
    reference.validate().map_err(RemoteError::from)?;
    Ok(reference)
}

/// owner 端内存资源存储：元数据在 governance ResourceStore，字节在同一键旁路。
pub struct ResourceBytes {
    store: ResourceStore,
    bytes: RwLock<HashMap<ResourceKey, Vec<u8>>>,
}

impl Default for ResourceBytes {
    fn default() -> Self {
        Self::new()
    }
}

impl ResourceBytes {
    pub fn new() -> Self {
        Self {
            store: ResourceStore::new(),
            bytes: RwLock::new(HashMap::new()),
        }
    }

    pub fn governance_store(&self) -> &ResourceStore {
        &self.store
    }

    /// 原子发布一个不可变 revision（digest 由内容 SHA-256 计算）。
    #[allow(clippy::too_many_arguments)]
    pub fn publish_bytes(
        &self,
        owner: ResourceOwner,
        file_id: impl Into<String>,
        revision: u64,
        media_type: &str,
        bytes: &[u8],
        now_ms: i64,
        ttl_ms: Option<u64>,
    ) -> Result<ResourceRef, RemoteError> {
        let draft = ResourceRef::new(
            owner,
            file_id,
            revision,
            sha256_digest(bytes),
            bytes.len() as u64,
            media_type,
            now_ms,
        )
        .map_err(RemoteError::from)?;
        let reference = match ttl_ms {
            Some(ttl_ms) => draft.with_expires_at(now_ms.saturating_add(ttl_ms as i64)),
            None => draft,
        };
        let key = ResourceKey::from_ref(&reference);
        self.store
            .publish(reference.clone(), now_ms)
            .map_err(RemoteError::from)?;
        self.bytes
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(key, bytes.to_vec());
        Ok(reference)
    }

    /// 读取前检查存在/撤销/过期/租约，并校验完整字节的 SHA-256 与长度。
    pub fn read_bytes(&self, reference: &ResourceRef, now_ms: i64) -> Result<Vec<u8>, RemoteError> {
        reference.validate().map_err(RemoteError::from)?;
        self.store
            .read_check(reference, now_ms)
            .map_err(RemoteError::from)?;
        let key = ResourceKey::from_ref(reference);
        let found = self
            .bytes
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&key)
            .cloned();
        let Some(bytes) = found else {
            return Err(RemoteError::resource(
                kitx_kernel::ErrorCode::RESOURCE_NOT_FOUND,
                "resource bytes are not available in this store",
            ));
        };
        self.store
            .verify_bytes(reference, &bytes)
            .map_err(RemoteError::from)?;
        Ok(bytes)
    }

    pub fn revoke(&self, reference: &ResourceRef, now_ms: i64) -> bool {
        self.store.revoke(reference, now_ms)
    }

    pub fn len(&self) -> usize {
        self.bytes
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// 分块读取请求（接收方签名）：`offset` + `maxBytes`，`resource` 完整携带 revision/digest。
#[derive(Clone, Debug, PartialEq)]
pub struct ResourceReadRequest {
    pub protocol: u32,
    pub request_id: String,
    pub from_node: String,
    pub to_node: String,
    pub session_id: String,
    pub transcript_digest: String,
    pub resource: ResourceRef,
    pub offset: u64,
    pub max_bytes: u32,
    pub deadline_unix_ms: u64,
    pub issued_at_unix_ms: u64,
    pub nonce: String,
    pub signature: Option<EnvelopeSignature>,
}

impl ResourceReadRequest {
    pub fn unsigned_json(&self) -> JsonValue {
        obj(vec![
            ("protocol", u64_json(self.protocol as u64)),
            ("requestId", JsonValue::String(self.request_id.clone())),
            ("fromNode", JsonValue::String(self.from_node.clone())),
            ("toNode", JsonValue::String(self.to_node.clone())),
            ("sessionId", JsonValue::String(self.session_id.clone())),
            (
                "transcriptDigest",
                JsonValue::String(self.transcript_digest.clone()),
            ),
            ("resource", resource_ref_to_json(&self.resource)),
            ("offset", u64_json(self.offset)),
            ("maxBytes", u64_json(self.max_bytes as u64)),
            ("deadlineUnixMs", u64_json(self.deadline_unix_ms)),
            ("issuedAtUnixMs", u64_json(self.issued_at_unix_ms)),
            ("nonce", JsonValue::String(self.nonce.clone())),
        ])
    }

    pub fn to_json(&self) -> JsonValue {
        let mut value = self.unsigned_json();
        if let Some(signature) = &self.signature {
            if let JsonValue::Object(pairs) = &mut value {
                pairs.push(("signature".to_string(), signature.to_json()));
            }
        }
        value
    }

    pub fn from_json(value: &JsonValue) -> Result<Self, RemoteError> {
        let protocol = req_u64(value, "protocol")?;
        let max_bytes = req_u64(value, "maxBytes")?;
        if protocol > u32::MAX as u64 || max_bytes > u32::MAX as u64 {
            return Err(RemoteError::invalid(
                "out_of_range",
                "protocol/maxBytes is too large",
            ));
        }
        let resource_value = value
            .lookup("resource")
            .ok_or_else(|| RemoteError::invalid_argument("missing field `resource`"))?;
        Ok(Self {
            protocol: protocol as u32,
            request_id: req_str(value, "requestId")?,
            from_node: req_str(value, "fromNode")?,
            to_node: req_str(value, "toNode")?,
            session_id: req_str(value, "sessionId")?,
            transcript_digest: req_str(value, "transcriptDigest")?,
            resource: resource_ref_from_json(resource_value)?,
            offset: req_u64(value, "offset")?,
            max_bytes: max_bytes as u32,
            deadline_unix_ms: req_u64(value, "deadlineUnixMs")?,
            issued_at_unix_ms: req_u64(value, "issuedAtUnixMs")?,
            nonce: req_str(value, "nonce")?,
            signature: signature_of(value)?,
        })
    }
}

/// 分块读取应答（owner 签名）：`data` 是 base64url 无填充的字节；`done` 表示到达末尾。
#[derive(Clone, Debug, PartialEq)]
pub struct ResourceReadResponse {
    pub protocol: u32,
    pub request_id: String,
    pub from_node: String,
    pub to_node: String,
    pub session_id: String,
    pub transcript_digest: String,
    pub request_nonce: String,
    pub resource: ResourceRef,
    pub offset: u64,
    pub total_size: u64,
    pub data: String,
    pub done: bool,
    pub signature: Option<EnvelopeSignature>,
}

impl ResourceReadResponse {
    pub fn unsigned_json(&self) -> JsonValue {
        obj(vec![
            ("protocol", u64_json(self.protocol as u64)),
            ("requestId", JsonValue::String(self.request_id.clone())),
            ("fromNode", JsonValue::String(self.from_node.clone())),
            ("toNode", JsonValue::String(self.to_node.clone())),
            ("sessionId", JsonValue::String(self.session_id.clone())),
            (
                "transcriptDigest",
                JsonValue::String(self.transcript_digest.clone()),
            ),
            (
                "requestNonce",
                JsonValue::String(self.request_nonce.clone()),
            ),
            ("resource", resource_ref_to_json(&self.resource)),
            ("offset", u64_json(self.offset)),
            ("totalSize", u64_json(self.total_size)),
            ("data", JsonValue::String(self.data.clone())),
            ("done", JsonValue::Bool(self.done)),
        ])
    }

    pub fn to_json(&self) -> JsonValue {
        let mut value = self.unsigned_json();
        if let Some(signature) = &self.signature {
            if let JsonValue::Object(pairs) = &mut value {
                pairs.push(("signature".to_string(), signature.to_json()));
            }
        }
        value
    }

    pub fn from_json(value: &JsonValue) -> Result<Self, RemoteError> {
        let protocol = req_u64(value, "protocol")?;
        if protocol > u32::MAX as u64 {
            return Err(RemoteError::invalid(
                "out_of_range",
                "protocol is too large",
            ));
        }
        let resource_value = value
            .lookup("resource")
            .ok_or_else(|| RemoteError::invalid_argument("missing field `resource`"))?;
        Ok(Self {
            protocol: protocol as u32,
            request_id: req_str(value, "requestId")?,
            from_node: req_str(value, "fromNode")?,
            to_node: req_str(value, "toNode")?,
            session_id: req_str(value, "sessionId")?,
            transcript_digest: req_str(value, "transcriptDigest")?,
            request_nonce: req_str(value, "requestNonce")?,
            resource: resource_ref_from_json(resource_value)?,
            offset: req_u64(value, "offset")?,
            total_size: req_u64(value, "totalSize")?,
            data: req_str(value, "data")?,
            done: req_bool(value, "done")?,
            signature: signature_of(value)?,
        })
    }

    pub fn decoded_data(&self) -> Result<Vec<u8>, RemoteError> {
        base64url_decode(&self.data).ok_or_else(|| {
            RemoteError::protocol(
                "invalid_resource_chunk",
                "resource chunk data is not base64url",
            )
        })
    }
}

fn signature_of(value: &JsonValue) -> Result<Option<EnvelopeSignature>, RemoteError> {
    match value.lookup("signature") {
        None | Some(JsonValue::Null) => Ok(None),
        Some(item) => Ok(Some(EnvelopeSignature::from_json(item)?)),
    }
}

fn require_signer(signer: &dyn EnvelopeSigner, expected_node: &str) -> Result<(), RemoteError> {
    if signer.node_id() != expected_node {
        return Err(RemoteError::permission_denied(
            "signer_identity_mismatch",
            "the local signer node id does not match the envelope fromNode",
        ));
    }
    Ok(())
}

pub fn sign_resource_read(
    request: ResourceReadRequest,
    signer: &dyn EnvelopeSigner,
) -> Result<ResourceReadRequest, RemoteError> {
    require_signer(signer, &request.from_node)?;
    let signature = sign_unsigned(signer, &request.unsigned_json())?;
    Ok(ResourceReadRequest {
        signature: Some(signature),
        ..request
    })
}

pub fn verify_resource_read_signature(
    verifier: &dyn EnvelopeVerifier,
    request: &ResourceReadRequest,
    signing_public_key: &[u8; 32],
) -> Result<(), RemoteError> {
    verify_unsigned(
        verifier,
        &request.from_node,
        signing_public_key,
        &request.unsigned_json(),
        &request.signature,
    )
}

pub fn sign_resource_read_response(
    response: ResourceReadResponse,
    signer: &dyn EnvelopeSigner,
) -> Result<ResourceReadResponse, RemoteError> {
    require_signer(signer, &response.from_node)?;
    let signature = sign_unsigned(signer, &response.unsigned_json())?;
    Ok(ResourceReadResponse {
        signature: Some(signature),
        ..response
    })
}

pub fn verify_resource_read_response_signature(
    verifier: &dyn EnvelopeVerifier,
    response: &ResourceReadResponse,
    signing_public_key: &[u8; 32],
) -> Result<(), RemoteError> {
    verify_unsigned(
        verifier,
        &response.from_node,
        signing_public_key,
        &response.unsigned_json(),
        &response.signature,
    )
}

/// 生成一个 base64url 分块（测试/服务便利）。
pub fn encode_resource_chunk(bytes: &[u8]) -> String {
    base64url_encode(bytes)
}

/// 校验 byte 级摘要（完整内容）：与 ResourceRef.digest 不符 → resource.digest_mismatch。
pub fn verify_resource_bytes(reference: &ResourceRef, bytes: &[u8]) -> Result<(), RemoteError> {
    if bytes.len() as u64 != reference.size || sha256_digest(bytes) != reference.digest {
        return Err(RemoteError::resource(
            kitx_kernel::ErrorCode::RESOURCE_DIGEST_MISMATCH,
            "received resource bytes do not match the reference digest/size",
        ));
    }
    Ok(())
}

/// 资源读取的合成能力名（不是 M1 契约；resource.read 的授权按此 capability 与 Grant 匹配）。
pub const TMPFS_READ_CAPABILITY: &str = "kitx.tmpfs.read";
pub const TMPFS_READ_MAJOR: u32 = 1;
pub const RESOURCE_PROTOCOL: u32 = REMOTE_PROTOCOL_VERSION;
