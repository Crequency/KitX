//! ResourceRef 最小资源管理（spec/08）：登记/查找/租约/Pin/撤销/过期检查/回收/摘要校验。
//!
//! 治理层只管理**元数据与生命周期**，不承载二进制字节。租约与 Pin 只延长可用性并阻止 GC，
//! 不扩大权限（申请租约需 owner 身份或一个覆盖该资源的 Authorization）。

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::RwLock;

use crate::authorizer::Authorization;
use crate::error::{ErrorCode, GovernanceError};
use crate::pattern::{media_type_matches, ResourceKind, ResourcePattern};
use crate::sha256::sha256_digest;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ResourceOwner {
    pub account: String,
    pub device: String,
}

impl ResourceOwner {
    pub fn new(account: impl Into<String>, device: impl Into<String>) -> Self {
        Self {
            account: account.into(),
            device: device.into(),
        }
    }

    fn validate(&self) -> Result<(), GovernanceError> {
        for (field, value) in [
            ("owner.account", &self.account),
            ("owner.device", &self.device),
        ] {
            if value.is_empty() || value.chars().count() > 128 {
                return Err(invalid(
                    "resource owner reference must be 1..=128 characters",
                    field,
                    "out_of_range",
                ));
            }
            if value
                .chars()
                .any(|ch| ch.is_control() || ch.is_whitespace())
            {
                return Err(invalid(
                    "resource owner reference must not contain whitespace",
                    field,
                    "constraint_violation",
                ));
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StorageKind {
    Node,
    Object,
    Disk,
}

impl StorageKind {
    pub fn as_str(self) -> &'static str {
        match self {
            StorageKind::Node => "node",
            StorageKind::Object => "object",
            StorageKind::Disk => "disk",
        }
    }

    pub fn from_str(value: &str) -> Option<Self> {
        match value {
            "node" => Some(StorageKind::Node),
            "object" => Some(StorageKind::Object),
            "disk" => Some(StorageKind::Disk),
            _ => None,
        }
    }
}

/// storage 仅作提示，不得据此推断可访问性（spec/08 §1）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StorageHint {
    pub kind: StorageKind,
    pub id: String,
}

impl StorageHint {
    pub fn new(kind: StorageKind, id: impl Into<String>) -> Self {
        Self {
            kind,
            id: id.into(),
        }
    }
}

fn invalid(message: &str, field: &'static str, reason: &'static str) -> GovernanceError {
    GovernanceError::invalid_argument(message)
        .with_reason(reason)
        .with_parameter(field)
}

/// spec/08 §1 ResourceRef。时间字段为 Unix epoch 毫秒（UTC）；wire 的 RFC3339 由适配层换算。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceRef {
    pub owner: ResourceOwner,
    pub file_id: String,
    pub revision: u64,
    pub digest: String,
    pub size: u64,
    pub media_type: String,
    pub immutable: bool,
    pub uploaded_at: i64,
    pub expires_at: Option<i64>,
    pub storage: Option<StorageHint>,
}

impl ResourceRef {
    /// 构造并校验；immutable 缺省 true。
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        owner: ResourceOwner,
        file_id: impl Into<String>,
        revision: u64,
        digest: impl Into<String>,
        size: u64,
        media_type: impl Into<String>,
        uploaded_at: i64,
    ) -> Result<Self, GovernanceError> {
        let reference = Self {
            owner,
            file_id: file_id.into(),
            revision,
            digest: digest.into(),
            size,
            media_type: media_type.into(),
            immutable: true,
            uploaded_at,
            expires_at: None,
            storage: None,
        };
        reference.validate()?;
        Ok(reference)
    }

    pub fn with_expires_at(mut self, expires_at: i64) -> Self {
        self.expires_at = Some(expires_at);
        self
    }

    pub fn with_immutable(mut self, immutable: bool) -> Self {
        self.immutable = immutable;
        self
    }

