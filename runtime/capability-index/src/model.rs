//! 能力索引的纯数据结构（不执行 I/O、不持有锁、不调用授权器）。

use std::collections::BTreeMap;
use std::fmt;

pub use kitx_kernel::Effects;
use kitx_kernel::{Approval, ContractSemantics, ContractStatus, Cost};
use kitx_standard::json::{to_json_string, JsonValue};

/// 能力契约的调用键：`capability@major`。索引按它聚合，同契约多实现只列一次。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CapabilityKey {
    pub capability: String,
    pub major: u32,
}

impl CapabilityKey {
    pub fn new(capability: impl Into<String>, major: u32) -> Self {
        Self {
            capability: capability.into(),
            major,
        }
    }

    /// 解析 `capability@major`（capability 自身不含 `@`）。
    pub fn parse(text: &str) -> Option<Self> {
        let (capability, major_text) = text.trim().rsplit_once('@')?;
        if capability.is_empty() || capability.contains('@') {
            return None;
        }
        if major_text.is_empty() || !major_text.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        if major_text.len() > 1 && major_text.starts_with('0') {
            return None;
        }
        let major = major_text.parse::<u32>().ok()?;
        if major == 0 {
            return None;
        }
        Some(Self {
            capability: capability.to_string(),
            major,
        })
    }

    pub fn as_string(&self) -> String {
        format!("{}@{}", self.capability, self.major)
    }
}

impl fmt::Display for CapabilityKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}@{}", self.capability, self.major)
    }
}

/// 模型侧工具名：`kitx.image.resize@1` → `kitx_image_resize_v1`；最长 64 字节。
/// 不在名字里携带契约摘要（摘要单独放在 `contract_digest`；绑定核验不靠名字）。
pub fn tool_name_for(key: &CapabilityKey) -> String {
    let mut base = String::with_capacity(key.capability.len());
    for ch in key.capability.chars() {
        if ch.is_ascii_alphanumeric() {
            base.push(ch.to_ascii_lowercase());
        } else {
            base.push('_');
        }
    }
    let suffix = format!("_v{}", key.major);
    if base.len() + suffix.len() <= 64 {
        return format!("{}{}", base, suffix);
    }
    // 超长名字：保留前缀 + 稳定短哈希，既避免碰撞也不把完整摘要塞进工具名。
    let digest = kitx_standard::kcj::digest_canonical(&key.as_string());
    let hash: String = digest
        .rsplit(':')
        .next()
        .unwrap_or("")
        .chars()
        .take(8)
        .collect();
    let prefix_len = 64usize.saturating_sub(suffix.len() + 1 + hash.len());
    let end = prefix_len.min(base.len());
    format!("{}_{}{}", &base[..end], hash, suffix)
}

/// 某次实现观察来自哪里（合并同一 offer 时保留来源集合）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum OfferOrigin {
    LocalCatalogue,
    ProviderManifest,
    RemoteDirectory,
}

impl OfferOrigin {
    pub fn as_str(self) -> &'static str {
        match self {
            OfferOrigin::LocalCatalogue => "local_catalogue",
            OfferOrigin::ProviderManifest => "provider_manifest",
            OfferOrigin::RemoteDirectory => "remote_directory",
        }
    }
}

/// 相对本 Node 的位置：本机或远程 Node。远端目录条目本身只是对端广告。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Location {
    Local,
    Remote,
}

impl Location {
    pub fn as_str(self) -> &'static str {
        match self {
            Location::Local => "local",
            Location::Remote => "remote",
        }
    }
    pub fn is_local(self) -> bool {
        self == Location::Local
    }
}

/// manifest `trust.level`（执行信任等级，不是授权）。
/// 顺序：Restricted < Isolated < Trusted（越低权限优先可用作并列时的偏好）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TrustLevel {
    Restricted,
    Isolated,
    Trusted,
}

