//! 内存中的 Capability Index：汇总契约、Provider manifest、本机 catalogue 与 M3 RemoteDirectory。
//!
//! 这里的所有写入都是调用方驱动的；不轮询、不联网、不读用户数据。摘要冲突/非法契约
//! 不改变既有索引；摘要不一致的 offer 永远不会被当作该契约的可用实现。

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;

use kitx_kernel::{CatalogueEntry, ContractSemantics, ContractStatus};
use kitx_remote::directory::{RemoteCapabilityEntry, RemoteDirectory};
use kitx_standard::contract::{validate_contract_document, Standard};
use kitx_standard::json::{parse_json, JsonValue};

use crate::error::IndexError;
use crate::model::{
    tool_name_for, CapabilityEntry, CapabilityKey, CapabilityOffer, CapabilitySchema,
    ContractRecord, DeviceInfo, Location, OfferOrigin, PermissionSpec, ResourceRole, ResourceSpec,
    ToolDefinition, TrustLevel,
};
use crate::schema::{brief_fields, build_schema_bundle};

/// 本机 manifest 的聚合结果（仅统计，不是审计）。unlinked_claims 表示契约未索引或摘要不符，暂不参与发现。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManifestIngest {
    pub provider_id: String,
    pub provider_version: String,
    pub claims: usize,
    pub linked_claims: usize,
    pub unlinked_claims: usize,
}

/// 一次 RemoteDirectory 快照同步的结果。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RemoteSyncReport {
    pub entries_seen: usize,
    pub offers_added: usize,
    pub offers_removed: usize,
}

/// 确定性、内存态的能力索引。
#[derive(Clone, Debug)]
pub struct CapabilityIndex {
    local_node_id: String,
    pub(crate) contracts: BTreeMap<CapabilityKey, ContractRecord>,
    pub(crate) offers: BTreeMap<CapabilityKey, Vec<CapabilityOffer>>,
    pub(crate) devices: BTreeMap<String, DeviceInfo>,
}

impl Default for CapabilityIndex {
    fn default() -> Self {
        Self::new("local")
    }
}

impl CapabilityIndex {
    /// local_node_id 是本索引所属 Node 的 nodeId；其它 deviceId 一律视为 Remote。
    pub fn new(local_node_id: impl Into<String>) -> Self {
        Self {
            local_node_id: local_node_id.into(),
            contracts: BTreeMap::new(),
            offers: BTreeMap::new(),
            devices: BTreeMap::new(),
        }
    }

    pub fn local_node_id(&self) -> &str {
        &self.local_node_id
    }

    pub fn len(&self) -> usize {
        self.contracts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.contracts.is_empty()
    }

    /// 登记设备元数据（用户可读名、类别、OS/arch、标签）。只用于偏好/展示/平台过滤，不是信任或授权。
    pub fn register_device(&mut self, info: DeviceInfo) {
        self.devices.insert(info.node_id.clone(), info);
    }

    pub fn device_info(&self, node_id: &str) -> Option<&DeviceInfo> {
        self.devices.get(node_id)
    }

    /// 读取设备描述；未登记的设备返回 Unknown kind 的占位（不编造硬件/OS）。
    pub(crate) fn device_or_unknown(&self, node_id: &str) -> DeviceInfo {
        self.devices
            .get(node_id)
            .cloned()
            .unwrap_or_else(|| DeviceInfo::new(node_id))
    }

    pub(crate) fn location_for(&self, device_id: &str) -> Location {
        if device_id == self.local_node_id {
            Location::Local
        } else {
            Location::Remote
        }
    }

    // ------------------------------------------------------------------
    // Capability Contract（标准事实源）
    // ------------------------------------------------------------------

