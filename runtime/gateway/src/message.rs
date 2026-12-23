//! 消息、工具定义、function calling 与模型请求（与具体供应商协议解耦的中性形状）。

use crate::budget::Budget;
use crate::model::{Modality, ModelTarget};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::System => "system",
            Role::User => "user",
            Role::Assistant => "assistant",
            Role::Tool => "tool",
        }
    }
}

/// 消息内容片段。Image.source 是资源引用（如 kitx-fs:// / ResourceRef），不是内联二进制。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContentPart {
    Text {
        text: String,
    },
    Image {
        source: String,
        media_type: Option<String>,
    },
}

impl ContentPart {
    pub fn text(text: impl Into<String>) -> Self {
        ContentPart::Text { text: text.into() }
    }

    pub fn image(source: impl Into<String>) -> Self {
        ContentPart::Image {
            source: source.into(),
            media_type: None,
        }
    }

    pub fn image_with_media_type(source: impl Into<String>, media_type: impl Into<String>) -> Self {
        ContentPart::Image {
            source: source.into(),
            media_type: Some(media_type.into()),
        }
    }

    pub fn modality(&self) -> Modality {
        match self {
            ContentPart::Text { .. } => Modality::Text,
            ContentPart::Image { .. } => Modality::Image,
        }
    }
}

/// 模型请求的一次工具调用（function call）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    /// 模型生成的 JSON 实参文本，由调用方解析并按 schema 校验后再走 Capability Router。
    pub arguments_json: String,
}

impl ToolCall {
    pub fn new(
        id: impl Into<String>,
        name: impl Into<String>,
        arguments_json: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            arguments_json: arguments_json.into(),
        }
    }
}

/// 对话消息；工具结果以 Role::Tool + tool_call_id 关联请求。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    pub role: Role,
    pub content: Vec<ContentPart>,
    /// 仅 assistant 使用：模型要求的工具调用。
    pub tool_calls: Vec<ToolCall>,
    /// 仅 Role::Tool 使用：回答哪个 ToolCall。
    pub tool_call_id: Option<String>,
    /// 可选参与者/工具名。
    pub name: Option<String>,
}

impl Message {
    pub fn new(role: Role, content: Vec<ContentPart>) -> Self {
        Self {
            role,
            content,
            tool_calls: Vec::new(),
            tool_call_id: None,
            name: None,
        }
    }

    pub fn system(text: impl Into<String>) -> Self {
        Self::new(Role::System, vec![ContentPart::Text { text: text.into() }])
    }

    pub fn user(text: impl Into<String>) -> Self {
        Self::new(Role::User, vec![ContentPart::Text { text: text.into() }])
    }

    pub fn assistant(text: impl Into<String>) -> Self {
        Self::new(
            Role::Assistant,
            vec![ContentPart::Text { text: text.into() }],
        )
    }

    pub fn assistant_tool_calls(tool_calls: Vec<ToolCall>) -> Self {
        Self {
            role: Role::Assistant,
            content: Vec::new(),
            tool_calls,
            tool_call_id: None,
            name: None,
        }
    }

    pub fn tool_result(tool_call_id: impl Into<String>, output: impl Into<String>) -> Self {
        Self {
            role: Role::Tool,
            content: vec![ContentPart::Text {
                text: output.into(),
            }],
            tool_calls: Vec::new(),
            tool_call_id: Some(tool_call_id.into()),
            name: None,
        }
    }

    pub fn with_name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// 本消息出现的输入模态（排序去重前保持出现顺序）。
    pub fn modalities(&self) -> Vec<Modality> {
        let mut out: Vec<Modality> = Vec::new();
        for part in &self.content {
            let modality = part.modality();
            if !out.contains(&modality) {
                out.push(modality);
            }
        }
        out
    }
}

/// 发给模型的工具定义（由 capability-index 的 schema 投影，仅模型可见字段）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    /// JSON Schema 文本（capability-index 生成；网关不解析/不执行）。
    pub input_schema_json: String,
}

impl ToolDefinition {
    pub fn new(
        name: impl Into<String>,
        description: impl Into<String>,
        input_schema_json: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            input_schema_json: input_schema_json.into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToolChoice {
    Auto,
    None,
    Required,
    Named(String),
}

/// 模型响应为何停止。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FinishReason {
    Stop,
    Length,
    ToolCalls,
    ContentFilter,
    Unknown,
}

impl FinishReason {
    pub fn as_str(self) -> &'static str {
        match self {
            FinishReason::Stop => "stop",
            FinishReason::Length => "length",
            FinishReason::ToolCalls => "tool_calls",
            FinishReason::ContentFilter => "content_filter",
            FinishReason::Unknown => "unknown",
        }
    }
}

/// 一次模型请求（中性形状，由 ModelBackend 适配到实际供应商协议）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelRequest {
    pub target: ModelTarget,
    pub messages: Vec<Message>,
    pub tools: Vec<ToolDefinition>,
    pub tool_choice: Option<ToolChoice>,
    pub max_output_tokens: Option<u32>,
    /// 调用方估算的 prompt token 数（网关不做 tokenizer；仅用于 context window 预检）。
    pub estimated_prompt_tokens: Option<u32>,
    /// 可选版本锁：若给出且与绑定模型的 prompt_template_version 不一致则拒绝。
    pub prompt_template_version: Option<String>,
    pub budget: Budget,
}

impl ModelRequest {
    pub fn new(target: impl Into<ModelTarget>) -> Self {
        Self {
            target: target.into(),
            messages: Vec::new(),
            tools: Vec::new(),
            tool_choice: None,
            max_output_tokens: None,
            estimated_prompt_tokens: None,
            prompt_template_version: None,
            budget: Budget::default(),
        }
    }

    pub fn with_system(mut self, text: impl Into<String>) -> Self {
        self.messages.push(Message::system(text));
        self
    }

    pub fn with_message(mut self, message: Message) -> Self {
        self.messages.push(message);
        self
    }

    pub fn with_messages(mut self, messages: Vec<Message>) -> Self {
        self.messages = messages;
        self
    }

    pub fn with_tools(mut self, tools: Vec<ToolDefinition>) -> Self {
        self.tools = tools;
        self
    }

    pub fn with_tool_choice(mut self, tool_choice: ToolChoice) -> Self {
        self.tool_choice = Some(tool_choice);
        self
    }

    pub fn with_max_output_tokens(mut self, max_output_tokens: u32) -> Self {
        self.max_output_tokens = Some(max_output_tokens);
        self
    }

    pub fn with_estimated_prompt_tokens(mut self, estimated_prompt_tokens: u32) -> Self {
        self.estimated_prompt_tokens = Some(estimated_prompt_tokens);
        self
    }

    pub fn with_prompt_template_version(mut self, version: impl Into<String>) -> Self {
        self.prompt_template_version = Some(version.into());
        self
    }

    pub fn with_budget(mut self, budget: Budget) -> Self {
        self.budget = budget;
        self
    }
}
