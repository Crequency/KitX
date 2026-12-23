//! KXP v2 包 manifest（M2 新拟 `kitx.kxp-manifest/2`，format = `kitx.package/v2`）。
//!
//! 顶层是 open 对象：未知字段按 standard/spec/03 的“信封开”策略忽略；已知字段做严格校验。
//! 文件表 `files[]` 只列包内除 manifest.json 以外的全部文件；manifest.json 自身由顶层 digest 绑定。
//! 每个 Provider 仍是 standard 的 `kitx.provider-manifest/1`，由 sdk/rust 的 validate_manifest 校验。

use kitx_standard::json::JsonValue;
use kitx_standard::regex_lite;

use crate::archive::validate_relative_path;
use crate::digest::{document_digest, package_identity_digest};
use crate::error::PackageError;
use crate::semver;

pub const KXP_SCHEMA: &str = "kitx.kxp-manifest/2";
pub const KXP_FORMAT: &str = "kitx.package/v2";
pub const PROVIDER_SCHEMA: &str = "kitx.provider-manifest/1";

const ID_PATTERN: &str = "^kitx(\\.[a-z]([a-z0-9-]*[a-z0-9])?)+$";
const SHA_PATTERN: &str = "^sha256:[0-9a-f]{64}$";
const PLATFORM_OS: [&str; 5] = ["windows", "linux", "macos", "android", "ios"];
const PLATFORM_ARCH: [&str; 4] = ["x86_64", "aarch64", "x86", "armv7"];
const MAX_FILES: usize = 4096;
const MAX_PROVIDERS: usize = 64;
const MAX_DECLARED_TOTAL_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEntry {
    pub path: String,
    pub sha256: String,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapabilityDecl {
    pub capability: String,
    pub major: i64,
    pub contract_digest: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Publisher {
    pub kind: String,
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderSummary {
    pub id: String,
    pub version: String,
    pub manifest: String,
    pub runtime: String,
    pub platform_os: Vec<String>,
    pub platform_arch: Vec<String>,
    pub provides: Vec<CapabilityDecl>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignatureRef {
    pub algorithm: String,
    pub key_id: String,
    /// `signatures/` 下的 detached signature artifact 路径（不列入 `files[]`）。
    pub path: String,
}

#[derive(Debug, Clone)]
pub struct PackageManifest {
    pub package_id: String,
    pub version: String,
    pub publisher: Publisher,
    pub released_at: String,
    pub changelog: Option<String>,
    pub compatibility_standard_version: String,
    pub compatibility_protocol: i64,
    pub compatibility_node_version: Option<String>,
    pub providers: Vec<ProviderSummary>,
    pub files: Vec<FileEntry>,
    pub digest: String,
    pub package_digest: String,
    pub signatures: Vec<SignatureRef>,
}

pub fn is_valid_package_id(id: &str) -> bool {
    regex_lite::is_match(ID_PATTERN, id)
}

fn invalid(message: impl Into<String>) -> PackageError {
    PackageError::invalid("manifest_schema", message)
}

fn provider_invalid(message: impl Into<String>) -> PackageError {
    PackageError::invalid("provider_manifest_invalid", message)
}

fn check_len(what: &str, text: &str, min: usize, max: usize) -> Result<(), PackageError> {
    let length = text.chars().count();
    if length < min || length > max {
        return Err(invalid(format!("{} length is out of range", what)));
    }
    Ok(())
}

fn require_object<'a>(value: &'a JsonValue, field: &str) -> Result<&'a JsonValue, PackageError> {
    match value.lookup(field) {
        Some(item) if item.is_object() => Ok(item),
        Some(_) => Err(invalid(format!("{} must be an object", field))),
        None => Err(invalid(format!("missing required field: {}", field))),
    }
}

fn require_array<'a>(
    value: &'a JsonValue,
    field: &str,
) -> Result<&'a Vec<JsonValue>, PackageError> {
    match value.lookup(field) {
        Some(item) => match item.as_array() {
            Some(array) => Ok(array),
            None => Err(invalid(format!("{} must be an array", field))),
        },
        None => Err(invalid(format!("missing required field: {}", field))),
    }
}

fn require_str<'a>(value: &'a JsonValue, field: &str) -> Result<&'a str, PackageError> {
    match value.lookup(field) {
        Some(JsonValue::String(text)) => Ok(text.as_str()),
        Some(_) => Err(invalid(format!("{} must be a string", field))),
        None => Err(invalid(format!("missing required field: {}", field))),
    }
}

