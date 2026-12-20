//! M4 Wave10：CLI --trusted-keys、SignatureReport→SignatureFacts 与签名包验证的接线测试。
//! 未运行（本轮禁编译/测试）；命令门禁见记录 m4-node-link.md §18。

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

use kitx_cli::cli::{revocation_facts_from_report, signature_facts_from_report};
use kitx_identity::{DeviceSecretKeys, Ed25519PublicKey};
use kitx_node::agent::{RevocationFacts, SignatureFacts};
use kitx_packages::jsonutil::{object, string};
use kitx_packages::signature::{KXP_SIGNATURE_DOMAIN, SIGNATURE_ARTIFACT_SCHEMA};
use kitx_packages::{ArchiveLimits, PackageStore, TrustedKeySet};
use kitx_standard::json::{parse_json, to_json_string, JsonValue};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn standard_dir() -> PathBuf {
    repo_root().join("standard")
}

fn sample_archive() -> PathBuf {
    repo_root().join("runtime/packages/examples/hello-kitx-0.2.0-m2.kxp")
}

fn run_kitx(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_kitx"))
        .args(args)
        .current_dir(repo_root())
        .env("KITX_STANDARD", standard_dir())
        .output()
        .expect("run kitx")
}

fn stdout_json(output: &Output) -> JsonValue {
    let text = String::from_utf8_lossy(&output.stdout);
    parse_json(text.trim()).unwrap_or_else(|error| panic!("stdout not JSON: {error}: {text}"))
}

fn stderr_text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn trace_events(payload: &JsonValue) -> Vec<JsonValue> {
    payload
        .lookup("trace")
        .and_then(|trace| trace.lookup("envelopes"))
        .and_then(JsonValue::as_array)
        .expect("trace.envelopes")
        .iter()
        .map(|envelope| {
            envelope
                .lookup("payload")
                .cloned()
                .expect("trace envelope payload")
        })
        .collect()
}

fn trace_event<'a>(events: &'a [JsonValue], kind: &str) -> Option<&'a JsonValue> {
    events
        .iter()
        .find(|event| event.lookup("kind").and_then(JsonValue::as_str) == Some(kind))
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
            "kitx-cli-trusted-{label}-{}-{nonce}",
            std::process::id()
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

fn trusted_keys_json(key_id: &str, public_key: &Ed25519PublicKey) -> String {
    format!(
        "{{\"schema\":\"kitx.trusted-keys/1\",\"keys\":[{{\"keyId\":\"{key_id}\",\"algorithm\":\"ed25519\",\"publicKey\":\"{}\"}}]}}",
        public_key.to_base64url()
    )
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
    key_id: String,
    public_key: Ed25519PublicKey,
}

/// 与 m2 kitx-packages signed fixture 一样：真实 Ed25519 签名、detached artifact、无 signedDigest。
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
    let mut manifest = parse_json(&manifest_text).expect("parse manifest");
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
    let manifest_digest =
        kitx_packages::digest::document_digest(&manifest).expect("manifest digest");
    set_field(&mut manifest, "digest", string(manifest_digest.clone()));
    pairs[manifest_index].1 = to_json_string(&manifest).into_bytes();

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
    pairs.push((signature_path, to_json_string(&artifact).into_bytes()));
    SignedFixture {
        archive: write_tar(&pairs),
        key_id: key_id.to_string(),
        public_key,
    }
}

#[test]
fn trusted_keys_flag_accepts_generated_key_and_rejects_bad_inputs() {
    let temp = TempDir::new("flag");
    let store = temp.path().join("store");
    fs::create_dir_all(&store).expect("create store dir");
    let store_str = store.to_str().expect("store path");

    let missing = temp.path().join("missing-keys.json");
    let out = run_kitx(&[
        "packages",
        "list",
        "--store",
        store_str,
        "--json",
        "--trusted-keys",
        missing.to_str().expect("missing path"),
    ]);
    assert_eq!(out.status.code(), Some(70));
    let payload = stdout_json(&out);
    assert_eq!(
        payload.lookup("code").and_then(JsonValue::as_str),
        Some("lifecycle.package_io_error")
    );

    let invalid = temp.path().join("invalid-keys.json");
    fs::write(&invalid, "{ not json").expect("write invalid trusted keys");
    let out = run_kitx(&[
        "packages",
        "list",
        "--store",
        store_str,
        "--json",
        "--trusted-keys",
        invalid.to_str().expect("invalid path"),
    ]);
    assert_eq!(out.status.code(), Some(2));
    let payload = stdout_json(&out);
    assert_eq!(
        payload.lookup("code").and_then(JsonValue::as_str),
        Some("lifecycle.package_invalid")
    );
    assert!(payload
        .lookup("message")
        .and_then(JsonValue::as_str)
        .map(|message| message.contains("trusted keys"))
        .unwrap_or(false));

    let invalid_revocation = temp.path().join("invalid-revocation.json");
    fs::write(&invalid_revocation, "{ not json").expect("write invalid revocation list");
    let out = run_kitx(&[
        "packages",
        "list",
        "--store",
        store_str,
        "--json",
        "--revocation-list",
        invalid_revocation
            .to_str()
            .expect("invalid revocation path"),
    ]);
    assert_eq!(out.status.code(), Some(2));
    let payload = stdout_json(&out);
    assert_eq!(
        payload.lookup("code").and_then(JsonValue::as_str),
        Some("lifecycle.package_invalid")
    );

    let revocation_list = temp.path().join("revocation-list.json");
    fs::write(
        &revocation_list,
        r#"{"schema":"kitx.revocation-list/1","listId":"wave10-test","entries":[]}"#,
    )
    .expect("write valid revocation list");
    let out = run_kitx(&[
        "packages",
        "list",
        "--store",
        store_str,
        "--json",
        "--revocation-list",
        revocation_list.to_str().expect("revocation list path"),
    ]);
    assert_eq!(out.status.code(), Some(0), "stderr: {}", stderr_text(&out));

    let missing_value = run_kitx(&[
        "packages",
        "list",
        "--store",
        store_str,
        "--json",
        "--trusted-keys",
    ]);
    assert_eq!(missing_value.status.code(), Some(2));
    let payload = stdout_json(&missing_value);
    assert_eq!(
        payload.lookup("code").and_then(JsonValue::as_str),
        Some("invalid_argument")
    );
    assert!(payload
        .lookup("message")
        .and_then(JsonValue::as_str)
        .map(|message| message.contains("--trusted-keys 缺少取值"))
        .unwrap_or(false));

    let keys = DeviceSecretKeys::generate().expect("generate ed25519 key");
    let keys_path = temp.path().join("trusted-keys.json");
    fs::write(
        &keys_path,
        trusted_keys_json("kitx.test.trusted", &keys.public_keys().signing),
    )
    .expect("write trusted keys");
    let keys_str = keys_path.to_str().expect("trusted keys path");
    let ok = run_kitx(&[
        "packages",
        "list",
        "--store",
        store_str,
        "--trusted-keys",
        keys_str,
        "--json",
    ]);
    assert_eq!(ok.status.code(), Some(0), "stderr: {}", stderr_text(&ok));
    let payload = stdout_json(&ok);
    assert_eq!(
        payload
            .lookup("packages")
            .and_then(JsonValue::as_array)
            .map(|packages| packages.len()),
        Some(0)
    );

    // 公共 --trusted-keys 解析（agent run 走 CommonOptions）；默认 system.info 仍正常完成。
    let agent = run_kitx(&[
        "agent",
        "run",
        "--goal",
        "查看本机系统信息",
        "--identity",
        "tester",
        "--approve-action",
        "read_only_tool",
        "--approve-approval",
        "apr-0001",
        "--store",
        store_str,
        "--trusted-keys",
        keys_str,
        "--json",
    ]);
    assert_eq!(
        agent.status.code(),
        Some(0),
        "stderr: {}",
        stderr_text(&agent)
    );
}

