//! 对正式契约 + ProviderRuntime + 模拟 Provider 的定向回归。
//! 这些测试不访问真实相册/模型/桌面，只验证注册、KTM 校验、确定性与取消。

use std::path::PathBuf;

use kitx_provider_runtime::{CallControl, ProviderOutcome, ProviderRuntime};
use kitx_scenario_providers::{
    scenario_runtime, simulated_provider, DESKTOP_SET_WALLPAPER, GALLERY_LATEST_IMAGE,
    IMAGE_STYLE_TRANSFER, PROVIDER_ID, PROVIDER_VERSION, SCENARIO_MAJOR, SIMULATED_CAPTURED_AT,
};
use kitx_standard::contract::Standard;
use kitx_standard::json::{parse_json, JsonValue, Number};

fn standard_root() -> Standard {
    Standard::new(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("standard"),
    )
}

/// 用契约里的第一条成功样例作输入，保证「文档样例」与「Provider 可执行」不漂移。
fn fixture_request(standard: &Standard, capability: &str) -> JsonValue {
    let text = std::fs::read_to_string(standard.contract_path(capability, SCENARIO_MAJOR as i64))
        .expect("contract file must exist");
    let document = parse_json(&text).expect("contract must be valid JSON");
    document
        .lookup("examples")
        .and_then(|examples| examples.as_array())
        .and_then(|examples| examples.first())
        .and_then(|example| example.lookup("request"))
        .cloned()
        .expect("the first example must contain a request object")
}

fn execute(runtime: &ProviderRuntime, capability: &str, request: &JsonValue) -> ProviderOutcome {
    runtime.execute(capability, SCENARIO_MAJOR, request, &CallControl::new())
}

fn success(outcome: ProviderOutcome) -> JsonValue {
    match outcome {
        ProviderOutcome::Succeeded { output } => output,
        other => panic!("expected ProviderOutcome::Succeeded, got {other:?}"),
    }
}

#[test]
fn manifest_loads_three_contracts_and_is_marked_test_only() {
    let standard = standard_root();
    let runtime = ProviderRuntime::new(&standard).expect("the standard contracts must load");
    assert!(runtime.catalog().is_empty());

    let entries = runtime
        .register(simulated_provider())
        .expect("the simulated provider must register");
    assert_eq!(entries.len(), 3);
    let keys: Vec<String> = entries.iter().map(|entry| entry.key()).collect();
    for capability in [
        GALLERY_LATEST_IMAGE,
        IMAGE_STYLE_TRANSFER,
        DESKTOP_SET_WALLPAPER,
    ] {
        assert!(keys.contains(&format!("{capability}@{SCENARIO_MAJOR}")));
    }
    for entry in &entries {
        assert_eq!(entry.major, SCENARIO_MAJOR);
        assert!(entry.flags.test_only, "simulated provider must be testOnly");
        let contract = runtime
            .contract(&entry.capability, entry.major)
            .expect("the contract must be present");
        assert_eq!(entry.contract_digest.as_str(), contract.digest());
    }
    let registered = runtime.provider(PROVIDER_ID).expect("registered provider");
    assert!(registered.test_only());
    assert_eq!(registered.provider_version(), PROVIDER_VERSION);
    assert_eq!(runtime.catalog().len(), 3);
}

#[test]
fn gallery_latest_image_is_deterministic_and_returns_a_resource_ref() {
    let standard = standard_root();
    let runtime = scenario_runtime(&standard).expect("scenario runtime");
    let request = fixture_request(&standard, GALLERY_LATEST_IMAGE);

    let first = success(execute(&runtime, GALLERY_LATEST_IMAGE, &request));
    let second = success(execute(&runtime, GALLERY_LATEST_IMAGE, &request));
    assert_eq!(
        first, second,
        "the same input must yield the same simulated photo"
    );
    assert_eq!(
        first.lookup("capturedAt").and_then(JsonValue::as_str),
        Some(SIMULATED_CAPTURED_AT)
    );
    let image = first.lookup("image").expect("response.image");
    assert_eq!(
        image.lookup("mediaType").and_then(JsonValue::as_str),
        Some("image/png")
    );
    assert_eq!(
        image.lookup("immutable").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert!(image
        .lookup("digest")
        .and_then(JsonValue::as_str)
        .is_some_and(|digest| digest.starts_with("sha256:")));
}

#[test]
fn style_transfer_is_deterministic_and_rejects_out_of_range_strength() {
    let standard = standard_root();
    let runtime = scenario_runtime(&standard).expect("scenario runtime");
    let request = fixture_request(&standard, IMAGE_STYLE_TRANSFER);

    let first = success(execute(&runtime, IMAGE_STYLE_TRANSFER, &request));
    let second = success(execute(&runtime, IMAGE_STYLE_TRANSFER, &request));
    assert_eq!(
        first, second,
        "the same input must yield the same simulated output"
    );

    let input_digest = request
        .lookup("image")
        .and_then(|image| image.lookup("digest"))
        .and_then(JsonValue::as_str)
        .expect("example image digest");
    let output_digest = first
        .lookup("image")
        .and_then(|image| image.lookup("digest"))
        .and_then(JsonValue::as_str)
        .expect("result image digest");
    assert_ne!(input_digest, output_digest);

    let mut bad = request.clone();
    let JsonValue::Object(fields) = &mut bad else {
        panic!("request must be an object");
    };
    let strength = fields
        .iter_mut()
        .find(|(name, _)| name.as_str() == "strength")
        .map(|(_, value)| value)
        .expect("the example must carry strength");
    *strength = JsonValue::Number(Number::new("1.5"));
    let outcome = execute(&runtime, IMAGE_STYLE_TRANSFER, &bad);
    assert!(matches!(outcome, ProviderOutcome::Failed { .. }));
    assert_eq!(
        outcome.error().map(|error| error.code()),
        Some("invalid_argument")
    );
}

#[test]
fn wallpaper_returns_applied_true_and_cancellation_is_reported() {
    let standard = standard_root();
    let runtime = scenario_runtime(&standard).expect("scenario runtime");
    let request = fixture_request(&standard, DESKTOP_SET_WALLPAPER);

    let output = success(execute(&runtime, DESKTOP_SET_WALLPAPER, &request));
    assert_eq!(
        output.lookup("applied").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(output.as_object().map(|fields| fields.len()), Some(1));

    let control = CallControl::new();
    assert!(control.cancel());
    let outcome = runtime.execute(DESKTOP_SET_WALLPAPER, SCENARIO_MAJOR, &request, &control);
    assert!(matches!(outcome, ProviderOutcome::Cancelled { .. }));
}
