//! Kernel 认识的 Provider 扩展面（Provider Runtime 实现此 trait 并注册）。

use kitx_standard::json::JsonValue;

use crate::contract::ContractEntry;
use crate::control::CallControl;
use crate::error::KernelError;
use crate::kernel::Kernel;
use crate::model::{Binding, InvocationRequest, InvocationResult};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapabilityClaim {
    pub capability: String,
    pub major: u32,
    pub contract_digest: String,
}

impl CapabilityClaim {
    pub fn new(
        capability: impl Into<String>,
        major: u32,
        contract_digest: impl Into<String>,
    ) -> Self {
        Self {
            capability: capability.into(),
            major,
            contract_digest: contract_digest.into(),
        }
    }

    pub fn key(&self) -> String {
        format!("{}@{}", self.capability, self.major)
    }
}

/// Provider 的自述：id/version + 它声明的 `capability@major → contractDigest`。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderDescriptor {
    pub id: String,
    pub version: String,
    /// 对应 manifest `distribution.packageDigest`；in_repo/builtin 时为 None。
    pub package_digest: Option<String>,
    pub capabilities: Vec<CapabilityClaim>,
    /// 对应 manifest `flags.testOnly`。
    pub test_only: bool,
}

impl ProviderDescriptor {
    pub fn new(
        id: impl Into<String>,
        version: impl Into<String>,
        capabilities: Vec<CapabilityClaim>,
    ) -> Self {
        Self {
            id: id.into(),
            version: version.into(),
            package_digest: None,
            capabilities,
            test_only: false,
        }
    }

    pub fn with_package_digest(mut self, digest: impl Into<String>) -> Self {
        self.package_digest = Some(digest.into());
        self
    }

    pub fn with_test_only(mut self, test_only: bool) -> Self {
        self.test_only = test_only;
        self
    }

    pub fn supports(&self, capability: &str, major: u32) -> Option<&CapabilityClaim> {
        self.capabilities
            .iter()
            .find(|c| c.capability == capability && c.major == major)
    }
}

/// Provider 的调用上下文。Provider 可以经 `kernel` 发起子调用。
pub struct ProviderCall<'a> {
    pub kernel: &'a Kernel,
    pub request: &'a InvocationRequest,
    pub invocation_id: &'a str,
    pub contract: &'a ContractEntry,
    pub binding: &'a Binding,
    pub control: &'a CallControl,
}

impl<'a> ProviderCall<'a> {
    pub fn input(&self) -> &JsonValue {
        &self.request.input
    }

    /// 以当前调用为父发起子调用；子请求未设 parent 时自动填本调用 id。
    /// 子调用受父的剩余预算/授权范围约束（超出 → `budget_exceeded` / `permission.*`）。
    pub fn invoke_child(
        &self,
        mut request: InvocationRequest,
        control: &CallControl,
    ) -> InvocationResult {
        if request.parent_invocation_id.is_none() {
            request.parent_invocation_id = Some(self.invocation_id.to_string());
        }
        self.kernel.invoke(request, control)
    }
}

/// 能力实现者。Provider Runtime 的 manifest 包装器实现此 trait。
pub trait Provider: Send + Sync {
    fn descriptor(&self) -> ProviderDescriptor;

    fn invoke(&self, call: ProviderCall<'_>) -> Result<JsonValue, KernelError>;
}
