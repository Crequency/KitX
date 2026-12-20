//! 安装存储与校验主流程（M2 最小 KXP v2）。
//!
//! 布局（store_root 由调用方指定）：
//!   <store>/packages/<packageId>/<64hex manifestDigest>/manifest.json
//!   <store>/packages/<packageId>/<64hex manifestDigest>/providers/...
//!   <store>/packages/<packageId>/<64hex manifestDigest>/.kitx/install-receipt.json
//!   <store>/.staging/<pid>-<nanos>.partial/        （写入中的临时目录）
//!
//! 安装顺序：校验全部内容（只读）→ 写 staging → rename 到内容寻址目录 → 写安装回执。
//! 同一 (packageId, manifestDigest) 幂等；不同摘要同 version 可并存，list 全部列出。

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use kitx_standard::contract::Standard;
use kitx_standard::json::{self, JsonValue};

use crate::archive::{read_tar, validate_relative_path, ArchiveEntry, ArchiveLimits};
use crate::digest::sha256_prefixed;
use crate::error::PackageError;
use crate::jsonutil::{bool_value, integer, object, string, string_array};
use crate::manifest::{
    check_provider_summary, is_valid_package_id, validate_package_manifest, PackageManifest,
};
use crate::revocation::{signature_key_ids, RevocationList, RevocationReport};
use crate::semver;
use crate::signature::{
    self, verify_package_signatures, SignatureEvidence, SignaturePolicy, SignatureReport,
    TrustedKeySet,
};

pub const RECEIPT_SCHEMA: &str = "kitx.install-receipt/1";
const RECEIPT_DIR: &str = ".kitx";
const RECEIPT_FILE: &str = "install-receipt.json";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapabilityRef {
    pub capability: String,
    pub major: i64,
    pub contract_digest: String,
}

impl CapabilityRef {
    pub fn id(&self) -> String {
        format!("{}@{}", self.capability, self.major)
    }

