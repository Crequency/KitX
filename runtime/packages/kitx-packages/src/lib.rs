//! kitx-packages · M2 最小 KXP v2 安装库。
//!
//! 读确定性 ustar 归档、校验包 manifest 与每个文件摘要、校验包内 standard
//! `kitx.provider-manifest/1`、用显式 trusted key set 做 Ed25519 包签名验证、
//! 把已验证内容落到内容寻址的安装目录。
//! 设计说明见 `runtime/packages/README.md`，接口与验收见仓库外 relaunch 记录。

#![forbid(unsafe_code)]

pub mod archive;
pub mod digest;
pub mod error;
pub mod jsonutil;
pub mod manifest;
pub mod revocation;
pub mod semver;
pub mod signature;
pub mod store;

pub use archive::{read_tar, ArchiveEntry, ArchiveLimits};
pub use error::PackageError;
pub use manifest::{validate_package_manifest, PackageManifest};
pub use revocation::{
    signature_key_ids, RevocationEntry, RevocationList, RevocationMatch, RevocationReport,
    KXP_REVOCATION_LIST_SCHEMA, REVOCATION_STATUS_NOT_CHECKED, REVOCATION_STATUS_NOT_REVOKED,
    REVOCATION_STATUS_REVOKED,
};
pub use signature::{
    signing_payload, verify_package_signatures, SignatureEvidence, SignatureOutcome,
    SignaturePolicy, SignatureReport, TrustedKey, TrustedKeySet, KXP_SIGNATURE_DOMAIN,
    SIGNATURE_ARTIFACT_SCHEMA, TRUSTED_KEYS_SCHEMA,
};
pub use store::{
    CapabilityRef, InstallResult, InstalledPackage, InstalledProvider, PackageStore, RemoveResult,
    ReverifiedInstalledPackage, VerifiedPackage,
};

/// KXP 安装库在 M2 的语义版本（不是包格式版本）。
pub const CRATE_VERSION: &str = "0.2.0-m2";