#[test]
fn signature_facts_follow_real_signed_package_reports() {
    let fixture = build_signed_fixture("kitx.test.release.2026");
    let temp = TempDir::new("report");
    let trusted = TrustedKeySet::new()
        .with_key(fixture.key_id.clone(), fixture.public_key)
        .expect("trusted key");
    let store = PackageStore::open(temp.path().join("verified"), standard_dir())
        .expect("open store")
        .with_trusted_keys(trusted);
    let verified = store
        .verify_bytes(&fixture.archive)
        .expect("verify signed archive");
    assert_eq!(verified.signature.status, "verified");
    assert_eq!(
        signature_facts_from_report(&verified.signature),
        SignatureFacts::Verified {
            key_id: Some(fixture.key_id.clone())
        }
    );

    let untrusted_store = PackageStore::open(temp.path().join("untrusted"), standard_dir())
        .expect("open untrusted store");
    let untrusted = untrusted_store
        .verify_bytes(&fixture.archive)
        .expect("verify without trusted keys");
    assert_eq!(untrusted.signature.status, "present-unverified");
    match signature_facts_from_report(&untrusted.signature) {
        SignatureFacts::PresentUnverified { artifacts, reason } => {
            assert_eq!(artifacts, untrusted.signature.artifacts);
            assert!(reason.contains("no_trusted_keys"), "{reason}");
        }
        other => panic!("expected PresentUnverified, got {other:?}"),
    }

    let other = DeviceSecretKeys::generate().expect("generate other key");
    let wrong_key = TrustedKeySet::new()
        .with_key(fixture.key_id.clone(), other.public_keys().signing)
        .expect("wrong trusted key");
    let wrong_store = PackageStore::open(temp.path().join("wrong"), standard_dir())
        .expect("open wrong-key store")
        .with_trusted_keys(wrong_key);
    let invalid = wrong_store
        .verify_bytes(&fixture.archive)
        .expect("verify with wrong trusted key");
    assert_eq!(invalid.signature.status, "invalid");
    match signature_facts_from_report(&invalid.signature) {
        SignatureFacts::Invalid { reason } => assert_eq!(reason, "signature_invalid"),
        other => panic!("expected Invalid, got {other:?}"),
    }

    let sample = fs::read(sample_archive()).expect("read unsigned sample");
    let absent = store
        .verify_bytes(&sample)
        .expect("verify unsigned sample with trusted set");
    assert_eq!(absent.signature.status, "absent");
    assert_eq!(
        signature_facts_from_report(&absent.signature),
        SignatureFacts::Absent
    );
}

#[test]
fn revocation_facts_follow_real_revocation_reports() {
    let fixture = build_signed_fixture("kitx.test.release.2026");
    let temp = TempDir::new("revocation");
    let trusted = TrustedKeySet::new()
        .with_key(fixture.key_id.clone(), fixture.public_key)
        .expect("trusted key");

    let no_list_store = PackageStore::open(temp.path().join("no-list"), standard_dir())
        .expect("open store")
        .with_trusted_keys(trusted.clone());
    let no_list = no_list_store
        .verify_bytes(&fixture.archive)
        .expect("verify without revocation list");
    assert_eq!(no_list.revocation.status, "not-checked");
    match revocation_facts_from_report(&no_list.revocation) {
        RevocationFacts::NoRevocationSource { reason } => {
            assert!(reason.contains("no_revocation_list"), "{reason}")
        }
        other => panic!("expected NoRevocationSource, got {other:?}"),
    }

    let empty_list = kitx_packages::RevocationList::from_json_str(
        r#"{"schema":"kitx.revocation-list/1","listId":"wave10-test","issuedAt":"2026-12-20T00:00:00Z","entries":[]}"#,
    )
    .expect("parse empty revocation list");
    let not_revoked_store = PackageStore::open(temp.path().join("not-revoked"), standard_dir())
        .expect("open store")
        .with_trusted_keys(trusted.clone())
        .with_revocation_list(empty_list);
    let not_revoked = not_revoked_store
        .verify_bytes(&fixture.archive)
        .expect("verify with non-matching revocation list");
    assert_eq!(not_revoked.revocation.status, "not-revoked");
    match revocation_facts_from_report(&not_revoked.revocation) {
        RevocationFacts::NotRevoked { source } => assert_eq!(
            Some(&source),
            not_revoked.revocation.source.as_ref(),
            "NotRevoked source must be passed through unchanged"
        ),
        other => panic!("expected NotRevoked, got {other:?}"),
    }

    let revoked_list_text = format!(
        "{{\"schema\":\"kitx.revocation-list/1\",\"listId\":\"wave10-test\",\"entries\":[{{\"kind\":\"packageDigest\",\"packageDigest\":\"{}\",\"reason\":\"bad build\"}}]}}",
        no_list.package_digest
    );
    let revoked_list = kitx_packages::RevocationList::from_json_str(&revoked_list_text)
        .expect("parse revoking list");
    let revoked_store = PackageStore::open(temp.path().join("revoked"), standard_dir())
        .expect("open store")
        .with_trusted_keys(trusted)
        .with_revocation_list(revoked_list);
    let revoked = revoked_store
        .verify_bytes(&fixture.archive)
        .expect("verify with revoking list");
    assert_eq!(revoked.revocation.status, "revoked");
    match revocation_facts_from_report(&revoked.revocation) {
        RevocationFacts::Revoked { source, detail } => {
            assert_eq!(
                source,
                revoked
                    .revocation
                    .source
                    .clone()
                    .unwrap_or_else(|| "operator-revocation-list".to_string())
            );
            assert_eq!(detail, revoked.revocation.detail);
        }
        other => panic!("expected Revoked, got {other:?}"),
    }
}