    pub fn to_json_value(&self) -> JsonValue {
        object(vec![
            ("id", string(self.id())),
            ("capability", string(self.capability.clone())),
            ("major", integer(self.major)),
            ("contractDigest", string(self.contract_digest.clone())),
        ])
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledProvider {
    pub id: String,
    pub version: String,
    /// 相对 installDir 的 `/` 路径。
    pub manifest_path: String,
    /// provider manifest 原始字节的 SHA-256（含 sha256: 前缀）。
    pub manifest_sha256: String,
    pub capabilities: Vec<CapabilityRef>,
}

impl InstalledProvider {
    pub fn to_json_value(&self) -> JsonValue {
        object(vec![
            ("id", string(self.id.clone())),
            ("version", string(self.version.clone())),
            ("manifestPath", string(self.manifest_path.clone())),
            ("manifestSha256", string(self.manifest_sha256.clone())),
            (
                "capabilities",
                JsonValue::Array(
                    self.capabilities
                        .iter()
                        .map(|capability| capability.to_json_value())
                        .collect(),
                ),
            ),
        ])
    }
}

fn providers_json(providers: &[InstalledProvider]) -> JsonValue {
    JsonValue::Array(
        providers
            .iter()
            .map(|provider| provider.to_json_value())
            .collect(),
    )
}

fn path_to_string(path: &Path) -> String {
    path.to_string_lossy().to_string()
}

/// install_bytes / install_path 的成功结果。`to_json_value()` 是 CLI / IPC 的稳定形状。
#[derive(Debug, Clone)]
pub struct InstallResult {
    pub package_id: String,
    pub version: String,
    pub manifest_digest: String,
    pub package_digest: String,
    pub install_dir: PathBuf,
    pub already_installed: bool,
    pub providers: Vec<InstalledProvider>,
    pub signature: SignatureReport,
    /// Wave10：显式 operator 吊销快照的评估报告（未配置 = not-checked；不是 revoked 就等于已吊销）。
    pub revocation: RevocationReport,
    pub warnings: Vec<String>,
}

impl InstallResult {
    pub fn to_json_value(&self) -> JsonValue {
        object(vec![
            ("packageId", string(self.package_id.clone())),
            ("version", string(self.version.clone())),
            ("manifestDigest", string(self.manifest_digest.clone())),
            ("packageDigest", string(self.package_digest.clone())),
            ("installDir", string(path_to_string(&self.install_dir))),
            ("alreadyInstalled", bool_value(self.already_installed)),
            ("providers", providers_json(&self.providers)),
            ("signature", self.signature.to_json_value()),
            ("revocation", self.revocation.to_json_value()),
            ("warnings", string_array(&self.warnings)),
        ])
    }

    pub fn to_json_string(&self) -> String {
        json::to_json_string(&self.to_json_value())
    }
}

/// list() 的一项（来自安装回执）。
#[derive(Debug, Clone)]
pub struct InstalledPackage {
    pub package_id: String,
    pub version: String,
    pub manifest_digest: String,
    pub package_digest: String,
    pub install_dir: PathBuf,
    /// Unix 秒。
    pub installed_at: i64,
    pub providers: Vec<InstalledProvider>,
    pub signature: SignatureReport,
    /// Wave10：由当前 store 的 revocation list 即时评估（旧回执 / 未配置 = not-checked）。
    pub revocation: RevocationReport,
}

impl InstalledPackage {
    pub fn to_json_value(&self) -> JsonValue {
        object(vec![
            ("packageId", string(self.package_id.clone())),
            ("version", string(self.version.clone())),
            ("manifestDigest", string(self.manifest_digest.clone())),
            ("packageDigest", string(self.package_digest.clone())),
            ("installDir", string(path_to_string(&self.install_dir))),
            ("installedAt", integer(self.installed_at)),
            ("providers", providers_json(&self.providers)),
            ("signature", self.signature.to_json_value()),
            ("revocation", self.revocation.to_json_value()),
        ])
    }
}

#[derive(Debug, Clone)]
pub struct RemoveResult {
    pub removed: bool,
    pub package_id: String,
    pub version: String,
    pub manifest_digest: String,
}

impl RemoveResult {
    pub fn to_json_value(&self) -> JsonValue {
        object(vec![
            ("removed", bool_value(self.removed)),
            ("packageId", string(self.package_id.clone())),
            ("version", string(self.version.clone())),
            ("manifestDigest", string(self.manifest_digest.clone())),
        ])
    }
}

/// verify_bytes 的结果：只验证、不写盘。
#[derive(Debug, Clone)]
pub struct VerifiedPackage {
    pub package_id: String,
    pub version: String,
    pub manifest_digest: String,
    pub package_digest: String,
    pub providers: Vec<InstalledProvider>,
    pub signature: SignatureReport,
    /// Wave10：显式 operator 吊销快照的评估报告。
    pub revocation: RevocationReport,
    pub warnings: Vec<String>,
}

impl VerifiedPackage {
    pub fn to_json_value(&self) -> JsonValue {
        object(vec![
            ("packageId", string(self.package_id.clone())),
            ("version", string(self.version.clone())),
            ("manifestDigest", string(self.manifest_digest.clone())),
            ("packageDigest", string(self.package_digest.clone())),
            ("providers", providers_json(&self.providers)),
            ("signature", self.signature.to_json_value()),
            ("revocation", self.revocation.to_json_value()),
            ("warnings", string_array(&self.warnings)),
        ])
    }
}

/// Wave13：从安装目录读盘重验得到的已安装包事实（baseline 用；不信任回执）。
#[derive(Debug, Clone)]
pub struct ReverifiedInstalledPackage {
    pub package_id: String,
    pub version: String,
    pub manifest_digest: String,
    /// 来自重验后的 manifest（不是回执声明）。baseline 应以此作为 packageDigest 的 key。
    pub package_digest: String,
    pub install_dir: PathBuf,
    pub providers: Vec<InstalledProvider>,
    pub signature: SignatureReport,
    pub revocation: RevocationReport,
    pub warnings: Vec<String>,
    /// true 仅当 install-receipt 可读且其身份/摘要/SignatureReport 与重验结果一致。
    /// false → 消费方必须按 Unknown 处理（不得 Verified）。
    pub receipt_consistent: bool,
    pub receipt_issues: Vec<String>,
}

impl ReverifiedInstalledPackage {
    pub fn to_json_value(&self) -> JsonValue {
        object(vec![
            ("packageId", string(self.package_id.clone())),
            ("version", string(self.version.clone())),
            ("manifestDigest", string(self.manifest_digest.clone())),
            ("packageDigest", string(self.package_digest.clone())),
            ("installDir", string(path_to_string(&self.install_dir))),
            ("providers", providers_json(&self.providers)),
            ("signature", self.signature.to_json_value()),
            ("revocation", self.revocation.to_json_value()),
            ("warnings", string_array(&self.warnings)),
            ("receiptConsistent", bool_value(self.receipt_consistent)),
            ("receiptIssues", string_array(&self.receipt_issues)),
        ])
    }

    /// Wave14：读取重验后的第 `index` 个 provider manifest 原始字节，并以重验时的
    /// `manifest_sha256` 再核对一次；启动重放应遍历 `self.providers`（不是 receipt 的）。
    pub fn read_provider_manifest(&self, index: usize) -> Result<Vec<u8>, PackageError> {
        let provider = self.providers.get(index).ok_or_else(|| {
            PackageError::invalid(
                "reverify_provider_index",
                "provider index is out of range for the reverified package",
            )
        })?;
        let mut target = self.install_dir.clone();
        for segment in provider.manifest_path.split('/') {
            target.push(segment);
        }
        let bytes = fs::read(&target)?;
        if sha256_prefixed(&bytes) != provider.manifest_sha256 {
            return Err(PackageError::digest_mismatch(
                "file_digest",
                "provider manifest changed after reverification",
            ));
        }
        Ok(bytes)
    }
}

#[derive(Debug, Clone)]
pub struct PackageStore {
    store_root: PathBuf,
    standard_root: PathBuf,
    standard_version: String,
    protocol_wire: i64,
    limits: ArchiveLimits,
    signature_policy: SignaturePolicy,
    trusted_keys: TrustedKeySet,
    revocation_list: Option<RevocationList>,
}

impl PackageStore {
    /// 只面向 store 的构造（list / remove 用）；install / verify 前需 with_standard。
    pub fn open_store(store_root: impl Into<PathBuf>) -> Self {
        PackageStore {
            store_root: store_root.into(),
            standard_root: PathBuf::new(),
            standard_version: String::new(),
            protocol_wire: 1,
            limits: ArchiveLimits::default(),
            signature_policy: SignaturePolicy::default(),
            trusted_keys: TrustedKeySet::new(),
            revocation_list: None,
        }
    }

    /// 读取 standard/VERSION.json 并设定 standard root（samples/contracts 在其下）。
    pub fn with_standard(
        mut self,
        standard_root: impl Into<PathBuf>,
    ) -> Result<Self, PackageError> {
        let standard_root = standard_root.into();
        let version_path = standard_root.join("VERSION.json");
        let text = fs::read_to_string(&version_path).map_err(|error| {
            PackageError::invalid(
                "standard_unavailable",
                format!("cannot read standard VERSION.json ({:?})", error.kind()),
            )
        })?;
        let doc = json::parse_json(&text).map_err(|_| {
            PackageError::invalid(
                "standard_unavailable",
                "standard VERSION.json is not valid JSON",
            )
        })?;
        let standard_version = doc
            .lookup("standard")
            .and_then(|standard| standard.lookup("version"))
            .and_then(|value| value.as_str())
            .ok_or_else(|| {
                PackageError::invalid(
                    "standard_unavailable",
                    "standard VERSION.json has no standard.version",
                )
            })?
            .to_string();
        let protocol_wire = doc
            .lookup("protocol")
            .and_then(|protocol| protocol.lookup("wire"))
            .and_then(|value| value.as_integer())
            .unwrap_or(1) as i64;
        self.standard_root = standard_root;
        self.standard_version = standard_version;
        self.protocol_wire = protocol_wire;
        Ok(self)
    }

    /// `standard_root` 指向 `standard/`（读 VERSION.json 与 samples/contracts）。
    pub fn open(
        store_root: impl Into<PathBuf>,
        standard_root: impl Into<PathBuf>,
    ) -> Result<Self, PackageError> {
        Self::open_store(store_root).with_standard(standard_root)
    }

    pub fn with_limits(mut self, limits: ArchiveLimits) -> Self {
        self.limits = limits;
        self
    }

    pub fn with_signature_policy(mut self, policy: SignaturePolicy) -> Self {
        self.signature_policy = policy;
        self
    }

    /// 显式提供受信任的发布者 key 集合；缺省为空集（不信任任何 key）。
    /// 不会从包内自带的公钥/默认全局 key 推断信任。
    pub fn with_trusted_keys(mut self, trusted_keys: TrustedKeySet) -> Self {
        self.trusted_keys = trusted_keys;
        self
    }

    pub fn trusted_keys(&self) -> &TrustedKeySet {
        &self.trusted_keys
    }

    /// 显式提供 operator 本地吊销快照（默认 None → 报告 not-checked → Baseline Unknown）。
    /// 该快照不是全球权威吊销源；仅表示“未命中此快照”的 not-revoked。
    pub fn with_revocation_list(mut self, revocation_list: RevocationList) -> Self {
        self.revocation_list = Some(revocation_list);
        self
    }

    pub fn revocation_list(&self) -> Option<&RevocationList> {
        self.revocation_list.as_ref()
    }

    pub fn store_root(&self) -> &Path {
        &self.store_root
    }

    pub fn standard_root(&self) -> &Path {
        &self.standard_root
    }

    pub fn standard_version(&self) -> &str {
        &self.standard_version
    }

    pub fn signature_policy(&self) -> SignaturePolicy {
        self.signature_policy
    }

    /// 只校验，不写盘。
    pub fn verify_bytes(&self, archive: &[u8]) -> Result<VerifiedPackage, PackageError> {
        let (verified, _entries) = self.verify_inner(archive)?;
        Ok(verified)
    }

    /// 校验归档字节并安装到 store；返回安装结果（含 providers 摘要）。
    pub fn install_bytes(&self, archive: &[u8]) -> Result<InstallResult, PackageError> {
        let (verified, entries) = self.verify_inner(archive)?;
        let digest_hex = match digest_hex(&verified.manifest_digest) {
            Some(hex) => hex.to_string(),
            None => {
                return Err(PackageError::digest_mismatch(
                    "manifest_digest",
                    "manifest digest is not a sha256 digest",
                ));
            }
        };
        let packages_root = self.store_root.join("packages");
        let id_dir = packages_root.join(&verified.package_id);
        let final_dir = id_dir.join(&digest_hex);

        if final_dir.is_dir() {
            let installed = read_installed(&final_dir)?;
            return Ok(self.install_result_from_installed(verified, installed, final_dir, true));
        }

        fs::create_dir_all(&id_dir)?;
        let staging_root = self.store_root.join(".staging");
        fs::create_dir_all(&staging_root)?;
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let staging_dir = staging_root.join(format!("{}-{}.partial", std::process::id(), nonce));

        let write_result: Result<(), PackageError> = (|| {
            fs::create_dir_all(&staging_dir)?;
            for entry in &entries {
                write_entry(&staging_dir, entry)?;
            }
            let installed_at = now_unix_seconds();
            let receipt = receipt_json(&verified, installed_at);
            let receipt_dir = staging_dir.join(RECEIPT_DIR);
            fs::create_dir_all(&receipt_dir)?;
            fs::write(
                receipt_dir.join(RECEIPT_FILE),
                json::to_json_string(&receipt).as_bytes(),
            )?;
            fs::rename(&staging_dir, &final_dir)?;
            Ok(())
        })();

        if let Err(error) = write_result {
            let _ = fs::remove_dir_all(&staging_dir);
            if final_dir.is_dir() {
                // 另一个安装者已先落地（或 Windows rename 遇到已存在目标）：按幂等成功处理。
                let installed = read_installed(&final_dir)?;
                return Ok(self.install_result_from_installed(verified, installed, final_dir, true));
            }
            return Err(error);
        }

        Ok(InstallResult {
            package_id: verified.package_id,
            version: verified.version,
            manifest_digest: verified.manifest_digest,
            package_digest: verified.package_digest,
            install_dir: final_dir,
            already_installed: false,
            providers: verified.providers,
            signature: verified.signature,
            revocation: verified.revocation,
            warnings: verified.warnings,
        })
    }

    /// 从本地文件读取归档并安装；超过 max_archive_bytes 时在整读前拒绝。
    pub fn install_path(&self, archive_path: &Path) -> Result<InstallResult, PackageError> {
        let metadata = fs::metadata(archive_path)?;
        if metadata.len() > self.limits.max_archive_bytes {
            return Err(PackageError::invalid(
                "limit_exceeded",
                "archive exceeds the size limit",
            ));
        }
        let bytes = fs::read(archive_path)?;
        self.install_bytes(&bytes)
    }

    fn install_result_from_installed(
        &self,
        verified: VerifiedPackage,
        installed: InstalledPackage,
        install_dir: PathBuf,
        already_installed: bool,
    ) -> InstallResult {
        InstallResult {
            package_id: verified.package_id,
            version: verified.version,
            manifest_digest: verified.manifest_digest,
            package_digest: verified.package_digest,
            install_dir,
            already_installed,
            providers: installed.providers,
            signature: verified.signature,
            revocation: verified.revocation,
            warnings: verified.warnings,
        }
    }

    /// 列出所有已安装包（按 packageId, version, manifestDigest 排序）。
    pub fn list(&self) -> Result<Vec<InstalledPackage>, PackageError> {
        let packages_root = self.store_root.join("packages");
        let mut packages: Vec<InstalledPackage> = Vec::new();
        let id_entries = match fs::read_dir(&packages_root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(packages),
            Err(error) => return Err(PackageError::io(error)),
        };
        for id_entry in id_entries {
            let id_entry = id_entry?;
            if !id_entry.file_type()?.is_dir() {
                continue;
            }
            let digest_entries = fs::read_dir(id_entry.path())?;
            for digest_entry in digest_entries {
                let digest_entry = digest_entry?;
                if !digest_entry.file_type()?.is_dir() {
                    continue;
                }
                let dir = digest_entry.path();
                let mut package = read_installed(&dir)?;
                package.revocation = self.evaluate_revocation(&package);
                packages.push(package);
            }
        }
        packages.sort_by(|a, b| {
            a.package_id
                .cmp(&b.package_id)
                .then_with(|| a.version.cmp(&b.version))
                .then_with(|| a.manifest_digest.cmp(&b.manifest_digest))
        });
        Ok(packages)
    }

    /// 用当前 store 的 revocation list 即时评估一个已安装包（未配置 → not-checked；旧回执同样）。
    fn evaluate_revocation(&self, package: &InstalledPackage) -> RevocationReport {
        match &self.revocation_list {
            Some(list) => list.evaluate(
                &package.package_digest,
                &signature_key_ids(&package.signature),
                Some(&package.manifest_digest),
            ),
            None => RevocationReport::not_checked(),
        }
    }

    /// 按 packageDigest（provider manifest 的 distribution.packageDigest / identity digest）筛选已安装包。
    pub fn list_by_package_digest(
        &self,
        package_digest: &str,
    ) -> Result<Vec<InstalledPackage>, PackageError> {
        Ok(self
            .list()?
            .into_iter()
            .filter(|package| package.package_digest == package_digest)
            .collect())
    }

    /// Wave13：不信任安装回执，从安装目录读盘重验（manifest.json + files[] + signatures/），
    /// 用当前 trusted_keys 做 Ed25519 verify，用当前 revocation_list 即时 evaluate。
    /// 只使用 `package.install_dir` 定位目录；返回的 package_digest/signature/revocation 均为重验结果。
    /// Err（缺文件/篡改/摘要不符等）→ 消费方必须按 Unknown 处理。
    pub fn reverify_installed(
        &self,
        package: &InstalledPackage,
    ) -> Result<ReverifiedInstalledPackage, PackageError> {
        self.reverify_install_dir(&package.install_dir)
    }

    /// 直接对安装目录重验；不读 receipt 作为信任源（仅事后比对 receipt_consistent）。
    pub fn reverify_install_dir(
        &self,
        install_dir: &Path,
    ) -> Result<ReverifiedInstalledPackage, PackageError> {
        let entries = read_installed_entries(install_dir, &self.limits)?;
        let (verified, _entries) = self.verify_entries(entries)?;
        let mut receipt_issues: Vec<String> = Vec::new();
        match read_installed(install_dir) {
            Ok(installed) => {
                if installed.package_id != verified.package_id {
                    receipt_issues.push(
                        "install receipt packageId does not match the reverified manifest"
                            .to_string(),
                    );
                }
                if installed.version != verified.version {
                    receipt_issues.push(
                        "install receipt version does not match the reverified manifest"
                            .to_string(),
                    );
                }
                if installed.manifest_digest != verified.manifest_digest {
                    receipt_issues.push(
                        "install receipt manifestDigest does not match the reverified manifest"
                            .to_string(),
                    );
                }
                if installed.package_digest != verified.package_digest {
                    receipt_issues.push(
                        "install receipt packageDigest does not match the reverified manifest"
                            .to_string(),
                    );
                }
                if installed.signature != verified.signature {
                    receipt_issues.push(
                        "install receipt signature report does not match the reverified signature"
                            .to_string(),
                    );
                }
                // Wave14：providers 全部字段（id/version/manifestPath/manifestSha256/capabilities）
                // 与顺序（Vec 相等；顺序 = manifest.providers 顺序）一并严格比较。
                // 启动重放必须用 reverified.providers，不能用 receipt 的 providers。
                if installed.providers != verified.providers {
                    receipt_issues.push(
                        "install receipt providers do not match the reverified manifest"
                            .to_string(),
                    );
                }
            }
            Err(error) => {
                receipt_issues.push(format!("install receipt cannot be read: {}", error.reason));
            }
        }
        let receipt_consistent = receipt_issues.is_empty();
        Ok(ReverifiedInstalledPackage {
            package_id: verified.package_id,
            version: verified.version,
            manifest_digest: verified.manifest_digest,
            package_digest: verified.package_digest,
            install_dir: install_dir.to_path_buf(),
            providers: verified.providers,
            signature: verified.signature,
            revocation: verified.revocation,
            warnings: verified.warnings,
            receipt_consistent,
            receipt_issues,
        })
    }

    /// 移除一个已安装包。`manifest_digest=None` 时要求该 version 在 store 中只有一份摘要。
    pub fn remove(
        &self,
        package_id: &str,
        version: &str,
        manifest_digest: Option<&str>,
    ) -> Result<RemoveResult, PackageError> {
        if !is_valid_package_id(package_id) {
            return Err(PackageError::invalid(
                "invalid_argument",
                "package id is not a valid KitX identifier",
            ));
        }
        if version.is_empty()
            || version.len() > 64
            || version.contains('/')
            || version.contains('\\')
        {
            return Err(PackageError::invalid(
                "invalid_argument",
                "package version is not a valid version string",
            ));
        }
        let id_dir = self.store_root.join("packages").join(package_id);
        if !id_dir.is_dir() {
            return Err(PackageError::not_found(
                "install_not_found",
                "no installed package matches the request",
            ));
        }

        let hex = match manifest_digest {
            Some(digest) => {
                let candidate = match digest_hex(digest) {
                    Some(hex) => hex.to_string(),
                    None => {
                        return Err(PackageError::invalid(
                            "invalid_argument",
                            "manifest digest must be sha256:<64 lowercase hex>",
                        ));
                    }
                };
                let dir = id_dir.join(&candidate);
                if !dir.is_dir() {
                    return Err(PackageError::not_found(
                        "install_not_found",
                        "no installed package matches the request",
                    ));
                }
                let installed = read_installed(&dir)?;
                if installed.package_id != package_id || installed.version != version {
                    return Err(PackageError::not_found(
                        "install_not_found",
                        "no installed package matches the request",
                    ));
                }
                candidate
            }
            None => {
                let mut matches: Vec<String> = Vec::new();
                for entry in fs::read_dir(&id_dir)? {
                    let entry = entry?;
                    if !entry.file_type()?.is_dir() {
                        continue;
                    }
                    let installed = match read_installed(&entry.path()) {
                        Ok(value) => value,
                        Err(_) => continue,
                    };
                    if installed.version == version {
                        if let Some(found) = digest_hex(&installed.manifest_digest) {
                            matches.push(found.to_string());
                        }
                    }
                }
                if matches.is_empty() {
                    return Err(PackageError::not_found(
                        "install_not_found",
                        "no installed package matches the request",
                    ));
                }
                if matches.len() > 1 {
                    return Err(PackageError::conflict(
                        "ambiguous_version",
                        "multiple installs share this version; pass manifestDigest to choose one",
                    ));
                }
                matches.remove(0)
            }
        };

        let target = id_dir.join(&hex);
        let installed = read_installed(&target)?;
        fs::remove_dir_all(&target)?;
        if let Ok(mut remaining) = fs::read_dir(&id_dir) {
            if remaining.next().is_none() {
                let _ = fs::remove_dir(&id_dir);
            }
        }
        Ok(RemoveResult {
            removed: true,
            package_id: package_id.to_string(),
            version: installed.version,
            manifest_digest: installed.manifest_digest,
        })
    }

    /// 已知 packageId 与 manifestDigest 时给出内容寻址目录（不检查是否存在）。
    pub fn package_dir(
        &self,
        package_id: &str,
        manifest_digest: &str,
    ) -> Result<PathBuf, PackageError> {
        if !is_valid_package_id(package_id) {
            return Err(PackageError::invalid(
                "invalid_argument",
                "package id is not a valid KitX identifier",
            ));
        }
        let hex = match digest_hex(manifest_digest) {
            Some(hex) => hex,
            None => {
                return Err(PackageError::invalid(
                    "invalid_argument",
                    "manifest digest must be sha256:<64 lowercase hex>",
                ));
            }
        };
        Ok(self.store_root.join("packages").join(package_id).join(hex))
    }

    fn verify_inner(
        &self,
        archive: &[u8],
    ) -> Result<(VerifiedPackage, Vec<ArchiveEntry>), PackageError> {
        if self.standard_version.is_empty() {
            return Err(PackageError::invalid(
                "standard_unavailable",
                "package store has no standard root configured",
            ));
        }
        let entries = read_tar(archive, &self.limits)?;
        self.verify_entries(entries)
    }

    /// 对已读入的条目做全部校验（verify_inner 与 Wave13 reverify_installed 共用）。
    fn verify_entries(
        &self,
        entries: Vec<ArchiveEntry>,
    ) -> Result<(VerifiedPackage, Vec<ArchiveEntry>), PackageError> {
        if self.standard_version.is_empty() {
            return Err(PackageError::invalid(
                "standard_unavailable",
                "package store has no standard root configured",
            ));
        }
        let manifest_entry = entries
            .iter()
            .find(|entry| entry.path == "manifest.json")
            .ok_or_else(|| {
                PackageError::invalid("manifest_missing", "archive does not contain manifest.json")
            })?;
        let manifest_text = std::str::from_utf8(&manifest_entry.bytes).map_err(|_| {
            PackageError::invalid("manifest_encoding", "manifest.json is not valid UTF-8")
        })?;
        let manifest_doc = json::parse_json(manifest_text).map_err(|error| {
            PackageError::invalid(
                "manifest_json",
                format!("manifest.json is not valid JSON: {}", error),
            )
        })?;
        let manifest = validate_package_manifest(&manifest_doc)?;

        if !semver::host_satisfies_standard(
            &manifest.compatibility_standard_version,
            &self.standard_version,
        ) {
            return Err(PackageError::unsupported(
                "standard_version_not_supported",
                format!(
                    "package requires KitX Standard {} which this node does not support",
                    manifest.compatibility_standard_version
                ),
            ));
        }
        if manifest.compatibility_protocol != self.protocol_wire {
            return Err(PackageError::unsupported(
                "protocol_not_supported",
                "package protocol is not supported by this node",
            ));
        }

        verify_file_set(&entries, &manifest)?;

        let standard = Standard::new(self.standard_root.clone());
        let mut providers: Vec<InstalledProvider> = Vec::new();
        for summary in &manifest.providers {
            let provider_entry = entries
                .iter()
                .find(|entry| entry.path == summary.manifest)
                .ok_or_else(|| {
                    PackageError::invalid(
                        "file_table",
                        "provider manifest is missing from the archive",
                    )
                })?;
            let provider_text = std::str::from_utf8(&provider_entry.bytes).map_err(|_| {
                PackageError::invalid(
                    "provider_manifest_invalid",
                    "provider manifest is not valid UTF-8",
                )
            })?;
            let provider_doc = json::parse_json(provider_text).map_err(|error| {
                PackageError::invalid(
                    "provider_manifest_invalid",
                    format!("provider manifest is not valid JSON: {}", error),
                )
            })?;
            check_provider_summary(summary, &provider_doc, &manifest.package_digest)?;
            kitx_standard::manifest::validate_manifest(&provider_doc, &standard)
                .map_err(|error| map_standard_error(error.code.as_str(), &error.message))?;
            providers.push(InstalledProvider {
                id: summary.id.clone(),
                version: summary.version.clone(),
                manifest_path: summary.manifest.clone(),
                manifest_sha256: sha256_prefixed(&provider_entry.bytes),
                capabilities: summary
                    .provides
                    .iter()
                    .map(|decl| CapabilityRef {
                        capability: decl.capability.clone(),
                        major: decl.major,
                        contract_digest: decl.contract_digest.clone(),
                    })
                    .collect(),
            });
        }

        // Wave9: 用显式 trusted key set 做真实 Ed25519 验证（不再有“恒 false”）。
        let signature = verify_package_signatures(&manifest, &entries, &self.trusted_keys);
        if self.signature_policy == SignaturePolicy::RequireSignature && !signature.verified {
            let (reason, message) = if signature.status == signature::STATUS_INVALID {
                (
                    "signature_invalid",
                    "package signature is invalid; require-signature policy rejects it",
                )
            } else {
                (
                    "signature_unverified",
                    "package signature is absent or not verified against the trusted key set; require-signature policy rejects it",
                )
            };
            return Err(PackageError::signature_required(reason, message));
        }
        let mut warnings: Vec<String> = Vec::new();
        if signature.status == signature::STATUS_ABSENT {
            warnings.push("package is unsigned; signature.verified=false".to_string());
        } else if signature.status == signature::STATUS_PRESENT_UNVERIFIED {
            warnings.push(
                "signature artifacts are present but were not verified against the trusted key set"
                    .to_string(),
            );
        } else if signature.status == signature::STATUS_INVALID {
            warnings.push("package signature is invalid; signature.verified=false".to_string());
        }

        // Wave10：只有显式传入 RevocationList 才有 revoked/not-revoked；否则 not-checked（Unknown）。
        let revocation = match &self.revocation_list {
            Some(list) => list.evaluate(
                &manifest.package_digest,
                &signature_key_ids(&signature),
                Some(&manifest.digest),
            ),
            None => RevocationReport::not_checked(),
        };

        Ok((
            VerifiedPackage {
                package_id: manifest.package_id.clone(),
                version: manifest.version.clone(),
                manifest_digest: manifest.digest.clone(),
                package_digest: manifest.package_digest.clone(),
                providers,
                signature,
                revocation,
                warnings,
            },
            entries,
        ))
    }
}

fn digest_hex(digest: &str) -> Option<&str> {
    let hex = digest.strip_prefix("sha256:")?;
    if hex.len() != 64 {
        return None;
    }
    if !hex
        .bytes()
        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return None;
    }
    Some(hex)
}

fn map_standard_error(code: &str, message: &str) -> PackageError {
    if code == "contract_mismatch" {
        PackageError::digest_mismatch("contract_digest_mismatch", message.to_string())
    } else if code == "lifecycle.unsupported_operation" {
        PackageError::unsupported("runtime_unsupported", message.to_string())
    } else if code == "capability_unavailable" || code == "version_not_supported" {
        PackageError::invalid("contract_unavailable", message.to_string())
    } else {
        PackageError::invalid("provider_manifest_invalid", message.to_string())
    }
}

fn verify_file_set(
    entries: &[ArchiveEntry],
    manifest: &PackageManifest,
) -> Result<(), PackageError> {
    if entries.len() != manifest.files.len() + 1 + manifest.signatures.len() {
        return Err(PackageError::invalid(
            "file_table",
            "archive entry count does not match the manifest file table and signature artifacts",
        ));
    }
    for file in &manifest.files {
        let entry = entries
            .iter()
            .find(|entry| entry.path == file.path)
            .ok_or_else(|| {
                PackageError::invalid(
                    "file_table",
                    "a file declared in the manifest is missing from the archive",
                )
            })?;
        if entry.bytes.len() as u64 != file.size {
            return Err(PackageError::digest_mismatch(
                "file_size",
                "file size does not match the manifest",
            ));
        }
        let actual = sha256_prefixed(&entry.bytes);
        if actual != file.sha256 {
            return Err(PackageError::digest_mismatch(
                "file_digest",
                "file sha256 does not match the manifest",
            ));
        }
    }
    for signature in &manifest.signatures {
        if !entries.iter().any(|entry| entry.path == signature.path) {
            return Err(PackageError::invalid(
                "file_table",
                "a signature artifact declared in the manifest is missing from the archive",
            ));
        }
    }
    for entry in entries {
        if entry.path == "manifest.json" {
            continue;
        }
        if manifest.files.iter().any(|file| file.path == entry.path) {
            continue;
        }
        if manifest
            .signatures
            .iter()
            .any(|signature| signature.path == entry.path)
        {
            continue;
        }
        return Err(PackageError::invalid(
            "file_table",
            "archive contains a file that the manifest does not declare",
        ));
    }
    Ok(())
}

fn write_entry(root: &Path, entry: &ArchiveEntry) -> Result<(), PackageError> {
    let mut target = root.to_path_buf();
    for segment in entry.path.split('/') {
        target.push(segment);
    }
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&target, &entry.bytes)?;
    Ok(())
}