    /// 校验一份 Capability Contract 并写入索引；同 (capability@major) 不同摘要会被拒绝。
    /// 成功后可立即按能力取 schema / 搜索（未注册任何 offer 时搜索会给出缺失实现 gap）。
    pub fn ingest_contract_document(
        &mut self,
        document: &JsonValue,
    ) -> Result<CapabilityKey, IndexError> {
        validate_contract_document(document).map_err(|error| IndexError::InvalidContract {
            message: format!("{}: {}", error.code, error.message),
        })?;

        let capability = document
            .lookup("capability")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| IndexError::InvalidContract {
                message: "validated contract lacks capability".to_string(),
            })?
            .to_string();
        let major_value = document
            .lookup("major")
            .and_then(JsonValue::as_integer)
            .ok_or_else(|| IndexError::InvalidContract {
                message: "validated contract lacks major".to_string(),
            })?;
        let major = u32::try_from(major_value).map_err(|_| IndexError::InvalidContract {
            message: "contract major is outside u32".to_string(),
        })?;
        let minor = document
            .lookup("minor")
            .and_then(JsonValue::as_integer)
            .unwrap_or(0)
            .max(0) as u32;
        let digest = document
            .lookup("digest")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| IndexError::InvalidContract {
                message: "validated contract lacks digest".to_string(),
            })?
            .to_string();
        let key = CapabilityKey::new(capability, major);

        if let Some(existing) = self.contracts.get(&key) {
            if existing.digest != digest {
                return Err(IndexError::ContractConflict {
                    capability_id: key.as_string(),
                    existing_digest: existing.digest.clone(),
                    incoming_digest: digest,
                });
            }
            // 同摘要幂等：契约内容按定义相同，不用重建；保留已有 offers。
            return Ok(key);
        }

        let bundle =
            build_schema_bundle(document).map_err(|error| IndexError::InvalidContract {
                message: format!("tool schema generation failed: {}", error),
            })?;
        let summary = document
            .lookup("summary")
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .to_string();
        let description = document
            .lookup("description")
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .to_string();
        let status = document
            .lookup("status")
            .and_then(JsonValue::as_str)
            .and_then(ContractStatus::parse)
            .unwrap_or(ContractStatus::Draft);
        let semantics = ContractSemantics::from_json(document.lookup("semantics"));
        let permissions = parse_permissions(document);
        let resources = parse_resources(document);
        let errors = string_list(document.lookup("errors"));
        let request_type =
            document
                .lookup("request")
                .cloned()
                .ok_or_else(|| IndexError::InvalidContract {
                    message: "validated contract lacks request".to_string(),
                })?;
        let response_type =
            document
                .lookup("response")
                .cloned()
                .ok_or_else(|| IndexError::InvalidContract {
                    message: "validated contract lacks response".to_string(),
                })?;
        let input_fields = brief_fields(&request_type);
        let output_fields = brief_fields(&response_type);
        let type_definitions = named_types(document);

        let schema_description = if description.trim().is_empty() {
            summary.clone()
        } else {
            format!("{}\n\n{}", summary, description)
        };
        let schema = CapabilitySchema {
            capability_id: key.as_string(),
            name: tool_name_for(&key),
            description: schema_description,
            input_schema: bundle.input_schema,
            output_schema: bundle.output_schema,
            closed_world: bundle.closed_world,
            contract_digest: digest.clone(),
        };
        let record = ContractRecord {
            key: key.clone(),
            digest,
            minor,
            status,
            summary,
            description,
            permissions,
            resources,
            errors,
            semantics,
            input_fields,
            output_fields,
            schema,
            request_type,
            response_type,
            type_definitions,
        };
        self.contracts.insert(key.clone(), record);
        Ok(key)
    }

    /// 从 standard 目录读取 samples/contracts/*.contract.json 并逐个索引（文件名排序）。
    pub fn ingest_standard_contracts(&mut self, standard: &Standard) -> Result<usize, IndexError> {
        let dir = standard.contracts_dir();
        let read = fs::read_dir(&dir).map_err(|error| IndexError::StandardRead {
            message: format!("{}: {}", dir.display(), error),
        })?;
        let mut paths: Vec<PathBuf> = Vec::new();
        for entry in read {
            let entry = entry.map_err(|error| IndexError::StandardRead {
                message: format!("{}: {}", dir.display(), error),
            })?;
            let path = entry.path();
            let is_contract = path
                .file_name()
                .and_then(|name| name.to_str())
                .map(|name| name.ends_with(".contract.json"))
                .unwrap_or(false);
            if is_contract {
                paths.push(path);
            }
        }
        paths.sort();
        // 先全部解析，避免半读状态产生误导。
        let mut documents = Vec::new();
        for path in paths {
            let text = fs::read_to_string(&path).map_err(|error| IndexError::StandardRead {
                message: format!("{}: {}", path.display(), error),
            })?;
            let document = parse_json(&text).map_err(|error| IndexError::InvalidContract {
                message: format!("{}: {}", path.display(), error),
            })?;
            documents.push(document);
        }
        let mut count = 0;
        for document in &documents {
            self.ingest_contract_document(document)?;
            count += 1;
        }
        Ok(count)
    }

    pub fn get_contract(&self, key: &CapabilityKey) -> Option<&ContractRecord> {
        self.contracts.get(key)
    }

    /// Convenience for callers that have a capability name + major (Workflow CapabilityCatalog adapter).
    pub fn get_contract_by_parts(&self, capability: &str, major: u32) -> Option<&ContractRecord> {
        self.contracts.get(&CapabilityKey::new(capability, major))
    }

    /// 移除契约（用于标准升级/替换的显式步骤）。保留 offers：重新注册同 key 的契约后仍可复用观察；
    /// 但只有摘要一致的 offer 才算可用。
    pub fn remove_contract(&mut self, key: &CapabilityKey) -> Option<ContractRecord> {
        self.contracts.remove(key)
    }

    pub fn get_entry(&self, key: &CapabilityKey) -> Option<CapabilityEntry> {
        let contract = self.contracts.get(key)?.clone();
        let offers = self.offers_for(key);
        Some(CapabilityEntry { contract, offers })
    }

    /// 所有已索引的契约（按 capability、major 排序），附当前 offers 快照。
    pub fn entries(&self) -> Vec<CapabilityEntry> {
        self.contracts
            .iter()
            .map(|(key, contract)| CapabilityEntry {
                contract: contract.clone(),
                offers: self.offers_for(key),
            })
            .collect()
    }

    pub fn offers_for(&self, key: &CapabilityKey) -> Vec<CapabilityOffer> {
        let mut offers = self.offers.get(key).cloned().unwrap_or_default();
        sort_offers(&mut offers);
        offers
    }

    pub fn get_capability_schema(&self, key: &CapabilityKey) -> Option<&CapabilitySchema> {
        self.contracts.get(key).map(|record| &record.schema)
    }

    /// 能力 id 是 "capability@major" 文本，例如 kitx.image.resize@1。
    pub fn get_capability_schema_by_id(&self, capability_id: &str) -> Option<&CapabilitySchema> {
        let key = CapabilityKey::parse(capability_id)?;
        self.get_capability_schema(&key)
    }

    /// 简短发现卡片（不携带完整 schema）。
    pub fn card(&self, key: &CapabilityKey) -> Option<crate::model::CapabilityCard> {
        self.get_entry(key).map(|entry| entry.card())
    }

    /// 完整的 LLM tool 定义（按入参顺序，未知能力/无法解析的 id 直接跳过，不编造）。
    pub fn tool_definitions<S: AsRef<str>>(&self, capability_ids: &[S]) -> Vec<ToolDefinition> {
        capability_ids
            .iter()
            .filter_map(|id| {
                self.get_capability_schema_by_id(id.as_ref())
                    .map(CapabilitySchema::tool_definition)
            })
            .collect()
    }

    pub fn tool_definition(&self, capability_id: &str) -> Option<ToolDefinition> {
        self.get_capability_schema_by_id(capability_id)
            .map(CapabilitySchema::tool_definition)
    }

    // ------------------------------------------------------------------
    // Provider manifest（实现声明 / 平台 / 信任等级；不提供可用性）
    // ------------------------------------------------------------------

    /// 汇入一份 Provider manifest。device_id 通常用本地 nodeId（或已登记的远端 nodeId）。
    /// manifest 不能证明实例正在运行，所以新 offer 的 available=false、原因 availability_not_observed；
    /// 真实的可用性由本机 catalogue 或远端目录覆盖。manifest 契约摘要与已索引契约不同只记为未关联。
    pub fn ingest_manifest(
        &mut self,
        manifest: &JsonValue,
        device_id: &str,
    ) -> Result<ManifestIngest, IndexError> {
        let location = self.location_for(device_id);
        let (provider_id, provider_version, offers) =
            parse_manifest_offers(manifest, device_id, location)?;
        let claims = offers.len();
        let mut linked_claims = 0usize;
        let mut unlinked_claims = 0usize;
        for offer in offers {
            let linked = self
                .contracts
                .get(&offer.key)
                .map(|record| record.digest == offer.contract_digest)
                .unwrap_or(false);
            if linked {
                linked_claims += 1;
            } else {
                unlinked_claims += 1;
            }
            self.upsert_manifest_offer(offer);
        }
        Ok(ManifestIngest {
            provider_id,
            provider_version,
            claims,
            linked_claims,
            unlinked_claims,
        })
    }

    /// 本机 manifest 入口：deviceId = local_node_id。
    pub fn ingest_local_manifest(
        &mut self,
        manifest: &JsonValue,
    ) -> Result<ManifestIngest, IndexError> {
        let device_id = self.local_node_id.clone();
        self.ingest_manifest(manifest, &device_id)
    }

    fn upsert_manifest_offer(&mut self, incoming: CapabilityOffer) {
        let list = self.offers.entry(incoming.key.clone()).or_default();
        if let Some(existing) = list
            .iter_mut()
            .find(|item| same_offer_identity(item, &incoming))
        {
            // 保留可用性与 unavailable_reason（来自 catalogue/remote 的观察）；manifest 只更新实现元数据。
            existing.contract_digest = incoming.contract_digest.clone();
            if incoming.package_digest.is_some() {
                existing.package_digest = incoming.package_digest.clone();
            }
            if incoming.trust_level.is_some() {
                existing.trust_level = incoming.trust_level;
            }
            existing.platform_os = incoming.platform_os.clone();
            existing.platform_arch = incoming.platform_arch.clone();
            existing.test_only = incoming.test_only;
            existing.deprecated = incoming.deprecated;
            add_source(&mut existing.sources, OfferOrigin::ProviderManifest);
        } else {
            list.push(incoming);
        }
    }

    // ------------------------------------------------------------------
    // 本机 Kernel::catalogue() 快照（availability 的本地权威观察）
    // ------------------------------------------------------------------

    /// 把 Kernel::catalogue() 的条目汇入为本地 offers；只接受带 providerId 的条目。
    /// 返回实际应用的条目数。一个条目不含 provider 时不会虚构 offer（保留契约供 gap 说明）。
    pub fn ingest_local_catalogue(&mut self, entries: &[CatalogueEntry]) -> usize {
        let device_id = self.local_node_id.clone();
        let location = self.location_for(&device_id);
        let mut applied = 0usize;
        for entry in entries {
            let Some(provider_id) = entry.provider_id.clone() else {
                continue;
            };
            let key = CapabilityKey::new(entry.capability.clone(), entry.major);
            let offer = CapabilityOffer {
                key,
                contract_digest: entry.contract_digest.clone(),
                device_id: device_id.clone(),
                location,
                provider_id: Some(provider_id),
                provider_version: entry.provider_version.clone(),
                package_digest: None,
                trust_level: None,
                platform_os: Vec::new(),
                platform_arch: Vec::new(),
                available: entry.available,
                unavailable_reason: entry.unavailable_reason.clone(),
                test_only: entry.test_only,
                deprecated: entry.deprecated,
                last_seen_unix_ms: None,
                sources: vec![OfferOrigin::LocalCatalogue],
            };
            self.upsert_catalogue_offer(offer);
            applied += 1;
        }
        applied
    }

    fn upsert_catalogue_offer(&mut self, incoming: CapabilityOffer) {
        let list = self.offers.entry(incoming.key.clone()).or_default();
        if let Some(existing) = list
            .iter_mut()
            .find(|item| same_offer_identity(item, &incoming))
        {
            // 本机 catalogue 是本地可用性的权威观察；保留 manifest 提供的 trust/platform/packageDigest。
            existing.contract_digest = incoming.contract_digest;
            existing.available = incoming.available;
            existing.unavailable_reason = incoming.unavailable_reason;
            existing.test_only = incoming.test_only;
            existing.deprecated = incoming.deprecated;
            add_source(&mut existing.sources, OfferOrigin::LocalCatalogue);
        } else {
            list.push(incoming);
        }
    }

    // ------------------------------------------------------------------
    // M3 RemoteDirectory（对端广告；只是线索）
    // ------------------------------------------------------------------

    /// 用某个 RemoteDirectory 的当前快照**替换**本索引中所有 remote_directory 来源的 offers。
    /// 不会触碰 local_catalogue / manifest 来源的 offers。返回同步计数。
    pub fn sync_remote_directory(&mut self, directory: &RemoteDirectory) -> RemoteSyncReport {
        let before: usize = self
            .offers
            .values()
            .flatten()
            .filter(|offer| offer.has_source(OfferOrigin::RemoteDirectory))
            .count();
        for list in self.offers.values_mut() {
            list.retain(|offer| !offer.has_source(OfferOrigin::RemoteDirectory));
        }
        self.offers.retain(|_, list| !list.is_empty());
        let entries = directory.entries();
        let entries_seen = entries.len();
        let offers_added = self.ingest_remote_entries(&entries);
        RemoteSyncReport {
            entries_seen,
            offers_added,
            offers_removed: before,
        }
    }

    /// 直接汇入远端目录条目（通常由 sync_remote_directory 调用，测试/适配器也可直接用）。
    /// 返回处理的条目数；同一 (node, capability@major) 重复条目会合并更新（未见到的旧条目请用 sync 清除）。
    pub fn ingest_remote_entries(&mut self, entries: &[RemoteCapabilityEntry]) -> usize {
        let mut count = 0usize;
        for entry in entries {
            let key = CapabilityKey::new(entry.capability.clone(), entry.major);
            let device_id = entry.node_id.clone();
            let location = self.location_for(&device_id);
            let offer = CapabilityOffer {
                key,
                contract_digest: entry.contract_digest.clone(),
                device_id,
                location,
                provider_id: None,
                provider_version: None,
                package_digest: None,
                trust_level: None,
                platform_os: Vec::new(),
                platform_arch: Vec::new(),
                available: entry.available,
                unavailable_reason: entry.unavailable_reason.clone(),
                test_only: false,
                deprecated: false,
                last_seen_unix_ms: Some(entry.last_seen_unix_ms),
                sources: vec![OfferOrigin::RemoteDirectory],
            };
            self.upsert_remote_offer(offer);
            count += 1;
        }
        count
    }

    fn upsert_remote_offer(&mut self, incoming: CapabilityOffer) {
        let list = self.offers.entry(incoming.key.clone()).or_default();
        if let Some(existing) = list
            .iter_mut()
            .find(|item| same_offer_identity(item, &incoming))
        {
            existing.contract_digest = incoming.contract_digest;
            existing.available = incoming.available;
            existing.unavailable_reason = incoming.unavailable_reason;
            existing.last_seen_unix_ms = incoming.last_seen_unix_ms;
            existing.location = incoming.location;
            add_source(&mut existing.sources, OfferOrigin::RemoteDirectory);
        } else {
            list.push(incoming);
        }
    }

    /// 设备下线/移除：清掉该 deviceId 的所有 offers 与设备元数据。返回移除的 offer 数量。
    pub fn remove_device(&mut self, device_id: &str) -> usize {
        let mut removed = 0usize;
        for list in self.offers.values_mut() {
            let before = list.len();
            list.retain(|offer| offer.device_id != device_id);
            removed += before - list.len();
        }
        self.offers.retain(|_, list| !list.is_empty());
        self.devices.remove(device_id);
        removed
    }

    /// Provider 卸载：移除某设备上某 provider 的所有 offers，返回移除数。
    pub fn remove_provider(&mut self, device_id: &str, provider_id: &str) -> usize {
        let mut removed = 0usize;
        for list in self.offers.values_mut() {
            let before = list.len();
            list.retain(|offer| {
                !(offer.device_id == device_id && offer.provider_id.as_deref() == Some(provider_id))
            });
            removed += before - list.len();
        }
        self.offers.retain(|_, list| !list.is_empty());
        removed
    }
}