#[test]
fn trusted_keys_flag_enables_require_signature_install_in_cli() {
    let fixture = build_signed_fixture("kitx.test.release.2026");
    let temp = TempDir::new("install");
    let archive_path = temp.path().join("signed.kxp");
    fs::write(&archive_path, &fixture.archive).expect("write signed archive");
    let keys_path = temp.path().join("trusted-keys.json");
    fs::write(
        &keys_path,
        trusted_keys_json(&fixture.key_id, &fixture.public_key),
    )
    .expect("write trusted keys");
    let archive_str = archive_path.to_str().expect("archive path");
    let keys_str = keys_path.to_str().expect("keys path");
    let store = temp.path().join("store");
    let store_str = store.to_str().expect("store path");

    let installed = run_kitx(&[
        "packages",
        "install",
        archive_str,
        "--store",
        store_str,
        "--trusted-keys",
        keys_str,
        "--require-signature",
        "--json",
    ]);
    assert_eq!(
        installed.status.code(),
        Some(0),
        "stderr: {}",
        stderr_text(&installed)
    );
    let payload = stdout_json(&installed);
    assert_eq!(
        payload
            .lookup("signature")
            .and_then(|signature| signature.lookup("status"))
            .and_then(JsonValue::as_str),
        Some("verified")
    );

    let untrusted_store = temp.path().join("untrusted-store");
    let rejected = run_kitx(&[
        "packages",
        "install",
        archive_str,
        "--store",
        untrusted_store.to_str().expect("untrusted store path"),
        "--require-signature",
        "--json",
    ]);
    assert_eq!(rejected.status.code(), Some(8));
    let payload = stdout_json(&rejected);
    assert_eq!(
        payload.lookup("code").and_then(JsonValue::as_str),
        Some("lifecycle.package_signature_required")
    );
}

// ---------------------------------------------------------------------------
// Wave11：显式 --candidate-package → candidate PackageFacts → 审批后 HostBridge 真安装
// ---------------------------------------------------------------------------

const CANDIDATE_INSTALL_SCRIPT: &str = r#"[
  {"kind":"request_install","install":{"providerId":"kitx.example.hello-kitx","version":"0.2.0-m2","reason":"安装用户显式候选包"},"reason":"申请安装显式候选 Provider"},
  {"kind":"finish","summary":"候选包安装流程结束","result":{"simulated":true}}
]"#;

struct CandidateSetup {
    archive: PathBuf,
    keys: PathBuf,
    revocation: PathBuf,
    script: PathBuf,
}

fn write_candidate_setup(
    temp: &TempDir,
    fixture: &SignedFixture,
    trusted_key_id: &str,
    trusted_public: Ed25519PublicKey,
) -> CandidateSetup {
    let archive = temp.path().join("candidate.kxp");
    fs::write(&archive, &fixture.archive).expect("write signed candidate archive");
    let keys = temp.path().join("candidate-trusted-keys.json");
    fs::write(&keys, trusted_keys_json(trusted_key_id, &trusted_public))
        .expect("write candidate trusted keys");
    let revocation = temp.path().join("candidate-revocation-list.json");
    fs::write(
        &revocation,
        r#"{"schema":"kitx.revocation-list/1","listId":"wave11-test","entries":[]}"#,
    )
    .expect("write candidate revocation list");
    let script = temp.path().join("candidate-install-script.json");
    fs::write(&script, CANDIDATE_INSTALL_SCRIPT).expect("write candidate install script");
    CandidateSetup {
        archive,
        keys,
        revocation,
        script,
    }
}