/// 读取安装目录内除 `.kitx` 回执目录外的所有普通文件，作为重验的 ArchiveEntry 集合。
/// 拒绝 symlink/重解析点/非普通文件；用当前 ArchiveLimits 限制大小。
fn read_installed_entries(
    install_dir: &Path,
    limits: &ArchiveLimits,
) -> Result<Vec<ArchiveEntry>, PackageError> {
    let mut entries: Vec<ArchiveEntry> = Vec::new();
    let mut total: u64 = 0;
    collect_installed_entries(install_dir, "", &mut entries, &mut total, limits)?;
    entries.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(entries)
}

fn collect_installed_entries(
    dir: &Path,
    prefix: &str,
    entries: &mut Vec<ArchiveEntry>,
    total: &mut u64,
    limits: &ArchiveLimits,
) -> Result<(), PackageError> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = match entry.file_name().into_string() {
            Ok(name) => name,
            Err(_) => {
                return Err(PackageError::invalid(
                    "unsafe_path",
                    "installed package contains a non-UTF-8 file name",
                ));
            }
        };
        if prefix.is_empty() && name == RECEIPT_DIR {
            // .kitx 是宿主回执目录，不是包内容；reverify 从不把它当信任源。
            continue;
        }
        let path = if prefix.is_empty() {
            name
        } else {
            format!("{}/{}", prefix, name)
        };
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            collect_installed_entries(&entry.path(), &path, entries, total, limits)?;
        } else if file_type.is_file() {
            validate_relative_path(&path)?;
            if entries.len() >= limits.max_entries {
                return Err(PackageError::invalid(
                    "limit_exceeded",
                    "installed package has too many files",
                ));
            }
            let metadata = entry.metadata()?;
            if metadata.len() > limits.max_file_bytes {
                return Err(PackageError::invalid(
                    "limit_exceeded",
                    "installed file exceeds the size limit",
                ));
            }
            let next_total = match (*total).checked_add(metadata.len()) {
                Some(value) => value,
                None => {
                    return Err(PackageError::invalid(
                        "limit_exceeded",
                        "installed package total size overflow",
                    ));
                }
            };
            if next_total > limits.max_total_bytes {
                return Err(PackageError::invalid(
                    "limit_exceeded",
                    "installed package exceeds the total size limit",
                ));
            }
            let bytes = fs::read(entry.path())?;
            if bytes.len() as u64 != metadata.len() {
                return Err(PackageError::invalid(
                    "reverify_io",
                    "installed file size changed while it was being read",
                ));
            }
            *total = next_total;
            entries.push(ArchiveEntry { path, bytes });
        } else {
            return Err(PackageError::invalid(
                "unsafe_path",
                "installed package contains a non-regular file (symlink or reparse point)",
            ));
        }
    }
    Ok(())
}