impl TrustLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            TrustLevel::Restricted => "restricted",
            TrustLevel::Isolated => "isolated",
            TrustLevel::Trusted => "trusted",
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "restricted" => Some(TrustLevel::Restricted),
            "isolated" => Some(TrustLevel::Isolated),
            "trusted" => Some(TrustLevel::Trusted),
            _ => None,
        }
    }
}

/// 设备类别：只用于理解用户偏好（例如“电脑”）与确定性排序，不是安全判定。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DeviceKind {
    Desktop,
    Laptop,
    Phone,
    Tablet,
    Server,
    Other,
    Unknown,
}

impl DeviceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            DeviceKind::Desktop => "desktop",
            DeviceKind::Laptop => "laptop",
            DeviceKind::Phone => "phone",
            DeviceKind::Tablet => "tablet",
            DeviceKind::Server => "server",
            DeviceKind::Other => "other",
            DeviceKind::Unknown => "unknown",
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "desktop" => Some(DeviceKind::Desktop),
            "laptop" => Some(DeviceKind::Laptop),
            "phone" => Some(DeviceKind::Phone),
            "tablet" => Some(DeviceKind::Tablet),
            "server" => Some(DeviceKind::Server),
            "other" => Some(DeviceKind::Other),
            "unknown" => Some(DeviceKind::Unknown),
            _ => None,
        }
    }
    /// 用户口语里的“电脑”可同时指向桌面机与笔记本。
    pub fn is_computer(self) -> bool {
        matches!(self, DeviceKind::Desktop | DeviceKind::Laptop)
    }
}

/// 设备描述：调用方可就已知设备登记；未登记的设备按 `Unknown` 处理但不编造。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceInfo {
    pub node_id: String,
    pub display_name: Option<String>,
    pub kind: DeviceKind,
    pub os: Option<String>,
    pub arch: Option<String>,
    pub tags: Vec<String>,
}

impl DeviceInfo {
    pub fn new(node_id: impl Into<String>) -> Self {
        Self {
            node_id: node_id.into(),
            display_name: None,
            kind: DeviceKind::Unknown,
            os: None,
            arch: None,
            tags: Vec::new(),
        }
    }
    pub fn with_display_name(mut self, name: impl Into<String>) -> Self {
        self.display_name = Some(name.into());
        self
    }
    pub fn with_kind(mut self, kind: DeviceKind) -> Self {
        self.kind = kind;
        self
    }
    pub fn with_os(mut self, os: impl Into<String>) -> Self {
        self.os = Some(os.into());
        self
    }
    pub fn with_arch(mut self, arch: impl Into<String>) -> Self {
        self.arch = Some(arch.into());
        self
    }
    pub fn with_tags(mut self, tags: Vec<String>) -> Self {
        self.tags = tags;
        self
    }
}

/// 契约声明的一条权限要求（`reason` 是呈现给用户/模型的解释，不是授权）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PermissionSpec {
    pub scope: String,
    pub resource: Option<String>,
    pub reason: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ResourceRole {
    Consumes,
    Produces,
}

impl ResourceRole {
    pub fn as_str(self) -> &'static str {
        match self {
            ResourceRole::Consumes => "consumes",
            ResourceRole::Produces => "produces",
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "consumes" => Some(ResourceRole::Consumes),
            "produces" => Some(ResourceRole::Produces),
            _ => None,
        }
    }
}

/// 契约的资源声明（只有类别与生命周期承诺，不含具体字节）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceSpec {
    pub role: ResourceRole,
    pub kind: String,
    pub media_type: Option<String>,
    pub immutable: Option<bool>,
    pub ttl_ms: Option<u64>,
}

/// 给 LLM 的短字段摘要（来自 request/response record 的顶层字段）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldBrief {
    pub name: String,
    pub type_summary: String,
    pub required: bool,
    pub description: Option<String>,
}