#[test]
fn candidate_install_requires_approval_and_installs_real_package() {
    let fixture = build_signed_fixture("kitx.test.release.2026");
    let temp = TempDir::new("candidate-install");
    let setup = write_candidate_setup(&temp, &fixture, &fixture.key_id, fixture.public_key);
    let store = temp.path().join("store");
    fs::create_dir_all(&store).expect("create candidate store");
    let archive_str = setup.archive.to_str().expect("archive path");
    let keys_str = setup.keys.to_str().expect("keys path");
    let revocation_str = setup.revocation.to_str().expect("revocation path");
    let script_str = setup.script.to_str().expect("script path");
    let store_str = store.to_str().expect("store path");

    let approved = run_kitx(&[
        "agent",
        "run",
        "--goal",
        "安装用户显式给出的候选包",
        "--identity",
        "wave11-candidate-install",
        "--script",
        script_str,
        "--store",
        store_str,
        "--trusted-keys",
        keys_str,
        "--revocation-list",
        revocation_str,
        "--candidate-package",
        archive_str,
        "--approve-action",
        "provider_install",
        "--approve-approval",
        "apr-0001",
        "--json",
    ]);
    assert_eq!(
        approved.status.code(),
        Some(0),
        "stderr: {}",
        stderr_text(&approved)
    );
    let approved_stderr = stderr_text(&approved);
    assert!(
        approved_stderr.contains("install: providerId=kitx.example.hello-kitx version=0.2.0-m2"),
        "approval card must show install version: {approved_stderr}"
    );
    let payload = stdout_json(&approved);
    assert_eq!(
        payload.lookup("status").and_then(JsonValue::as_str),
        Some("completed")
    );
    let events = trace_events(&payload);
    let host_result = trace_event(&events, "host_action_result")
        .expect("approved install must reach HostBridge and record host_action_result");
    assert_eq!(
        host_result.lookup("action").and_then(JsonValue::as_str),
        Some("provider_install")
    );
    assert_eq!(
        host_result.lookup("succeeded").and_then(JsonValue::as_bool),
        Some(true)
    );
    let detail = host_result
        .lookup("detail")
        .and_then(JsonValue::as_str)
        .unwrap_or("");
    assert!(detail.contains("已安装"), "detail: {detail}");
    assert!(
        detail.contains("install-receipt.json"),
        "detail must point at the receipt: {detail}"
    );

    let listed = run_kitx(&[
        "packages",
        "list",
        "--store",
        store_str,
        "--trusted-keys",
        keys_str,
        "--revocation-list",
        revocation_str,
        "--json",
    ]);
    assert_eq!(
        listed.status.code(),
        Some(0),
        "stderr: {}",
        stderr_text(&listed)
    );
    let listed = stdout_json(&listed);
    let packages = listed
        .lookup("packages")
        .and_then(JsonValue::as_array)
        .expect("packages after install");
    assert_eq!(packages.len(), 1, "one candidate must be installed");
    assert_eq!(
        packages[0].lookup("packageId").and_then(JsonValue::as_str),
        Some("kitx.example.hello-kitx")
    );
    assert_eq!(
        packages[0]
            .lookup("signature")
            .and_then(|signature| signature.lookup("status"))
            .and_then(JsonValue::as_str),
        Some("verified")
    );
}

#[test]
fn candidate_install_without_approval_does_not_install() {
    let fixture = build_signed_fixture("kitx.test.release.2026");
    let temp = TempDir::new("candidate-unapproved");
    let setup = write_candidate_setup(&temp, &fixture, &fixture.key_id, fixture.public_key);
    let store = temp.path().join("store");
    fs::create_dir_all(&store).expect("create candidate store");
    let archive_str = setup.archive.to_str().expect("archive path");
    let keys_str = setup.keys.to_str().expect("keys path");
    let revocation_str = setup.revocation.to_str().expect("revocation path");
    let script_str = setup.script.to_str().expect("script path");
    let store_str = store.to_str().expect("store path");

    let denied = run_kitx(&[
        "agent",
        "run",
        "--goal",
        "安装用户显式给出的候选包（未批准）",
        "--identity",
        "wave11-candidate-unapproved",
        "--script",
        script_str,
        "--store",
        store_str,
        "--trusted-keys",
        keys_str,
        "--revocation-list",
        revocation_str,
        "--candidate-package",
        archive_str,
        "--json",
    ]);
    assert_eq!(
        denied.status.code(),
        Some(8),
        "stderr: {}",
        stderr_text(&denied)
    );
    let payload = stdout_json(&denied);
    assert_eq!(
        payload.lookup("status").and_then(JsonValue::as_str),
        Some("blocked_by_policy")
    );
    assert_eq!(
        payload
            .lookup("blocked")
            .and_then(|blocked| blocked.lookup("source"))
            .and_then(JsonValue::as_str),
        Some("user_denial")
    );
    let events = trace_events(&payload);
    assert!(trace_event(&events, "host_action_requested").is_none());
    assert!(trace_event(&events, "host_action_result").is_none());

    let listed = run_kitx(&[
        "packages",
        "list",
        "--store",
        store_str,
        "--trusted-keys",
        keys_str,
        "--revocation-list",
        revocation_str,
        "--json",
    ]);
    assert_eq!(listed.status.code(), Some(0));
    let listed = stdout_json(&listed);
    assert_eq!(
        listed
            .lookup("packages")
            .and_then(JsonValue::as_array)
            .map(|packages| packages.len()),
        Some(0),
        "unapproved install must leave the store empty"
    );
}

#[test]
fn candidate_install_with_invalid_signature_is_baseline_fail_and_not_installed() {
    let fixture = build_signed_fixture("kitx.test.release.2026");
    let wrong_key = DeviceSecretKeys::generate().expect("generate wrong key");
    let temp = TempDir::new("candidate-invalid-signature");
    // 同一 keyId、错公钥 → SignatureReport=invalid（不是缺失/未验证）。
    let setup = write_candidate_setup(
        &temp,
        &fixture,
        &fixture.key_id,
        wrong_key.public_keys().signing,
    );
    let store = temp.path().join("store");
    fs::create_dir_all(&store).expect("create candidate store");
    let archive_str = setup.archive.to_str().expect("archive path");
    let keys_str = setup.keys.to_str().expect("keys path");
    let revocation_str = setup.revocation.to_str().expect("revocation path");
    let script_str = setup.script.to_str().expect("script path");
    let store_str = store.to_str().expect("store path");

    let blocked = run_kitx(&[
        "agent",
        "run",
        "--goal",
        "安装签名无效的候选包必须被 baseline 阻断",
        "--identity",
        "wave11-candidate-invalid",
        "--script",
        script_str,
        "--store",
        store_str,
        "--trusted-keys",
        keys_str,
        "--revocation-list",
        revocation_str,
        "--candidate-package",
        archive_str,
        "--approve-action",
        "provider_install",
        "--approve-approval",
        "apr-0001",
        "--json",
    ]);
    assert_eq!(
        blocked.status.code(),
        Some(8),
        "stderr: {}",
        stderr_text(&blocked)
    );
    let payload = stdout_json(&blocked);
    assert_eq!(
        payload.lookup("status").and_then(JsonValue::as_str),
        Some("blocked_by_policy")
    );
    assert_eq!(
        payload
            .lookup("blocked")
            .and_then(|blocked| blocked.lookup("source"))
            .and_then(JsonValue::as_str),
        Some("baseline")
    );
    let reason = payload
        .lookup("blocked")
        .and_then(|blocked| blocked.lookup("reason"))
        .and_then(JsonValue::as_str)
        .unwrap_or("");
    assert!(
        reason.contains("签名=fail") && reason.contains("包签名无效"),
        "reason: {reason}"
    );
    let events = trace_events(&payload);
    assert!(trace_event(&events, "host_action_requested").is_none());
    assert!(trace_event(&events, "approval_requested").is_none());

    let listed = run_kitx(&[
        "packages",
        "list",
        "--store",
        store_str,
        "--trusted-keys",
        keys_str,
        "--revocation-list",
        revocation_str,
        "--json",
    ]);
    assert_eq!(listed.status.code(), Some(0));
    let listed = stdout_json(&listed);
    assert_eq!(
        listed
            .lookup("packages")
            .and_then(JsonValue::as_array)
            .map(|packages| packages.len()),
        Some(0),
        "invalid-signature candidate must not be installed"
    );
}

