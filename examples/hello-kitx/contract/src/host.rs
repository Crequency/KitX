//! Provider 接口与**临时**静态分发宿主。
//!
//! M0 的 `Host` 只做三件事：注册 Provider、按「能力 + 契约主版本」路由、把错误结构化。
//! 能力目录、权限检查、资源管理与 Provider 生命周期在 M2 由 Kernel 接管；
//! 这里保持无状态、无 I/O、无并发策略，便于整体替换。
//!
//! 与 runtime 的最小接口约定（见 `records/m0-hello-kitx.md`）：
//! Kernel 需要能把「能力标识 + 主版本 → 一个 `Provider`」的映射建起来，
//! 并把取消信号以 `WorkControl` 或等价句柄传给 Provider。

use std::sync::Arc;

use crate::{
    control::WorkControl, Invocation, InvocationError, InvocationResult, InvokeResult, Params,
};

/// 一个能力描述，供能力目录枚举与版本判定使用。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapabilityDescriptor {
    /// 能力标识，例如 `kitx.example.greet`；主版本单独给出，不写进标识。
    pub id: String,
    /// 契约主版本。
    pub major: u32,
    /// 人可读摘要，仅用于目录展示。
    pub summary: String,
}

/// Provider 的自述信息。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderDescriptor {
    pub id: String,
    pub version: String,
    pub capabilities: Vec<CapabilityDescriptor>,
}

/// Provider 收到的一次调用上下文。
pub struct Call<'a> {
    pub invocation: &'a Invocation,
    /// 取消句柄。Provider 若要执行可取消的长时间工作，应在等待点上响应它。
    pub control: &'a WorkControl,
}

/// 能力实现者。
///
/// 要求 `Send + Sync`：宿主可能跨线程调用；这与 M2 Kernel 的多线程执行前提一致。
pub trait Provider: Send + Sync {
    fn descriptor(&self) -> ProviderDescriptor;
    fn invoke(&self, call: Call<'_>) -> InvokeResult;
}

/// 临时宿主：静态注册 + 精确版本路由。
#[derive(Default)]
pub struct Host {
    providers: Vec<Arc<dyn Provider>>,
}

impl Host {
    pub fn new() -> Self {
        Self::default()
    }

    /// 注册 Provider；同一 `id` 重复注册时替换旧的实现。
    pub fn register(&mut self, provider: Arc<dyn Provider>) -> ProviderDescriptor {
        let descriptor = provider.descriptor();
        if let Some(slot) = self
            .providers
            .iter_mut()
            .find(|existing| existing.descriptor().id == descriptor.id)
        {
            *slot = provider;
        } else {
            self.providers.push(provider);
        }
        descriptor
    }

    /// 移除 Provider（用于验证「移除样例 Provider 后能力不可用」）。
    pub fn remove(&mut self, provider_id: &str) -> bool {
        let before = self.providers.len();
        self.providers
            .retain(|provider| provider.descriptor().id != provider_id);
        self.providers.len() != before
    }

    pub fn provider_ids(&self) -> Vec<String> {
        self.providers
            .iter()
            .map(|provider| provider.descriptor().id)
            .collect()
    }

    /// 能力目录：按能力标识与主版本排序，输出稳定。
    pub fn catalogue(&self) -> Vec<CapabilityDescriptor> {
        let mut capabilities: Vec<CapabilityDescriptor> = self
            .providers
            .iter()
            .flat_map(|provider| provider.descriptor().capabilities)
            .collect();
        capabilities.sort_by(|left, right| {
            left.id
                .cmp(&right.id)
                .then_with(|| left.major.cmp(&right.major))
        });
        capabilities
    }

    /// 路由并执行一次调用。
    ///
    /// 错误优先级：能力不存在 → 主版本不支持 → Provider 执行结果。
    pub fn invoke(&self, invocation: &Invocation, control: &WorkControl) -> InvocationResult {
        let mut supported_majors: Vec<u32> = Vec::new();
        for provider in &self.providers {
            for capability in provider.descriptor().capabilities {
                if capability.id == invocation.capability {
                    supported_majors.push(capability.major);
                }
            }
        }

        if supported_majors.is_empty() {
            return InvocationResult::failed(
                invocation.id.clone(),
                InvocationError::capability_unavailable(format!(
                    "capability unavailable: {}@{}",
                    invocation.capability, invocation.major
                )),
            );
        }

        if !supported_majors.contains(&invocation.major) {
            supported_majors.sort_unstable();
            supported_majors.dedup();
            let supported = supported_majors
                .iter()
                .map(|major| major.to_string())
                .collect::<Vec<_>>()
                .join(", ");
            return InvocationResult::failed(
                invocation.id.clone(),
                InvocationError::version_not_supported(format!(
                    "capability {} does not support major version {}; supported: [{}]",
                    invocation.capability, invocation.major, supported
                )),
            );
        }

        for provider in &self.providers {
            let matched = provider.descriptor().capabilities.iter().any(|capability| {
                capability.id == invocation.capability && capability.major == invocation.major
            });
            if matched {
                let result = provider.invoke(Call {
                    invocation,
                    control,
                });
                return InvocationResult::from_result(invocation.id.clone(), result);
            }
        }

        InvocationResult::failed(
            invocation.id.clone(),
            InvocationError::capability_unavailable(format!(
                "capability unavailable: {}@{}",
                invocation.capability, invocation.major
            )),
        )
    }

    /// 便捷入口：给定参数表直接调用，调用 ID 由调用方提供。
    pub fn invoke_with_params(
        &self,
        id: impl Into<String>,
        capability: impl Into<String>,
        major: u32,
        params: Params,
        control: &WorkControl,
    ) -> InvocationResult {
        self.invoke(&Invocation::new(id, capability, major, params), control)
    }
}