    pub fn with_storage(mut self, storage: StorageHint) -> Self {
        self.storage = Some(storage);
        self
    }

    pub fn validate(&self) -> Result<(), GovernanceError> {
        self.owner.validate()?;
        validate_uuid(&self.file_id)?;
        if self.revision == 0 {
            return Err(invalid(
                "resource revision must be at least 1",
                "revision",
                "out_of_range",
            ));
        }
        let Some(hex) = self.digest.strip_prefix("sha256:") else {
            return Err(invalid(
                "resource digest must have the form sha256:<64 lowercase hex>",
                "digest",
                "constraint_violation",
            ));
        };
        if hex.len() != 64
            || !hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(invalid(
                "resource digest must have the form sha256:<64 lowercase hex>",
                "digest",
                "constraint_violation",
            ));
        }
        validate_media_type(&self.media_type)?;
        if self.uploaded_at < 0 {
            return Err(invalid(
                "uploadedAt must not be negative",
                "uploadedAt",
                "out_of_range",
            ));
        }
        Ok(())
    }

    /// spec/08 §1.1 的派生 URI（仅展示/日志；不是授权凭证）。
    pub fn derived_uri(&self) -> String {
        format!(
            "kitx-tmpfs://{}/{}/{}@{}",
            self.owner.account, self.owner.device, self.file_id, self.revision
        )
    }
}

fn validate_uuid(value: &str) -> Result<(), GovernanceError> {
    let bytes = value.as_bytes();
    let shape_ok = bytes.len() == 36
        && bytes[8] == b'-'
        && bytes[13] == b'-'
        && bytes[18] == b'-'
        && bytes[23] == b'-'
        && bytes
            .iter()
            .enumerate()
            .all(|(index, byte)| [8usize, 13, 18, 23].contains(&index) || byte.is_ascii_hexdigit());
    if shape_ok {
        Ok(())
    } else {
        Err(invalid(
            "fileId must be a hyphenated UUID",
            "fileId",
            "constraint_violation",
        ))
    }
}

fn validate_media_type(media_type: &str) -> Result<(), GovernanceError> {
    let len = media_type.chars().count();
    if len == 0 || len > 255 {
        return Err(invalid(
            "mediaType length must be in 1..=255",
            "mediaType",
            "out_of_range",
        ));
    }
    if media_type.chars().any(|ch| ch.is_control()) || media_type.trim() != media_type {
        return Err(invalid(
            "mediaType must not contain control characters or surrounding whitespace",
            "mediaType",
            "constraint_violation",
        ));
    }
    let mut parts = media_type.split(';');
    let base = parts.next().unwrap_or("").trim();
    let Some((type_part, subtype_part)) = base.split_once('/') else {
        return Err(invalid(
            "mediaType must have the form type/subtype",
            "mediaType",
            "constraint_violation",
        ));
    };
    let token_ok = |part: &str| {
        !part.is_empty()
            && part.bytes().all(|b| {
                b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'+' || b == b'-' || b == b'.'
            })
    };
    if !token_ok(type_part) || !token_ok(subtype_part) {
        return Err(invalid(
            "mediaType type/subtype must be lowercase tokens",
            "mediaType",
            "constraint_violation",
        ));
    }
    for parameter in parts {
        if parameter.trim().is_empty() {
            return Err(invalid(
                "mediaType parameters must not be empty",
                "mediaType",
                "constraint_violation",
            ));
        }
    }
    Ok(())
}

/// (owner, fileId, revision) 组成的定位键。同一 fileId 的新 revision 是不同引用。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ResourceKey {
    pub owner_account: String,
    pub owner_device: String,
    pub file_id: String,
    pub revision: u64,
}

impl ResourceKey {
    pub fn from_ref(reference: &ResourceRef) -> Self {
        Self {
            owner_account: reference.owner.account.clone(),
            owner_device: reference.owner.device.clone(),
            file_id: reference.file_id.clone(),
            revision: reference.revision,
        }
    }
}