fn now_unix_seconds() -> i64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(duration) => duration.as_secs() as i64,
        Err(_) => 0,
    }
}

fn receipt_json(verified: &VerifiedPackage, installed_at: i64) -> JsonValue {
    object(vec![
        ("schema", string(RECEIPT_SCHEMA)),
        ("packageId", string(verified.package_id.clone())),
        ("version", string(verified.version.clone())),
        ("manifestDigest", string(verified.manifest_digest.clone())),
        ("packageDigest", string(verified.package_digest.clone())),
        ("installedAt", integer(installed_at)),
        ("providers", providers_json(&verified.providers)),
        ("signature", verified.signature.to_json_value()),
    ])
}

fn read_installed(dir: &Path) -> Result<InstalledPackage, PackageError> {
    let path = dir.join(RECEIPT_DIR).join(RECEIPT_FILE);
    let text = fs::read_to_string(&path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            PackageError::invalid(
                "receipt_missing",
                "installed package has no install receipt",
            )
        } else {
            PackageError::io(error)
        }
    })?;
    let doc = json::parse_json(&text).map_err(|_| {
        PackageError::invalid("receipt_invalid", "install receipt is not valid JSON")
    })?;
    installed_package_from_json(&doc, dir)
}

fn receipt_string(value: &JsonValue, key: &str) -> Result<String, PackageError> {
    value
        .lookup(key)
        .and_then(|item| item.as_str())
        .map(|text| text.to_string())
        .ok_or_else(|| {
            PackageError::invalid(
                "receipt_invalid",
                format!("install receipt field {} is missing or not a string", key),
            )
        })
}

