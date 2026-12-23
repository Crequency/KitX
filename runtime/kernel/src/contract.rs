//! Capability Contract 目录（spec/04）：注册、摘要/语义解析与标准目录加载。
//! 契约文档的合法性校验完全复用 `kitx_standard::contract::validate_contract_document`。

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

use kitx_standard::contract::{validate_contract_document, Standard};
use kitx_standard::json::{parse_json, JsonValue};

use crate::error::{ErrorCode, KernelError};
use crate::util::{string_array, Obj};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContractStatus {
    Draft,
    Stable,
    Deprecated,
    Removed,
}

impl ContractStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            ContractStatus::Draft => "draft",
            ContractStatus::Stable => "stable",
            ContractStatus::Deprecated => "deprecated",
            ContractStatus::Removed => "removed",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "draft" => Some(ContractStatus::Draft),
            "stable" => Some(ContractStatus::Stable),
            "deprecated" => Some(ContractStatus::Deprecated),
            "removed" => Some(ContractStatus::Removed),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effects {
    Pure,
    Reads,
    Writes,
    External,
    Destructive,
}

impl Effects {
    pub fn as_str(self) -> &'static str {
        match self {
            Effects::Pure => "pure",
            Effects::Reads => "reads",
            Effects::Writes => "writes",
            Effects::External => "external",
            Effects::Destructive => "destructive",
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "pure" => Some(Effects::Pure),
            "reads" => Some(Effects::Reads),
            "writes" => Some(Effects::Writes),
            "external" => Some(Effects::External),
            "destructive" => Some(Effects::Destructive),
            _ => None,
        }
    }
    /// 可能有系统外/破坏性副作用：幂等键缺失拒绝、期限到期只能 `unknown`。
    pub fn is_risky(self) -> bool {
        matches!(self, Effects::External | Effects::Destructive)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Idempotency {
    None,
    Natural,
    CallerKey,
}

impl Idempotency {
    pub fn as_str(self) -> &'static str {
        match self {
            Idempotency::None => "none",
            Idempotency::Natural => "natural",
            Idempotency::CallerKey => "caller_key",
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "none" => Some(Idempotency::None),
            "natural" => Some(Idempotency::Natural),
            "caller_key" => Some(Idempotency::CallerKey),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cancellation {
    Immediate,
    Cooperative,
    None,
}

impl Cancellation {
    pub fn as_str(self) -> &'static str {
        match self {
            Cancellation::Immediate => "immediate",
            Cancellation::Cooperative => "cooperative",
            Cancellation::None => "none",
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "immediate" => Some(Cancellation::Immediate),
            "cooperative" => Some(Cancellation::Cooperative),
            "none" => Some(Cancellation::None),
            _ => None,
        }
    }
    pub fn is_cancellable(self) -> bool {
        !matches!(self, Cancellation::None)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Concurrency {
    Any,
    SinglePerSubject,
    SinglePerResource,
}

impl Concurrency {
    pub fn as_str(self) -> &'static str {
        match self {
            Concurrency::Any => "any",
            Concurrency::SinglePerSubject => "single_per_subject",
            Concurrency::SinglePerResource => "single_per_resource",
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "any" => Some(Concurrency::Any),
            "single_per_subject" => Some(Concurrency::SinglePerSubject),
            "single_per_resource" => Some(Concurrency::SinglePerResource),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Approval {
    Never,
    Optional,
    Required,
}

impl Approval {
    pub fn as_str(self) -> &'static str {
        match self {
            Approval::Never => "never",
            Approval::Optional => "optional",
            Approval::Required => "required",
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "never" => Some(Approval::Never),
            "optional" => Some(Approval::Optional),
            "required" => Some(Approval::Required),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cost {
    Free,
    Metered,
}

impl Cost {
    pub fn as_str(self) -> &'static str {
        match self {
            Cost::Free => "free",
            Cost::Metered => "metered",
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "free" => Some(Cost::Free),
            "metered" => Some(Cost::Metered),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Restore {
    None,
    Snapshot,
    Trash,
    Compensate,
}

impl Restore {
    pub fn as_str(self) -> &'static str {
        match self {
            Restore::None => "none",
            Restore::Snapshot => "snapshot",
            Restore::Trash => "trash",
            Restore::Compensate => "compensate",
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "none" => Some(Restore::None),
            "snapshot" => Some(Restore::Snapshot),
            "trash" => Some(Restore::Trash),
            "compensate" => Some(Restore::Compensate),
            _ => None,
        }
    }
}

/// 契约 `semantics` 的解析结果（缺省取 spec/04 §5 的保守默认值）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContractSemantics {
    pub effects: Effects,
    pub idempotency: Idempotency,
    pub cancellation: Cancellation,
    pub concurrency: Concurrency,
    pub approval: Approval,
    pub cost: Cost,
    pub restore: Restore,
    pub deterministic: bool,
    pub default_deadline_ms: u64,
    pub max_deadline_ms: u64,
}

impl Default for ContractSemantics {
    fn default() -> Self {
        Self {
            effects: Effects::Pure,
            idempotency: Idempotency::None,
            cancellation: Cancellation::Cooperative,
            concurrency: Concurrency::Any,
            approval: Approval::Never,
            cost: Cost::Free,
            restore: Restore::None,
            deterministic: true,
            default_deadline_ms: 10_000,
            max_deadline_ms: 300_000,
        }
    }
}

impl ContractSemantics {
    pub fn from_json(semantics: Option<&JsonValue>) -> Self {
        let mut out = Self::default();
        let Some(sem) = semantics else {
            return out;
        };
        if let Some(v) = sem
            .lookup("effects")
            .and_then(|v| v.as_str())
            .and_then(Effects::parse)
        {
            out.effects = v;
        }
        if let Some(v) = sem
            .lookup("idempotency")
            .and_then(|v| v.as_str())
            .and_then(Idempotency::parse)
        {
            out.idempotency = v;
        }
        if let Some(v) = sem
            .lookup("cancellation")
            .and_then(|v| v.as_str())
            .and_then(Cancellation::parse)
        {
            out.cancellation = v;
        }
        if let Some(v) = sem
            .lookup("concurrency")
            .and_then(|v| v.as_str())
            .and_then(Concurrency::parse)
        {
            out.concurrency = v;
        }
        if let Some(v) = sem
            .lookup("approval")
            .and_then(|v| v.as_str())
            .and_then(Approval::parse)
        {
            out.approval = v;
        }
        if let Some(v) = sem
            .lookup("cost")
            .and_then(|v| v.as_str())
            .and_then(Cost::parse)
        {
            out.cost = v;
        }
        if let Some(v) = sem
            .lookup("restore")
            .and_then(|v| v.as_str())
            .and_then(Restore::parse)
        {
            out.restore = v;
        }
        if let Some(v) = sem.lookup("deterministic").and_then(|v| v.as_bool()) {
            out.deterministic = v;
        }
        if let Some(v) = sem.lookup("defaultDeadlineMs").and_then(|v| v.as_integer()) {
            if v >= 1 {
                out.default_deadline_ms = v as u64;
            }
        }
        if let Some(v) = sem.lookup("maxDeadlineMs").and_then(|v| v.as_integer()) {
            if v >= 1 {
                out.max_deadline_ms = v as u64;
            }
        }
        if out.max_deadline_ms == 0 {
            out.max_deadline_ms = 1;
        }
        out
    }

    /// 按契约 `[1, maxDeadlineMs]` 夹取调用方给的相对期限；缺省用 `defaultDeadlineMs`。
    pub fn effective_timeout_ms(&self, timeout_ms: Option<u64>) -> u64 {
        let max = self.max_deadline_ms.max(1);
        let default = self.default_deadline_ms.clamp(1, max);
        timeout_ms.unwrap_or(default).clamp(1, max)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PermissionRequirement {
    pub scope: String,
    pub resource: Option<String>,
}

#[derive(Clone, Debug)]
pub struct ContractEntry {
    pub capability: String,
    pub major: u32,
    pub minor: u32,
    pub status: ContractStatus,
    pub summary: String,
    pub digest: String,
    pub document: JsonValue,
    pub semantics: ContractSemantics,
    pub permissions: Vec<PermissionRequirement>,
    pub errors: Vec<String>,
}

impl ContractEntry {
    pub fn requires_approval(&self) -> bool {
        self.semantics.approval == Approval::Required
    }
    pub fn key(&self) -> String {
        format!("{}@{}", self.capability, self.major)
    }
    pub fn permission_scopes(&self) -> Vec<String> {
        self.permissions.iter().map(|p| p.scope.clone()).collect()
    }
    pub fn permission_scopes_json(&self) -> JsonValue {
        string_array(&self.permission_scopes())
    }
}

/// 能力目录的一条（每个 `(capability, major)` 一条；有契约、可能还没有实现）。
#[derive(Clone, Debug)]
pub struct CatalogueEntry {
    pub capability: String,
    pub major: u32,
    pub contract_digest: String,
    pub contract_minor: u32,
    pub contract_status: ContractStatus,
    pub summary: String,
    pub provider_id: Option<String>,
    pub provider_version: Option<String>,
    pub available: bool,
    pub unavailable_reason: Option<String>,
    pub test_only: bool,
    pub deprecated: bool,
    pub effects: Effects,
    pub idempotency: Idempotency,
    pub cancellation: Cancellation,
    pub approval: Approval,
    pub permissions: Vec<PermissionRequirement>,
    pub default_deadline_ms: u64,
    pub max_deadline_ms: u64,
}

impl CatalogueEntry {
    pub fn key(&self) -> String {
        format!("{}@{}", self.capability, self.major)
    }

    pub fn to_json(&self) -> JsonValue {
        let permission_json = JsonValue::Array(
            self.permissions
                .iter()
                .map(|p| {
                    let mut o = Obj::new().str("scope", p.scope.clone());
                    if let Some(resource) = &p.resource {
                        o = o.str("resource", resource.clone());
                    }
                    o.build()
                })
                .collect(),
        );
        Obj::new()
            .str("capability", self.capability.clone())
            .u64("major", self.major as u64)
            .str("contractDigest", self.contract_digest.clone())
            .u64("contractMinor", self.contract_minor as u64)
            .str("contractStatus", self.contract_status.as_str())
            .str("summary", self.summary.clone())
            .opt_str("providerId", self.provider_id.clone())
            .opt_str("providerVersion", self.provider_version.clone())
            .bool("available", self.available)
            .opt_str("unavailableReason", self.unavailable_reason.clone())
            .bool("testOnly", self.test_only)
            .bool("deprecated", self.deprecated)
            .str("effects", self.effects.as_str())
            .str("idempotency", self.idempotency.as_str())
            .str("cancellation", self.cancellation.as_str())
            .str("approval", self.approval.as_str())
            .value("permissions", permission_json)
            .u64("defaultDeadlineMs", self.default_deadline_ms)
            .u64("maxDeadlineMs", self.max_deadline_ms)
            .build()
    }
}

/// 契约目录（可独立使用；Kernel 内部以 RwLock 持有）。
#[derive(Clone, Debug, Default)]
pub struct ContractCatalog {
    entries: HashMap<(String, u32), ContractEntry>,
}

impl ContractCatalog {
    pub fn new() -> Self {
        Self::default()
    }

    /// 注册契约。重复注册同摘要幂等；同 `capability@major` 不同摘要 → `contract_mismatch`。
    pub fn register(&mut self, document: JsonValue) -> Result<ContractEntry, KernelError> {
        validate_contract_document(&document).map_err(KernelError::from_kitx)?;
        let capability = document
            .lookup("capability")
            .and_then(|v| v.as_str())
            .ok_or_else(|| KernelError::internal("validated contract is missing capability"))?
            .to_string();
        let major = document
            .lookup("major")
            .and_then(|v| v.as_integer())
            .ok_or_else(|| KernelError::internal("validated contract is missing major"))?
            as u32;
        let minor = document
            .lookup("minor")
            .and_then(|v| v.as_integer())
            .unwrap_or(0) as u32;
        let digest = document
            .lookup("digest")
            .and_then(|v| v.as_str())
            .ok_or_else(|| KernelError::internal("validated contract is missing digest"))?
            .to_string();
        let summary = document
            .lookup("summary")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let status = document
            .lookup("status")
            .and_then(|v| v.as_str())
            .and_then(ContractStatus::parse)
            .unwrap_or(ContractStatus::Draft);
        let key = (capability.clone(), major);
        if let Some(existing) = self.entries.get(&key) {
            if existing.digest == digest {
                return Ok(existing.clone());
            }
            return Err(KernelError::new(
                ErrorCode::CONTRACT_MISMATCH,
                format!(
                    "a different contract is already registered for {}@{}",
                    capability, major
                ),
            ));
        }
        let semantics = ContractSemantics::from_json(document.lookup("semantics"));
        let permissions = parse_permissions(&document);
        let errors = document
            .lookup("errors")
            .and_then(|v| v.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(|i| i.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let entry = ContractEntry {
            capability,
            major,
            minor,
            status,
            summary,
            digest,
            document,
            semantics,
            permissions,
            errors,
        };
        self.entries.insert(key, entry.clone());
        Ok(entry)
    }

    /// 从 `standard/samples/contracts/*.contract.json` 批量注册（按文件名排序）。
    pub fn load_standard(&mut self, standard: &Standard) -> Result<usize, KernelError> {
        let dir = standard.contracts_dir();
        let read = fs::read_dir(&dir).map_err(|error| {
            KernelError::internal(format!(
                "cannot read contracts directory {}: {}",
                dir.display(),
                error
            ))
        })?;
        let mut files: Vec<PathBuf> = Vec::new();
        for entry in read {
            let entry = entry.map_err(|error| {
                KernelError::internal(format!("cannot enumerate contracts: {}", error))
            })?;
            let path = entry.path();
            let is_contract = path
                .file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.ends_with(".contract.json"))
                .unwrap_or(false);
            if is_contract {
                files.push(path);
            }
        }
        files.sort();
        let mut count = 0usize;
        for path in files {
            let text = fs::read_to_string(&path).map_err(|error| {
                KernelError::internal(format!(
                    "cannot read contract {}: {}",
                    path.display(),
                    error
                ))
            })?;
            let document = parse_json(&text).map_err(|error| {
                let k = error.to_kitx_error();
                KernelError::internal(format!(
                    "cannot parse contract {}: {}",
                    path.display(),
                    k.message
                ))
            })?;
            self.register(document)?;
            count += 1;
        }
        Ok(count)
    }

    pub fn get(&self, capability: &str, major: u32) -> Option<&ContractEntry> {
        self.entries.get(&(capability.to_string(), major))
    }

    pub fn majors(&self, capability: &str) -> Vec<u32> {
        let mut majors: Vec<u32> = self
            .entries
            .keys()
            .filter(|(cap, _)| cap == capability)
            .map(|(_, major)| *major)
            .collect();
        majors.sort_unstable();
        majors
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn entries_sorted(&self) -> Vec<&ContractEntry> {
        let mut entries: Vec<&ContractEntry> = self.entries.values().collect();
        entries.sort_by(|a, b| a.capability.cmp(&b.capability).then(a.major.cmp(&b.major)));
        entries
    }
}

fn parse_permissions(document: &JsonValue) -> Vec<PermissionRequirement> {
    document
        .lookup("permissions")
        .and_then(|v| v.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    item.lookup("scope").and_then(|v| v.as_str()).map(|scope| {
                        PermissionRequirement {
                            scope: scope.to_string(),
                            resource: item
                                .lookup("resource")
                                .and_then(|v| v.as_str())
                                .map(str::to_string),
                        }
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn standard_root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../standard")
    }

    #[test]
    fn loads_the_m1_contract_samples() {
        let mut catalog = ContractCatalog::new();
        let count = catalog
            .load_standard(&Standard::new(standard_root()))
            .expect("standard contracts load");
        assert!(
            count >= 2,
            "expected at least the two M1 sample contracts, got {}",
            count
        );
        let greet = catalog
            .get("kitx.example.greet", 1)
            .expect("greet@1")
            .clone();
        assert_eq!(
            greet.digest,
            "sha256:9ce5af44123010a52228c7ec0d94ec74e918ebaea501be4a930d8eec2cce8f81"
        );
        assert_eq!(greet.semantics.idempotency, Idempotency::Natural);
        assert_eq!(greet.semantics.cancellation, Cancellation::Cooperative);
        assert_eq!(greet.semantics.default_deadline_ms, 5000);
        assert_eq!(greet.semantics.max_deadline_ms, 30000);
        // 同文档重复注册幂等
        let again = catalog.register(greet.document.clone()).unwrap();
        assert_eq!(again.digest, greet.digest);
    }

    #[test]
    fn effective_timeout_clamps_to_the_contract_window() {
        let semantics = ContractSemantics {
            default_deadline_ms: 5000,
            max_deadline_ms: 30000,
            ..ContractSemantics::default()
        };
        assert_eq!(semantics.effective_timeout_ms(None), 5000);
        assert_eq!(semantics.effective_timeout_ms(Some(0)), 1);
        assert_eq!(semantics.effective_timeout_ms(Some(100)), 100);
        assert_eq!(semantics.effective_timeout_ms(Some(999_999)), 30000);
    }
}
