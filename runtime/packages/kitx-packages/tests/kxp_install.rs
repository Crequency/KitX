//! M2 KXP v2 安装库的集成/单元测试。本轮（写码阶段）不运行；下轮由 CI 执行。
//!
//! 定向命令（限流）：cargo test --manifest-path runtime/packages/kitx-packages/Cargo.toml -j 4 -- --test-threads=4

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use kitx_packages::{ArchiveLimits, PackageStore, SignaturePolicy};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("..")
        .to_path_buf()
}

fn standard_dir() -> PathBuf {
    repo_root().join("standard")
}

fn sample_archive() -> PathBuf {
    repo_root()
        .join("runtime")
        .join("packages")
        .join("examples")
        .join("hello-kitx-0.2.0-m2.kxp")
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!(
            "kitx-packages-{}-{}-{}-{}",
            label,
            std::process::id(),
            nonce,
            std::thread::current()
                .name()
                .unwrap_or("test")
                .replace("::", "-")
        ));
        fs::create_dir_all(&path).expect("create temp dir");
        TempDir { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

#[test]
fn sample_package_installs_lists_and_removes() {
    let temp = TempDir::new("install");
    let store = PackageStore::open(temp.path(), standard_dir()).expect("open store");
    assert_eq!(store.standard_version(), "1.0.0-draft.1");
    assert!(!kitx_packages::signature::ed25519_verification_implemented());

    // 只验证不写盘。
    let archive_bytes = fs::read(sample_archive()).expect("read sample archive");
    let verified = store.verify_bytes(&archive_bytes).expect("verify sample");
    assert_eq!(verified.package_id, "kitx.example.hello-kitx");
    assert_eq!(verified.version, "0.2.0-m2");
    assert_eq!(
        verified.manifest_digest,
        "sha256:c01fbadcfb7c4c0ee3411cc7551aba2b1c0e30a7acd002ca3282298df1e7781e"
    );
    assert_eq!(
        verified.package_digest,
        "sha256:f86a70fa835644d227287a29dd117848c3c037cfbde38246cae7779bde9ee1eb"
    );
    assert_eq!(verified.signature.status, "absent");
    assert!(!verified.signature.verified);
    assert_eq!(verified.providers.len(), 1);
    assert_eq!(verified.providers[0].id, "kitx.example.hello-kitx");
    assert_eq!(verified.providers[0].capabilities.len(), 1);
    assert_eq!(
        verified.providers[0].capabilities[0].id(),
        "kitx.example.greet@1"
    );
    assert!(store.list().expect("list before install").is_empty());

    let installed = store
        .install_path(&sample_archive())
        .expect("install sample");
    assert!(!installed.already_installed);
    assert_eq!(installed.package_id, "kitx.example.hello-kitx");
    assert_eq!(installed.signature.status, "absent");
    assert!(!installed.signature.verified);
    assert!(installed.install_dir.join("manifest.json").is_file());
    let provider_manifest_path = installed
        .install_dir
        .join(&installed.providers[0].manifest_path);
    assert!(provider_manifest_path.is_file());
    assert!(installed
        .install_dir
        .join(".kitx")
        .join("install-receipt.json")
        .is_file());

    // 幂等：同一摘要再次安装不重复写，alreadyInstalled=true。
    let again = store
        .install_path(&sample_archive())
        .expect("reinstall sample");
    assert!(again.already_installed);
    assert_eq!(again.manifest_digest, installed.manifest_digest);

    let listed = store.list().expect("list after install");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].package_id, "kitx.example.hello-kitx");
    assert_eq!(listed[0].version, "0.2.0-m2");
    assert_eq!(listed[0].manifest_digest, installed.manifest_digest);
    assert_eq!(listed[0].providers.len(), 1);
    assert_eq!(
        listed[0].providers[0].capabilities[0].id(),
        "kitx.example.greet@1"
    );

    let removed = store
        .remove("kitx.example.hello-kitx", "0.2.0-m2", None)
        .expect("remove");
    assert!(removed.removed);
    assert_eq!(removed.manifest_digest, installed.manifest_digest);
    assert!(store.list().expect("list after remove").is_empty());

    let missing = store
        .remove("kitx.example.hello-kitx", "0.2.0-m2", None)
        .expect_err("second remove must fail");
    assert_eq!(missing.code, "lifecycle.package_not_found");
}

