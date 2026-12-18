//! 模型目录项、路由目标与解析后的绑定（06 §2 的 ModelRequirement / ModelRef）。

use crate::error::GatewayError;

/// 模型推理实际发生在哪里。
/// local = 本机；remote-node = 经 KitX Network 解析到另一台设备的 AI Gateway；
/// cloud = 账户服务（官方 / 自部署）的云端 AI Gateway。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ModelLocality {
    Local,
    RemoteNode,
    Cloud,
}

impl ModelLocality {
    pub fn as_str(self) -> &'static str {
        match self {
            ModelLocality::Local => "local",
            ModelLocality::RemoteNode => "remote-node",
            ModelLocality::Cloud => "cloud",
        }
    }

    pub fn from_str(value: &str) -> Option<Self> {
        match value {
            "local" => Some(ModelLocality::Local),
            "remote-node" => Some(ModelLocality::RemoteNode),
            "cloud" => Some(ModelLocality::Cloud),
            _ => None,
        }
    }

    pub fn is_local(self) -> bool {
        matches!(self, ModelLocality::Local)
    }
}

impl std::fmt::Display for ModelLocality {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 可被路由筛选的模态（消息 ContentPart 本轮实现 text / image；audio/video 是未来扩展位）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Modality {
    Text,
    Image,
    Audio,
    Video,
}

impl Modality {
    pub fn as_str(self) -> &'static str {
        match self {
            Modality::Text => "text",
            Modality::Image => "image",
            Modality::Audio => "audio",
            Modality::Video => "video",
        }
    }
}

/// 数据暴露等级（严格 → 宽松）。ModelRequirement.max_privacy 表示允许的最宽等级：
/// 模型自己的 privacy 必须 <= max_privacy（LocalOnly 最严格，PublicCloud 最宽松）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PrivacyClass {
    /// 数据不出本机设备。
    LocalOnly,
    /// 仅可信私有网络 / 自部署网关。
    PrivateNetwork,
    /// 可交给公共云供应商。
    PublicCloud,
}

impl PrivacyClass {
    pub fn as_str(self) -> &'static str {
        match self {
            PrivacyClass::LocalOnly => "local-only",
            PrivacyClass::PrivateNetwork => "private-network",
            PrivacyClass::PublicCloud => "public-cloud",
        }
    }
}

/// 模型目录中的一条：模型身份 + 位置 + 能力 + 成本/隐私 + prompt 模板版本。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelDescriptor {
    pub model_id: String,
    pub provider_id: String,
    pub locality: ModelLocality,
    /// 运行推理的设备（local / remote-node 必填；cloud 必须为 None）。
    pub device_id: Option<String>,
    /// 可选 Gateway 标识：云端账户服务实例 id，或该设备上的 AI Gateway 实例 id。
    pub gateway_id: Option<String>,
    pub family: String,
    pub input_modalities: Vec<Modality>,
    pub output_modalities: Vec<Modality>,
    pub context_window: u32,
    pub supports_tools: bool,
    pub supports_streaming: bool,
    pub privacy: PrivacyClass,
    /// 声明的估算成本（micros）；实际结算以 Usage.cost_micros 为准。
    pub estimated_cost_micros: u64,
    pub prompt_template_id: String,
    pub prompt_template_version: String,
}

impl ModelDescriptor {
    /// 构造目录项；安全性默认 LocalOnly，能力开关默认关闭，须用 with_* 显式声明。
    pub fn new(
        model_id: impl Into<String>,
        provider_id: impl Into<String>,
        locality: ModelLocality,
        device_id: Option<&str>,
        family: impl Into<String>,
    ) -> Self {
        Self {
            model_id: model_id.into(),
            provider_id: provider_id.into(),
            locality,
            device_id: device_id.map(str::to_string),
            gateway_id: None,
            family: family.into(),
            input_modalities: vec![Modality::Text],
            output_modalities: vec![Modality::Text],
            context_window: 0,
            supports_tools: false,
            supports_streaming: false,
            privacy: PrivacyClass::LocalOnly,
            estimated_cost_micros: 0,
            prompt_template_id: "kitx.chat.default".to_string(),
            prompt_template_version: "1".to_string(),
        }
    }

    pub fn with_gateway_id(mut self, gateway_id: impl Into<String>) -> Self {
        self.gateway_id = Some(gateway_id.into());
        self
    }

    pub fn with_input_modalities(mut self, modalities: Vec<Modality>) -> Self {
        self.input_modalities = modalities;
        self
    }

    pub fn with_output_modalities(mut self, modalities: Vec<Modality>) -> Self {
        self.output_modalities = modalities;
        self
    }

    pub fn with_context_window(mut self, context_window: u32) -> Self {
        self.context_window = context_window;
        self
    }