/// 一条实现/观察。同契约的多个 offer 才表示多 Provider/多设备可用性。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapabilityOffer {
    pub key: CapabilityKey,
    pub contract_digest: String,
    pub device_id: String,
    pub location: Location,
    /// 远端目录广告不带 provider 身份（None），本地 manifest/catalogue 才有。
    pub provider_id: Option<String>,
    pub provider_version: Option<String>,
    pub package_digest: Option<String>,
    pub trust_level: Option<TrustLevel>,
    /// manifest 的 `platform.os`（能力提供者声明的平台），不是设备实测。
    pub platform_os: Vec<String>,
    pub platform_arch: Vec<String>,
    pub available: bool,
    pub unavailable_reason: Option<String>,
    pub test_only: bool,
    pub deprecated: bool,
    /// 远端目录的 lastSeenUnixMs；本机观察没有这个字段。
    pub last_seen_unix_ms: Option<i64>,
    pub sources: Vec<OfferOrigin>,
}

impl CapabilityOffer {
    pub fn is_available(&self) -> bool {
        self.available
    }
    pub fn provider_label(&self) -> String {
        match (&self.provider_id, &self.provider_version) {
            (Some(id), Some(version)) => format!("{}@{}", id, version),
            (Some(id), None) => id.clone(),
            (None, _) => "(provider not reported)".to_string(),
        }
    }
    pub fn has_source(&self, origin: OfferOrigin) -> bool {
        self.sources.contains(&origin)
    }
}

/// 给 LLM 的工具定义（input schema 是 JSON 文本，便于网关直接放入模型请求）。
#[derive(Clone, Debug, PartialEq)]
pub struct ToolDefinition {
    pub capability_id: String,
    pub name: String,
    pub description: String,
    pub input_schema_json: String,
    pub contract_digest: String,
    /// 仅当 request 根及生成到的嵌套 record 都为 closed（additionalProperties:false）。
    pub closed_world: bool,
}

/// 完整 schema：input 供工具调用，output 供 Workflow 类型检查/规划。
#[derive(Clone, Debug, PartialEq)]
pub struct CapabilitySchema {
    pub capability_id: String,
    pub name: String,
    pub description: String,
    pub input_schema: JsonValue,
    pub output_schema: JsonValue,
    pub closed_world: bool,
    pub contract_digest: String,
}

impl CapabilitySchema {
    pub fn input_schema_json(&self) -> String {
        to_json_string(&self.input_schema)
    }
    pub fn output_schema_json(&self) -> String {
        to_json_string(&self.output_schema)
    }
    pub fn tool_definition(&self) -> ToolDefinition {
        ToolDefinition {
            capability_id: self.capability_id.clone(),
            name: self.name.clone(),
            description: self.description.clone(),
            input_schema_json: self.input_schema_json(),
            contract_digest: self.contract_digest.clone(),
            closed_world: self.closed_world,
        }
    }
}

/// 一个已索引的契约（事实来自 Capability Contract）。
#[derive(Clone, Debug, PartialEq)]
pub struct ContractRecord {
    pub key: CapabilityKey,
    pub digest: String,
    pub minor: u32,
    pub status: ContractStatus,
    pub summary: String,
    pub description: String,
    pub permissions: Vec<PermissionSpec>,
    pub resources: Vec<ResourceSpec>,
    pub errors: Vec<String>,
    pub semantics: ContractSemantics,
    pub input_fields: Vec<FieldBrief>,
    pub output_fields: Vec<FieldBrief>,
    pub schema: CapabilitySchema,
    /// 契约原始 request KTM 类型表达式（供 Workflow 类型检查；不是生成后的 JSON Schema）。
    pub request_type: JsonValue,
    /// 契约原始 response KTM 类型表达式。
    pub response_type: JsonValue,
    /// 契约 `types` 命名类型表（name → KTM 类型表达式），供 ref 解析。
    pub type_definitions: BTreeMap<String, JsonValue>,
}

impl ContractRecord {
    pub fn capability_id(&self) -> String {
        self.key.as_string()
    }
    pub fn requires_approval(&self) -> bool {
        self.semantics.approval == Approval::Required
    }
}

/// 一条能力条目：契约 + 观察到的实现。
#[derive(Clone, Debug, PartialEq)]
pub struct CapabilityEntry {
    pub contract: ContractRecord,
    pub offers: Vec<CapabilityOffer>,
}

