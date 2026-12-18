//! kernel 适配器：把 kitx-kernel 的契约目录与调用接缝适配成 workflow 的 trait。
//!
//! 之所以放到 feature 后面：本 crate 的核心（IR / 校验 / 引擎）不应依赖 Kernel，
//! 由 Node 决定是接本地 Kernel、远端 Node 会话，还是别的实现。
//!
//! 启用方式：Cargo 依赖里 features = ["kernel-adapter"]。

use kitx_standard::json::JsonValue;

use crate::json_util::get_str;
use crate::ports::{
    ActorRef, BindingSnapshot, CapabilityCatalog, CapabilityInvoker, CapabilitySignature,
    InvokeContext, InvokeError, InvokeOutcome,
};
use crate::types::PortType;

// ---------------------------------------------------------------------------
// 能力目录
// ---------------------------------------------------------------------------

/// 把 Kernel 的契约目录读成 workflow 需要的签名。
pub struct KernelCatalog<'a> {
    kernel: &'a kitx_kernel::Kernel,
}

impl<'a> KernelCatalog<'a> {
    pub fn new(kernel: &'a kitx_kernel::Kernel) -> Self {
        KernelCatalog { kernel }
    }

    fn signature(&self, capability: &str, major: u32) -> Option<CapabilitySignature> {
        let entry = self.kernel.contract(capability, major)?;
        let document = &entry.document;
        let request = PortType::from_json(document.lookup("request")?).ok()?;
        let response = PortType::from_json(document.lookup("response")?).ok()?;

        let mut permissions: Vec<String> = Vec::new();
        for requirement in entry.permissions.iter() {
            if !permissions.iter().any(|scope| scope == &requirement.scope) {
                permissions.push(requirement.scope.clone());
            }
        }

        let mut resources: Vec<String> = Vec::new();
        if let Some(items) = document
            .lookup("resources")
            .and_then(|value| value.as_array())
        {
            for item in items.iter() {
                if let Some(kind) = get_str(item, "kind") {
                    if !resources.iter().any(|existing| existing == &kind) {
                        resources.push(kind);
                    }
                }
            }
        }

        Some(
            CapabilitySignature::new(entry.capability.clone(), entry.major, request, response)
                .with_contract_digest(entry.digest.clone())
                .with_effects(&[entry.semantics.effects.as_str()])
                .with_idempotency(entry.semantics.idempotency.as_str())
                .with_cancellable(entry.semantics.cancellation.is_cancellable())
                .with_permissions(
                    &permissions
                        .iter()
                        .map(|scope| scope.as_str())
                        .collect::<Vec<&str>>(),
                )
                .with_resources(
                    &resources
                        .iter()
                        .map(|kind| kind.as_str())
                        .collect::<Vec<&str>>(),
                ),
        )
    }
}

impl<'a> CapabilityCatalog for KernelCatalog<'a> {
    fn resolve(&self, capability: &str, major: u32) -> Option<CapabilitySignature> {
        self.signature(capability, major)
    }
}

// ---------------------------------------------------------------------------
// 能力调用
// ---------------------------------------------------------------------------

/// 把 workflow 的能力调用翻译成 Kernel 的 InvocationRequest。
///
/// 权限、取消、幂等、预算仍然由 Kernel 判定；本适配器不复制任何授权逻辑。
pub struct KernelInvoker<'a> {
    kernel: &'a kitx_kernel::Kernel,
    child_budget: kitx_kernel::Budget,
}

impl<'a> KernelInvoker<'a> {
    pub fn new(kernel: &'a kitx_kernel::Kernel) -> Self {
        KernelInvoker {
            kernel,
            // Kernel 缺省最保守：不允许子调用。需要 Provider 发起子调用时显式放开。
            child_budget: kitx_kernel::Budget::default(),
        }
    }

    pub fn with_child_budget(mut self, budget: kitx_kernel::Budget) -> Self {
        self.child_budget = budget;
        self
    }

    fn principal(actor: &ActorRef) -> kitx_kernel::Principal {
        let kind = kitx_kernel::PrincipalKind::parse(&actor.kind)
            .unwrap_or(kitx_kernel::PrincipalKind::LocalUser);
        kitx_kernel::Principal::new(kind, actor.id.clone())
    }
}

impl<'a> CapabilityInvoker for KernelInvoker<'a> {
    fn invoke_capability(
        &self,
        context: &InvokeContext<'_>,
        capability: &str,
        major: u32,
        input: &JsonValue,
    ) -> Result<InvokeOutcome, InvokeError> {
        let mut request = kitx_kernel::InvocationRequest::new(
            format!("{}.{}", context.run_id, context.node_id),
            capability,
            major,
            input.clone(),
            Self::principal(context.actor),
        )
        .with_trace_id(context.trace_id);

        if let Some(deadline) = context.deadline_ms {
            request = request.with_deadline_unix_ms(deadline);
        }
        if let Some(parent) = context.parent_invocation_id {
            request = request.with_parent_invocation_id(parent);
        }
        if let Some(key) = context.idempotency_key {
            request = request.with_idempotency_key(key);
        }
        request = request.with_budget(self.child_budget);

        let control = kitx_kernel::CallControl::new();
        let result = self.kernel.invoke(request, &control);

        if result.is_success() {
            let output = result.output.clone().unwrap_or(JsonValue::Null);
            let binding = BindingSnapshot::new(
                result.binding.provider_id.clone(),
                result.binding.provider_version.clone(),
            )
            .with_device_id(result.binding.node.clone())
            .with_contract_digest(result.binding.contract_digest.clone());
            Ok(InvokeOutcome::new(output)
                .with_invocation_id(result.invocation_id.clone())
                .with_binding(binding))
        } else {
            Err(map_kernel_error(&result))
        }
    }
}

fn map_kernel_error(result: &kitx_kernel::InvocationResult) -> InvokeError {
    match result.status {
        kitx_kernel::InvocationStatus::Cancelled => InvokeError::Cancelled,
        kitx_kernel::InvocationStatus::TimedOut => InvokeError::DeadlineExceeded,
        _ => {
            let code = result
                .error
                .as_ref()
                .map(|error| error.code.as_str().to_string())
                .unwrap_or_else(|| "execution_failed".to_string());
            let message = result
                .error
                .as_ref()
                .map(|error| error.message.clone())
                .unwrap_or_else(|| "Kernel 调用失败".to_string());
            if code.starts_with("permission.") {
                InvokeError::Denied { code, message }
            } else if code == "capability.unbound" || code == "capability_unavailable" {
                InvokeError::Unavailable { message }
            } else {
                InvokeError::Failed { code, message }
            }
        }
    }
}
