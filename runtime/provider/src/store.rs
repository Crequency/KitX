//! 契约文档与本地契约目录（从标准目录读取，不访问网络）。

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use kitx_standard::contract::validate_contract_document;
use kitx_standard::error::KitxError;
use kitx_standard::invocation::type_env_from_contract;
use kitx_standard::json::{self, JsonValue};
use kitx_standard::types::validate_value;

use crate::error::ProviderError;
use crate::manifest::PermissionRequirement;

/// 已通过 `kitx-standard` 校验的一份 Capability Contract。
#[derive(Clone, Debug, PartialEq)]
pub struct ContractDocument {
    document: JsonValue,
    digest: String,
    capability: String,
    major: u32,
    minor: u32,
    status: String,
    summary: String,
}

fn required_str(document: &JsonValue, key: &str) -> Result<String, ProviderError> {
    document
        .lookup(key)
        .and_then(|value| value.as_str())
        .map(|value| value.to_string())
        .ok_or_else(|| {
            ProviderError::invalid_argument(format!(
                "contract field {} is missing or not a string",
                key
            ))
        })
}

impl ContractDocument {
    /// 解析并校验 JSON 文本：语法错误（protocol.*）、KTM/契约/digest 校验（invalid_argument 等）
    /// 都经 `ProviderError::from_kitx` 保留 code 与 reason。
    pub fn parse(text: &str) -> Result<Self, ProviderError> {
        let document = json::parse_json(text)
            .map_err(|error| ProviderError::from_kitx(&error.to_kitx_error()))?;
        Self::from_value(document)
    }

    /// 校验一个已解析的契约文档。摘要必须已写在文档里并与内容一致。
    pub fn from_value(document: JsonValue) -> Result<Self, ProviderError> {
        validate_contract_document(&document).map_err(|error| ProviderError::from_kitx(&error))?;
        let capability = required_str(&document, "capability")?;
        let major = match document
            .lookup("major")
            .and_then(|value| value.as_integer())
        {
            Some(value) if value >= 1 && value <= u32::MAX as i128 => value as u32,
            _ => {
                return Err(ProviderError::invalid_argument(
                    "contract major must be a positive UInt32",
                ))
            }
        };
        let minor = match document
            .lookup("minor")
            .and_then(|value| value.as_integer())
        {
            Some(value) if value >= 0 && value <= u32::MAX as i128 => value as u32,
            _ => {
                return Err(ProviderError::invalid_argument(
                    "contract minor must be a non-negative UInt32",
                ))
            }
        };
        let status = required_str(&document, "status")?;
        let summary = required_str(&document, "summary")?;
        let digest = required_str(&document, "digest")?;
        Ok(Self {
            document,
            digest,
            capability,
            major,
            minor,
            status,
            summary,
        })
    }

    pub fn document(&self) -> &JsonValue {
        &self.document
    }

    pub fn digest(&self) -> &str {
        &self.digest
    }

    pub fn capability(&self) -> &str {
        &self.capability
    }

    pub fn major(&self) -> u32 {
        self.major
    }

    pub fn minor(&self) -> u32 {
        self.minor
    }

    pub fn status(&self) -> &str {
        &self.status
    }

    pub fn summary(&self) -> &str {
        &self.summary
    }

    pub fn key(&self) -> String {
        format!("{}@{}", self.capability, self.major)
    }

    /// 契约 `permissions`（scope + 可选 resource/reason）。
    pub fn permissions(&self) -> Vec<PermissionRequirement> {
        let mut result = Vec::new();
        if let Some(items) = self
            .document
            .lookup("permissions")
            .and_then(|value| value.as_array())
        {
            for item in items.iter() {
                if let Some(scope) = item.lookup("scope").and_then(|value| value.as_str()) {
                    result.push(PermissionRequirement {
                        scope: scope.to_string(),
                        resource: item
                            .lookup("resource")
                            .and_then(|value| value.as_str())
                            .map(str::to_string),
                        reason: item
                            .lookup("reason")
                            .and_then(|value| value.as_str())
                            .map(str::to_string),
                    });
                }
            }
        }
        result
    }

