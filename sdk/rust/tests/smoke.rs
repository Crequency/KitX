//! 轻量回归测试（非 conformance 的补充）：SHA-256、KCJ、regex 零宽匹配、adapter handle_line。

use kitx_standard::adapter::handle_line;
use kitx_standard::contract::Standard;
use kitx_standard::json::parse_json;
use kitx_standard::kcj::{canonicalize, digest_canonical};
use kitx_standard::regex_lite::is_match;
use kitx_standard::sha256::sha256_hex;
use std::path::PathBuf;

#[test]
fn sha256_known_answers() {
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        sha256_hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
}

#[test]
fn kcj_orders_keys_and_escapes() {
    let v = parse_json(r#"{"b":"x","a":1}"#).unwrap();
    assert_eq!(canonicalize(&v).unwrap(), r#"{"a":1,"b":"x"}"#);
    let s = parse_json(r#"{"s":"tab\there, quote\" and \\ backslash"}"#).unwrap();
    assert_eq!(
        canonicalize(&s).unwrap(),
        r#"{"s":"tab\there, quote\" and \\ backslash"}"#
    );
}

#[test]
fn kcj_digest_known_answer() {
    let v = parse_json(r#"{"message":"Hello, Dynesshely!"}"#).unwrap();
    let canon = canonicalize(&v).unwrap();
    assert_eq!(canon, r#"{"message":"Hello, Dynesshely!"}"#);
    assert_eq!(
        digest_canonical(&canon),
        "sha256:2b58efe8f8a3130bc93593660ef5dbd57aa8bfc9894609331cbf90917d289f7b"
    );
}

#[test]
fn regex_anchors_are_zero_width() {
    assert!(is_match("^[a-z]+$", "abc"));
    assert!(!is_match("^[a-z]+$", "123"));
    assert!(is_match("^[a-z][a-zA-Z0-9]{0,63}$", "name"));
    assert!(is_match("^sha256:[0-9a-f]{64}$", &format!("sha256:{}", "0".repeat(64))));
    assert!(!is_match("^[1-9][0-9]{0,19}$", "0"));
}

#[test]
fn adapter_accepts_closed_record_object() {
    let line = r#"{"caseId":"t","subject":"encoding","type":{"kind":"record","closed":true,"fields":[{"name":"a","required":true,"type":{"kind":"primitive","name":"Int32"}}]},"input":{"kind":"value","value":{"a":1}}}"#;
    let std = Standard::new(PathBuf::from("standard"));
    let resp = handle_line(line, &std);
    assert_eq!(resp.lookup("accepted").and_then(|v| v.as_bool()), Some(true));
    assert_eq!(
        resp.lookup("canonical").and_then(|v| v.as_str()),
        Some(r#"{"a":1}"#)
    );
}

#[test]
fn adapter_reports_duration_sign_mismatch() {
    let line = r#"{"caseId":"t","subject":"encoding","type":{"kind":"primitive","name":"Duration"},"input":{"kind":"value","value":{"seconds":"-3","nanos":500000000}}}"#;
    let std = Standard::new(PathBuf::from("standard"));
    let resp = handle_line(line, &std);
    assert_eq!(resp.lookup("accepted").and_then(|v| v.as_bool()), Some(false));
    assert_eq!(
        resp.lookup("code").and_then(|v| v.as_str()),
        Some("invalid_argument")
    );
    assert_eq!(
        resp.lookup("reason").and_then(|v| v.as_str()),
        Some("duration_sign_mismatch")
    );
}
