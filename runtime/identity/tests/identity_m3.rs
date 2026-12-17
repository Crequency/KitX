//! M3 身份层最小测试计划的可执行版本（本轮**未运行**；只落代码）。
//!
//! 运行前提：集成 owner 把 runtime/identity 加入根 workspace 且在根 Cargo.toml / 锁文件
//! 解析了 ed25519-dalek 等依赖。命令见 records/m3-identity.md。
//! 测试内使用本文件的 `TestKeyStore`（仅测试），不依赖库的 `test-support` feature。

use std::sync::Mutex;

use kitx_identity::*;
use serde_json::Value;
use sha2::{Digest, Sha256};

/// 测试用内存 keystore；库内 `MemoryKeyStore` 受 `test-support` feature 管控。
struct TestKeyStore {
    inner: Mutex<Option<DeviceKeyMaterial>>,
}

impl TestKeyStore {
    fn new() -> Self {
        Self {
            inner: Mutex::new(None),
        }
    }
}

impl DeviceKeyStore for TestKeyStore {
    fn load(&self) -> Result<Option<DeviceKeyMaterial>, KeyStoreError> {
        let guard = self.inner.lock().unwrap();
        Ok(guard.as_ref().cloned())
    }

    fn store(&self, material: &DeviceKeyMaterial) -> Result<(), KeyStoreError> {
        *self.inner.lock().unwrap() = Some(material.clone());
        Ok(())
    }

    fn delete(&self) -> Result<(), KeyStoreError> {
        *self.inner.lock().unwrap() = None;
        Ok(())
    }
}

fn device(fill: u8) -> DeviceSecretKeys {
    let mut bytes = [0u8; 64];
    for (index, byte) in bytes.iter_mut().enumerate() {
        *byte = fill.wrapping_add(index as u8);
    }
    DeviceSecretKeys::from_key_material(&DeviceKeyMaterial::from_bytes(bytes))
}

fn issuer() -> (IssuerSigningKey, IssuerId, TrustedIssuer) {
    let issuer_id = IssuerId::parse("kitx.test.issuer").unwrap();
    let key = IssuerSigningKey::from_seed(issuer_id.clone(), &[0x44u8; 32]);
    let trust = key.trusted_issuer();
    (key, issuer_id, trust)
}

const ISSUED_AT: i64 = 10_000;
const EXPIRES_AT: i64 = 20_000;

fn issue_fixture() -> (
    DeviceCertificate,
    DeviceSecretKeys,
    TrustedIssuer,
    IssuerSigningKey,
    IssuerId,
) {
    let (issuer_key, issuer_id, trust) = issuer();
    let keys = device(1);
    let cert = issue_device_certificate(
        &issuer_key,
        CertId::parse("cert-001").unwrap(),
        AccountId::parse("account-001").unwrap(),
        &keys.public_keys(),
        ISSUED_AT,
        EXPIRES_AT,
    )
    .unwrap();
    (cert, keys, trust, issuer_key, issuer_id)
}

#[test]
fn node_id_is_the_sha256_fingerprint_of_the_ed25519_key() {
    let keys = device(1).public_keys();
    let mut hasher = Sha256::new();
    hasher.update(b"kitx-node-v1");
    hasher.update(keys.signing.as_bytes());
    let digest = hasher.finalize();
    let expected = base64url_encode(&digest[..]);
    assert_eq!(keys.node_id().as_str(), expected);
    assert_eq!(expected.len(), 43);
    assert!(!expected.contains('='));
    assert_eq!(NodeId::parse(&expected).unwrap(), keys.node_id());
    assert!(keys.node_id().verify_public_key(&keys.signing));
    assert!(!keys
        .node_id()
        .verify_public_key(&device(2).public_keys().signing));
    let bad_values = [
        String::new(),
        "AAAA".to_owned(),
        format!("{expected}="),
        format!("{expected} "),
    ];
    for bad in &bad_values {
        assert!(NodeId::parse(bad).is_err(), "should reject {bad:?}");
    }
}

