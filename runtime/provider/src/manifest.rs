//! Provider Manifest（`kitx.provider-manifest/1`）解析与校验。
//!
//! 结构/枚举校验与 `provides[].contractDigest` 的比对复用 `kitx-standard` 的参考校验器
//! `kitx_standard::manifest::validate_manifest`；本模块只在其上提取宿主需要的强类型视图。

use kitx_standard::contract::Standard;
use kitx_standard::json::{self, JsonValue};
use kitx_standard::kcj::document_digest;
use kitx_standard::manifest::validate_manifest;

use crate::error::ProviderError;

/// `provides[]` 的一条：能力 + 主版本 + 声明的契约摘要。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManifestProvide {
    pub capability: String,
    pub major: u32,
    pub minor: Option<u32>,
    pub contract_digest: String,
}

/// `flags`：目录显隐与弃用标记。
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ManifestFlags {
    pub test_only: bool,
    pub deprecated: bool,
    pub experimental: bool,
    pub replaced_by: Option<String>,
}

/// 一条权限声明（契约 permissions 带 reason；manifest requires.permissions 不带）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PermissionRequirement {
    pub scope: String,
    pub resource: Option<String>,
    pub reason: Option<String>,
}

/// 通过校验的 Manifest 视图；保留原始文档以支持 open 字段与审计。
#[derive(Clone, Debug, PartialEq)]
pub struct ProviderManifest {
    document: JsonValue,
    digest: String,
    id: String,
    version: String,
    package_digest: Option<String>,
    provides: Vec<ManifestProvide>,
    flags: ManifestFlags,
    runtime_kind: String,
    platform_os: Vec<String>,
    platform_arch: Vec<String>,
    trust_level: String,
}

fn get<'a>(root: &'a JsonValue, path: &[&str]) -> Option<&'a JsonValue> {
    let mut current = root;
    for key in path {
        current = current.lookup(key)?;
    }
    Some(current)
}

fn get_string(root: &JsonValue, path: &[&str]) -> Option<String> {
    get(root, path)
        .and_then(|value| value.as_str())
        .map(|value| value.to_string())
}

fn get_bool(root: &JsonValue, path: &[&str]) -> bool {
    get(root, path)
        .and_then(|value| value.as_bool())
        .unwrap_or(false)
}

fn get_string_list(root: &JsonValue, path: &[&str]) -> Vec<String> {
    get(root, path)
        .and_then(|value| value.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn provides_from(document: &JsonValue) -> Vec<ManifestProvide> {
    match get(document, &["provides"]).and_then(|value| value.as_array()) {
        Some(items) => items
            .iter()
            .filter_map(|item| {
                let capability = item
                    .lookup("capability")
                    .and_then(|value| value.as_str())?
                    .to_string();
                let major = item.lookup("major").and_then(|value| value.as_integer())? as u32;
                let minor = item
                    .lookup("minor")
                    .and_then(|value| value.as_integer())
                    .map(|value| value as u32);
                let contract_digest = item
                    .lookup("contractDigest")
                    .and_then(|value| value.as_str())?
                    .to_string();
                Some(ManifestProvide {
                    capability,
                    major,
                    minor,
                    contract_digest,
                })
            })
            .collect(),
        None => Vec::new(),
    }
}

impl ProviderManifest {
    /// 校验 manifest 文档（`kitx_standard::manifest::validate_manifest`）并计算 manifest 摘要。
    /// 摘要算法与 `spec/03 §4` 一致：去掉顶层 `digest`（manifest 无此字段）后的 KCJ 的 SHA-256。
    pub fn parse(document: JsonValue, standard: &Standard) -> Result<Self, ProviderError> {
        validate_manifest(&document, standard).map_err(|error| ProviderError::from_kitx(&error))?;
        let digest =
            document_digest(&document).map_err(|error| ProviderError::from_kitx(&error))?;
        Ok(Self::from_validated(document, digest))
    }

    pub fn parse_str(text: &str, standard: &Standard) -> Result<Self, ProviderError> {
        let document = json::parse_json(text)
            .map_err(|error| ProviderError::from_kitx(&error.to_kitx_error()))?;
        Self::parse(document, standard)
    }

    fn from_validated(document: JsonValue, digest: String) -> Self {
        let id = get_string(&document, &["provider", "id"]).unwrap_or_default();
        let version = get_string(&document, &["provider", "version"]).unwrap_or_default();
        let package_digest = get_string(&document, &["provider", "distribution", "packageDigest"]);
        let provides = provides_from(&document);
        let flags = ManifestFlags {
            test_only: get_bool(&document, &["flags", "testOnly"]),
            deprecated: get_bool(&document, &["flags", "deprecated"]),
            experimental: get_bool(&document, &["flags", "experimental"]),
            replaced_by: get_string(&document, &["flags", "replacedBy"]),
        };
        let runtime_kind = get_string(&document, &["runtime", "kind"]).unwrap_or_default();
        let platform_os = get_string_list(&document, &["platform", "os"]);
        let platform_arch = get_string_list(&document, &["platform", "arch"]);
        let trust_level = get_string(&document, &["trust", "level"]).unwrap_or_default();
        Self {
            document,
            digest,
            id,
            version,
            package_digest,
            provides,
            flags,
            runtime_kind,
            platform_os,
            platform_arch,
            trust_level,
        }
    }

    /// 完整 manifest 文档（open 对象，保留未知字段）。
    pub fn document(&self) -> &JsonValue {
        &self.document
    }

    /// manifest 摘要：`sha256:` + 小写 hex(SHA-256(KCJ(document)))。
    pub fn digest(&self) -> &str {
        &self.digest
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn version(&self) -> &str {
        &self.version
    }

    /// `provider.distribution.packageDigest`；in_repo/builtin 时为 None。
    pub fn package_digest(&self) -> Option<&str> {
        self.package_digest.as_deref()
    }

    pub fn provides(&self) -> &[ManifestProvide] {
        &self.provides
    }

    pub fn flags(&self) -> &ManifestFlags {
        &self.flags
    }

    pub fn test_only(&self) -> bool {
        self.flags.test_only
    }

    pub fn runtime_kind(&self) -> &str {
        &self.runtime_kind
    }

    pub fn platform_os(&self) -> &[String] {
        &self.platform_os
    }

    pub fn platform_arch(&self) -> &[String] {
        &self.platform_arch
    }

    pub fn trust_level(&self) -> &str {
        &self.trust_level
    }

    /// 当前进程平台/架构是否在 manifest 声明的清单内（用于加载期过滤；不做静默降级）。
    pub fn supports_current_platform(&self) -> bool {
        let os = current_os();
        let arch = current_arch();
        os.map(|os| self.platform_os.iter().any(|item| item.as_str() == os))
            .unwrap_or(false)
            && arch
                .map(|arch| self.platform_arch.iter().any(|item| item.as_str() == arch))
                .unwrap_or(false)
    }
}

/// 当前 OS 的规范标签；不支持的标准平台返回 None。
pub fn current_os() -> Option<&'static str> {
    match std::env::consts::OS {
        "windows" => Some("windows"),
        "linux" => Some("linux"),
        "macos" => Some("macos"),
        "android" => Some("android"),
        "ios" => Some("ios"),
        _ => None,
    }
}

/// 当前 CPU 架构的规范标签（与 `spec/05` 的 platform.arch 词表一致）；无法归类时 None。
pub fn current_arch() -> Option<&'static str> {
    match std::env::consts::ARCH {
        "x86_64" => Some("x86_64"),
        "aarch64" => Some("aarch64"),
        "x86" => Some("x86"),
        "arm" => Some("armv7"),
        _ => None,
    }
}