fn installed_provider_from_json(value: &JsonValue) -> Result<InstalledProvider, PackageError> {
    if value.as_object().is_none() {
        return Err(PackageError::invalid(
            "receipt_invalid",
            "install receipt provider must be an object",
        ));
    }
    let capabilities_value = value
        .lookup("capabilities")
        .and_then(|item| item.as_array())
        .ok_or_else(|| {
            PackageError::invalid(
                "receipt_invalid",
                "install receipt provider.capabilities is missing",
            )
        })?;
    let mut capabilities: Vec<CapabilityRef> = Vec::new();
    for item in capabilities_value {
        let capability = receipt_string(item, "capability")?;
        let major = item
            .lookup("major")
            .and_then(|number| number.as_integer())
            .and_then(|number| i64::try_from(number).ok())
            .ok_or_else(|| {
                PackageError::invalid(
                    "receipt_invalid",
                    "install receipt capability major is invalid",
                )
            })?;
        let contract_digest = receipt_string(item, "contractDigest")?;
        capabilities.push(CapabilityRef {
            capability,
            major,
            contract_digest,
        });
    }
    Ok(InstalledProvider {
        id: receipt_string(value, "id")?,
        version: receipt_string(value, "version")?,
        manifest_path: receipt_string(value, "manifestPath")?,
        manifest_sha256: receipt_string(value, "manifestSha256")?,
        capabilities,
    })
}