// ---------------------------------------------------------------------------
// Wave12：scripted request_grant → 用户审批 → 宿主签发 GrantStore → 同 run 调用通过治理
// ---------------------------------------------------------------------------

#[test]
fn request_grant_after_approval_is_issued_and_next_tool_call_succeeds() {
    let temp = TempDir::new("grant-flow");
    // 与 CLI run_agent_run 构造的 Goal principal 完全一致（--identity + --agent-session）。
    let subject = kitx_kernel::Principal::agent_session("as-wave12-grant").with_on_behalf_of(
        kitx_kernel::Principal::local_user("u-kitx-test-wave12-grant"),
    );
    let script_template = r#"[
      {"kind":"request_grant","grant":{"subject":__SUBJECT__,"capabilities":["kitx.system.info@1"],"resources":[],"reason":"申请本轮读取系统信息授权"},"reason":"需要读取系统信息"},
      {"kind":"call_tool","capability":"kitx.system.info","major":1,"input":{"includeProcess":false},"reason":"使用已授权能力"},
      {"kind":"finish","summary":"授权后系统信息读取完成","result":{"simulated":true}}
    ]"#;
    let script = script_template.replace("__SUBJECT__", &to_json_string(&subject.to_json()));
    let script_path = temp.path().join("grant-script.json");
    fs::write(&script_path, script).expect("write grant script");

    let out = run_kitx(&[
        "agent",
        "run",
        "--goal",
        "申请授权并在同一 run 内调用系统信息",
        "--identity",
        "wave12-grant",
        "--agent-session",
        "as-wave12-grant",
        "--grant",
        "none",
        "--script",
        script_path.to_str().expect("grant script path"),
        "--approve-action",
        "grant_request",
        "--approve-action",
        "read_only_tool",
        "--approve-approval",
        "apr-0001",
        "--approve-approval",
        "apr-0002",
        "--json",
    ]);
    assert_eq!(out.status.code(), Some(0), "stderr: {}", stderr_text(&out));
    let stderr = stderr_text(&out);
    assert!(
        stderr.contains("grant: capabilities=[kitx.system.info@1] resources=[]"),
        "approval card must show grant range: {stderr}"
    );
    assert!(
        stderr.contains("one-time only")
            && stderr.contains("expires 15 minutes after user approval"),
        "approval card must explain one-time 15-minute grant lifetime: {stderr}"
    );
    let payload = stdout_json(&out);
    assert_eq!(
        payload.lookup("status").and_then(JsonValue::as_str),
        Some("completed")
    );
    assert_eq!(
        payload
            .lookup("state")
            .and_then(|state| state.lookup("toolCalls"))
            .and_then(JsonValue::as_integer),
        Some(1)
    );
    let events = trace_events(&payload);
    let grant_result = events
        .iter()
        .find(|event| {
            event.lookup("kind").and_then(JsonValue::as_str) == Some("host_action_result")
                && event.lookup("action").and_then(JsonValue::as_str) == Some("grant_request")
        })
        .expect("approved grant must reach HostBridge request_grant");
    assert_eq!(
        grant_result
            .lookup("succeeded")
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    let detail = grant_result
        .lookup("detail")
        .and_then(JsonValue::as_str)
        .unwrap_or("");
    assert!(detail.contains("已由宿主签发 grant-"), "detail: {detail}");

    let tool_finished = events
        .iter()
        .find(|event| {
            event.lookup("kind").and_then(JsonValue::as_str) == Some("tool_call_finished")
                && event.lookup("capability").and_then(JsonValue::as_str)
                    == Some("kitx.system.info@1")
        })
        .expect("grant inserted into shared GrantStore must allow the later kernel call");
    assert_eq!(
        tool_finished.lookup("status").and_then(JsonValue::as_str),
        Some("succeeded")
    );

    let approvals: Vec<&JsonValue> = events
        .iter()
        .filter(|event| {
            event.lookup("kind").and_then(JsonValue::as_str) == Some("approval_resolved")
        })
        .collect();
    assert_eq!(
        approvals.len(),
        2,
        "grant + tool each require one exact approval"
    );
    assert!(approvals.iter().all(|event| {
        event.lookup("approved").and_then(JsonValue::as_bool) == Some(true)
            && event.lookup("scope").and_then(JsonValue::as_str) == Some("once")
    }));
}