    fn validate_value_at(&self, root: &str, value: &JsonValue) -> Result<(), KitxError> {
        let type_expr = self
            .document
            .lookup(root)
            .ok_or_else(|| KitxError::internal(format!("contract missing {} type", root)))?;
        let env = type_env_from_contract(&self.document);
        validate_value(type_expr, value, &env, 0)
    }

    /// 按契约 `request` 校验输入（KTM 全部规则）。
    pub fn validate_request(&self, input: &JsonValue) -> Result<(), KitxError> {
        self.validate_value_at("request", input)
    }

    /// 按契约 `response` 校验输出（KTM 全部规则）。
    pub fn validate_response(&self, output: &JsonValue) -> Result<(), KitxError> {
        self.validate_value_at("response", output)
    }
}

/// 以 `capability@major` 为键的已校验契约目录。
#[derive(Clone, Debug, Default)]
pub struct ContractCatalog {
    entries: BTreeMap<String, Arc<ContractDocument>>,
}

impl ContractCatalog {
    pub fn new() -> Self {
        Self::default()
    }

    /// 从 `<standard_root>/samples/contracts/*.contract.json` 载入并校验全部契约。
    /// 只识别文件名以 `.contract.json` 结尾的条目，按文件名排序以保持确定性。
    pub fn load_standard_dir(standard_root: impl AsRef<Path>) -> Result<Self, ProviderError> {
        let dir = standard_root.as_ref().join("samples").join("contracts");
        let listing = fs::read_dir(&dir).map_err(|_| {
            ProviderError::invalid_argument("cannot read the standard contracts directory")
        })?;
        let mut paths: Vec<PathBuf> = Vec::new();
        for entry in listing.flatten() {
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
        let mut catalog = Self::new();
        for path in paths {
            let file_name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("")
                .to_string();
            let text = fs::read_to_string(&path).map_err(|_| {
                ProviderError::invalid_argument(
                    "cannot read a contract file in the standard directory",
                )
            })?;
            let document = ContractDocument::parse(&text)?;
            let expected = format!(
                "{}@{}.contract.json",
                document.capability(),
                document.major()
            );
            if expected != file_name {
                return Err(ProviderError::invalid_argument(
                    "contract file name does not match its declared capability and major",
                ));
            }
            catalog.insert(document)?;
        }
        Ok(catalog)
    }

    /// 插入一份已校验契约。相同 cap@major + 相同摘要为幂等；不同摘要拒绝（contract_mismatch）。
    pub fn insert(
        &mut self,
        document: ContractDocument,
    ) -> Result<Arc<ContractDocument>, ProviderError> {
        let key = document.key();
        if let Some(existing) = self.entries.get(&key) {
            if existing.digest() != document.digest() {
                return Err(ProviderError::contract_mismatch(format!(
                    "a different contract digest is already registered for {}",
                    key
                )));
            }
            return Ok(existing.clone());
        }
        let entry = Arc::new(document);
        self.entries.insert(key, entry.clone());
        Ok(entry)
    }

    pub fn get(&self, capability: &str, major: u32) -> Option<&Arc<ContractDocument>> {
        self.entries.get(&format!("{}@{}", capability, major))
    }

    pub fn contains(&self, capability: &str, major: u32) -> bool {
        self.entries
            .contains_key(&format!("{}@{}", capability, major))
    }

    /// 该 capability 是否存在任何主版本的契约（用于区分 version_not_supported 与 capability_unavailable）。
    pub fn has_any_major(&self, capability: &str) -> bool {
        let prefix = format!("{}@", capability);
        self.entries.keys().any(|key| key.starts_with(&prefix))
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Arc<ContractDocument>> + '_ {
        self.entries.values()
    }
}