fn signature_from_json(value: &JsonValue) -> Result<SignatureReport, PackageError> {
    let status = match value.lookup("status").and_then(|item| item.as_str()) {
        Some("absent") => "absent",
        Some("present-unverified") => "present-unverified",
        Some("invalid") => "invalid",
        Some("verified") => "verified",
        _ => {
            return Err(PackageError::invalid(
                "receipt_invalid",
                "install receipt signature status is invalid",
            ));
        }
    };
    let artifacts_value = value
        .lookup("artifacts")
        .and_then(|item| item.as_array())
        .ok_or_else(|| {
            PackageError::invalid(
                "receipt_invalid",
                "install receipt signature.artifacts is missing",
            )
        })?;
    let mut artifacts: Vec<String> = Vec::new();
    for item in artifacts_value {
        match item.as_str() {
            Some(text) => artifacts.push(text.to_string()),
            None => {
                return Err(PackageError::invalid(
                    "receipt_invalid",
                    "install receipt signature artifact must be a string",
                ));
            }
        }
    }
    let key_id = value
        .lookup("keyId")
        .and_then(|item| item.as_str())
        .map(|text| text.to_string());
    let reason = value
        .lookup("reason")
        .and_then(|item| item.as_str())
        .map(|text| text.to_string());
    let mut evidence: Vec<SignatureEvidence> = Vec::new();
    if let Some(items) = value.lookup("evidence").and_then(|item| item.as_array()) {
        for item in items {
            evidence.push(SignatureEvidence::from_json_value(item)?);
        }
    }
    Ok(SignatureReport {
        status: status.to_string(),
        verified: status == "verified",
        artifacts,
        key_id,
        evidence,
        reason,
    })
}

