//! KitX M4 验收场景的确定性模拟 Provider（**sandbox / test only**）。
//!
//! 本 crate 实现三份正式样例契约：
//! - `kitx.gallery.latest-image@1`
//! - `kitx.image.style-transfer@1`
//! - `kitx.desktop.set-wallpaper@1`
//!
//! 它只做**确定性模拟**：不读取真实相册，不运行任何 AI 模型，不修改真实桌面。
//! 输出只由输入（及固定常量）决定，便于在没有真实硬件/模型的环境里验证
//! capability-index、ProviderRuntime 与 Workflow 的接线。Provider manifest 标记
//! `flags.testOnly=true`，不能当作生产 Provider 使用。

#![forbid(unsafe_code)]

use std::sync::Arc;

use kitx_provider_runtime::{Provider, ProviderCall, ProviderError, ProviderRuntime};
use kitx_standard::contract::Standard;
use kitx_standard::json::{parse_json, JsonValue};
use kitx_standard::sha256::sha256_hex;

/// 正式契约 id（不含 `@major`）。
pub const GALLERY_LATEST_IMAGE: &str = "kitx.gallery.latest-image";
pub const IMAGE_STYLE_TRANSFER: &str = "kitx.image.style-transfer";
pub const DESKTOP_SET_WALLPAPER: &str = "kitx.desktop.set-wallpaper";
/// 三份契约的 major；本模拟器只实现 `@1`。
pub const SCENARIO_MAJOR: u32 = 1;

/// 模拟 Provider 的 id / version / manifest（与 manifests 下的 JSON 一致）。
pub const PROVIDER_ID: &str = "kitx.scenario.simulated";
pub const PROVIDER_VERSION: &str = "0.1.0-m4";
pub const RUNTIME_ENTRY: &str = "kitx_scenario_providers::simulated_provider";
pub const MANIFEST_JSON: &str =
    include_str!("../../../standard/samples/providers/kitx.scenario.simulated.provider.json");

/// 相册模拟返回的固定拍摄时刻（RFC 3339 UTC）。
pub const SIMULATED_CAPTURED_AT: &str = "2026-12-18T04:03:07Z";

const SCENARIO_OWNER_ACCOUNT: &str = "acct-scenario";
const GALLERY_DEVICE: &str = "dev-scenario-phone";
const STYLE_DEVICE: &str = "dev-scenario-desktop";
const GALLERY_FILE_ID: &str = "6f0c6f8e-2b6e-4b61-9e0a-2f4a4f5c0001";
const STYLE_FILE_ID: &str = "6f0c6f8e-2b6e-4b61-9e0a-2f4a4f5c0002";

fn text(value: impl Into<String>) -> JsonValue {
    JsonValue::String(value.into())
}

fn object(pairs: Vec<(&str, JsonValue)>) -> JsonValue {
    JsonValue::Object(
        pairs
            .into_iter()
            .map(|(key, value)| (key.to_string(), value))
            .collect(),
    )
}

fn digest_of(label: &str) -> String {
    format!("sha256:{}", sha256_hex(label.as_bytes()))
}

/// 构造一个符合 `kitx.resource-ref/1` 的确定性图片引用（模拟对象，不对应真实文件）。
fn simulated_image(
    device: &str,
    file_id: &str,
    digest: &str,
    size: &str,
    uploaded_at: &str,
    expires_at: &str,
) -> JsonValue {
    object(vec![
        (
            "owner",
            object(vec![
                ("account", text(SCENARIO_OWNER_ACCOUNT)),
                ("device", text(device)),
            ]),
        ),
        ("fileId", text(file_id)),
        ("revision", text("1")),
        ("digest", text(digest)),
        ("size", text(size)),
        ("mediaType", text("image/png")),
        ("immutable", JsonValue::Bool(true)),
        ("uploadedAt", text(uploaded_at)),
        ("expiresAt", text(expires_at)),
    ])
}

/// testOnly 的确定性模拟 Provider；无状态、可共享。
#[derive(Clone, Copy, Debug, Default)]
pub struct ScenarioSimulatedProvider;

impl ScenarioSimulatedProvider {
    pub fn new() -> Self {
        Self
    }
}

/// 返回模拟 Provider 的 `Arc<dyn Provider>`（注册到 `ProviderRuntime`）。
pub fn simulated_provider() -> Arc<dyn Provider> {
    Arc::new(ScenarioSimulatedProvider::new())
}

impl Provider for ScenarioSimulatedProvider {
    fn manifest(&self) -> JsonValue {
        // include_str! 文档已在仓库内校验；解析失败时返回空对象，让 register 报 invalid_argument。
        parse_json(MANIFEST_JSON).unwrap_or(JsonValue::Object(Vec::new()))
    }