    pub fn with_tools(mut self, supports_tools: bool) -> Self {
        self.supports_tools = supports_tools;
        self
    }

    pub fn with_streaming(mut self, supports_streaming: bool) -> Self {
        self.supports_streaming = supports_streaming;
        self
    }

    pub fn with_privacy(mut self, privacy: PrivacyClass) -> Self {
        self.privacy = privacy;
        self
    }

    pub fn with_estimated_cost_micros(mut self, estimated_cost_micros: u64) -> Self {
        self.estimated_cost_micros = estimated_cost_micros;
        self
    }

    pub fn with_prompt_template(
        mut self,
        prompt_template_id: impl Into<String>,
        prompt_template_version: impl Into<String>,
    ) -> Self {
        self.prompt_template_id = prompt_template_id.into();
        self.prompt_template_version = prompt_template_version.into();
        self
    }

    /// 目录注册与请求校验用；错误只描述字段，不包含任何 prompt 正文。
    pub fn validate(&self) -> Result<(), GatewayError> {
        if self.model_id.trim().is_empty() {
            return Err(GatewayError::invalid_argument("model_id must not be empty")
                .with_reason("missing_model_id"));
        }
        if self.provider_id.trim().is_empty() {
            return Err(
                GatewayError::invalid_argument("provider_id must not be empty")
                    .with_reason("missing_provider_id"),
            );
        }
        if self.family.trim().is_empty() {
            return Err(GatewayError::invalid_argument("family must not be empty")
                .with_reason("missing_family"));
        }
        if self.input_modalities.is_empty() {
            return Err(
                GatewayError::invalid_argument("input_modalities must not be empty")
                    .with_reason("missing_input_modalities"),
            );
        }
        if self.output_modalities.is_empty() {
            return Err(
                GatewayError::invalid_argument("output_modalities must not be empty")
                    .with_reason("missing_output_modalities"),
            );
        }
        if self.context_window == 0 {
            return Err(
                GatewayError::invalid_argument("context_window must be greater than zero")
                    .with_reason("invalid_context_window"),
            );
        }
        if self.prompt_template_id.trim().is_empty() {
            return Err(
                GatewayError::invalid_argument("prompt_template_id must not be empty")
                    .with_reason("missing_prompt_template_id"),
            );
        }
        if self.prompt_template_version.trim().is_empty() {
            return Err(GatewayError::invalid_argument(
                "prompt_template_version must not be empty",
            )
            .with_reason("missing_prompt_template_version"));
        }
        match self.locality {
            ModelLocality::Local | ModelLocality::RemoteNode => {
                if self
                    .device_id
                    .as_deref()
                    .map(|id| id.trim().is_empty())
                    .unwrap_or(true)
                {
                    return Err(GatewayError::invalid_argument(
                        "local and remote-node models require a non-empty device_id",
                    )
                    .with_reason("missing_device_id"));
                }
            }
            ModelLocality::Cloud => {
                if self.device_id.is_some() {
                    return Err(GatewayError::invalid_argument(
                        "cloud models carry gateway_id instead of device_id",
                    )
                    .with_reason("cloud_model_has_device_id"));
                }
                if self
                    .gateway_id
                    .as_deref()
                    .map(|id| id.trim().is_empty())
                    .unwrap_or(true)
                {
                    return Err(GatewayError::invalid_argument(
                        "cloud models require a non-empty gateway_id",
                    )
                    .with_reason("missing_gateway_id"));
                }
            }
        }
        Ok(())
    }
}

/// 精确指定一个模型（可再以 provider_id / device_id 消歧）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelRef {
    pub model_id: String,
    pub provider_id: Option<String>,
    pub device_id: Option<String>,
}

impl ModelRef {
    pub fn new(model_id: impl Into<String>) -> Self {
        Self {
            model_id: model_id.into(),
            provider_id: None,
            device_id: None,
        }
    }

    pub fn with_provider_id(mut self, provider_id: impl Into<String>) -> Self {
        self.provider_id = Some(provider_id.into());
        self
    }

    pub fn with_device_id(mut self, device_id: impl Into<String>) -> Self {
        self.device_id = Some(device_id.into());
        self
    }
}

/// 约束式模型需求（06 §2）：模型家族、模态、上下文、工具、隐私、成本、位置。
/// 没有任何字段时等价于「目录中第一条已注册模型」。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModelRequirement {
    pub family: Option<String>,
    pub required_input_modalities: Vec<Modality>,
    pub required_output_modalities: Vec<Modality>,
    pub min_context_window: u32,
    pub require_tools: bool,
    pub require_streaming: bool,
    /// 允许的最宽隐私等级；模型自身 privacy 必须 <= 它。
    pub max_privacy: Option<PrivacyClass>,
    pub max_estimated_cost_micros: Option<u64>,
    pub locality: Option<ModelLocality>,
    pub device_id: Option<String>,
}

