//! 操作信封：签名载荷布局、指纹与 JSON wire（kitx-account-sync/v1）编解码的静态测试。

use kitx_account::payload;
use kitx_account::{AccountScope, OperationEnvelope, OPERATION_SIGNATURE_DOMAIN};
use kitx_standard::json::{JsonValue, Number};

fn scope() -> AccountScope {
    AccountScope::new("kitx.test.issuer", "account-001")
}

fn sample(signature: &str) -> OperationEnvelope {
    OperationEnvelope::new(
        &scope(),
        "node-a:1",
        "node-a",
        1,
        "Device.Rename",
        "node-b",
        payload::device_rename("Living Room PC"),
        10,
        signature,
    )
}

fn replace_field(value: &JsonValue, key: &str, replacement: JsonValue) -> JsonValue {
    match value {
        JsonValue::Object(pairs) => JsonValue::Object(
            pairs
                .iter()
                .map(|(name, item)| {
                    if name == key {
                        (name.clone(), replacement.clone())
                    } else {
                        (name.clone(), item.clone())
                    }
                })
                .collect(),
        ),
        other => other.clone(),
    }
}

#[test]
fn signature_payload_has_the_agreed_binary_layout_and_domain_separated_input() {
    let operation = sample("sig");
    let payload_bytes = operation.signing_payload().unwrap();
    // u16be(1)
    assert_eq!(&payload_bytes[0..2], &1u16.to_be_bytes());
    // lp(operationId) = u32be(len) || UTF-8
    let operation_len = u32::from_be_bytes(payload_bytes[2..6].try_into().unwrap()) as usize;
    assert_eq!(&payload_bytes[6..6 + operation_len], b"node-a:1");
    // 字段顺序中的 actorNodeId 也在：扫描到最后一段 KCJ(payload) 结尾是 }
    assert_eq!(*payload_bytes.last().unwrap(), b'}');
    assert!(payload_bytes.windows(6).any(|window| window == b"\"name\""));

    let signing_input = operation.signing_input().unwrap();
    let context = b"kitx-signature-v1\0";
    assert!(signing_input.starts_with(context));
    let domain_offset = context.len();
    let domain_len = u16::from_be_bytes([
        signing_input[domain_offset],
        signing_input[domain_offset + 1],
    ]) as usize;
    assert_eq!(domain_len, OPERATION_SIGNATURE_DOMAIN.len());
    assert_eq!(
        &signing_input[domain_offset + 2..domain_offset + 2 + domain_len],
        OPERATION_SIGNATURE_DOMAIN.as_bytes()
    );
    assert_eq!(
        &signing_input[domain_offset + 2 + domain_len..],
        payload_bytes.as_slice()
    );
    assert_eq!(OPERATION_SIGNATURE_DOMAIN, "kitx.account.operation.v1");
}

#[test]
fn fingerprint_ignores_signature_and_changes_with_any_body_field() {
    let unsigned = sample("");
    let signed = sample("some-signature");
    assert_eq!(
        unsigned.fingerprint_hex().unwrap(),
        signed.fingerprint_hex().unwrap()
    );
    assert_ne!(unsigned.signature, signed.signature);
    assert_eq!(unsigned.fingerprint_hex().unwrap().len(), 64);

    let mut changed = sample("some-signature");
    changed.payload = payload::device_rename("Bedroom PC");
    assert_ne!(
        signed.fingerprint_hex().unwrap(),
        changed.fingerprint_hex().unwrap()
    );
    let mut other_sequence = sample("some-signature");
    other_sequence.sequence = 2;
    assert_ne!(
        signed.fingerprint_hex().unwrap(),
        other_sequence.fingerprint_hex().unwrap()
    );
    // 指纹稳定（相同输入）
    assert_eq!(
        signed.fingerprint_hex().unwrap(),
        sample("some-signature").fingerprint_hex().unwrap()
    );
}

#[test]
fn json_wire_uses_fixed_field_order_and_decimal_string_u64() {
    let operation = sample("c2ln");
    let json = operation.to_json_value();
    let JsonValue::Object(pairs) = &json else {
        panic!("expected object")
    };
    let keys: Vec<&str> = pairs.iter().map(|(key, _)| key.as_str()).collect();
    assert_eq!(
        keys,
        vec![
            "operationId",
            "issuerId",
            "accountId",
            "actorNodeId",
            "sequence",
            "type",
            "target",
            "payload",
            "baseRevision",
            "signature",
        ]
    );
    assert_eq!(
        json.lookup("sequence").and_then(JsonValue::as_str),
        Some("1")
    );
    assert_eq!(
        json.lookup("baseRevision").and_then(JsonValue::as_str),
        Some("10")
    );
    assert_eq!(
        json.lookup("type").and_then(JsonValue::as_str),
        Some("Device.Rename")
    );
    let decoded = OperationEnvelope::from_json_value(&json).unwrap();
    assert_eq!(decoded, operation);
    assert_eq!(
        decoded.fingerprint_hex().unwrap(),
        operation.fingerprint_hex().unwrap()
    );

    // UInt64 必须是字符串：数字形态拒绝。
    let numeric_sequence = replace_field(&json, "sequence", JsonValue::Number(Number::new("1")));
    assert!(OperationEnvelope::from_json_value(&numeric_sequence).is_err());
    let numeric_base = replace_field(&json, "baseRevision", JsonValue::Number(Number::new("10")));
    assert!(OperationEnvelope::from_json_value(&numeric_base).is_err());
    // payload 必须是对象。
    let bad_payload = replace_field(&json, "payload", JsonValue::string("not-an-object"));
    assert!(OperationEnvelope::from_json_value(&bad_payload).is_err());
}

#[test]
fn structure_validation_is_scope_qualified() {
    let operation = sample("sig");
    operation.validate_structure(&scope()).unwrap();
    let other = AccountScope::new("kitx.test.issuer", "account-002");
    assert!(operation.validate_structure(&other).is_err());
    let other_issuer = AccountScope::new("kitx.test.other", "account-001");
    assert!(operation.validate_structure(&other_issuer).is_err());

    let mut zero_sequence = operation.clone();
    zero_sequence.sequence = 0;
    assert!(zero_sequence.validate_structure(&scope()).is_err());
}
