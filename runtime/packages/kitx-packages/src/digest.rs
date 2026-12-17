//! 摘要：完全复用 sdk/rust 的 KCJ（RFC 8785 + KitX 限制）与 SHA-256。
//!
//! - manifestDigest = document_digest(完整包 manifest 去掉自身顶层 digest 字段)。
//! - packageDigest  = document_digest(identity 投影 {schema, format, package, compatibility})。
//!   identity 投影不含 files / providers / digest / packageDigest，因此不自指，
//!   可以被包内 provider manifest 的 distribution.packageDigest 引用。
//!   这是 M2 对 standard “包摘要” 的临时解释，待标准后续修订。

use kitx_standard::json::JsonValue;
use kitx_standard::{kcj, sha256};

use crate::error::PackageError;

/// 文档摘要：sha256: + 小写 hex（KCJ 后 UTF-8 字节）。
pub fn document_digest(value: &JsonValue) -> Result<String, PackageError> {
    kcj::document_digest(value).map_err(|error| {
        PackageError::invalid(
            "manifest_digest",
            format!("cannot canonicalize package manifest: {}", error.message),
        )
    })
}

/// 任意字节的 SHA-256，带 sha256: 前缀。
pub fn sha256_prefixed(bytes: &[u8]) -> String {
    format!("sha256:{}", sha256::sha256_hex(bytes))
}

/// identity 投影的字段（顺序无关，KCJ 会按 UTF-16 码元排序）。
pub const IDENTITY_FIELDS: [&str; 4] = ["schema", "format", "package", "compatibility"];

/// packageDigest：只覆盖 identity 投影，不含任何文件摘要。
pub fn package_identity_digest(manifest: &JsonValue) -> Result<String, PackageError> {
    if manifest.as_object().is_none() {
        return Err(PackageError::invalid(
            "manifest_schema",
            "package manifest must be a JSON object",
        ));
    }
    let mut pairs: Vec<(String, JsonValue)> = Vec::new();
    for key in IDENTITY_FIELDS {
        match manifest.lookup(key) {
            Some(value) => pairs.push((key.to_string(), value.clone())),
            None => {
                return Err(PackageError::invalid(
                    "manifest_schema",
                    format!("missing identity field: {}", key),
                ));
            }
        }
    }
    document_digest(&JsonValue::Object(pairs))
}