#[test]
fn request_grant_denied_or_only_model_decides_never_reaches_host_bridge() {
    let temp = TempDir::new("grant-denied");
    let subject = kitx_kernel::Principal::agent_session("as-wave12-grant-denied")
        .with_on_behalf_of(kitx_kernel::Principal::local_user(
            "u-kitx-test-wave12-grant-denied",
        ));
    let script_template = r#"[
      {"kind":"request_grant","grant":{"subject":__SUBJECT__,"capabilities":["kitx.system.info@1"],"resources":[],"reason":"申请系统信息授权"},"reason":"申请"},
      {"kind":"finish","summary":"不应完成","result":{"simulated":true}}
    ]"#;
    let script = script_template.replace("__SUBJECT__", &to_json_string(&subject.to_json()));
    let script_path = temp.path().join("grant-denied-script.json");
    fs::write(&script_path, script).expect("write denied grant script");

    let out = run_kitx(&[
        "agent",
        "run",
        "--goal",
        "未获用户的 grant 审批不能签发",
        "--identity",
        "wave12-grant-denied",
        "--agent-session",
        "as-wave12-grant-denied",
        "--grant",
        "none",
        "--autonomy",
        "grant_request=model_decides",
        "--script",
        script_path.to_str().expect("denied script path"),
        "--json",
    ]);
    assert_eq!(out.status.code(), Some(8), "stderr: {}", stderr_text(&out));
    let payload = stdout_json(&out);
    assert_eq!(
        payload.lookup("status").and_then(JsonValue::as_str),
        Some("blocked_by_policy")
    );
    assert_eq!(
        payload
            .lookup("blocked")
            .and_then(|blocked| blocked.lookup("source"))
            .and_then(JsonValue::as_str),
        Some("user_denial")
    );
    let events = trace_events(&payload);
    assert!(events.iter().any(|event| {
        event.lookup("kind").and_then(JsonValue::as_str) == Some("approval_resolved")
            && event.lookup("approved").and_then(JsonValue::as_bool) == Some(false)
    }));
    assert!(!events.iter().any(|event| {
        event.lookup("kind").and_then(JsonValue::as_str) == Some("host_action_requested")
            && event.lookup("action").and_then(JsonValue::as_str) == Some("grant_request")
    }));
    assert!(!events.iter().any(|event| {
        event.lookup("kind").and_then(JsonValue::as_str) == Some("host_action_result")
            && event.lookup("action").and_then(JsonValue::as_str) == Some("grant_request")
    }));
}

#[test]
fn request_grant_wildcard_card_is_high_visibility_but_decision_is_unchanged() {
    let temp = TempDir::new("grant-wildcard-card");
    let subject = kitx_kernel::Principal::agent_session("as-wave12-wildcard").with_on_behalf_of(
        kitx_kernel::Principal::local_user("u-kitx-test-wave12-wildcard"),
    );
    let script = r#"[
      {"kind":"request_grant","grant":{"subject":__SUBJECT__,"capabilities":["*@*"],"resources":[],"reason":"申请通配授权"},"reason":"通配能力请求"},
      {"kind":"finish","summary":"不应完成","result":{"simulated":true}}
    ]"#
    .replace("__SUBJECT__", &to_json_string(&subject.to_json()));
    let script_path = temp.path().join("grant-wildcard-script.json");
    fs::write(&script_path, script).expect("write wildcard grant script");

    // 不给 approve action / approval id：CLI 照样打印审批卡后 Deny（决定不变，exit 8）。
    let out = run_kitx(&[
        "agent",
        "run",
        "--goal",
        "通配 grant 只做提示，不改变审批决定",
        "--identity",
        "wave12-wildcard",
        "--agent-session",
        "as-wave12-wildcard",
        "--grant",
        "none",
        "--script",
        script_path.to_str().expect("wildcard script path"),
        "--json",
    ]);
    assert_eq!(out.status.code(), Some(8));
    let stderr = stderr_text(&out);
    assert!(
        stderr.contains("!!! WARNING: wildcard grant scope requested"),
        "wildcard approval card must be high-visibility: {stderr}"
    );
    assert!(stderr.contains("capabilities=[*@*]"), "{stderr}");
    assert!(stderr.contains("one-time only"), "{stderr}");
    let payload = stdout_json(&out);
    assert_eq!(
        payload.lookup("status").and_then(JsonValue::as_str),
        Some("blocked_by_policy")
    );
    assert_eq!(
        payload
            .lookup("blocked")
            .and_then(|blocked| blocked.lookup("source"))
            .and_then(JsonValue::as_str),
        Some("user_denial")
    );
}

// ---------------------------------------------------------------------------
// Wave13：两次独立 run 的真实安装 → 重放 → 调用（不是同 run 直接使用候选）
// ---------------------------------------------------------------------------

