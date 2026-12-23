//! 内建能力 `kitx.system.info@1` 的 Provider 实现。
//!
//! 只读取 std 暴露的主机基本信息：OS 族、CPU 架构、available_parallelism、指针宽度、字节序；
//! 可选返回当前进程 PID。不读文件、不访问网络、不返回主机名/用户名。

use std::sync::Arc;

use kitx_provider_runtime::{current_arch, current_os, Provider, ProviderCall, ProviderError};
use kitx_standard::json::{JsonValue, Number};

/// 能力 id（不含 @major）。
pub const SYSTEM_INFO_CAPABILITY: &str = "kitx.system.info";
pub const SYSTEM_INFO_MAJOR: u32 = 1;

/// 内建 Provider Manifest 原文（`runtime/providers/manifests/kitx.builtin.system.provider.json`）。
pub const MANIFEST_JSON: &str = include_str!("../manifests/kitx.builtin.system.provider.json");

fn number(value: impl ToString) -> JsonValue {
    JsonValue::Number(Number::new(value.to_string()))
}

fn optional_bool(input: &JsonValue, field: &str) -> Result<bool, ProviderError> {
    match input.lookup(field) {
        None => Ok(false),
        Some(value) => match value.as_bool() {
            Some(flag) => Ok(flag),
            None => Err(ProviderError::invalid_argument(format!(
                "field {} must be a boolean",
                field
            ))
            .with_reason("type_mismatch")
            .with_detail("parameter", JsonValue::String(field.to_string()))),
        },
    }
}

/// 内建系统信息 Provider。无状态、可共享。
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemInfoProvider;

impl SystemInfoProvider {
    pub fn new() -> Self {
        Self
    }
}

pub fn system_info_provider() -> Arc<dyn Provider> {
    Arc::new(SystemInfoProvider::new())
}

impl Provider for SystemInfoProvider {
    fn manifest(&self) -> JsonValue {
        // include_str! 的文档已在仓库内校验；解析失败时返回空对象，让注册校验报 invalid_argument。
        kitx_standard::json::parse_json(MANIFEST_JSON).unwrap_or(JsonValue::Object(Vec::new()))
    }

    fn invoke(&self, call: ProviderCall<'_>) -> Result<JsonValue, ProviderError> {
        if call.capability != SYSTEM_INFO_CAPABILITY || call.major != SYSTEM_INFO_MAJOR {
            return Err(ProviderError::internal(
                "system info provider only implements kitx.system.info@1",
            ));
        }

        // 协作取消检查点：取消发生在执行开始前/刚开始时直接确认取消，不产生任何副作用。
        call.check_cancelled()?;

        let include_process = optional_bool(call.input, "includeProcess")?;
        let os = current_os().ok_or_else(|| {
            ProviderError::execution_failed(
                "the current operating system is not supported by kitx.system.info@1",
            )
        })?;
        let arch = current_arch().ok_or_else(|| {
            ProviderError::execution_failed(
                "the current CPU architecture is not supported by kitx.system.info@1",
            )
        })?;
        // 无法探测时的保守回退：1（契约描述已明示）。
        let raw_cpu_count = std::thread::available_parallelism()
            .map(|parallelism| parallelism.get())
            .unwrap_or(1);
        let cpu_count = u32::try_from(raw_cpu_count).unwrap_or(u32::MAX).max(1);
        let pointer_width_bits = usize::BITS;
        let byte_order = if cfg!(target_endian = "little") {
            "little"
        } else {
            "big"
        };

        let mut fields: Vec<(String, JsonValue)> = vec![
            ("os".to_string(), JsonValue::String(os.to_string())),
            ("arch".to_string(), JsonValue::String(arch.to_string())),
            ("cpuCount".to_string(), number(cpu_count)),
            ("pointerWidthBits".to_string(), number(pointer_width_bits)),
            (
                "byteOrder".to_string(),
                JsonValue::String(byte_order.to_string()),
            ),
        ];
        if include_process {
            fields.push(("processId".to_string(), number(std::process::id())));
        }
        Ok(JsonValue::Object(fields))
    }
}