/// owner 对租约/续租的策略上限（M2 可选；缺省无额外上限）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LeasePolicy {
    /// 单次租约 ttl 上限（毫秒）。
    pub max_lease_ttl_ms: Option<u64>,
    /// 绝对时间上限（epoch ms）：续租不得使 expiresAt 超过它。
    pub max_lease_expires_at: Option<i64>,
}

/// 已发布版本（登记记录）。revokedAt 非空即读取返回 resource.denied。
#[derive(Clone, Debug)]
pub struct ResourceRecord {
    pub reference: ResourceRef,
    pub published_at: i64,
    pub revoked_at: Option<i64>,
    pub lease_policy: LeasePolicy,
}

impl ResourceRecord {
    pub fn is_revoked(&self) -> bool {
        self.revoked_at.is_some()
    }
}

/// spec/08 §5 租约；Pin 是 expiresAt=None、pinned=true 的无限期租约。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lease {
    pub lease_id: String,
    pub resource: ResourceRef,
    /// None 表示无限期（仅 Pin）。
    pub expires_at: Option<i64>,
    pub renewable: bool,
    pub holder: String,
    pub pinned: bool,
}

#[derive(Clone, Debug)]
pub struct LeaseRequest {
    pub resource: ResourceRef,
    pub ttl_ms: u64,
    pub holder: String,
}

impl LeaseRequest {
    pub fn new(resource: ResourceRef, ttl_ms: u64, holder: impl Into<String>) -> Self {
        Self {
            resource,
            ttl_ms,
            holder: holder.into(),
        }
    }
}

