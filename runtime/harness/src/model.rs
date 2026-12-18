//! 模型网关的数据面类型（对应 06 §2 的 ModelRequirement / ModelRef 与 `kitx.ai.chat@1` 形状）。
//!
//! harness 不实现网关：只声明「模型在哪里跑」的证据形状，让 Trace 与 Workflow 绑定都能核对位置。

use crate::json::Json;
use crate::value::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelLocation {
    /// 模型运行在本机（数据不出设备）。
    Local,
    /// 经 KitX Network 解析到另一台设备的 AI Gateway。
    RemoteNode,
    /// 账户服务的云端 AI Gateway（数据可能离开个人设备）。
    Cloud,
}

impl ModelLocation {
    pub fn as_str(self) -> &'static str {
        match self {
            ModelLocation::Local => "local",
            ModelLocation::RemoteNode => "remote-node",
            ModelLocation::Cloud => "cloud",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "local" => ModelLocation::Local,
            "remote-node" => ModelLocation::RemoteNode,
            "cloud" => ModelLocation::Cloud,
            _ => return None,
        })
    }
}

/// 一次模型执行的实际落点：哪个模型、在哪台 Node、是否本地。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelPlacement {
    pub model_id: String,
    pub node_id: String,
    pub location: ModelLocation,
}

impl ModelPlacement {
    pub fn local(model_id: impl Into<String>, node_id: impl Into<String>) -> Self {
        Self {
            model_id: model_id.into(),
            node_id: node_id.into(),
            location: ModelLocation::Local,
        }
    }

    pub fn describe(&self) -> String {
        format!(
            "{} @ {}（{}）",
            self.model_id,
            self.node_id,
            self.location.as_str()
        )
    }

    pub fn to_json(&self) -> Json {
        Json::obj(vec![
            ("modelId", Json::str(self.model_id.clone())),
            ("nodeId", Json::str(self.node_id.clone())),
            ("location", Json::str(self.location.as_str())),
        ])
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelDescriptor {
    pub model_id: String,
    pub node_id: String,
    pub location: ModelLocation,
    pub family: String,
    /// 模态，例如 `image>image` / `text>text`。
    pub modality: String,
    pub context_tokens: u64,
    /// 每千 token 的成本单位（本地模型为 0）。
    pub cost_units_per_kilo: u64,
    pub license: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ModelRunRequest {
    pub node_id: String,
    pub model_id: String,
    /// 能力内的阶段名，例如 `style-transfer`。
    pub stage: String,
    pub params: Vec<(String, Value)>,
    pub input: Value,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelUsage {
    pub model_id: String,
    pub node_id: String,
    pub location: ModelLocation,
    pub prompt_tokens: u64,
    pub output_tokens: u64,
}

impl ModelUsage {
    pub fn cost_units(&self, descriptor: Option<&ModelDescriptor>) -> u64 {
        match descriptor {
            Some(descriptor) => {
                let tokens = self.prompt_tokens + self.output_tokens;
                descriptor.cost_units_per_kilo * tokens.div_ceil(1000)
            }
            None => 0,
        }
    }

    pub fn to_json(&self) -> Json {
        Json::obj(vec![
            ("modelId", Json::str(self.model_id.clone())),
            ("nodeId", Json::str(self.node_id.clone())),
            ("location", Json::str(self.location.as_str())),
            ("promptTokens", Json::int(self.prompt_tokens as i64)),
            ("outputTokens", Json::int(self.output_tokens as i64)),
        ])
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ModelRunResponse {
    pub output: Value,
    pub usage: ModelUsage,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModelError {
    NoSuchModel { model_id: String, node_id: String },
    Offline { node_id: String },
    PrivacyViolation { reason: String },
    Failed { message: String },
}

impl ModelError {
    pub fn message(&self) -> String {
        match self {
            ModelError::NoSuchModel { model_id, node_id } => {
                format!("节点 {node_id} 上没有模型 {model_id}")
            }
            ModelError::Offline { node_id } => format!("节点 {node_id} 不在线"),
            ModelError::PrivacyViolation { reason } => format!("违反隐私约束：{reason}"),
            ModelError::Failed { message } => message.clone(),
        }
    }
}