#[test]
fn two_runs_install_then_replay_calls_installed_hello_kitx_provider() {
    let fixture = build_signed_fixture("kitx.test.release.2026");
    let temp = TempDir::new("two-run-replay");
    let setup = write_candidate_setup(&temp, &fixture, &fixture.key_id, fixture.public_key);
    let store = temp.path().join("store");
    fs::create_dir_all(&store).expect("create replay store");
    let archive_str = setup.archive.to_str().expect("archive path");
    let keys_str = setup.keys.to_str().expect("keys path");
    let revocation_str = setup.revocation.to_str().expect("revocation path");
    let store_str = store.to_str().expect("store path");

    // run 1：同 store，批准并真实安装 signed hello-kitx 候选包。
    let install_script = temp.path().join("run1-install-script.json");
    fs::write(&install_script, CANDIDATE_INSTALL_SCRIPT).expect("write run1 install script");
    let run1 = run_kitx(&[
        "agent",
        "run",
        "--goal",
        "第一次 run：安装候选 Provider",
        "--identity",
        "wave13-run1",
        "--script",
        install_script.to_str().expect("run1 script path"),
        "--store",
        store_str,
        "--trusted-keys",
        keys_str,
        "--revocation-list",
        revocation_str,
        "--candidate-package",
        archive_str,
        "--approve-action",
        "provider_install",
        "--approve-approval",
        "apr-0001",
        "--json",
    ]);
    assert_eq!(
        run1.status.code(),
        Some(0),
        "stderr: {}",
        stderr_text(&run1)
    );
    let run1_payload = stdout_json(&run1);
    assert_eq!(
        run1_payload.lookup("status").and_then(JsonValue::as_str),
        Some("completed")
    );
    let run1_events = trace_events(&run1_payload);
    let install_result = run1_events
        .iter()
        .find(|event| {
            event.lookup("kind").and_then(JsonValue::as_str) == Some("host_action_result")
                && event.lookup("action").and_then(JsonValue::as_str) == Some("provider_install")
        })
        .expect("run1 install host_action_result");
    assert_eq!(
        install_result
            .lookup("succeeded")
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    // run1 的 outcome detail 写明本 run 未注册；actual provider only next run.
    assert!(install_result
        .lookup("detail")
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .contains("已安装"));

    // run 2：完全独立进程、同 --store；不传 --candidate-package。启动重放会从已安装
    // receipt/manifest 绑定 hello-kitx ProviderRuntime 能力，再让它真的被 Agent 调用。
    let call_script = temp.path().join("run2-call-script.json");
    fs::write(
        &call_script,
        r#"[
          {"kind":"call_tool","capability":"kitx.example.greet","major":1,"input":{"name":"Wave13"},"reason":"调用重放后已安装的 hello-kitx 能力"},
          {"kind":"finish","summary":"已安装 provider 调用完成","result":{"simulated":true}}
        ]"#,
    )
    .expect("write run2 call script");
    let run2 = run_kitx(&[
        "agent",
        "run",
        "--goal",
        "第二次 run：重放并调用已安装 Provider",
        "--identity",
        "wave13-run2",
        "--script",
        call_script.to_str().expect("run2 script path"),
        "--store",
        store_str,
        "--trusted-keys",
        keys_str,
        "--revocation-list",
        revocation_str,
        "--approve-action",
        "read_only_tool",
        "--approve-approval",
        "apr-0001",
        "--json",
    ]);
    assert_eq!(
        run2.status.code(),
        Some(0),
        "stderr: {}",
        stderr_text(&run2)
    );
    let run2_payload = stdout_json(&run2);
    assert_eq!(
        run2_payload.lookup("status").and_then(JsonValue::as_str),
        Some("completed")
    );
    assert_eq!(
        run2_payload
            .lookup("state")
            .and_then(|state| state.lookup("toolCalls"))
            .and_then(JsonValue::as_integer),
        Some(1)
    );
    let run2_events = trace_events(&run2_payload);
    let greet = run2_events
        .iter()
        .find(|event| {
            event.lookup("kind").and_then(JsonValue::as_str) == Some("tool_call_finished")
                && event.lookup("capability").and_then(JsonValue::as_str)
                    == Some("kitx.example.greet@1")
        })
        .expect("run2 must actually call installed hello-kitx provider");
    assert_eq!(
        greet.lookup("status").and_then(JsonValue::as_str),
        Some("succeeded"),
        "run2 greet must succeed: {greet:?}"
    );
    let output = greet.lookup("output").expect("greet output");
    assert_eq!(
        output.lookup("message").and_then(JsonValue::as_str),
        Some("Hello, Wave13!")
    );
    let binding = greet.lookup("binding").expect("greet binding");
    assert_eq!(
        binding.lookup("providerId").and_then(JsonValue::as_str),
        Some("kitx.example.hello-kitx")
    );
}

// ---------------------------------------------------------------------------
// Wave13：旧 receipt 伪造 verified 不再被 baseline 接受（重验安装目录）
// ---------------------------------------------------------------------------

#[test]
fn forged_verified_receipt_for_unsigned_package_is_rejected_by_reverification() {
    let temp = TempDir::new("forged-receipt");
    let store_path = temp.path().join("store");
    let store = PackageStore::open(store_path.clone(), standard_dir())
        .expect("open store for unsigned install");
    let sample = sample_archive();
    let installed = store
        .install_path(&sample)
        .expect("install unsigned sample package");
    assert_eq!(installed.signature.status, "absent");

    // 只改 install-receipt 的 signature 声明（files 没动）：旧 Wave10 的 list 代码会把
    // 这个回执当成 verified；Wave13 的 reverify_installed 必须从安装目录重算并判不一致。
    let receipt_path = installed
        .install_dir
        .join(".kitx")
        .join("install-receipt.json");
    let mut receipt = parse_json(&fs::read_to_string(&receipt_path).expect("read install receipt"))
        .expect("parse install receipt");
    let forged_signature = parse_json(
        r#"{"status":"verified","verified":true,"artifacts":[],"keyId":"kitx.test.forged","evidence":[],"reason":null}"#,
    )
    .expect("parse forged signature report");
    set_field(&mut receipt, "signature", forged_signature);
    fs::write(&receipt_path, to_json_string(&receipt)).expect("write forged receipt");

    let forged_key = DeviceSecretKeys::generate().expect("generate forged trusted key");
    let keys_path = temp.path().join("forged-trusted-keys.json");
    fs::write(
        &keys_path,
        trusted_keys_json("kitx.test.forged", &forged_key.public_keys().signing),
    )
    .expect("write forged trusted key file");
    let revocation_path = temp.path().join("forged-revocation-list.json");
    fs::write(
        &revocation_path,
        r#"{"schema":"kitx.revocation-list/1","listId":"wave13-test","entries":[]}"#,
    )
    .expect("write revocation list");

    let call_script = temp.path().join("call-greet-script.json");
    fs::write(
        &call_script,
        r#"[
          {"kind":"call_tool","capability":"kitx.example.greet","major":1,"input":{"name":"Forged"},"reason":"尝试调用未签名包安装的 Provider"},
          {"kind":"finish","summary":"不应到达","result":{"simulated":true}}
        ]"#,
    )
    .expect("write greet script");

    let replay = run_kitx(&[
        "agent",
        "run",
        "--goal",
        "伪造回执 verified 的未签名包不得获得 baseline 信任",
        "--identity",
        "wave13-forged",
        "--script",
        call_script.to_str().expect("call script path"),
        "--store",
        store_path.to_str().expect("store path"),
        "--trusted-keys",
        keys_path.to_str().expect("trusted keys path"),
        "--revocation-list",
        revocation_path.to_str().expect("revocation list path"),
        "--approve-action",
        "read_only_tool",
        "--approve-approval",
        "apr-0001",
        "--json",
    ]);
    // Wave14：启动重放会在注册前跳过 receipt_consistent=false 的包，因此这里不会进入
    // baseline 拦截，而是能力索引标记 unavailable → capability_gap。关键安全断言是
    // 伪造的 Provider 从未被注册、也从未被调用（无 tool_call_started/finished）。
    assert_eq!(
        replay.status.code(),
        Some(0),
        "forged package should be skipped before use: stderr={}",
        stderr_text(&replay)
    );
    assert!(
        stderr_text(&replay).contains("receipt_consistent=false"),
        "forged receipt must be skipped with an auditable warning: {}",
        stderr_text(&replay)
    );
    let payload = stdout_json(&replay);
    assert_eq!(
        payload.lookup("status").and_then(JsonValue::as_str),
        Some("completed")
    );
    assert_eq!(
        payload
            .lookup("state")
            .and_then(|state| state.lookup("toolCalls"))
            .and_then(JsonValue::as_integer),
        Some(0)
    );
    let events = trace_events(&payload);
    assert!(
        events.iter().any(|event| {
            event.lookup("kind").and_then(JsonValue::as_str) == Some("capability_gap")
        }),
        "forged provider's capability must be unavailable"
    );
    for forbidden in [
        "tool_call_started",
        "tool_call_finished",
        "approval_requested",
        "host_action_requested",
        "host_action_result",
    ] {
        assert!(
            !events.iter().any(|event| {
                event.lookup("kind").and_then(JsonValue::as_str) == Some(forbidden)
            }),
            "forged provider must never reach {forbidden}"
        );
    }
}

