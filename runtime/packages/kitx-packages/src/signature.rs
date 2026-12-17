//! 签名状态与策略（M2）。
//!
//! 重要边界：M2 **没有**实现 Ed25519 验证，仓内也没有可用的签名 / SHA-512 依赖。
//! 这里只做签名信封的存在与结构识别（由 manifest.rs 的结构校验负责），
//! 结果中的 `verified` 恒为 false，状态只有 absent / present-unverified。
//! 不得把 present-unverified 描述为“已验签”。真正验签留 M3。

use crate::jsonutil::{bool_value, object, string, string_array};
use crate::manifest::PackageManifest;
use kitx_standard::json::JsonValue;

pub const STATUS_ABSENT: &str = "absent";
pub const STATUS_PRESENT_UNVERIFIED: &str = "present-unverified";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignatureReport {
    /// "absent" 或 "present-unverified"；M2 不产生 "verified"。
    pub status: String,
    /// 恒为 false（M2 无密码学验签）。
    pub verified: bool,
    /// 包内与签名相关的文件（signatures/ 下的文件或 manifest.signatures[].path）。
    pub artifacts: Vec<String>,
}

impl SignatureReport {
    pub fn absent() -> Self {
        SignatureReport {
            status: STATUS_ABSENT.to_string(),
            verified: false,
            artifacts: Vec::new(),
        }
    }

    pub fn from_manifest(manifest: &PackageManifest) -> Self {
        let mut artifacts: Vec<String> = Vec::new();
        for signature in &manifest.signatures {
            if !artifacts.iter().any(|item| item == &signature.path) {
                artifacts.push(signature.path.clone());
            }
        }
        for file in &manifest.files {
            if file.path.starts_with("signatures/")
                && !artifacts.iter().any(|item| item == &file.path)
            {
                artifacts.push(file.path.clone());
            }
        }
        artifacts.sort();
        let status = if artifacts.is_empty() {
            STATUS_ABSENT
        } else {
            STATUS_PRESENT_UNVERIFIED
        };
        SignatureReport {
            status: status.to_string(),
            verified: false,
            artifacts,
        }
    }

    pub fn to_json_value(&self) -> JsonValue {
        object(vec![
            ("status", string(self.status.clone())),
            ("verified", bool_value(false)),
            ("artifacts", string_array(&self.artifacts)),
        ])
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignaturePolicy {
    /// M2 默认：未签名可安装，但明确报 absent / present-unverified 且 verified=false。
    AllowUnsigned,
    /// 要求密码学验签；M2 无验签实现，因此任何包都会以 lifecycle.package_signature_required 拒绝。
    RequireSignature,
}

impl Default for SignaturePolicy {
    fn default() -> Self {
        SignaturePolicy::AllowUnsigned
    }
}

/// M2 的诚实常量：密码学验签尚未实现。
pub fn ed25519_verification_implemented() -> bool {
    false
}
