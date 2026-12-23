//! hello-kitx 样例 Provider（M0 C）。
//!
//! 能力 `kitx.example.greet@1`：`{ name: String } -> { message: String }`。
//! 问候语**只在这里**由取到的 `name` 生成；CLI、客户端与测试都不得自己拼。
//!
//! 另外两个能力是**仅用于测试**的样例，不属于 greet 契约：
//! - `kitx.example.greet.slow@1`：可控长时样例，用于取消与释放路径，不依赖固定延时；
//! - `kitx.example.greet.fail@1`：执行阶段强制失败，用于结构化错误路径。

#![forbid(unsafe_code)]

use std::sync::Arc;

use hello_kitx_contract::{
    Call, CapabilityDescriptor, ControlSignal, Invocation, InvocationError, InvokeResult, Params,
    Provider, ProviderDescriptor, WorkControl, GREET_CAPABILITY, GREET_FAIL_CAPABILITY,
    GREET_MAJOR, GREET_SLOW_CAPABILITY,
};

/// Provider 标识（Provider Manifest 的 `provider.id`）。
pub const PROVIDER_ID: &str = "kitx.example.hello-kitx";
/// Provider 版本（与契约主版本无关）。
pub const PROVIDER_VERSION: &str = "0.1.0-m0";
/// 姓名长度上限，避免样例在异常输入下产生无界输出。
pub const MAX_NAME_CHARS: usize = 64;

/// 样例 Provider。无内部状态，可安全共享。
#[derive(Clone, Copy, Debug, Default)]
pub struct GreetProvider;

impl GreetProvider {
    pub fn new() -> Self {
        Self
    }

    /// 便于注册到宿主：`host.register(GreetProvider::shared())`。
    pub fn shared() -> Arc<Self> {
        Arc::new(Self::new())
    }
}

/// Provider Manifest（与 `contract/manifests/provider-manifest.json` 保持一致）。
pub fn provider_descriptor() -> ProviderDescriptor {
    ProviderDescriptor {
        id: PROVIDER_ID.to_string(),
        version: PROVIDER_VERSION.to_string(),
        capabilities: vec![
            CapabilityDescriptor {
                id: GREET_CAPABILITY.to_string(),
                major: GREET_MAJOR,
                summary: "把姓名替换进问候语".to_string(),
            },
            CapabilityDescriptor {
                id: GREET_SLOW_CAPABILITY.to_string(),
                major: GREET_MAJOR,
                summary: "可控长时样例（仅测试用）：进入等待点后由调用方释放或取消".to_string(),
            },
            CapabilityDescriptor {
                id: GREET_FAIL_CAPABILITY.to_string(),
                major: GREET_MAJOR,
                summary: "强制失败样例（仅测试用）：在执行阶段返回 execution_failed".to_string(),
            },
        ],
    }
}

impl Provider for GreetProvider {
    fn descriptor(&self) -> ProviderDescriptor {
        provider_descriptor()
    }

    fn invoke(&self, call: Call<'_>) -> InvokeResult {
        let invocation = call.invocation;
        if invocation.major != GREET_MAJOR {
            return Err(InvocationError::version_not_supported(format!(
                "provider {} 不支持 {}@{}",
                PROVIDER_ID, invocation.capability, invocation.major
            )));
        }

        let capability = invocation.capability.as_str();
        if capability == GREET_CAPABILITY {
            greet(&invocation.params)
        } else if capability == GREET_SLOW_CAPABILITY {
            greet_slow(invocation, call.control)
        } else if capability == GREET_FAIL_CAPABILITY {
            Err(InvocationError::execution_failed(
                "模拟执行失败：样例在能力执行阶段返回错误".to_string(),
            ))
        } else {
            Err(InvocationError::capability_unavailable(format!(
                "capability unavailable: {}@{}",
                invocation.capability, invocation.major
            )))
        }
    }
}

/// 参数校验 + 姓名规范化。所有 greet 类能力共用，避免两条路径规则不一致。
fn validated_name(params: &Params) -> Result<String, InvocationError> {
    let raw = params.require_string("name")?;
    let name = raw.trim();
    if name.is_empty() {
        return Err(InvocationError::invalid_argument(
            "parameter name 不能为空".to_string(),
        ));
    }
    if name.chars().count() > MAX_NAME_CHARS {
        return Err(InvocationError::invalid_argument(format!(
            "parameter name 超过 {MAX_NAME_CHARS} 个字符"
        )));
    }
    if name.chars().any(char::is_control) {
        return Err(InvocationError::invalid_argument(
            "parameter name 不能包含控制字符".to_string(),
        ));
    }
    Ok(name.to_string())
}

fn greet(params: &Params) -> InvokeResult {
    let name = validated_name(params)?;
    Ok(Params::new().with_str("message", format!("Hello, {name}!")))
}

/// 可控长时样例：阻塞在取消句柄上，直到调用方 `release()` 或 `cancel()`。
fn greet_slow(invocation: &Invocation, control: &WorkControl) -> InvokeResult {
    let name = validated_name(&invocation.params)?;
    let outcome = invocation.params.optional_string("outcome")?;
    let outcome = outcome.map(str::trim);
    match outcome {
        None | Some("release") | Some("fail") => {}
        Some(other) => {
            return Err(InvocationError::invalid_argument(format!(
                "parameter outcome 只接受 release 或 fail，收到 {other}"
            )));
        }
    }

    match control.enter_and_wait() {
        ControlSignal::Cancelled => Err(InvocationError::cancelled(format!(
            "调用 {} 已被取消",
            invocation.id
        ))),
        ControlSignal::Released => {
            if outcome == Some("fail") {
                Err(InvocationError::execution_failed(
                    "模拟执行失败：长时样例在释放阶段返回错误".to_string(),
                ))
            } else {
                Ok(Params::new().with_str("message", format!("Hello, {name}!")))
            }
        }
    }
}
