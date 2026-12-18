//! 模型目录与确定性路由。
//!
//! 路由抽象 = ModelRouter trait；默认 FirstRegisteredRouter：按目录注册顺序取第一条满足
//! 全部约束的模型（不使用相关性分数、不猜）。显式 ModelRef 不经过 router。
//! Requirement 可携带 locality / privacy / cost / modalities / context / tools 约束，
//! 因而与 local model、remote-node、cloud 三种位置是同一抽象。

use crate::error::{ErrorCode, GatewayError};
use crate::model::{
    BindingSource, ModelBinding, ModelDescriptor, ModelRef, ModelRequirement, ModelTarget,
};

/// 需求 → 已解析绑定。实现方可自定义选型策略（如按成本、按拓扑、按健康度）。
pub trait ModelRouter: Send + Sync {
    fn route(
        &self,
        requirement: &ModelRequirement,
        models: &[ModelDescriptor],
    ) -> Result<ModelBinding, GatewayError>;
}

/// 默认路由器：按注册顺序取第一条 matches 的模型。确定性、可复现。
#[derive(Clone, Copy, Debug, Default)]
pub struct FirstRegisteredRouter;

impl ModelRouter for FirstRegisteredRouter {
    fn route(
        &self,
        requirement: &ModelRequirement,
        models: &[ModelDescriptor],
    ) -> Result<ModelBinding, GatewayError> {
        match models.iter().find(|model| requirement.matches(model)) {
            Some(model) => Ok(ModelBinding::new(
                model.clone(),
                BindingSource::RequirementMatch,
            )),
            None => Err(GatewayError::new(
                ErrorCode::CapabilityUnavailable,
                "no model in the catalog satisfies the requirement",
            )
            .with_reason("no_model_candidate")),
        }
    }
}

/// 模型目录：只存已注册的声明（本地模型 / 远程设备 / 云端 Gateway 同构）。
#[derive(Clone, Debug, Default)]
pub struct ModelCatalog {
    models: Vec<ModelDescriptor>,
}

impl ModelCatalog {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn models(&self) -> &[ModelDescriptor] {
        &self.models
    }

    pub fn len(&self) -> usize {
        self.models.len()
    }

    pub fn is_empty(&self) -> bool {
        self.models.is_empty()
    }

    /// 同一个 (modelId, providerId, deviceId, gatewayId) 只能注册一次；语义不同请换 id。
    pub fn register(&mut self, model: ModelDescriptor) -> Result<(), GatewayError> {
        model.validate()?;
        let duplicate = self.models.iter().any(|existing| {
            existing.model_id == model.model_id
                && existing.provider_id == model.provider_id
                && existing.device_id == model.device_id
                && existing.gateway_id == model.gateway_id
        });
        if duplicate {
            return Err(GatewayError::invalid_argument(format!(
                "model binding already registered: {} @ {}",
                model.model_id, model.provider_id
            ))
            .with_reason("duplicate_model_binding"));
        }
        self.models.push(model);
        Ok(())
    }

    /// 显式 ModelRef：先按 modelId + 可选 providerId/deviceId 过滤；0 条或 >1 条都是
    /// invalid_argument（不得猜一个）。device_id 对 cloud 无意义（cloud descriptor 无 device）。
    pub fn resolve_reference(&self, reference: &ModelRef) -> Result<ModelBinding, GatewayError> {
        if reference.model_id.trim().is_empty() {
            return Err(GatewayError::invalid_argument(
                "model reference must carry a non-empty model_id",
            )
            .with_reason("missing_model_id"));
        }
        let mut matches = self.models.iter().filter(|model| {
            model.model_id == reference.model_id
                && reference
                    .provider_id
                    .as_deref()
                    .map(|provider| model.provider_id == provider)
                    .unwrap_or(true)
                && reference
                    .device_id
                    .as_deref()
                    .map(|device| model.device_id.as_deref() == Some(device))
                    .unwrap_or(true)
        });
        let first = matches.next();
        match (first, matches.next()) {
            (None, _) => Err(GatewayError::invalid_argument(format!(
                "no model matches reference '{}'",
                reference.model_id
            ))
            .with_reason("model_ref_not_found")
            .with_missing(vec![reference.model_id.clone()])),
            (Some(model), None) => Ok(ModelBinding::new(model.clone(), BindingSource::ExplicitRef)),
            (Some(_), Some(_)) => Err(GatewayError::invalid_argument(format!(
                "model reference '{}' is ambiguous; add provider_id or device_id",
                reference.model_id
            ))
            .with_reason("ambiguous_model_ref")),
        }
    }

    /// 需求式：交给默认确定性路由器（不做加权排序）。
    pub fn match_requirement(
        &self,
        requirement: &ModelRequirement,
    ) -> Result<ModelBinding, GatewayError> {
        FirstRegisteredRouter.route(requirement, &self.models)
    }

    pub fn resolve(&self, target: &ModelTarget) -> Result<ModelBinding, GatewayError> {
        match target {
            ModelTarget::Reference(reference) => self.resolve_reference(reference),
            ModelTarget::Requirement(requirement) => self.match_requirement(requirement),
        }
    }
}