impl ModelRequirement {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_family(mut self, family: impl Into<String>) -> Self {
        self.family = Some(family.into());
        self
    }

    pub fn require_input_modality(mut self, modality: Modality) -> Self {
        self.required_input_modalities.push(modality);
        self
    }

    pub fn require_output_modality(mut self, modality: Modality) -> Self {
        self.required_output_modalities.push(modality);
        self
    }

    pub fn with_min_context_window(mut self, min_context_window: u32) -> Self {
        self.min_context_window = min_context_window;
        self
    }

    pub fn with_require_tools(mut self, require_tools: bool) -> Self {
        self.require_tools = require_tools;
        self
    }

    pub fn with_require_streaming(mut self, require_streaming: bool) -> Self {
        self.require_streaming = require_streaming;
        self
    }

    pub fn with_max_privacy(mut self, max_privacy: PrivacyClass) -> Self {
        self.max_privacy = Some(max_privacy);
        self
    }

    pub fn with_max_estimated_cost_micros(mut self, max_estimated_cost_micros: u64) -> Self {
        self.max_estimated_cost_micros = Some(max_estimated_cost_micros);
        self
    }

    pub fn with_locality(mut self, locality: ModelLocality) -> Self {
        self.locality = Some(locality);
        self
    }

    pub fn with_device_id(mut self, device_id: impl Into<String>) -> Self {
        self.device_id = Some(device_id.into());
        self
    }

    /// 全部约束的 AND。privacy 是上限比较（更严格模型总能通过同等级的需求）。
    pub fn matches(&self, descriptor: &ModelDescriptor) -> bool {
        if let Some(family) = &self.family {
            if &descriptor.family != family {
                return false;
            }
        }
        if !self
            .required_input_modalities
            .iter()
            .all(|modality| descriptor.input_modalities.contains(modality))
        {
            return false;
        }
        if !self
            .required_output_modalities
            .iter()
            .all(|modality| descriptor.output_modalities.contains(modality))
        {
            return false;
        }
        if descriptor.context_window < self.min_context_window {
            return false;
        }
        if self.require_tools && !descriptor.supports_tools {
            return false;
        }
        if self.require_streaming && !descriptor.supports_streaming {
            return false;
        }
        if let Some(max_privacy) = self.max_privacy {
            if descriptor.privacy > max_privacy {
                return false;
            }
        }
        if let Some(max_estimated_cost_micros) = self.max_estimated_cost_micros {
            if descriptor.estimated_cost_micros > max_estimated_cost_micros {
                return false;
            }
        }
        if let Some(locality) = self.locality {
            if descriptor.locality != locality {
                return false;
            }
        }
        if let Some(device_id) = &self.device_id {
            if descriptor.device_id.as_deref() != Some(device_id.as_str()) {
                return false;
            }
        }
        true
    }
}

/// 调用方选模型的两种方式：精确 ModelRef 或约束式 ModelRequirement。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModelTarget {
    Reference(ModelRef),
    Requirement(ModelRequirement),
}

impl From<ModelRef> for ModelTarget {
    fn from(value: ModelRef) -> Self {
        ModelTarget::Reference(value)
    }
}

impl From<ModelRequirement> for ModelTarget {
    fn from(value: ModelRequirement) -> Self {
        ModelTarget::Requirement(value)
    }
}

/// 绑定是显式引用解析出来的，还是按需求匹配出来的（只作审计/解释，不改变语义）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BindingSource {
    ExplicitRef,
    RequirementMatch,
}

/// 解析后的实际绑定快照：本次调用固定用它，不放宽到目录中的其它模型。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelBinding {
    pub descriptor: ModelDescriptor,
    pub source: BindingSource,
}

impl ModelBinding {
    pub fn new(descriptor: ModelDescriptor, source: BindingSource) -> Self {
        Self { descriptor, source }
    }

    pub fn model_id(&self) -> &str {
        &self.descriptor.model_id
    }

    pub fn provider_id(&self) -> &str {
        &self.descriptor.provider_id
    }

    pub fn device_id(&self) -> Option<&str> {
        self.descriptor.device_id.as_deref()
    }

    pub fn gateway_id(&self) -> Option<&str> {
        self.descriptor.gateway_id.as_deref()
    }

    pub fn locality(&self) -> ModelLocality {
        self.descriptor.locality
    }

    pub fn context_window(&self) -> u32 {
        self.descriptor.context_window
    }

    pub fn prompt_template_version(&self) -> &str {
        &self.descriptor.prompt_template_version
    }
}