fn require_i64(value: &JsonValue, field: &str) -> Result<i64, PackageError> {
    match value.lookup(field) {
        Some(JsonValue::Number(number)) => match number.as_i64() {
            Some(integer) => Ok(integer),
            None => Err(invalid(format!("{} must be an integer", field))),
        },
        Some(_) => Err(invalid(format!("{} must be an integer", field))),
        None => Err(invalid(format!("missing required field: {}", field))),
    }
}

fn validate_string_set(
    value: &JsonValue,
    field: &str,
    allowed: &[&str],
    what: &str,
) -> Result<Vec<String>, PackageError> {
    let array = require_array(value, field)?;
    if array.is_empty() {
        return Err(invalid(format!("{} must not be empty", what)));
    }
    let mut items: Vec<String> = Vec::new();
    for item in array {
        let text = match item.as_str() {
            Some(text) => text,
            None => return Err(invalid(format!("{} entries must be strings", what))),
        };
        if !allowed.contains(&text) {
            return Err(invalid(format!("{} contains an unsupported value", what)));
        }
        if items.iter().any(|existing| existing == text) {
            return Err(invalid(format!("{} contains a duplicate value", what)));
        }
        items.push(text.to_string());
    }
    Ok(items)
}

fn string_values(value: &JsonValue, field: &str) -> Result<Vec<String>, PackageError> {
    let array = require_array(value, field)?;
    if array.is_empty() {
        return Err(provider_invalid(format!("{} must not be empty", field)));
    }
    let mut items: Vec<String> = Vec::new();
    for item in array {
        match item.as_str() {
            Some(text) => items.push(text.to_string()),
            None => {
                return Err(provider_invalid(format!(
                    "{} entries must be strings",
                    field
                )))
            }
        }
    }
    Ok(items)
}

fn same_string_set(a: &[String], b: &[String]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().all(|item| b.iter().any(|other| other == item))
}

fn valid_date(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return false;
    }
    for (index, byte) in bytes.iter().enumerate() {
        if index == 4 || index == 7 {
            continue;
        }
        if !byte.is_ascii_digit() {
            return false;
        }
    }
    let month = match text[5..7].parse::<u32>() {
        Ok(value) => value,
        Err(_) => return false,
    };
    let day = match text[8..10].parse::<u32>() {
        Ok(value) => value,
        Err(_) => return false,
    };
    (1..=12).contains(&month) && (1..=31).contains(&day)
}

