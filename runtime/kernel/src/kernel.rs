//! 能力注册表与路由。Kernel 只认识 `Provider` / `InvocationRequest` / `CallControl`。

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::Arc;

use crate::control::CallControl;
use crate::error::InvocationError;
use crate::invocation::InvocationOutcome;
use crate::provider::{CapabilityDescriptor, Provider, ProviderCall, ProviderDescriptor};

#[derive(Default)]
pub struct Kernel {
    providers: Vec<Arc<dyn Provider>>,
}

impl Kernel {
    pub fn new() -> Self {
        Self::default()
    }

    /// 注册 Provider；同一 `provider.id` 重复注册时替换旧实现（与 hello-kitx 的 Host 语义一致）。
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

    pub fn remove(&mut self, provider_id: &str) -> bool {
        let before = self.providers.len();
        self.providers
            .retain(|provider| provider.descriptor().id != provider_id);
        self.providers.len() != before
    }

    pub fn provider_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self
            .providers
            .iter()
            .map(|provider| provider.descriptor().id)
            .collect();
        ids.sort();
        ids
    }

    /// 能力目录，按 (能力标识, 主版本) 排序，输出稳定。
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

    pub fn supported_majors(&self, capability: &str) -> Vec<u32> {
        let mut majors: Vec<u32> = self
            .providers
            .iter()
            .flat_map(|provider| provider.descriptor().capabilities)
            .filter(|entry| entry.id == capability)
            .map(|entry| entry.major)
            .collect();
        majors.sort_unstable();
        majors.dedup();
        majors
    }

    /// 错误优先级：已取消 → 能力不存在 → 主版本不支持 → Provider 结果（含 panic 转 internal）。
    pub fn invoke(
        &self,
        request: &crate::invocation::InvocationRequest,
        control: &CallControl,
    ) -> InvocationOutcome {
        if control.is_cancelled() {
            return InvocationOutcome::failed(
                request.id.clone(),
                request.capability.clone(),
                request.major,
                InvocationError::cancelled(format!("调用 {} 在开始前已被取消", request.id)),
            );
        }

        let majors = self.supported_majors(&request.capability);
        if majors.is_empty() {
            return InvocationOutcome::failed(
                request.id.clone(),
                request.capability.clone(),
                request.major,
                InvocationError::capability_unavailable(format!(
                    "capability unavailable: {}@{}",
                    request.capability, request.major
                )),
            );
        }

        if !majors.contains(&request.major) {
            let supported = majors
                .iter()
                .map(|major| major.to_string())
                .collect::<Vec<_>>()
                .join(", ");
            return InvocationOutcome::failed(
                request.id.clone(),
                request.capability.clone(),
                request.major,
                InvocationError::version_not_supported(format!(
                    "capability {} does not support major version {}; supported: [{}]",
                    request.capability, request.major, supported
                )),
            );
        }

        for provider in &self.providers {
            let descriptor = provider.descriptor();
            if descriptor.supports(&request.capability, request.major) {
                if control.is_cancelled() {
                    return InvocationOutcome::failed(
                        request.id.clone(),
                        request.capability.clone(),
                        request.major,
                        InvocationError::cancelled(format!("调用 {} 已被取消", request.id)),
                    );
                }
                let call = ProviderCall { request, control };
                let result = catch_unwind(AssertUnwindSafe(|| provider.invoke(call)));
                return match result {
                    Ok(Ok(body)) => InvocationOutcome::ok(
                        request.id.clone(),
                        request.capability.clone(),
                        request.major,
                        body,
                    ),
                    Ok(Err(error)) => InvocationOutcome::failed(
                        request.id.clone(),
                        request.capability.clone(),
                        request.major,
                        error,
                    ),
                    Err(_) => InvocationOutcome::failed(
                        request.id.clone(),
                        request.capability.clone(),
                        request.major,
                        InvocationError::internal(format!(
                            "Provider {} 在执行 {}@{} 时 panic，已隔离并转为 internal",
                            descriptor.id, request.capability, request.major
                        )),
                    ),
                };
            }
        }

        InvocationOutcome::failed(
            request.id.clone(),
            request.capability.clone(),
            request.major,
            InvocationError::capability_unavailable(format!(
                "capability unavailable: {}@{}",
                request.capability, request.major
            )),
        )
    }
}
