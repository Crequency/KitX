//! M2 KXP v2 安装库的集成/单元测试。本轮（写码阶段）不运行；下轮由 CI 执行。
//!
//! 定向命令（限流）：cargo test --manifest-path runtime/packages/kitx-packages/Cargo.toml -j 4 -- --test-threads=4

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use kitx_identity::{DeviceSecretKeys, Ed25519PublicKey};
use kitx_packages::jsonutil::{object, string};
use kitx_packages::signature::{SignatureOutcome, KXP_SIGNATURE_DOMAIN, SIGNATURE_ARTIFACT_SCHEMA};
use kitx_packages::{ArchiveLimits, PackageStore, SignaturePolicy, TrustedKeySet};
use kitx_standard::json::JsonValue;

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
    assert!(kitx_packages::signature::ed25519_verification_implemented());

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
fn require_signature_rejects_unsigned_sample_and_writes_nothing() {
    let temp = TempDir::new("require-signature");
    let store = PackageStore::open(temp.path(), standard_dir())
        .expect("open store")
        .with_signature_policy(SignaturePolicy::RequireSignature);
    let error = store
        .install_path(&sample_archive())
        .expect_err("unsigned sample must be rejected by RequireSignature");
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
fn set_field(value: &mut JsonValue, key: &str, new_value: JsonValue) {
    if let JsonValue::Object(pairs) = value {
        if let Some(slot) = pairs.iter_mut().find(|(name, _)| name == key) {
            slot.1 = new_value;
        } else {
            pairs.push((key.to_string(), new_value));
        }
    }
}

fn write_tar(entries: &[(String, Vec<u8>)]) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    for (name, data) in entries {
        out.extend_from_slice(&tar_header(name, data.len(), b'0'));
        let start = out.len();
        out.extend_from_slice(data);
        let padded = (data.len() + 511) / 512 * 512;
        out.resize(start + padded, 0);
    }
    out.extend_from_slice(&[0u8; 1024]);
    out
}

struct SignedFixture {
    archive: Vec<u8>,
    entries: Vec<(String, Vec<u8>)>,
    key_id: String,
    public_key: Ed25519PublicKey,
    manifest_digest: String,
}

/// 在示例包基础上生成真实 Ed25519 签名的包（签名 artifact 是 detached，不进 files[]）。
fn build_signed_fixture(key_id: &str) -> SignedFixture {
    let keys = DeviceSecretKeys::generate().expect("generate ed25519 key");
    let public_key = keys.public_keys().signing;
    let sample = fs::read(sample_archive()).expect("read sample archive");
    let entries =
        kitx_packages::read_tar(&sample, &ArchiveLimits::default()).expect("read sample tar");
    let mut pairs: Vec<(String, Vec<u8>)> = entries
        .into_iter()
        .map(|entry| (entry.path, entry.bytes))
        .collect();
    let manifest_index = pairs
        .iter()
        .position(|(path, _)| path == "manifest.json")
        .expect("manifest entry");
    let manifest_text = String::from_utf8(pairs[manifest_index].1.clone()).expect("utf8 manifest");
    let mut manifest = kitx_standard::json::parse_json(&manifest_text).expect("parse manifest");
    let signature_path = "signatures/ed25519.json".to_string();
    set_field(
        &mut manifest,
        "signatures",
        JsonValue::Array(vec![object(vec![
            ("algorithm", string("ed25519")),
            ("keyId", string(key_id)),
            ("path", string(signature_path.clone())),
        ])]),
    );
    // document_digest 去掉顶层 digest，因此先设置 signatures 元数据再重算最终摘要。
    let manifest_digest = kitx_packages::digest::document_digest(&manifest).expect("digest");
    set_field(&mut manifest, "digest", string(manifest_digest.clone()));
    pairs[manifest_index].1 = kitx_standard::json::to_json_string(&manifest).into_bytes();

    let signature = keys
        .sign(
            KXP_SIGNATURE_DOMAIN,
            kitx_packages::signature::signing_payload(&manifest_digest),
        )
        .expect("sign manifest digest");
    let artifact = object(vec![
        ("schema", string(SIGNATURE_ARTIFACT_SCHEMA)),
        ("algorithm", string("ed25519")),
        ("keyId", string(key_id)),
        ("signedDigest", string(manifest_digest.clone())),
        ("signature", string(signature.to_base64url())),
    ]);
    pairs.push((
        signature_path,
        kitx_standard::json::to_json_string(&artifact).into_bytes(),
    ));
    let archive = write_tar(&pairs);
    SignedFixture {
        archive,
        entries: pairs,
        key_id: key_id.to_string(),
        public_key,
        manifest_digest,
    }
}

fn trusted_for(fixture: &SignedFixture) -> TrustedKeySet {
    TrustedKeySet::new()
        .with_key(fixture.key_id.clone(), fixture.public_key)
        .expect("trusted key")
}