#[test]
fn require_signature_rejects_and_writes_nothing() {
    let temp = TempDir::new("require-signature");
    let store = PackageStore::open(temp.path(), standard_dir())
        .expect("open store")
        .with_signature_policy(SignaturePolicy::RequireSignature);
    let error = store
        .install_path(&sample_archive())
        .expect_err("M2 cannot verify signatures");
    assert_eq!(error.code, "lifecycle.package_signature_required");
    assert_eq!(error.reason, "signature_unverified");
    assert_eq!(error.layer(), "lifecycle");
    assert!(!error.retryable());
    assert!(store.list().expect("list").is_empty());
}

#[test]
fn tampered_file_is_rejected() {
    let temp = TempDir::new("tampered-file");
    let store = PackageStore::open(temp.path(), standard_dir()).expect("open store");
    let mut bytes = fs::read(sample_archive()).expect("read sample archive");
    let needle = b"\"maxConcurrency\": 4";
    let offset = find_subslice(&bytes, needle).expect("find maxConcurrency in archive");
    let digit = offset + needle.len() - 1;
    bytes[digit] = b'5';
    let error = store
        .install_bytes(&bytes)
        .expect_err("tampered archive must fail");
    assert_eq!(error.code, "lifecycle.package_digest_mismatch");
    assert_eq!(error.reason, "file_digest");
    assert!(store.list().expect("list").is_empty());
}

#[test]
fn tampered_manifest_digest_is_rejected() {
    let temp = TempDir::new("tampered-manifest");
    let store = PackageStore::open(temp.path(), standard_dir()).expect("open store");
    let mut bytes = fs::read(sample_archive()).expect("read sample archive");
    let needle = b"\"digest\": \"sha256:";
    let offset = find_subslice(&bytes, needle).expect("find digest in archive");
    let hex = offset + needle.len();
    bytes[hex] = if bytes[hex] == b'0' { b'1' } else { b'0' };
    let error = store
        .install_bytes(&bytes)
        .expect_err("tampered manifest must fail");
    assert_eq!(error.code, "lifecycle.package_digest_mismatch");
    assert_eq!(error.reason, "manifest_digest");
    assert!(store.list().expect("list").is_empty());
}

fn tar_header(name: &str, size: usize, typeflag: u8) -> [u8; 512] {
    let mut header = [0u8; 512];
    let name_bytes = name.as_bytes();
    header[..name_bytes.len()].copy_from_slice(name_bytes);
    header[100..108].copy_from_slice(b"0000644\0");
    header[108..116].copy_from_slice(b"0000000\0");
    header[116..124].copy_from_slice(b"0000000\0");
    let size_octal = format!("{:011o}\0", size);
    header[124..136].copy_from_slice(size_octal.as_bytes());
    header[136..148].copy_from_slice(b"00000000000\0");
    for byte in &mut header[148..156] {
        *byte = b' ';
    }
    header[156] = typeflag;
    header[257..263].copy_from_slice(b"ustar\0");
    header[263..265].copy_from_slice(b"00");
    let sum: u32 = header.iter().map(|byte| *byte as u32).sum();
    let checksum = format!("{:06o}\0 ", sum);
    header[148..156].copy_from_slice(checksum.as_bytes());
    header
}

#[test]
fn traversal_path_and_symlink_entries_are_rejected() {
    let limits = ArchiveLimits::default();

    // 一个名为 ../evil.txt 的普通文件条目 + 两个零块。
    let mut archive = Vec::new();
    archive.extend_from_slice(&tar_header("../evil.txt", 1, b'0'));
    archive.extend_from_slice(&[b'x', 0, 0, 0]);
    archive.extend_from_slice(&[0u8; 1024]);
    let error =
        kitx_packages::read_tar(&archive, &limits).expect_err("traversal path must be rejected");
    assert_eq!(error.reason, "unsafe_path");

    // typeflag=2（symlink）必须被拒绝。
    let mut archive = Vec::new();
    archive.extend_from_slice(&tar_header("link", 0, b'2'));
    archive.extend_from_slice(&[0u8; 1024]);
    let error = kitx_packages::read_tar(&archive, &limits).expect_err("symlink must be rejected");
    assert_eq!(error.reason, "archive_entry_type");
}