/// 申请租约的调用方：owner 本人，或一个覆盖该资源的已允许 Authorization。
pub enum ResourceAccess<'a> {
    Owner(&'a ResourceOwner),
    Authorization(&'a Authorization),
}

#[derive(Clone)]
struct LeaseEntry {
    key: ResourceKey,
    reference: ResourceRef,
    holder: String,
    expires_at: Option<i64>,
    renewable: bool,
    pinned: bool,
}

impl LeaseEntry {
    fn to_lease(&self, lease_id: &str) -> Lease {
        Lease {
            lease_id: lease_id.to_string(),
            resource: self.reference.clone(),
            expires_at: self.expires_at,
            renewable: self.renewable,
            holder: self.holder.clone(),
            pinned: self.pinned,
        }
    }
}

#[derive(Default)]
struct ResourceStoreInner {
    resources: BTreeMap<ResourceKey, ResourceRecord>,
    leases: BTreeMap<String, LeaseEntry>,
}

/// 进程内 ResourceStore：发布、读取检查、租约/Pin、撤销、过期回收。线程安全。
#[derive(Default)]
pub struct ResourceStore {
    inner: RwLock<ResourceStoreInner>,
    next_lease: AtomicU64,
}

impl ResourceStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// 原子发布：发布前不存在、发布后立即可见；重复的 (owner,fileId,revision) 被拒绝。
    pub fn publish(
        &self,
        reference: ResourceRef,
        now_ms: i64,
    ) -> Result<ResourceKey, GovernanceError> {
        self.publish_with_policy(reference, LeasePolicy::default(), now_ms)
    }

    pub fn publish_with_policy(
        &self,
        reference: ResourceRef,
        policy: LeasePolicy,
        now_ms: i64,
    ) -> Result<ResourceKey, GovernanceError> {
        reference.validate()?;
        let key = ResourceKey::from_ref(&reference);
        let mut inner = self
            .inner
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if inner.resources.contains_key(&key) {
            return Err(invalid(
                "a resource with this owner, fileId and revision already exists",
                "revision",
                "constraint_violation",
            ));
        }
        inner.resources.insert(
            key.clone(),
            ResourceRecord {
                reference,
                published_at: now_ms,
                revoked_at: None,
                lease_policy: policy,
            },
        );
        Ok(key)
    }

    pub fn get(&self, reference: &ResourceRef) -> Option<ResourceRecord> {
        self.get_by_key(&ResourceKey::from_ref(reference))
    }

    pub fn get_by_key(&self, key: &ResourceKey) -> Option<ResourceRecord> {
        let inner = self
            .inner
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.resources.get(key).cloned()
    }

    /// 同一 (owner, fileId) 的所有 revision，按 revision 升序。
    pub fn find_by_file(&self, owner: &ResourceOwner, file_id: &str) -> Vec<ResourceRecord> {
        let inner = self
            .inner
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner
            .resources
            .iter()
            .filter(|(key, _)| {
                key.owner_account == owner.account
                    && key.owner_device == owner.device
                    && key.file_id == file_id
            })
            .map(|(_, record)| record.clone())
            .collect()
    }

    pub fn latest(&self, owner: &ResourceOwner, file_id: &str) -> Option<ResourceRecord> {
        self.find_by_file(owner, file_id)
            .into_iter()
            .max_by_key(|record| record.reference.revision)
    }

    pub fn len(&self) -> usize {
        let inner = self
            .inner
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.resources.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// 撤销读取权（不是删除内容）；之后读取返回 resource.denied。返回是否存在。
    pub fn revoke(&self, reference: &ResourceRef, now_ms: i64) -> bool {
        self.revoke_by_key(&ResourceKey::from_ref(reference), now_ms)
    }

    pub fn revoke_by_key(&self, key: &ResourceKey, now_ms: i64) -> bool {
        let mut inner = self
            .inner
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match inner.resources.get_mut(key) {
            Some(record) => {
                if record.revoked_at.is_none() {
                    record.revoked_at = Some(now_ms);
                }
                true
            }
            None => false,
        }
    }

    /// 修改某版本的租约策略（owner 管理操作）；返回是否存在。
    pub fn set_lease_policy(&self, reference: &ResourceRef, policy: LeasePolicy) -> bool {
        let mut inner = self
            .inner
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match inner.resources.get_mut(&ResourceKey::from_ref(reference)) {
            Some(record) => {
                record.lease_policy = policy;
                true
            }
            None => false,
        }
    }

    /// 读取前检查：存在性 → 撤销 → 过期（含活跃租约/Pin 的延长）。不在这里判授权
    /// （授权由 Authorizer 完成；租约申请时的 can_read 仅验证读取凭证）。
    pub fn read_check(
        &self,
        reference: &ResourceRef,
        now_ms: i64,
    ) -> Result<ResourceRecord, GovernanceError> {
        reference.validate()?;
        let key = ResourceKey::from_ref(reference);
        let inner = self
            .inner
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(record) = inner.resources.get(&key) else {
            return Err(resource_not_found());
        };
        if record.revoked_at.is_some() {
            return Err(GovernanceError::resource(
                ErrorCode::ResourceDenied,
                "resource access has been revoked",
            ));
        }
        if let Some(deadline) = effective_deadline(&inner, &key, now_ms) {
            if now_ms >= deadline {
                return Err(expired(deadline));
            }
        }
        Ok(record.clone())
    }

    /// 版本是否存在且已被撤销。
    pub fn is_revoked(&self, reference: &ResourceRef) -> bool {
        let inner = self
            .inner
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner
            .resources
            .get(&ResourceKey::from_ref(reference))
            .map(|record| record.revoked_at.is_some())
            .unwrap_or(false)
    }

    pub fn is_expired(&self, reference: &ResourceRef, now_ms: i64) -> bool {
        let key = ResourceKey::from_ref(reference);
        let inner = self
            .inner
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !inner.resources.contains_key(&key) {
            return true;
        }
        effective_deadline(&inner, &key, now_ms)
            .map(|deadline| now_ms >= deadline)
            .unwrap_or(false)
    }

    /// spec/08 §3 第 1 步：字节大小与 SHA-256 校验；不符 → resource.digest_mismatch（retryable）。
    pub fn verify_bytes(
        &self,
        reference: &ResourceRef,
        bytes: &[u8],
    ) -> Result<(), GovernanceError> {
        reference.validate()?;
        if bytes.len() as u64 != reference.size {
            return Err(GovernanceError::resource(
                ErrorCode::ResourceDigestMismatch,
                "content size does not match the resource reference",
            ));
        }
        if sha256_digest(bytes) != reference.digest {
            return Err(GovernanceError::resource(
                ErrorCode::ResourceDigestMismatch,
                "content digest does not match the resource reference",
            ));
        }
        Ok(())
    }

    /// 申请租约：需 owner 身份或覆盖该资源的 Authorization；不扩大任何权限。
    pub fn lease(
        &self,
        request: LeaseRequest,
        access: ResourceAccess<'_>,
        now_ms: i64,
    ) -> Result<Lease, GovernanceError> {
        request.resource.validate()?;
        validate_ttl(request.ttl_ms)?;
        validate_holder(&request.holder)?;
        let key = ResourceKey::from_ref(&request.resource);
        let mut inner = self
            .inner
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(record) = inner.resources.get(&key) else {
            return Err(resource_not_found());
        };
        if record.revoked_at.is_some() {
            return Err(GovernanceError::resource(
                ErrorCode::ResourceDenied,
                "resource access has been revoked",
            ));
        }
        if !can_read(&access, &record.reference) {
            return Err(GovernanceError::resource(
                ErrorCode::ResourceDenied,
                "no read permission for the resource",
            ));
        }
        if let Some(deadline) = effective_deadline(&inner, &key, now_ms) {
            if now_ms >= deadline {
                return Err(expired(deadline));
            }
        }
        let proposed = now_ms.saturating_add(ttl_to_i64(request.ttl_ms));
        check_policy_limits(&record.lease_policy, request.ttl_ms, proposed)?;
        let renewable = record
            .lease_policy
            .max_lease_expires_at
            .map(|limit| proposed < limit)
            .unwrap_or(true);
        let reference = record.reference.clone();
        let lease_id = self.next_lease_id(now_ms);
        let entry = LeaseEntry {
            key,
            reference,
            holder: request.holder,
            expires_at: Some(proposed),
            renewable,
            pinned: false,
        };
        let lease = entry.to_lease(&lease_id);
        inner.leases.insert(lease_id, entry);
        Ok(lease)
    }

    /// 续租：不得使 expiresAt 超过 owner 策略上限；过期或超限必须失败（不静默继续）。
    pub fn renew(
        &self,
        lease_id: &str,
        ttl_ms: u64,
        now_ms: i64,
    ) -> Result<Lease, GovernanceError> {
        validate_ttl(ttl_ms)?;
        let mut inner = self
            .inner
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(existing) = inner.leases.get(lease_id).cloned() else {
            return Err(resource_not_found());
        };
        if existing.pinned {
            return Ok(existing.to_lease(lease_id));
        }
        if let Some(deadline) = existing.expires_at {
            if now_ms >= deadline {
                return Err(expired(deadline));
            }
        }
        let Some(record) = inner.resources.get(&existing.key) else {
            return Err(resource_not_found());
        };
        if record.revoked_at.is_some() {
            return Err(GovernanceError::resource(
                ErrorCode::ResourceDenied,
                "resource access has been revoked",
            ));
        }
        let proposed = now_ms.saturating_add(ttl_to_i64(ttl_ms));
        check_policy_limits(&record.lease_policy, ttl_ms, proposed)?;
        let renewable = record
            .lease_policy
            .max_lease_expires_at
            .map(|limit| proposed < limit)
            .unwrap_or(true);
        let Some(entry) = inner.leases.get_mut(lease_id) else {
            return Err(resource_not_found());
        };
        entry.expires_at = Some(proposed);
        entry.renewable = renewable;
        Ok(entry.to_lease(lease_id))
    }

    /// 释放租约/解除 Pin；幂等：不存在返回 false。
    pub fn release(&self, lease_id: &str) -> bool {
        let mut inner = self
            .inner
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.leases.remove(lease_id).is_some()
    }

    /// 仅 owner 可 Pin；Pin 是无限期租约，阻止 GC 并让引用在 expiresAt 之后仍可读。
    pub fn pin(
        &self,
        reference: &ResourceRef,
        holder: &str,
        access: ResourceAccess<'_>,
        now_ms: i64,
    ) -> Result<Lease, GovernanceError> {
        reference.validate()?;
        validate_holder(holder)?;
        let key = ResourceKey::from_ref(reference);
        let mut inner = self
            .inner
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(record) = inner.resources.get(&key) else {
            return Err(resource_not_found());
        };
        if record.revoked_at.is_some() {
            return Err(GovernanceError::resource(
                ErrorCode::ResourceDenied,
                "resource access has been revoked",
            ));
        }
        let is_owner = match &access {
            ResourceAccess::Owner(owner) => *owner == &record.reference.owner,
            ResourceAccess::Authorization(_) => false,
        };
        if !is_owner {
            return Err(GovernanceError::resource(
                ErrorCode::ResourceDenied,
                "only the resource owner may pin a resource",
            ));
        }
        if let Some(deadline) = effective_deadline(&inner, &key, now_ms) {
            if now_ms >= deadline {
                return Err(expired(deadline));
            }
        }
        let lease_id = self.next_lease_id(now_ms);
        let pinned_reference = record.reference.clone();
        let entry = LeaseEntry {
            key,
            reference: pinned_reference,
            holder: holder.to_string(),
            expires_at: None,
            renewable: false,
            pinned: true,
        };
        let lease = entry.to_lease(&lease_id);
        inner.leases.insert(lease_id, entry);
        Ok(lease)
    }

    /// 解除 Pin（等价于 release）。
    pub fn unpin(&self, lease_id: &str) -> bool {
        self.release(lease_id)
    }

    /// 当前活跃的租约与 Pin（过滤已过期项）。
    pub fn leases(&self, now_ms: i64) -> Vec<Lease> {
        let inner = self
            .inner
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner
            .leases
            .iter()
            .filter(|(_, entry)| {
                entry.pinned || entry.expires_at.map(|exp| exp > now_ms).unwrap_or(true)
            })
            .map(|(lease_id, entry)| entry.to_lease(lease_id))
            .collect()
    }

    pub fn lease_by_id(&self, lease_id: &str) -> Option<Lease> {
        let inner = self
            .inner
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner
            .leases
            .get(lease_id)
            .map(|entry| entry.to_lease(lease_id))
    }

    /// 过期检查与回收：清理过期租约，回收已过期且不被有效租约/Pin 保护的版本。
    /// 未过期版本（含仅被撤销但仍在 expiresAt 内的版本）不回收。返回被回收的键。
    pub fn sweep_expired(&self, now_ms: i64) -> Vec<ResourceKey> {
        let mut inner = self
            .inner
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.leases.retain(|_, entry| {
            entry.pinned || entry.expires_at.map(|exp| exp > now_ms).unwrap_or(true)
        });
        let protected: BTreeSet<ResourceKey> = inner
            .leases
            .values()
            .filter(|entry| {
                entry.pinned || entry.expires_at.map(|exp| exp > now_ms).unwrap_or(true)
            })
            .map(|entry| entry.key.clone())
            .collect();
        let collect: Vec<ResourceKey> = inner
            .resources
            .iter()
            .filter(|(key, record)| {
                !protected.contains(*key)
                    && record
                        .reference
                        .expires_at
                        .map(|expires_at| expires_at <= now_ms)
                        .unwrap_or(false)
            })
            .map(|(key, _)| key.clone())
            .collect();
        for key in &collect {
            inner.resources.remove(key);
        }
        collect
    }

    fn next_lease_id(&self, now_ms: i64) -> String {
        format!(
            "lease-{:x}-{:04}",
            now_ms,
            self.next_lease.fetch_add(1, Ordering::Relaxed) + 1
        )
    }
}

fn ttl_to_i64(ttl_ms: u64) -> i64 {
    i64::try_from(ttl_ms).unwrap_or(i64::MAX)
}

fn validate_ttl(ttl_ms: u64) -> Result<(), GovernanceError> {
    if ttl_ms == 0 {
        return Err(invalid(
            "ttlMs must be a positive integer",
            "ttlMs",
            "out_of_range",
        ));
    }
    Ok(())
}

fn validate_holder(holder: &str) -> Result<(), GovernanceError> {
    if holder.is_empty() || holder.chars().count() > 128 {
        return Err(invalid(
            "holder must be 1..=128 characters",
            "holder",
            "out_of_range",
        ));
    }
    Ok(())
}

fn resource_not_found() -> GovernanceError {
    GovernanceError::resource(ErrorCode::ResourceNotFound, "resource not found")
}

fn expired(deadline: i64) -> GovernanceError {
    GovernanceError::resource(ErrorCode::ResourceExpired, "resource has expired")
        .with_limit_text("expiresAt", deadline.to_string())
}

fn check_policy_limits(
    policy: &LeasePolicy,
    ttl_ms: u64,
    proposed_expires_at: i64,
) -> Result<(), GovernanceError> {
    if let Some(max_ttl) = policy.max_lease_ttl_ms {
        if ttl_ms > max_ttl {
            return Err(GovernanceError::resource(
                ErrorCode::ResourceDenied,
                "lease ttl exceeds the owner policy limit",
            )
            .with_limit_number("maxLeaseTtlMs", max_ttl));
        }
    }
    if let Some(max_expires_at) = policy.max_lease_expires_at {
        if proposed_expires_at > max_expires_at {
            return Err(GovernanceError::resource(
                ErrorCode::ResourceDenied,
                "lease would exceed the owner policy limit",
            )
            .with_limit_text("expiresAt", max_expires_at.to_string()));
        }
    }
    Ok(())
}

/// 有效可用性截止：ResourceRef.expiresAt 与活跃租约的较大值；Pin 表示无限期（None）。
fn effective_deadline(inner: &ResourceStoreInner, key: &ResourceKey, now_ms: i64) -> Option<i64> {
    let record = inner.resources.get(key)?;
    let mut deadline = record.reference.expires_at;
    for lease in inner.leases.values() {
        if &lease.key != key {
            continue;
        }
        match lease.expires_at {
            None => return None,
            Some(expires_at) if expires_at > now_ms => {
                deadline = Some(
                    deadline
                        .map(|current| current.max(expires_at))
                        .unwrap_or(expires_at),
                );
            }
            Some(_) => {}
        }
    }
    deadline
}

fn can_read(access: &ResourceAccess<'_>, reference: &ResourceRef) -> bool {
    match access {
        ResourceAccess::Owner(owner) => *owner == &reference.owner,
        ResourceAccess::Authorization(authorization) => authorization
            .matched_resources()
            .iter()
            .any(|pattern| pattern_permits_resource(pattern, reference)),
    }
}

fn pattern_permits_resource(pattern: &ResourcePattern, reference: &ResourceRef) -> bool {
    match pattern.kind {
        ResourceKind::Media => media_type_matches(&pattern.pattern, &reference.media_type),
        ResourceKind::Resource => {
            pattern.pattern == "*" || pattern.pattern == reference.owner.account
        }
        ResourceKind::Device => pattern.pattern == "*" || pattern.pattern == reference.owner.device,
        // ResourceRef 不携带路径、显示器 id 或网络端点，无法据此证明覆盖。
        ResourceKind::Path | ResourceKind::Display | ResourceKind::Network => false,
    }
}