impl CapabilityEntry {
    pub fn capability_id(&self) -> String {
        self.contract.capability_id()
    }
    /// 是否有至少一个摘要一致且可用的 offer（不代表已通过授权/信任过滤）。
    pub fn has_available_offer(&self) -> bool {
        self.offers
            .iter()
            .any(|offer| offer.available && offer.contract_digest == self.contract.digest)
    }
    pub fn card(&self) -> CapabilityCard {
        CapabilityCard::from_parts(&self.contract, &self.offers)
    }
}

/// 给模型看的短卡片（06 §3 的 CapabilityCard）：不含完整 schema；按需再取。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapabilityCard {
    pub capability_id: String,
    pub summary: String,
    pub tags: Vec<String>,
    pub input_fields: Vec<FieldBrief>,
    pub output_fields: Vec<FieldBrief>,
    pub effects: Effects,
    pub approval: Approval,
    pub cost: Cost,
    pub status: ContractStatus,
    pub permissions: Vec<PermissionSpec>,
    pub contract_digest: String,
    pub available: bool,
    pub available_devices: Vec<String>,
    pub providers: Vec<String>,
    pub platforms: Vec<String>,
    pub trust_levels: Vec<TrustLevel>,
    pub deprecated: bool,
}

impl CapabilityCard {
    pub(crate) fn from_parts(record: &ContractRecord, offers: &[CapabilityOffer]) -> Self {
        // 只认摘要一致的 offer；摘要不同的实现不得冒充该契约可用。
        let same_digest: Vec<&CapabilityOffer> = offers
            .iter()
            .filter(|offer| offer.contract_digest == record.digest)
            .collect();
        let available_devices = sorted_unique(
            same_digest
                .iter()
                .filter(|offer| offer.available)
                .map(|offer| offer.device_id.clone()),
        );
        let providers = sorted_unique(same_digest.iter().filter_map(|offer| {
            offer
                .provider_id
                .as_ref()
                .map(|id| match &offer.provider_version {
                    Some(version) => format!("{}@{}", id, version),
                    None => id.clone(),
                })
        }));
        let platforms = sorted_unique(
            same_digest
                .iter()
                .flat_map(|offer| offer.platform_os.clone()),
        );
        let trust_levels = sorted_unique(same_digest.iter().filter_map(|offer| offer.trust_level));
        let deprecated = record.status == ContractStatus::Deprecated
            || record.status == ContractStatus::Removed
            || same_digest.iter().any(|offer| offer.deprecated);
        Self {
            capability_id: record.capability_id(),
            summary: record.summary.clone(),
            tags: derive_tags(record),
            input_fields: record.input_fields.clone(),
            output_fields: record.output_fields.clone(),
            effects: record.semantics.effects,
            approval: record.semantics.approval,
            cost: record.semantics.cost,
            status: record.status,
            permissions: record.permissions.clone(),
            contract_digest: record.digest.clone(),
            available: !available_devices.is_empty(),
            available_devices,
            providers,
            platforms,
            trust_levels,
            deprecated,
        }
    }
}

/// 从契约推导的检索标签（不是人工维护的全文索引；可用于模型理解分组）。
pub(crate) fn derive_tags(record: &ContractRecord) -> Vec<String> {
    let mut tags = Vec::new();
    for segment in record.key.capability.split('.') {
        if segment != "kitx" && !segment.is_empty() {
            tags.push(segment.to_string());
        }
    }
    for permission in &record.permissions {
        if !permission.scope.is_empty() {
            tags.push(permission.scope.clone());
        }
    }
    for resource in &record.resources {
        if !resource.kind.is_empty() {
            tags.push(resource.kind.clone());
        }
    }
    tags.sort();
    tags.dedup();
    tags
}

fn sorted_unique<T: Ord>(values: impl Iterator<Item = T>) -> Vec<T> {
    let mut out: Vec<T> = values.collect();
    out.sort();
    out.dedup();
    out
}