#[test]
fn signatures_are_domain_separated_and_tamper_evident() {
    let keys = device(5);
    let public = keys.public_keys().signing;
    let signature = keys
        .sign(DOMAIN_SESSION_AUTH, b"transcript-digest")
        .unwrap();
    verify_signature(
        &public,
        DOMAIN_SESSION_AUTH,
        b"transcript-digest",
        &signature,
    )
    .unwrap();
    for (domain, payload) in [
        (DOMAIN_NODE_ANNOUNCE, &b"transcript-digest"[..]),
        (DOMAIN_SESSION_AUTH, &b"transcript-digest!"[..]),
        (DOMAIN_DEVICE_CERTIFICATE, &b"transcript-digest"[..]),
    ] {
        let error = verify_signature(&public, domain, payload, &signature).unwrap_err();
        assert_eq!(error.kind(), IdentityErrorKind::InvalidSignature);
    }
    let other = device(6).public_keys().signing;
    assert_eq!(
        verify_signature(
            &other,
            DOMAIN_SESSION_AUTH,
            b"transcript-digest",
            &signature
        )
        .unwrap_err()
        .kind(),
        IdentityErrorKind::InvalidSignature
    );
    let mut bytes = signature.to_bytes();
    bytes[0] ^= 0x01;
    let modified = Ed25519Signature::from_bytes(bytes);
    assert!(verify_signature(
        &public,
        DOMAIN_SESSION_AUTH,
        b"transcript-digest",
        &modified
    )
    .is_err());
    assert!(verify_signature(&public, "not a domain", b"x", &signature).is_err());
}

#[test]
fn issued_certificate_verifies_and_roundtrips_through_json() {
    let (cert, keys, trust, _issuer_key, issuer_id) = issue_fixture();
    let view = verify_device_certificate(&cert, &trust, ISSUED_AT, 0).unwrap();
    assert_eq!(view.node_id(), &keys.node_id());
    assert_eq!(view.account_id().as_str(), "account-001");
    assert_eq!(view.issuer_id(), &issuer_id);
    assert_eq!(view.cert_id().as_str(), "cert-001");
    assert_eq!(view.signing_public_key(), &keys.public_keys().signing);
    assert_eq!(
        view.key_agreement_public_key(),
        &keys.public_keys().agreement
    );
    assert_eq!(view.issued_at_ms(), ISSUED_AT);
    assert_eq!(view.expires_at_ms(), EXPIRES_AT);
    assert_eq!(view.verified_at_ms(), ISSUED_AT);
    let scope = AccountScope::new(issuer_id.clone(), AccountId::parse("account-001").unwrap());
    assert_eq!(view.scope(), &scope);
    assert!(view.is_same_account(&scope));
    assert!(cert.belongs_to_scope(&scope));

    let bytes = cert.to_json_bytes().unwrap();
    let parsed = DeviceCertificate::from_json_slice(&bytes).unwrap();
    assert_eq!(parsed, cert);
    verify_device_certificate(&parsed, &trust, ISSUED_AT, 0).unwrap();
    let value = cert.to_json();
    assert_eq!(value["version"].as_u64(), Some(1));
    assert_eq!(value["certId"].as_str(), Some("cert-001"));
    assert_eq!(value["issuedAt"].as_i64(), Some(ISSUED_AT));
    assert_eq!(value["expiresAt"].as_i64(), Some(EXPIRES_AT));
    assert_eq!(value.as_object().unwrap().len(), 10);
    // 时间必须是 JSON 整数；字符串 / 浮点不合法（不给非规范线形留余地）。
    let mut string_time = value.clone();
    string_time
        .as_object_mut()
        .unwrap()
        .insert("issuedAt".to_owned(), Value::String(ISSUED_AT.to_string()));
    assert!(DeviceCertificate::from_json(&string_time).is_err());
}

