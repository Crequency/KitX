//! 把 hello-kitx 的样例 Provider 适配到 Kernel 的 Provider 接口。
//!
//! 这是 M0 的**组合根**：示例契约与 Provider 属于 `examples/hello-kitx`，
//! 运行时本身不认识它们。M2 用能力目录、Provider Runtime 和正式 IDL 替换。

use std::sync::Arc;

use hello_kitx_contract as hello;
use hello_kitx_provider as hello_provider;
use kitx_kernel::{
    ControlWait, ErrorCode, InvocationError, JsonValue, Provider, ProviderCall, ProviderDescriptor,
};

#[derive(Clone, Copy, Debug, Default)]
pub struct HelloKitxProvider;

impl HelloKitxProvider {
    pub fn new() -> Self {
        Self
    }

    pub fn shared() -> Arc<dyn Provider> {
        Arc::new(Self::new())
    }
}

impl Provider for HelloKitxProvider {
    fn descriptor(&self) -> ProviderDescriptor {
        let descriptor = hello_provider::provider_descriptor();
        ProviderDescriptor {
            id: descriptor.id,
            version: descriptor.version,
            capabilities: descriptor
                .capabilities
                .into_iter()
                .map(|entry| kitx_kernel::CapabilityDescriptor {
                    id: entry.id,
                    major: entry.major,
                    summary: entry.summary,
                })
                .collect(),
        }
    }

    fn invoke(&self, call: ProviderCall<'_>) -> Result<JsonValue, InvocationError> {
        let params = to_hello_params(&call.request.input)?;
        let invocation = hello::Invocation::new(
            call.request.id.clone(),
            call.request.capability.clone(),
            call.request.major,
            params,
        );

        let hello_control = hello::WorkControl::new();
        let worker_control = hello_control.clone();
        let watcher = call.control.clone();
        let bridge = std::thread::Builder::new()
            .name(format!("kitx-cancel-bridge-{}", call.request.id))
            .spawn(move || {
                if watcher.wait() == ControlWait::Cancelled {
                    worker_control.cancel();
                }
            })
            .map_err(|error| InvocationError::internal(format!("取消观察线程启动失败：{error}")))?;

        // 让调用方知道 Provider 已开始执行；取消可以安全地在此之后发出。
        call.control.mark_waiting();
        let provider = hello_provider::GreetProvider::new();
        let result = hello::Provider::invoke(
            &provider,
            hello::Call {
                invocation: &invocation,
                control: &hello_control,
            },
        );
        call.control.finish();
        let _ = bridge.join();

        match result {
            Ok(body) => Ok(from_hello_params(&body)),
            Err(error) => Err(map_hello_error(error)),
        }
    }
}

fn to_hello_params(input: &JsonValue) -> Result<hello::Params, InvocationError> {
    let entries = input
        .as_object()
        .ok_or_else(|| InvocationError::invalid_argument("input 必须是 JSON 对象"))?;
    let mut params = hello::Params::new();
    for (key, value) in entries {
        let converted = match value {
            JsonValue::Null => hello::Value::Null,
            JsonValue::Bool(flag) => hello::Value::Bool(*flag),
            JsonValue::Integer(number) => hello::Value::Integer(*number),
            JsonValue::String(text) => hello::Value::String(text.clone()),
            JsonValue::Array(_) | JsonValue::Object(_) => {
                return Err(InvocationError::invalid_argument(format!(
                    "参数 {key} 是嵌套值；M0 的 hello-kitx 契约只接受扁平标量"
                )));
            }
        };
        params.push(key, converted);
    }
    Ok(params)
}

fn from_hello_params(params: &hello::Params) -> JsonValue {
    let mut object = JsonValue::object();
    if let JsonValue::Object(entries) = &mut object {
        for (key, value) in params.entries() {
            let converted = match value {
                hello::Value::Null => JsonValue::Null,
                hello::Value::Bool(flag) => JsonValue::Bool(*flag),
                hello::Value::Integer(number) => JsonValue::Integer(*number),
                hello::Value::String(text) => JsonValue::String(text.clone()),
            };
            entries.push((key.clone(), converted));
        }
    }
    object
}

fn map_hello_error(error: hello::InvocationError) -> InvocationError {
    let code = ErrorCode::from_wire(error.code().as_str()).unwrap_or(ErrorCode::Internal);
    InvocationError::new(code, error.message().to_string())
}