// ---------------------------------------------------------------------------
// Wave14：启动重放只使用 reverify 后的 providers，不信任 receipt 的 providers
// ---------------------------------------------------------------------------

#[test]
fn startup_replay_ignores_forged_receipt_providers_after_reverify() {
    let fixture = build_signed_fixture("kitx.test.release.2026");
    let temp = TempDir::new("forged-replay-providers");
    let store_path = temp.path().join("store");
    let trusted = TrustedKeySet::new()
        .with_key(fixture.key_id.clone(), fixture.public_key)
        .expect("trusted key");
    let revocation = kitx_packages::RevocationList::from_json_str(
        r#"{"schema":"kitx.revocation-list/1","listId":"wave14-test","entries":[]}"#,
    )
    .expect("revocation list");
    let store = PackageStore::open(store_path.clone(), standard_dir())
        .expect("open replay store")
        .with_trusted_keys(trusted)
        .with_revocation_list(revocation);
    let installed = store
        .install_bytes(&fixture.archive)
        .expect("install signed fixture for replay test");
    let original_provider_manifest_path = installed.providers[0].manifest_path.clone();

    let replay_with_fresh_runtime = || {
        let standard = kitx_standard::contract::Standard::new(standard_dir());
        let kernel = kitx_kernel::Kernel::new("node-wave14-replay");
        kernel
            .load_standard_contracts(&standard)
            .expect("load standard contracts for replay test");
        let runtime = std::sync::Arc::new(
            kitx_provider_runtime::ProviderRuntime::new(&standard)
                .expect("provider runtime for replay test"),
        );
        (std::sync::Arc::new(kernel), runtime)
    };

    // 正常已安装（receipt providers 一致）时 helper 会真实注册 hello-kitx。
    let (kernel, runtime) = replay_with_fresh_runtime();
    let good = kitx_cli::assembly::replay_installed_providers(&store, kernel.as_ref(), &runtime);
    assert_eq!(
        good.registered_provider_ids,
        vec!["kitx.example.hello-kitx".to_string()]
    );
    assert_eq!(runtime.providers().len(), 1);
    assert!(
        good.skipped.is_empty(),
        "unexpected skips: {:?}",
        good.skipped
    );

    // 伪造 receipt.providers：把 manifestPath 指向另一个合法的 provider manifest
    // （examples 里的 hello-kitx provider-manifest.json，同一 packageDigest 系列但要替代
    // 真实已安装 manifest）。不改安装目录实际文件/签名。reverify 应报告 providers 不一致。
    // 若启动重放仍信任 receipt 的 providers，就会去读这个合法 manifest 并注册了。
    let other_valid_provider_manifest = repo_root().join(
        "runtime/packages/examples/hello-kitx-0.2.0-m2/providers/kitx.example.hello-kitx/0.2.0-m2/provider-manifest.json",
    );
    assert!(other_valid_provider_manifest.is_file());
    let receipt_path = installed
        .install_dir
        .join(".kitx")
        .join("install-receipt.json");
    let mut receipt =
        parse_json(&fs::read_to_string(&receipt_path).expect("read installed receipt"))
            .expect("parse installed receipt");
    let mut changed = false;
    if let JsonValue::Object(pairs) = &mut receipt {
        for (key, value) in pairs.iter_mut() {
            if key != "providers" {
                continue;
            }
            if let JsonValue::Array(items) = value {
                for item in items {
                    set_field(
                        item,
                        "manifestPath",
                        JsonValue::String(
                            other_valid_provider_manifest.to_string_lossy().into_owned(),
                        ),
                    );
                    changed = true;
                }
            }
        }
    }
    assert!(
        changed,
        "receipt.providers[*].manifestPath was not modified"
    );
    fs::write(&receipt_path, to_json_string(&receipt)).expect("write forged providers receipt");

    let packages = store.list().expect("list after receipt tamper");
    assert_eq!(packages.len(), 1);
    let reverified = store
        .reverify_installed(&packages[0])
        .expect("reverify installed directory after receipt tamper");
    assert!(
        !reverified.receipt_consistent,
        "tampered receipt.providers must make receipt inconsistent"
    );
    assert!(
        reverified
            .receipt_issues
            .iter()
            .any(|issue| issue.contains("providers")),
        "receipt issues should mention providers: {:?}",
        reverified.receipt_issues
    );
    assert_eq!(
        reverified.providers[0].manifest_path, original_provider_manifest_path,
        "reverified providers must come from the installed manifest, not the receipt"
    );

    let (kernel, runtime) = replay_with_fresh_runtime();
    let report = kitx_cli::assembly::replay_installed_providers(&store, kernel.as_ref(), &runtime);
    assert!(
        report.registered_provider_ids.is_empty(),
        "forged receipt providers must never be registered: {:?}",
        report.registered_provider_ids
    );
    assert!(
        report
            .skipped
            .iter()
            .any(|reason| reason.contains("receipt_consistent=false")),
        "forged receipt providers must be reported skipped: {:?}",
        report.skipped
    );
    assert!(
        runtime.providers().is_empty(),
        "no provider may be registered from receipt providers"
    );
}