// ----------------------------------------------------------------------------
// helpers
// ----------------------------------------------------------------------------

fn same_offer_identity(left: &CapabilityOffer, right: &CapabilityOffer) -> bool {
    left.device_id == right.device_id
        && left.provider_id == right.provider_id
        && left.provider_version == right.provider_version
}

fn add_source(sources: &mut Vec<OfferOrigin>, origin: OfferOrigin) {
    if !sources.contains(&origin) {
        sources.push(origin);
    }
    sources.sort();
    sources.dedup();
}

fn sort_offers(offers: &mut [CapabilityOffer]) {
    offers.sort_by(|a, b| {
        a.device_id
            .cmp(&b.device_id)
            .then_with(|| a.provider_id.cmp(&b.provider_id))
            .then_with(|| a.provider_version.cmp(&b.provider_version))
            .then_with(|| a.contract_digest.cmp(&b.contract_digest))
            .then_with(|| a.sources.cmp(&b.sources))
    });
}

fn string_list(value: Option<&JsonValue>) -> Vec<String> {
    value
        .and_then(JsonValue::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(|value| value.to_string()))
                .collect()
        })
        .unwrap_or_default()
}

fn parse_permissions(document: &JsonValue) -> Vec<PermissionSpec> {
    document
        .lookup("permissions")
        .and_then(JsonValue::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let scope = item
                        .lookup("scope")
                        .and_then(JsonValue::as_str)?
                        .to_string();
                    Some(PermissionSpec {
                        scope,
                        resource: item
                            .lookup("resource")
                            .and_then(JsonValue::as_str)
                            .map(|value| value.to_string()),
                        reason: item
                            .lookup("reason")
                            .and_then(JsonValue::as_str)
                            .map(|value| value.to_string()),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn parse_resources(document: &JsonValue) -> Vec<ResourceSpec> {
    document
        .lookup("resources")
        .and_then(JsonValue::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let role = item
                        .lookup("role")
                        .and_then(JsonValue::as_str)
                        .and_then(ResourceRole::parse)?;
                    let kind = item.lookup("kind").and_then(JsonValue::as_str)?.to_string();
                    Some(ResourceSpec {
                        role,
                        kind,
                        media_type: item
                            .lookup("mediaType")
                            .and_then(JsonValue::as_str)
                            .map(|value| value.to_string()),
                        immutable: item.lookup("immutable").and_then(JsonValue::as_bool),
                        ttl_ms: item
                            .lookup("ttlMs")
                            .and_then(JsonValue::as_integer)
                            .and_then(|n| u64::try_from(n).ok()),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn named_types(document: &JsonValue) -> BTreeMap<String, JsonValue> {
    let mut out = BTreeMap::new();
    if let Some(items) = document.lookup("types").and_then(JsonValue::as_array) {
        for item in items {
            if let (Some(name), Some(ty)) = (
                item.lookup("name").and_then(JsonValue::as_str),
                item.lookup("type").cloned(),
            ) {
                out.insert(name.to_string(), ty);
            }
        }
    }
    out
}

/// 解析 manifest 里对发现有用的字段，返回 (providerId, providerVersion, offers)。
/// 不替代 kitx_standard::manifest::validate_manifest：调用方应把已通过标准校验的 manifest 交给索引。
fn parse_manifest_offers(
    manifest: &JsonValue,
    device_id: &str,
    location: Location,
) -> Result<(String, String, Vec<CapabilityOffer>), IndexError> {
    let schema = manifest
        .lookup("schema")
        .and_then(JsonValue::as_str)
        .unwrap_or("");
    if schema != crate::MANIFEST_SCHEMA_ID {
        return Err(IndexError::InvalidManifest {
            message: format!("manifest.schema must be {}", crate::MANIFEST_SCHEMA_ID),
        });
    }
    let provider = manifest
        .lookup("provider")
        .ok_or_else(|| IndexError::InvalidManifest {
            message: "manifest lacks provider".to_string(),
        })?;
    let provider_id = provider
        .lookup("id")
        .and_then(JsonValue::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| IndexError::InvalidManifest {
            message: "manifest.provider.id is required".to_string(),
        })?
        .to_string();
    if provider_id == "kitx.host.unbound" {
        return Err(IndexError::InvalidManifest {
            message: "kitx.host.unbound is reserved and cannot be a real provider".to_string(),
        });
    }
    let provider_version = provider
        .lookup("version")
        .and_then(JsonValue::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| IndexError::InvalidManifest {
            message: "manifest.provider.version is required".to_string(),
        })?
        .to_string();
    let package_digest = provider
        .lookup("distribution")
        .and_then(|distribution| distribution.lookup("packageDigest"))
        .and_then(JsonValue::as_str)
        .map(|value| value.to_string());
    let platform = manifest.lookup("platform");
    let platform_os = string_list(platform.and_then(|value| value.lookup("os")));
    let platform_arch = string_list(platform.and_then(|value| value.lookup("arch")));
    let trust_level = manifest
        .lookup("trust")
        .and_then(|trust| trust.lookup("level"))
        .and_then(JsonValue::as_str)
        .and_then(TrustLevel::parse);
    let flags = manifest.lookup("flags");
    let test_only = flags
        .and_then(|value| value.lookup("testOnly"))
        .and_then(JsonValue::as_bool)
        .unwrap_or(false);
    let deprecated_flag = flags
        .and_then(|value| value.lookup("deprecated"))
        .and_then(JsonValue::as_bool)
        .unwrap_or(false);
    let provides = manifest
        .lookup("provides")
        .and_then(JsonValue::as_array)
        .ok_or_else(|| IndexError::InvalidManifest {
            message: "manifest.provides must be an array".to_string(),
        })?;

    let mut offers = Vec::new();
    let mut seen: BTreeSet<CapabilityKey> = BTreeSet::new();
    for claim in provides {
        let capability = claim
            .lookup("capability")
            .and_then(JsonValue::as_str)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| IndexError::InvalidManifest {
                message: "provides[] entry lacks capability".to_string(),
            })?
            .to_string();
        let major_value = claim
            .lookup("major")
            .and_then(JsonValue::as_integer)
            .ok_or_else(|| IndexError::InvalidManifest {
                message: format!("provides[] entry {} lacks major", capability),
            })?;
        let major = u32::try_from(major_value).map_err(|_| IndexError::InvalidManifest {
            message: format!("provides[] entry {} major is outside u32", capability),
        })?;
        if major == 0 {
            return Err(IndexError::InvalidManifest {
                message: format!("provides[] entry {} major must be >= 1", capability),
            });
        }
        let contract_digest = claim
            .lookup("contractDigest")
            .and_then(JsonValue::as_str)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| IndexError::InvalidManifest {
                message: format!("provides[] entry {} lacks contractDigest", capability),
            })?
            .to_string();
        let key = CapabilityKey::new(capability, major);
        if !seen.insert(key.clone()) {
            return Err(IndexError::InvalidManifest {
                message: format!("duplicate capability claim in manifest: {}", key),
            });
        }
        offers.push(CapabilityOffer {
            key,
            contract_digest,
            device_id: device_id.to_string(),
            location,
            provider_id: Some(provider_id.clone()),
            provider_version: Some(provider_version.clone()),
            package_digest: package_digest.clone(),
            trust_level,
            platform_os: platform_os.clone(),
            platform_arch: platform_arch.clone(),
            available: false,
            unavailable_reason: Some("availability_not_observed".to_string()),
            test_only,
            deprecated: deprecated_flag,
            last_seen_unix_ms: None,
            sources: vec![OfferOrigin::ProviderManifest],
        });
    }
    Ok((provider_id, provider_version, offers))
}

/// 测试/适配器便捷：从 json 文本读取契约。
pub fn parse_contract_text(text: &str) -> Result<JsonValue, IndexError> {
    parse_json(text).map_err(|error| IndexError::InvalidContract {
        message: format!("invalid JSON: {}", error),
    })
}