#[test]
fn verification_rejects_tampering_wrong_keys_and_wrong_node_id() {
    let (cert, _keys, trust, _issuer_key, issuer_id) = issue_fixture();
    let other_keys = device(9).public_keys();

    let mut changed_account = cert.clone();
    changed_account.account_id = AccountId::parse("account-002").unwrap();
    assert_eq!(
        verify_device_certificate(&changed_account, &trust, ISSUED_AT, 0)
            .unwrap_err()
            .kind(),
        IdentityErrorKind::InvalidSignature
    );

    let mut changed_agreement = cert.clone();
    changed_agreement.key_agreement_public_key = other_keys.agreement;
    assert_eq!(
        verify_device_certificate(&changed_agreement, &trust, ISSUED_AT, 0)
            .unwrap_err()
            .kind(),
        IdentityErrorKind::InvalidSignature
    );

    let mut changed_node = cert.clone();
    changed_node.node_id = keys_node_id(&other_keys);
    assert_eq!(
        verify_device_certificate(&changed_node, &trust, ISSUED_AT, 0)
            .unwrap_err()
            .kind(),
        IdentityErrorKind::NodeIdMismatch
    );
    assert!(changed_node
        .verify_signature(&trust.root_public_key)
        .is_err());

    let other_root = IssuerSigningKey::from_seed(issuer_id.clone(), &[0x45u8; 32]);
    let wrong_root = TrustedIssuer::new(issuer_id.clone(), other_root.public_key());
    assert_eq!(
        verify_device_certificate(&cert, &wrong_root, ISSUED_AT, 0)
            .unwrap_err()
            .kind(),
        IdentityErrorKind::InvalidSignature
    );

    let other_issuer_id = IssuerId::parse("kitx.test.other").unwrap();
    let wrong_issuer = TrustedIssuer::new(other_issuer_id.clone(), trust.root_public_key);
    assert_eq!(
        verify_device_certificate(&cert, &wrong_issuer, ISSUED_AT, 0)
            .unwrap_err()
            .kind(),
        IdentityErrorKind::IssuerMismatch
    );

    let draft = DeviceCertificateDraft::new(
        CertId::parse("cert-002").unwrap(),
        issuer_id.clone(),
        AccountId::parse("account-001").unwrap(),
        &_keys.public_keys(),
        ISSUED_AT,
        EXPIRES_AT,
    );
    let other_issuer_signer = IssuerSigningKey::from_seed(other_issuer_id, &[0x44u8; 32]);
    assert_eq!(
        draft.clone().sign(&other_issuer_signer).unwrap_err().kind(),
        IdentityErrorKind::IssuerMismatch
    );
    let mut bad_draft = draft;
    bad_draft.node_id = keys_node_id(&other_keys);
    assert_eq!(
        bad_draft.sign(&_issuer_key).unwrap_err().kind(),
        IdentityErrorKind::NodeIdMismatch
    );
}

fn keys_node_id(keys: &DevicePublicKeys) -> NodeId {
    keys.node_id()
}