fn installed_package_from_json(
    doc: &JsonValue,
    dir: &Path,
) -> Result<InstalledPackage, PackageError> {
    let schema = receipt_string(doc, "schema")?;
    if schema != RECEIPT_SCHEMA {
        return Err(PackageError::invalid(
            "receipt_invalid",
            "install receipt schema is not supported",
        ));
    }
    let providers_value = doc
        .lookup("providers")
        .and_then(|item| item.as_array())
        .ok_or_else(|| {
            PackageError::invalid("receipt_invalid", "install receipt providers is missing")
        })?;
    let mut providers: Vec<InstalledProvider> = Vec::new();
    for item in providers_value {
        providers.push(installed_provider_from_json(item)?);
    }
    let signature_value = doc.lookup("signature").ok_or_else(|| {
        PackageError::invalid("receipt_invalid", "install receipt signature is missing")
    })?;
    let signature = signature_from_json(signature_value)?;
    let installed_at = doc
        .lookup("installedAt")
        .and_then(|value| value.as_integer())
        .and_then(|value| i64::try_from(value).ok())
        .ok_or_else(|| {
            PackageError::invalid("receipt_invalid", "install receipt installedAt is invalid")
        })?;
    Ok(InstalledPackage {
        package_id: receipt_string(doc, "packageId")?,
        version: receipt_string(doc, "version")?,
        manifest_digest: receipt_string(doc, "manifestDigest")?,
        package_digest: receipt_string(doc, "packageDigest")?,
        install_dir: dir.to_path_buf(),
        installed_at,
        providers,
        signature,
        // 回执不持久化 revocation：list() 用当前 store 的 revocation list 即时评估；旧的 receipt JSON 缺省即 not-checked。
        revocation: RevocationReport::not_checked(),
    })
}
