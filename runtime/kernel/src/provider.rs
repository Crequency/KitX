//! Kernel 认识的唯一扩展面：Provider。

use crate::control::CallControl;
use crate::error::InvocationError;
use crate::invocation::InvocationRequest;
use crate::json::JsonValue;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapabilityDescriptor {
    pub id: String,
    pub major: u32,
    pub summary: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderDescriptor {
    pub id: String,
    pub version: String,
    pub capabilities: Vec<CapabilityDescriptor>,
}

impl ProviderDescriptor {
    pub fn supports(&self, capability: &str, major: u32) -> bool {
        self.capabilities
            .iter()
            .any(|entry| entry.id == capability && entry.major == major)
    }
}

/// Provider 收到的调用上下文。
pub struct ProviderCall<'a> {
    pub request: &'a InvocationRequest,
    pub control: &'a CallControl,
}

/// 能力实现者。Kernel 只通过这个 trait 认识业务。
pub trait Provider: Send + Sync {
    fn descriptor(&self) -> ProviderDescriptor;

    fn invoke(&self, call: ProviderCall<'_>) -> Result<JsonValue, InvocationError>;
}