/// 校验 `kitx.kxp-manifest/2` 文档。摘要自洽、file table 形状、provider 摘要一致都在这里检查。
pub fn validate_package_manifest(doc: &JsonValue) -> Result<PackageManifest, PackageError> {
    if doc.as_object().is_none() {
        return Err(invalid("package manifest must be a JSON object"));
    }

    let schema = require_str(doc, "schema")?;
    if schema != KXP_SCHEMA {
        return Err(invalid(format!("schema must be {}", KXP_SCHEMA)));
    }
    let format = require_str(doc, "format")?;
    if format != KXP_FORMAT {
        return Err(PackageError::unsupported(
            "format_not_supported",
            format!("package format must be {}", KXP_FORMAT),
        ));
    }

    let package = require_object(doc, "package")?;
    let package_id = require_str(package, "id")?.to_string();
    if !regex_lite::is_match(ID_PATTERN, &package_id) {
        return Err(invalid("package.id is not a valid KitX identifier"));
    }
    let version = require_str(package, "version")?.to_string();
    if !semver::is_valid(&version) {
        return Err(invalid("package.version must be SemVer 2.0.0"));
    }
    let publisher_doc = require_object(package, "publisher")?;
    let publisher_kind = require_str(publisher_doc, "kind")?.to_string();
    if !matches!(
        publisher_kind.as_str(),
        "repository" | "account" | "organization" | "builtin"
    ) {
        return Err(invalid("package.publisher.kind is invalid"));
    }
    let publisher_id = require_str(publisher_doc, "id")?.to_string();
    check_len("package.publisher.id", &publisher_id, 1, 128)?;
    let released_at = require_str(package, "releasedAt")?.to_string();
    if !valid_date(&released_at) {
        return Err(invalid(
            "package.releasedAt must be an ISO date (YYYY-MM-DD)",
        ));
    }
    let changelog = match package.lookup("changelog") {
        None => None,
        Some(JsonValue::String(text)) => {
            check_len("package.changelog", text, 0, 4000)?;
            Some(text.clone())
        }
        Some(_) => return Err(invalid("package.changelog must be a string")),
    };
    let publisher = Publisher {
        kind: publisher_kind,
        id: publisher_id,
    };

    let compatibility = require_object(doc, "compatibility")?;
    let standard_version = require_str(compatibility, "standardVersion")?.to_string();
    if !semver::is_valid(&standard_version) {
        return Err(invalid(
            "compatibility.standardVersion must be SemVer 2.0.0",
        ));
    }
    let protocol = require_i64(compatibility, "protocol")?;
    if protocol < 1 {
        return Err(invalid("compatibility.protocol must be >= 1"));
    }
    let node_version = match compatibility.lookup("nodeVersion") {
        None => None,
        Some(JsonValue::String(text)) => {
            check_len("compatibility.nodeVersion", text, 0, 64)?;
            Some(text.clone())
        }
        Some(_) => return Err(invalid("compatibility.nodeVersion must be a string")),
    };

    let providers_array = require_array(doc, "providers")?;
    if providers_array.is_empty() || providers_array.len() > MAX_PROVIDERS {
        return Err(invalid("providers must contain 1..=64 entries"));
    }
    let mut providers: Vec<ProviderSummary> = Vec::new();
    for item in providers_array {
        if item.as_object().is_none() {
            return Err(invalid("providers item must be an object"));
        }
        let id = require_str(item, "id")?.to_string();
        if !regex_lite::is_match(ID_PATTERN, &id) {
            return Err(invalid("providers[].id is not a valid KitX identifier"));
        }
        let provider_version = require_str(item, "version")?.to_string();
        if !semver::is_valid(&provider_version) {
            return Err(invalid("providers[].version must be SemVer 2.0.0"));
        }
        let manifest_path = require_str(item, "manifest")?.to_string();
        validate_relative_path(&manifest_path)?;
        let expected_path = format!(
            "providers/{}/{}/provider-manifest.json",
            id, provider_version
        );
        if manifest_path != expected_path {
            return Err(invalid(
                "providers[].manifest must be providers/<id>/<version>/provider-manifest.json",
            ));
        }
        let runtime = require_str(item, "runtime")?.to_string();
        if !matches!(
            runtime.as_str(),
            "rust-native" | "dotnet" | "python" | "wasm"
        ) {
            return Err(invalid("providers[].runtime is invalid"));
        }
        let platform = require_object(item, "platform")?;
        let platform_os =
            validate_string_set(platform, "os", &PLATFORM_OS, "providers[].platform.os")?;
        let platform_arch = validate_string_set(
            platform,
            "arch",
            &PLATFORM_ARCH,
            "providers[].platform.arch",
        )?;
        let provides_array = require_array(item, "provides")?;
        if provides_array.is_empty() {
            return Err(invalid("providers[].provides must not be empty"));
        }
        let mut provides: Vec<CapabilityDecl> = Vec::new();
        for decl in provides_array {
            if decl.as_object().is_none() {
                return Err(invalid("providers[].provides item must be an object"));
            }
            let capability = require_str(decl, "capability")?.to_string();
            if !regex_lite::is_match(ID_PATTERN, &capability) {
                return Err(invalid("providers[].provides[].capability is invalid"));
            }
            let major = require_i64(decl, "major")?;
            if major < 1 {
                return Err(invalid("providers[].provides[].major must be >= 1"));
            }
            let contract_digest = require_str(decl, "contractDigest")?.to_string();
            if !regex_lite::is_match(SHA_PATTERN, &contract_digest) {
                return Err(invalid(
                    "providers[].provides[].contractDigest must be sha256:<64 lowercase hex>",
                ));
            }
            if provides
                .iter()
                .any(|existing| existing.capability == capability && existing.major == major)
            {
                return Err(invalid("duplicate capability in providers[].provides"));
            }
            provides.push(CapabilityDecl {
                capability,
                major,
                contract_digest,
            });
        }
        if providers
            .iter()
            .any(|existing| existing.id == id && existing.version == provider_version)
        {
            return Err(invalid("duplicate provider id@version in package manifest"));
        }
        providers.push(ProviderSummary {
            id,
            version: provider_version,
            manifest: manifest_path,
            runtime,
            platform_os,
            platform_arch,
            provides,
        });
    }

    let files_array = require_array(doc, "files")?;
    if files_array.is_empty() || files_array.len() > MAX_FILES {
        return Err(invalid("files must contain 1..=4096 entries"));
    }
    let mut files: Vec<FileEntry> = Vec::new();
    let mut lowercase_paths: Vec<String> = Vec::new();
    let mut total_size: u64 = 0;
    for item in files_array {
        if item.as_object().is_none() {
            return Err(invalid("files item must be an object"));
        }
        let path = require_str(item, "path")?.to_string();
        validate_relative_path(&path)?;
        if path == "manifest.json" {
            return Err(invalid("files[] must not list manifest.json"));
        }
        if path.starts_with("signatures/") {
            return Err(invalid(
                "files[] must not list detached signature artifacts under signatures/",
            ));
        }
        let lowercase = path.to_lowercase();
        if lowercase_paths
            .iter()
            .any(|existing| existing == &lowercase)
        {
            return Err(invalid("files[] contains a duplicate path"));
        }
        lowercase_paths.push(lowercase);
        let sha256 = require_str(item, "sha256")?.to_string();
        if !regex_lite::is_match(SHA_PATTERN, &sha256) {
            return Err(invalid("files[].sha256 must be sha256:<64 lowercase hex>"));
        }
        let size = require_i64(item, "size")?;
        if size < 0 {
            return Err(invalid("files[].size must be >= 0"));
        }
        total_size = match total_size.checked_add(size as u64) {
            Some(value) => value,
            None => return Err(invalid("files total size overflow")),
        };
        if total_size > MAX_DECLARED_TOTAL_BYTES {
            return Err(PackageError::invalid(
                "limit_exceeded",
                "declared file sizes exceed the hard total limit",
            ));
        }
        files.push(FileEntry {
            path,
            sha256,
            size: size as u64,
        });
    }
    for provider in &providers {
        if !files.iter().any(|entry| entry.path == provider.manifest) {
            return Err(invalid("providers[].manifest must be listed in files[]"));
        }
    }

    if let Some(permissions) = doc.lookup("permissions") {
        let array = match permissions.as_array() {
            Some(array) => array,
            None => return Err(invalid("permissions must be an array")),
        };
        for permission in array {
            if permission.as_object().is_none() {
                return Err(invalid("permissions item must be an object"));
            }
            let _ = require_str(permission, "scope")?;
            if let Some(resource) = permission.lookup("resource") {
                if resource.as_str().is_none() {
                    return Err(invalid("permissions[].resource must be a string"));
                }
            }
        }
    }

    let mut signatures: Vec<SignatureRef> = Vec::new();
    if let Some(signature_value) = doc.lookup("signatures") {
        let array = match signature_value.as_array() {
            Some(array) => array,
            None => return Err(invalid("signatures must be an array")),
        };
        if array.len() > 16 {
            return Err(invalid("signatures must contain at most 16 entries"));
        }
        for item in array {
            if item.as_object().is_none() {
                return Err(invalid("signatures item must be an object"));
            }
            let algorithm = require_str(item, "algorithm")?.to_string();
            if algorithm != "ed25519" {
                return Err(invalid("signatures[].algorithm must be ed25519 in KXP v2"));
            }
            let key_id = require_str(item, "keyId")?.to_string();
            check_len("signatures[].keyId", &key_id, 1, 128)?;
            if item.lookup("signedDigest").is_some() {
                return Err(invalid(
                    "signatures[].signedDigest is not allowed in the manifest; it belongs to the detached signature artifact",
                ));
            }
            let path = require_str(item, "path")?.to_string();
            validate_relative_path(&path)?;
            if !path.starts_with("signatures/") {
                return Err(invalid("signatures[].path must be under signatures/"));
            }
            if files.iter().any(|entry| entry.path == path) {
                return Err(invalid(
                    "signatures[].path must not be listed in files[] (detached signature artifacts are outside the file table)",
                ));
            }
            if signatures.iter().any(|existing| existing.path == path) {
                return Err(invalid("signatures[] contains a duplicate path"));
            }
            signatures.push(SignatureRef {
                algorithm,
                key_id,
                path,
            });
        }
    }

    let declared_digest = require_str(doc, "digest")?.to_string();
    if !regex_lite::is_match(SHA_PATTERN, &declared_digest) {
        return Err(PackageError::digest_mismatch(
            "manifest_digest",
            "digest must be sha256:<64 lowercase hex>",
        ));
    }
    let computed_digest = document_digest(doc)?;
    if computed_digest != declared_digest {
        return Err(PackageError::digest_mismatch(
            "manifest_digest",
            "package manifest digest does not match its content",
        ));
    }

    let declared_package_digest = require_str(doc, "packageDigest")?.to_string();
    if !regex_lite::is_match(SHA_PATTERN, &declared_package_digest) {
        return Err(PackageError::digest_mismatch(
            "package_digest",
            "packageDigest must be sha256:<64 lowercase hex>",
        ));
    }
    let computed_package_digest = package_identity_digest(doc)?;
    if computed_package_digest != declared_package_digest {
        return Err(PackageError::digest_mismatch(
            "package_digest",
            "packageDigest does not match the identity projection",
        ));
    }

    Ok(PackageManifest {
        package_id,
        version,
        publisher,
        released_at,
        changelog,
        compatibility_standard_version: standard_version,
        compatibility_protocol: protocol,
        compatibility_node_version: node_version,
        providers,
        files,
        digest: declared_digest,
        package_digest: declared_package_digest,
        signatures,
    })
}

