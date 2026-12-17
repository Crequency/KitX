//! hello-kitx 示例 Provider 的 M1 契约实现（`kitx.example.greet@1`）。
//!
//! 与 M0 的旧 `examples/hello-kitx/provider` 不同，本实现面向 M1 契约：
//! `{ name: String(1..=64, 无控制字符) } -> { message: String }`；语义保持 `{name} -> "Hello, {name}!"`。
//! 它由宿主编译进 Node；KXP 安装后，宿主读取安装回执里的 provider manifest（runtime.kind=rust-native,
//! runtime.entry=`hello_kitx_provider`）并用 [`bind_installed_provider`] 绑定。

use std::sync::Arc;

use kitx_provider_runtime::{Provider, ProviderCall, ProviderError};
use kitx_standard::json::JsonValue;

pub const HELLO_KITX_PROVIDER_ID: &str = "kitx.example.hello-kitx";
/// 与安装包 manifest `runtime.entry` 约定的 compiled binding 名称。
pub const HELLO_KITX_ENTRY: &str = "hello_kitx_provider";
pub const GREET_CAPABILITY: &str = "kitx.example.greet";
pub const GREET_MAJOR: u32 = 1;

/// hello-kitx 示例实现：manifest 由外部（KXP 安装包）提供；handler 固定实现 greet@1。
#[derive(Clone, Debug)]
pub struct HelloKitxProvider {
    manifest: JsonValue,
}

impl HelloKitxProvider {
    pub fn new(manifest: JsonValue) -> Self {
        Self { manifest }
    }
}

impl Provider for HelloKitxProvider {
    fn manifest(&self) -> JsonValue {
        self.manifest.clone()
    }

    fn invoke(&self, call: ProviderCall<'_>) -> Result<JsonValue, ProviderError> {
        if call.capability != GREET_CAPABILITY || call.major != GREET_MAJOR {
            return Err(ProviderError::internal(
                "hello-kitx only implements kitx.example.greet@1",
            ));
        }
        call.check_cancelled()?;

        let raw = call
            .input
            .lookup("name")
            .and_then(|value| value.as_str())
            .ok_or_else(|| {
                ProviderError::invalid_argument("field name must be a string")
                    .with_reason("type_mismatch")
                    .with_detail("parameter", JsonValue::String("name".to_string()))
            })?;
        // 契约描述：去首尾空白后 1–64 个字符。KTM 已校验原串长度 1..=64 且无控制字符。
        let name = raw.trim();
        if name.is_empty() {
            return Err(ProviderError::invalid_argument(
                "name must not be empty after trimming whitespace",
            )
            .with_reason("constraint_violation")
            .with_detail("parameter", JsonValue::String("name".to_string())));
        }

        let message = format!("Hello, {}!", name);
        Ok(JsonValue::Object(vec![(
            "message".to_string(),
            JsonValue::String(message),
        )]))
    }
}

/// 用外部 manifest 构造 hello-kitx 示例 Provider（manifest 的校验/摘要比对在 runtime.register 时进行）。
pub fn hello_kitx_provider(manifest: JsonValue) -> Arc<dyn Provider> {
    Arc::new(HelloKitxProvider::new(manifest))
}

fn get<'a>(root: &'a JsonValue, path: &[&str]) -> Option<&'a JsonValue> {
    let mut current = root;
    for key in path {
        current = current.lookup(key)?;
    }
    Some(current)
}

/// 把已安装 Provider 的 manifest 文档绑定到宿主编译期实现。
///
/// 目前只认识 `runtime.kind="rust-native"` + `runtime.entry="hello_kitx_provider"` +
/// `provider.id="kitx.example.hello-kitx"`，且 `provides` 只能声明 `kitx.example.greet@1`。
/// 其它 runtime/entry 一律拒绝（`lifecycle.unsupported_operation`），不做动态加载或降级。
pub fn bind_installed_provider(manifest: JsonValue) -> Result<Arc<dyn Provider>, ProviderError> {
    let runtime_kind = get(&manifest, &["runtime", "kind"])
        .and_then(|value| value.as_str())
        .unwrap_or("");
    if runtime_kind != "rust-native" {
        return Err(ProviderError::unsupported_operation(format!(
            "installed provider runtime kind '{}' has no compiled binding in this Node",
            runtime_kind
        )));
    }
    let entry = get(&manifest, &["runtime", "entry"])
        .and_then(|value| value.as_str())
        .unwrap_or("");
    if entry != HELLO_KITX_ENTRY {
        return Err(ProviderError::unsupported_operation(format!(
            "no compiled binding is registered for runtime entry '{}'",
            entry
        )));
    }
    let provider_id = get(&manifest, &["provider", "id"])
        .and_then(|value| value.as_str())
        .unwrap_or("");
    if provider_id != HELLO_KITX_PROVIDER_ID {
        return Err(ProviderError::invalid_argument(
            "runtime entry hello_kitx_provider is reserved for kitx.example.hello-kitx",
        ));
    }
    let provides = get(&manifest, &["provides"]).and_then(|value| value.as_array());
    let usable = matches!(provides, Some(items) if !items.is_empty() && items.iter().all(|item| {
        item.lookup("capability").and_then(|value| value.as_str()) == Some(GREET_CAPABILITY)
            && item.lookup("major").and_then(|value| value.as_integer()) == Some(GREET_MAJOR as i128)
    }));
    if !usable {
        return Err(ProviderError::unsupported_operation(
            "hello_kitx_provider only implements kitx.example.greet@1",
        ));
    }
    Ok(hello_kitx_provider(manifest))
}