#[test]
fn validity_is_a_half_open_interval_and_clock_skew_does_not_extend_expiry() {
    let (cert, _keys, trust, _issuer_key, issuer_id) = issue_fixture();
    assert!(verify_device_certificate(&cert, &trust, ISSUED_AT - 1, 0).is_err());
    assert_eq!(
        verify_device_certificate(&cert, &trust, ISSUED_AT - 1, 0)
            .unwrap_err()
            .kind(),
        IdentityErrorKind::CertificateNotYetValid
    );
    assert!(verify_device_certificate(&cert, &trust, ISSUED_AT - 1, 1).is_ok());
    assert!(verify_device_certificate(&cert, &trust, ISSUED_AT, 0).is_ok());
    assert!(verify_device_certificate(&cert, &trust, EXPIRES_AT - 1, 0).is_ok());
    assert_eq!(
        verify_device_certificate(&cert, &trust, EXPIRES_AT, 0)
            .unwrap_err()
            .kind(),
        IdentityErrorKind::CertificateExpired
    );
    assert_eq!(
        verify_device_certificate(&cert, &trust, EXPIRES_AT, 1_000)
            .unwrap_err()
            .kind(),
        IdentityErrorKind::CertificateExpired
    );
    assert!(verify_device_certificate(&cert, &trust, i64::MAX, i64::MAX).is_err());
    assert_eq!(
        verify_device_certificate(&cert, &trust, ISSUED_AT, -1)
            .unwrap_err()
            .kind(),
        IdentityErrorKind::InvalidField
    );

    let draft = DeviceCertificateDraft::new(
        CertId::parse("cert-inverted").unwrap(),
        issuer_id,
        AccountId::parse("account-001").unwrap(),
        &device(1).public_keys(),
        EXPIRES_AT,
        EXPIRES_AT,
    );
    // 用正确 issuer 密钥验证 draft 结构；签字前 validate 会拒绝倒置/空窗口。
    let (issuer_key, _issuer_id2, _trust2) = issuer();
    assert_eq!(
        draft.sign(&issuer_key).unwrap_err().kind(),
        IdentityErrorKind::InvalidValidityWindow
    );
}

#[test]
fn account_scope_is_issuer_qualified() {
    let (cert, _keys, _trust, _issuer_key, issuer_id) = issue_fixture();
    let scope_same = AccountScope::new(issuer_id.clone(), AccountId::parse("account-001").unwrap());
    let scope_other_account =
        AccountScope::new(issuer_id.clone(), AccountId::parse("account-002").unwrap());
    let scope_other_issuer = AccountScope::new(
        IssuerId::parse("kitx.test.other").unwrap(),
        AccountId::parse("account-001").unwrap(),
    );
    assert!(cert.belongs_to_scope(&scope_same));
    assert!(!cert.belongs_to_scope(&scope_other_account));
    assert!(!cert.belongs_to_scope(&scope_other_issuer));
    assert_ne!(scope_same, scope_other_issuer);
    let view = verify_device_certificate(&cert, &_trust, ISSUED_AT, 0).unwrap();
    assert!(view.is_same_account(&scope_same));
    assert!(!view.is_same_account(&scope_other_issuer));
}

#[test]
fn revocation_oracle_reports_stale_revoked_and_unknown() {
    let (cert, _keys, trust, issuer_key, issuer_id) = issue_fixture();
    let second = issue_device_certificate(
        &issuer_key,
        CertId::parse("cert-002").unwrap(),
        AccountId::parse("account-001").unwrap(),
        &device(2).public_keys(),
        ISSUED_AT,
        EXPIRES_AT,
    )
    .unwrap();
    let mut list = MemoryRevocationOracle::new(12_000);
    assert!(check_revocation(&cert, &list, 12_000, 1_000).is_ok());
    assert!(check_revocation(&cert, &list, 13_000, 1_000).is_ok());
    assert_eq!(
        check_revocation(&cert, &list, 13_001, 1_000)
            .unwrap_err()
            .kind(),
        IdentityErrorKind::RevocationStale
    );
    assert_eq!(
        check_revocation(&cert, &list, 11_999, 1_000)
            .unwrap_err()
            .kind(),
        IdentityErrorKind::RevocationStale
    );
    assert_eq!(
        check_revocation(&cert, &list, 12_000, -1)
            .unwrap_err()
            .kind(),
        IdentityErrorKind::InvalidField
    );
    assert_eq!(cert.revocation_key().issuer_id, issuer_id);
    assert_eq!(cert.revocation_key().cert_id.as_str(), "cert-001");

    list.revoke(
        cert.revocation_key(),
        Some(12_500),
        Some("unit-test".to_owned()),
    );
    assert_eq!(
        check_revocation(&cert, &list, 12_000, 1_000)
            .unwrap_err()
            .kind(),
        IdentityErrorKind::CertificateRevoked
    );
    assert!(check_revocation(&second, &list, 12_000, 1_000).is_ok());
    assert_eq!(
        verify_device_certificate_with_revocation(&cert, &trust, 12_000, 0, &list, 1_000)
            .unwrap_err()
            .kind(),
        IdentityErrorKind::CertificateRevoked
    );
    assert!(
        verify_device_certificate_with_revocation(&second, &trust, 12_000, 0, &list, 1_000).is_ok()
    );

    struct UnknownOracle;
    impl RevocationOracle for UnknownOracle {
        fn status(&self, _key: &RevocationKey) -> RevocationStatus {
            RevocationStatus::Unknown { reason: None }
        }
    }
    assert_eq!(
        check_revocation(&cert, &UnknownOracle, 12_000, 1_000)
            .unwrap_err()
            .kind(),
        IdentityErrorKind::RevocationUnknown
    );
    // 不调 check_revocation 时，纯证书验证不包含吊销语义（离线仅证书有效期路径）。
    verify_device_certificate(&cert, &trust, 12_000, 0).unwrap();
}