fn map_provider<T>(result: Result<T, PackageError>) -> Result<T, PackageError> {
    result.map_err(|error| provider_invalid(error.message))
}

/// 核对包 manifest 的 Provider 摘要与包内 provider manifest 文档一致（不含摘要自洽，后者由 sdk 校验）。
pub fn check_provider_summary(
    summary: &ProviderSummary,
    provider_doc: &JsonValue,
    expected_package_digest: &str,
) -> Result<(), PackageError> {
    if provider_doc.as_object().is_none() {
        return Err(provider_invalid("provider manifest must be a JSON object"));
    }
    let schema = map_provider(require_str(provider_doc, "schema"))?;
    if schema != PROVIDER_SCHEMA {
        return Err(provider_invalid(
            "provider manifest schema must be kitx.provider-manifest/1",
        ));
    }
    let provider = map_provider(require_object(provider_doc, "provider"))?;
    let id = map_provider(require_str(provider, "id"))?;
    let version = map_provider(require_str(provider, "version"))?;
    if id != summary.id || version != summary.version {
        return Err(provider_invalid(
            "provider manifest identity does not match the package manifest summary",
        ));
    }
    let distribution = map_provider(require_object(provider, "distribution"))?;
    let distribution_kind = map_provider(require_str(distribution, "kind"))?;
    if distribution_kind != "kxp" {
        return Err(provider_invalid(
            "provider.distribution.kind must be kxp inside an installed package",
        ));
    }
    let package_digest = map_provider(require_str(distribution, "packageDigest"))?;
    if package_digest != expected_package_digest {
        return Err(PackageError::digest_mismatch(
            "package_digest",
            "provider manifest packageDigest does not match the package identity digest",
        ));
    }
    let runtime = map_provider(require_object(provider_doc, "runtime"))?;
    let runtime_kind = map_provider(require_str(runtime, "kind"))?;
    if runtime_kind != summary.runtime {
        return Err(provider_invalid(
            "provider manifest runtime.kind does not match the package manifest summary",
        ));
    }
    let platform = map_provider(require_object(provider_doc, "platform"))?;
    let os = map_provider(string_values(platform, "os"))?;
    let arch = map_provider(string_values(platform, "arch"))?;
    if !same_string_set(&os, &summary.platform_os)
        || !same_string_set(&arch, &summary.platform_arch)
    {
        return Err(provider_invalid(
            "provider manifest platform does not match the package manifest summary",
        ));
    }
    let provides = map_provider(require_array(provider_doc, "provides"))?;
    if provides.len() != summary.provides.len() {
        return Err(provider_invalid(
            "provider manifest provides does not match the package manifest summary",
        ));
    }
    for declared in &summary.provides {
        let mut found = false;
        for item in provides {
            let capability = map_provider(require_str(item, "capability"))?;
            let major = map_provider(require_i64(item, "major"))?;
            let digest = map_provider(require_str(item, "contractDigest"))?;
            if capability == declared.capability
                && major == declared.major
                && digest == declared.contract_digest
            {
                found = true;
                break;
            }
        }
        if !found {
            return Err(provider_invalid(
                "provider manifest provides does not match the package manifest summary",
            ));
        }
    }
    Ok(())
}