    fn invoke(&self, call: ProviderCall<'_>) -> Result<JsonValue, ProviderError> {
        if call.major != SCENARIO_MAJOR {
            return Err(ProviderError::internal(format!(
                "scenario simulator only implements major {SCENARIO_MAJOR}"
            )));
        }
        call.check_cancelled()?;
        match call.capability {
            GALLERY_LATEST_IMAGE => gallery_latest_image(call.input),
            IMAGE_STYLE_TRANSFER => image_style_transfer(call.input),
            DESKTOP_SET_WALLPAPER => desktop_set_wallpaper(call.input),
            other => Err(ProviderError::internal(format!(
                "scenario simulator does not implement {other}@{SCENARIO_MAJOR}"
            ))),
        }
    }
}

/// `kitx.gallery.latest-image@1`：固定返回同一张模拟图片引用与拍摄时刻。
fn gallery_latest_image(input: &JsonValue) -> Result<JsonValue, ProviderError> {
    if let Some(mode) = input.lookup("mode") {
        if mode.as_str() != Some("latest") {
            return Err(ProviderError::invalid_argument("mode must be latest")
                .with_reason("constraint_violation")
                .with_detail("parameter", text("mode")));
        }
    }
    let digest = digest_of("kitx.scenario.simulated/gallery/latest-image/v1");
    Ok(object(vec![
        (
            "image",
            simulated_image(
                GALLERY_DEVICE,
                GALLERY_FILE_ID,
                &digest,
                "20480",
                "2026-12-18T04:03:08Z",
                "2026-12-18T04:13:08Z",
            ),
        ),
        ("capturedAt", text(SIMULATED_CAPTURED_AT)),
    ]))
}

/// `kitx.image.style-transfer@1`：用输入摘要 + 风格 + 强度生成确定性输出摘要。
/// 这是**摘要映射**，不是模型推理。
fn image_style_transfer(input: &JsonValue) -> Result<JsonValue, ProviderError> {
    let image = input.lookup("image").ok_or_else(|| {
        ProviderError::invalid_argument("field image is required")
            .with_reason("missing")
            .with_detail("parameter", text("image"))
    })?;
    let source_digest = image
        .lookup("digest")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| {
            ProviderError::invalid_argument("field image.digest must be a string")
                .with_reason("type_mismatch")
        })?;
    let style = input
        .lookup("style")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| {
            ProviderError::invalid_argument("field style must be a string")
                .with_reason("type_mismatch")
        })?;
    // KTM 已校验 *required*：缺省时用与样例一致的 0.6；存在时必须是 0..=1 的 Float64。
    let strength = match input.lookup("strength") {
        None => 0.6_f64,
        Some(value) => value
            .as_number()
            .and_then(|number| number.as_f64())
            .ok_or_else(|| {
                ProviderError::invalid_argument("field strength must be a Float64")
                    .with_reason("type_mismatch")
            })?,
    };
    let seed = format!(
        "kitx.scenario.simulated/image/style-transfer/v1|style={style}|strengthBits={:016x}|image={source_digest}",
        strength.to_bits()
    );
    let digest = format!("sha256:{}", sha256_hex(seed.as_bytes()));
    Ok(object(vec![(
        "image",
        simulated_image(
            STYLE_DEVICE,
            STYLE_FILE_ID,
            &digest,
            "49152",
            "2026-12-18T04:03:09Z",
            "2026-12-18T04:13:09Z",
        ),
    )]))
}

/// `kitx.desktop.set-wallpaper@1`：模拟成功，**不触碰真实桌面**。
fn desktop_set_wallpaper(input: &JsonValue) -> Result<JsonValue, ProviderError> {
    if input
        .lookup("image")
        .and_then(JsonValue::as_object)
        .is_none()
    {
        return Err(
            ProviderError::invalid_argument("field image must be a resource reference")
                .with_reason("type_mismatch")
                .with_detail("parameter", text("image")),
        );
    }
    Ok(object(vec![("applied", JsonValue::Bool(true))]))
}

/// 把一个模拟 Provider 注册进已有的 `ProviderRuntime`（提供三份契约）。
pub fn register_simulated(runtime: &ProviderRuntime) -> Result<(), ProviderError> {
    runtime.register(simulated_provider()).map(|_| ())
}

/// 构造一个已注册模拟 Provider 的运行时（标准根由调用方给出）。
pub fn scenario_runtime(standard: &Standard) -> Result<ProviderRuntime, ProviderError> {
    let runtime = ProviderRuntime::new(standard)?;
    register_simulated(&runtime)?;
    Ok(runtime)
}