#[test]
fn signed_package_verifies_with_explicit_trusted_key() {
    let fixture = build_signed_fixture("kitx.test.release.2026");
    assert!(fixture.manifest_digest.starts_with("sha256:"));
    let temp = TempDir::new("signed-verify");
    let store = PackageStore::open(temp.path(), standard_dir())
        .expect("open store")
        .with_trusted_keys(trusted_for(&fixture));

    let verified = store
        .verify_bytes(&fixture.archive)
        .expect("verify signed package");
    assert_eq!(verified.signature.status, "verified");
    assert!(verified.signature.verified);
    assert_eq!(
        verified.signature.key_id.as_deref(),
        Some(fixture.key_id.as_str())
    );
    assert_eq!(verified.signature.evidence.len(), 1);
    assert_eq!(
        verified.signature.evidence[0].outcome,
        SignatureOutcome::Verified
    );
    assert_eq!(
        verified.signature.artifacts,
        vec!["signatures/ed25519.json".to_string()]
    );

    let installed = store
        .install_bytes(&fixture.archive)
        .expect("install signed package");
    assert!(installed.signature.verified);
    assert_eq!(
        installed.signature.key_id.as_deref(),
        Some(fixture.key_id.as_str())
    );

    // 安装回执保留 verified 状态、keyId 与 evidence；list 能读回。
    let listed = store.list().expect("list signed package");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].signature.status, "verified");
    assert!(listed[0].signature.verified);
    assert_eq!(
        listed[0].signature.key_id.as_deref(),
        Some(fixture.key_id.as_str())
    );
    assert_eq!(listed[0].signature.evidence.len(), 1);
    assert_eq!(
        listed[0].signature.evidence[0].outcome,
        SignatureOutcome::Verified
    );

    // RequireSignature 在真实验签通过时应接受。
    let strict_temp = TempDir::new("signed-strict-accept");
    let strict = PackageStore::open(strict_temp.path(), standard_dir())
        .expect("open strict store")
        .with_signature_policy(SignaturePolicy::RequireSignature)
        .with_trusted_keys(trusted_for(&fixture));
    let strict_result = strict
        .install_bytes(&fixture.archive)
        .expect("strict install accepts verified signature");
    assert!(strict_result.signature.verified);
}

#[test]
fn signed_package_without_trusted_keys_is_present_unverified() {
    let fixture = build_signed_fixture("kitx.test.release.2026");
    let temp = TempDir::new("signed-no-trust");
    let store = PackageStore::open(temp.path(), standard_dir()).expect("open store");
    let verified = store
        .verify_bytes(&fixture.archive)
        .expect("verify structurally");
    assert_eq!(verified.signature.status, "present-unverified");
    assert!(!verified.signature.verified);
    assert!(verified.signature.key_id.is_none());
    assert_eq!(verified.signature.evidence.len(), 1);
    assert_eq!(
        verified.signature.evidence[0].outcome,
        SignatureOutcome::UnknownKey
    );
    assert_eq!(
        verified.signature.reason.as_deref(),
        Some("no_trusted_keys")
    );

    let strict = PackageStore::open(temp.path(), standard_dir())
        .expect("open store")
        .with_signature_policy(SignaturePolicy::RequireSignature);
    let error = strict
        .install_bytes(&fixture.archive)
        .expect_err("RequireSignature rejects unverified signature");
    assert_eq!(error.code, "lifecycle.package_signature_required");
    assert_eq!(error.reason, "signature_unverified");
    assert!(strict.list().expect("list").is_empty());
}

#[test]
fn unknown_trusted_key_id_is_present_unverified() {
    let fixture = build_signed_fixture("kitx.test.unknown");
    let other = DeviceSecretKeys::generate().expect("generate other key");
    let trusted = TrustedKeySet::new()
        .with_key("kitx.test.someone-else", other.public_keys().signing)
        .expect("trusted key");
    let temp = TempDir::new("signed-unknown-key");
    let store = PackageStore::open(temp.path(), standard_dir())
        .expect("open store")
        .with_trusted_keys(trusted);
    let verified = store
        .verify_bytes(&fixture.archive)
        .expect("verify structurally");
    assert_eq!(verified.signature.status, "present-unverified");
    assert!(!verified.signature.verified);
    assert_eq!(verified.signature.reason.as_deref(), Some("unknown_key"));
    assert_eq!(
        verified.signature.evidence[0].outcome,
        SignatureOutcome::UnknownKey
    );
}