#[test]
fn registration_proof_binds_node_id_keys_and_challenge() {
    let keys = device(3);
    let proof = DeviceRegistrationProof::create(&keys, b"issuer-challenge-0123456789").unwrap();
    proof.verify().unwrap();
    let bytes = serde_json::to_vec(&proof.to_json()).unwrap();
    let parsed = DeviceRegistrationProof::from_json_slice(&bytes).unwrap();
    assert_eq!(parsed, proof);
    parsed.verify().unwrap();
    let mut other_challenge = proof.clone();
    other_challenge.challenge = b"another-challenge".to_vec();
    assert!(other_challenge.verify().is_err());
    let mut other_node = proof.clone();
    other_node.node_id = device(4).node_id();
    assert_eq!(
        other_node.verify().unwrap_err().kind(),
        IdentityErrorKind::NodeIdMismatch
    );
    let mut other_key = proof.clone();
    other_key.key_agreement_public_key = device(4).public_keys().agreement;
    assert!(other_key.verify().is_err());
    assert!(DeviceRegistrationProof::create(&keys, b"").is_err());
}

#[test]
fn json_decoder_rejects_unknown_fields_bad_version_and_noncanonical_signature() {
    let (cert, _keys, _trust, _issuer_key, _issuer_id) = issue_fixture();
    let value = cert.to_json();
    let mut unknown = value.clone();
    unknown
        .as_object_mut()
        .unwrap()
        .insert("extra".to_owned(), Value::Bool(true));
    assert!(DeviceCertificate::from_json(&unknown).is_err());
    let mut wrong_version = value.clone();
    wrong_version
        .as_object_mut()
        .unwrap()
        .insert("version".to_owned(), Value::from(2));
    assert_eq!(
        DeviceCertificate::from_json(&wrong_version)
            .unwrap_err()
            .kind(),
        IdentityErrorKind::InvalidCertificateVersion
    );
    let mut padded_signature = value.clone();
    let signature = padded_signature["signature"].as_str().unwrap().to_owned();
    padded_signature.as_object_mut().unwrap().insert(
        "signature".to_owned(),
        Value::String(format!("{signature}=")),
    );
    assert!(DeviceCertificate::from_json(&padded_signature).is_err());
    let mut missing = value.clone();
    missing.as_object_mut().unwrap().remove("signature");
    assert!(DeviceCertificate::from_json(&missing).is_err());
    let mut float_time = value;
    float_time
        .as_object_mut()
        .unwrap()
        .insert("expiresAt".to_owned(), serde_json::json!(123.5));
    assert!(DeviceCertificate::from_json(&float_time).is_err());
    assert!(DeviceCertificate::from_json_slice(b"{not json").is_err());
    assert!(DeviceCertificate::from_json_slice(b"[]").is_err());
}

