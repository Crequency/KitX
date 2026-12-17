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
    assert!(is_match(
        "^sha256:[0-9a-f]{64}$",
        &format!("sha256:{}", "0".repeat(64))
    ));
    assert!(!is_match("^[1-9][0-9]{0,19}$", "0"));
}

#[test]
fn adapter_accepts_closed_record_object() {
    let line = r#"{"caseId":"t","subject":"encoding","type":{"kind":"record","closed":true,"fields":[{"name":"a","required":true,"type":{"kind":"primitive","name":"Int32"}}]},"input":{"kind":"value","value":{"a":1}}}"#;
    let std = Standard::new(PathBuf::from("standard"));
    let resp = handle_line(line, &std);
    assert_eq!(
        resp.lookup("accepted").and_then(|v| v.as_bool()),
        Some(true)
    );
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
    assert_eq!(
        resp.lookup("accepted").and_then(|v| v.as_bool()),
        Some(false)
    );
    assert_eq!(
        resp.lookup("code").and_then(|v| v.as_str()),
        Some("invalid_argument")
    );
    assert_eq!(
        resp.lookup("reason").and_then(|v| v.as_str()),
        Some("duration_sign_mismatch")
    );
}

// --- errata E6/E7（47 cases）补充回归：result 的 status/layer 映射与 pre-binding ---

use kitx_standard::invocation::{
    validate_invocation_result, KITX_HOST_UNBOUND, KITX_NO_CONTRACT_DIGEST,
};

fn repo_standard() -> Standard {
    Standard::new(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("standard"),
    )
}

fn result_failed_permission_denied() -> &'static str {
    r#"{"protocol":1,"id":"r-r1","invocationId":"inv-000000000000000000000000B1","status":"failed","error":{"code":"permission.denied","layer":"permission","retryable":false,"message":"no grant matches kitx.image.resize@1"},"binding":{"capability":"kitx.image.resize","major":1,"contractDigest":"sha256:0cb4ee54a5c2d3ef3131fcce270183b2da4eeaee74536c315ffe4f00c6f2bc19","providerId":"kitx.contrib.image","providerVersion":"2.1.0"},"replayed":false}"#
}

fn result_unbound_capability_unavailable() -> &'static str {
    r#"{"protocol":1,"id":"r-r3","invocationId":"inv-000000000000000000000000B1","status":"failed","error":{"code":"capability_unavailable","layer":"contract","retryable":false,"message":"capability unavailable: kitx.example.absent@1"},"binding":{"capability":"kitx.example.absent","major":1,"contractDigest":"sha256:0000000000000000000000000000000000000000000000000000000000000000","providerId":"kitx.host.unbound","providerVersion":"0.2.0-m2"},"replayed":false}"#
}

fn result_failed_with_transport_layer() -> &'static str {
    r#"{"protocol":1,"id":"r-r5","invocationId":"inv-000000000000000000000000B2","status":"failed","error":{"code":"transport.closed","layer":"transport","retryable":true,"message":"connection closed"},"binding":{"capability":"kitx.example.greet","major":1,"contractDigest":"sha256:9ce5af44123010a52228c7ec0d94ec74e918ebaea501be4a930d8eec2cce8f81","providerId":"kitx.example.hello-kitx","providerVersion":"0.1.0-m1"},"replayed":false}"#
}

#[test]
fn result_failed_allows_permission_layer() {
    let v = parse_json(result_failed_permission_denied()).unwrap();
    assert!(validate_invocation_result(&v, &repo_standard()).is_ok());
}

#[test]
fn result_unbound_no_contract_unknown_capability_is_legal() {
    assert_eq!(KITX_HOST_UNBOUND, "kitx.host.unbound");
    assert_eq!(KITX_NO_CONTRACT_DIGEST.len(), 71);
    let v = parse_json(result_unbound_capability_unavailable()).unwrap();
    assert!(validate_invocation_result(&v, &repo_standard()).is_ok());
}

#[test]
fn result_failed_with_transport_layer_is_invalid_argument() {
    let v = parse_json(result_failed_with_transport_layer()).unwrap();
    let err = validate_invocation_result(&v, &repo_standard()).unwrap_err();
    assert_eq!(err.code, "invalid_argument");
}

#[test]
fn result_bound_provider_with_zero_digest_is_contract_mismatch() {
    let mut v = parse_json(result_unbound_capability_unavailable()).unwrap();
    // 改 capability 为真实存在的 greet@1，providerId 改成已绑定，digest 保持 NO_CONTRACT。
    if let JsonValue::Object(pairs) = &mut v {
        for (k, val) in pairs.iter_mut() {
            if k.as_str() == "binding" {
                if let JsonValue::Object(bp) = val {
                    for (bk, bv) in bp.iter_mut() {
                        match bk.as_str() {
                            "capability" => *bv = JsonValue::String("kitx.example.greet".into()),
                            "providerId" => {
                                *bv = JsonValue::String("kitx.example.hello-kitx".into())
                            }
                            "providerVersion" => *bv = JsonValue::String("0.1.0-m1".into()),
                            _ => {}
                        }
                    }
                }
            }
            if k.as_str() == "error" {
                if let JsonValue::Object(ep) = val {
                    for (ek, ev) in ep.iter_mut() {
                        if ek.as_str() == "code" {
                            *ev = JsonValue::String("execution_failed".into());
                        }
                    }
                }
            }
        }
    }
    let err = validate_invocation_result(&v, &repo_standard()).unwrap_err();
    assert_eq!(err.code, "contract_mismatch");
}

use kitx_standard::json::JsonValue;