#[test]
fn wrong_trusted_key_for_same_key_id_is_invalid() {
    let fixture = build_signed_fixture("kitx.test.release.2026");
    let other = DeviceSecretKeys::generate().expect("generate other key");
    let wrong = TrustedKeySet::new()
        .with_key(fixture.key_id.clone(), other.public_keys().signing)
        .expect("trusted key");
    let temp = TempDir::new("signed-wrong-key");
    let store = PackageStore::open(temp.path(), standard_dir())
        .expect("open store")
        .with_trusted_keys(wrong.clone());
    let verified = store
        .verify_bytes(&fixture.archive)
        .expect("verify structurally");
    assert_eq!(verified.signature.status, "invalid");
    assert!(!verified.signature.verified);
    assert_eq!(
        verified.signature.reason.as_deref(),
        Some("signature_invalid")
    );
    assert_eq!(
        verified.signature.evidence[0].outcome,
        SignatureOutcome::Invalid
    );
    assert_eq!(
        verified.signature.evidence[0].reason.as_deref(),
        Some("signature_invalid")
    );

    let strict = PackageStore::open(temp.path(), standard_dir())
        .expect("open store")
        .with_signature_policy(SignaturePolicy::RequireSignature)
        .with_trusted_keys(wrong);
    let error = strict
        .verify_bytes(&fixture.archive)
        .expect_err("invalid signature must be rejected by RequireSignature");
    assert_eq!(error.code, "lifecycle.package_signature_required");
    assert_eq!(error.reason, "signature_invalid");
}

#[test]
fn tampered_signature_artifact_is_invalid() {
    let fixture = build_signed_fixture("kitx.test.release.2026");
    let mut pairs = fixture.entries.clone();
    let index = pairs
        .iter()
        .position(|(path, _)| path == "signatures/ed25519.json")
        .expect("signature artifact entry");
    let text = String::from_utf8(pairs[index].1.clone()).expect("artifact utf8");
    let mut artifact = kitx_standard::json::parse_json(&text).expect("artifact json");
    let signature = artifact
        .lookup("signature")
        .and_then(|value| value.as_str())
        .expect("signature field")
        .to_string();
    let mut chars: Vec<char> = signature.chars().collect();
    chars[0] = if chars[0] == 'A' { 'B' } else { 'A' };
    set_field(
        &mut artifact,
        "signature",
        string(chars.into_iter().collect::<String>()),
    );
    pairs[index].1 = kitx_standard::json::to_json_string(&artifact).into_bytes();
    let tampered = write_tar(&pairs);
    let temp = TempDir::new("signed-tampered");
    let store = PackageStore::open(temp.path(), standard_dir())
        .expect("open store")
        .with_trusted_keys(trusted_for(&fixture));
    let verified = store.verify_bytes(&tampered).expect("verify structurally");
    assert_eq!(verified.signature.status, "invalid");
    assert!(!verified.signature.verified);
    assert_eq!(
        verified.signature.reason.as_deref(),
        Some("signature_invalid")
    );
}

#[test]
fn manifest_changed_after_signing_is_invalid() {
    let fixture = build_signed_fixture("kitx.test.release.2026");
    let mut pairs = fixture.entries.clone();
    let index = pairs
        .iter()
        .position(|(path, _)| path == "manifest.json")
        .expect("manifest entry");
    let text = String::from_utf8(pairs[index].1.clone()).expect("manifest utf8");
    let mut manifest = kitx_standard::json::parse_json(&text).expect("manifest json");
    // 改顶层 permissions（在 manifestDigest 内、但不在 packageDigest 的 identity 投影内）并重算 digest，
    // 使 manifest 自身摘要自洽，但签名 artifact 仍绑定旧 digest。
    set_field(
        &mut manifest,
        "permissions",
        JsonValue::Array(vec![object(vec![("scope", string("test.after_signing"))])]),
    );
    let new_digest = kitx_packages::digest::document_digest(&manifest).expect("new digest");
    assert_ne!(new_digest, fixture.manifest_digest);
    set_field(&mut manifest, "digest", string(new_digest));
    pairs[index].1 = kitx_standard::json::to_json_string(&manifest).into_bytes();
    let tampered = write_tar(&pairs);
    let temp = TempDir::new("signed-manifest-changed");
    let store = PackageStore::open(temp.path(), standard_dir())
        .expect("open store")
        .with_trusted_keys(trusted_for(&fixture));
    let verified = store.verify_bytes(&tampered).expect("verify structurally");
    assert_eq!(verified.signature.status, "invalid");
    assert!(!verified.signature.verified);
    assert_eq!(
        verified.signature.reason.as_deref(),
        Some("artifact_metadata_mismatch")
    );
}

#[test]
fn trusted_key_set_json_roundtrip() {
    let fixture = build_signed_fixture("kitx.test.json");
    let text = format!(
        "{{\"schema\":\"kitx.trusted-keys/1\",\"keys\":[{{\"keyId\":\"{}\",\"algorithm\":\"ed25519\",\"publicKey\":\"{}\"}}]}}",
        fixture.key_id,
        fixture.public_key.to_base64url()
    );
    let trusted = TrustedKeySet::from_json_str(&text).expect("parse trusted keys json");
    assert_eq!(trusted.len(), 1);
    assert!(trusted.get(&fixture.key_id).is_some());
    assert!(trusted.get("kitx.test.other").is_none());
}