#[test]
fn memory_key_store_reuses_the_persisted_identity() {
    let store = TestKeyStore::new();
    assert!(store.load().unwrap().is_none());
    let (first, created) = load_or_create_device_keys(&store).unwrap();
    assert!(created);
    let node_id = first.node_id();
    let public = first.public_keys();
    assert!(format!("{:?}", first).contains("redacted"));
    assert_eq!(store.load().unwrap().unwrap().as_bytes().len(), 64);
    drop(first);
    let (second, created_again) = load_or_create_device_keys(&store).unwrap();
    assert!(!created_again);
    assert_eq!(second.public_keys(), public);
    assert_eq!(second.node_id(), node_id);
    store.delete().unwrap();
    assert!(store.load().unwrap().is_none());
}

/// 这组常量由独立实现（Python 3.14 + cryptography 50.0.2）按 wire 契约计算。
/// Rust 与 Python 两套 Ed25519 实现对同一字节输入产生完全相同的签名/NodeId，
/// 证明 wire 布局、base64url 与域前缀不是本 crate 自洽却对外不兼容。
#[test]
fn cross_language_reference_vector_matches_an_independent_ed25519_implementation() {
    let keys = device(1);
    let public = keys.public_keys();
    assert_eq!(
        public.signing.to_base64url(),
        "ebVWLo_mVPlAeLES6KmLp5AfhTrmlb7X4OORC60ElmQ"
    );
    assert_eq!(
        public.agreement.to_base64url(),
        "WGmv9FBUlzLLqu1eXfmzCm2jHLDldCutWtShp2jxpns"
    );
    assert_eq!(
        public.node_id().as_str(),
        "Xfd_cHFgRPd_IXpUNVbcCHJ2rJ8aFDY5EnoFzhIzv8k"
    );

    let (issuer_key, _issuer_id, trust) = issuer();
    assert_eq!(
        issuer_key.public_key().to_base64url(),
        "11l5O7wTooGagnx2rbb7qKSa7gB_SfLQmS2ZuCWtLEg"
    );
    let cert = issue_device_certificate(
        &issuer_key,
        CertId::parse("cert-001").unwrap(),
        AccountId::parse("account-001").unwrap(),
        &public,
        10_000,
        20_000,
    )
    .unwrap();
    assert_eq!(
        cert.signature.to_base64url(),
        "AJVRQMauWUzB-_KMyRNVnRUl2puV1scB2-Ded8ZZX1YVePsJwpSEvxcFpRXZGPTWSDte_rrpziJf1n9snlmdCQ"
    );
    let input = cert.signature_input().unwrap();
    assert_eq!(input.len(), 252);
    assert_eq!(
        base64url_encode(&Sha256::digest(&input)[..]),
        "DGQaLfRsxJSAnfcZP80jKHxrnf7D6HHTOQImKeViElU"
    );
    verify_device_certificate(&cert, &trust, 10_000, 0).unwrap();

    let device3 = device(3);
    let proof = DeviceRegistrationProof::create(&device3, b"issuer-challenge-0123456789").unwrap();
    assert_eq!(
        proof.node_id.as_str(),
        "qh4tzBz4It4mCqlolbVghj02xEZNq54NHglihBOfagw"
    );
    assert_eq!(
        proof.signing_public_key.to_base64url(),
        "SB7edy2hV4XJ5ZoIYgG4w_nDBxKeP8bX80qk3-1YFOU"
    );
    assert_eq!(
        proof.key_agreement_public_key.to_base64url(),
        "jEh87mmzouAN93B8Z7v5gU8DpHVudmFm7IyCx0dWvV4"
    );
    assert_eq!(
        proof.signature.to_base64url(),
        "lXyMEH_4FLpG_hLXZHzDxW9sXvVcoeb54sNgC1hT5DV1bY1LjfRu1tEjUk2YjvGHQigb6SC4V_voOG2Lmj4vCg"
    );
    assert_eq!(
        base64url_encode(&Sha256::digest(&proof.signature_input().unwrap())[..]),
        "ypVtEj9w2AzNu9VITYI33JET48PmdnsqO9IEqZ4XF3E"
    );
    proof.verify().unwrap();
}
