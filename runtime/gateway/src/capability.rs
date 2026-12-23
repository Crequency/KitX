//! 与 capability-index 的工具 schema 对接面。
//!
//! 本 crate 不依赖 capability-index：同一字段形状可在集成层用一个薄适配器实现
//! ToolSchemaSource（m4-capability-index 的 CapabilityIndex::tool_definitions(ids) 返回值
//! 与 ToolSchema 同字段）。ToolSchemaSource 返回顺序 = 入参顺序；未知 id 跳过（与索引一致）。

use crate::message::ToolDefinition;

/// capability-index 的 schema 投影 + 契约出处（审计用，不送给模型）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolSchema {
    /// 能力契约 id：capability@major，例如 kitx.image.styleTransfer@1。
    pub capability_id: String,
    /// 模型可见的 function 名（index 生成，<=64 字节，例 kitx_image_resize_v1）。
    pub name: String,
    pub description: String,
    /// JSON Schema 2020-12 子集文本（含 $defs/oneOf；不是 OpenAI strict 形态）。
    pub input_schema_json: String,
    /// 契约摘要（来源绑定/审计）；不写在 ToolDefinition 里送给模型。
    pub contract_digest: String,
    /// 仅表示输入 schema 为 closed world（additionalProperties:false），不是 OpenAI strict。
    pub closed_world: bool,
}

impl ToolSchema {
    /// 模型可见投影：只保留 name / description / 参数 schema。
    pub fn to_tool_definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name.clone(),
            description: self.description.clone(),
            input_schema_json: self.input_schema_json.clone(),
        }
    }
}

/// 能力索引 → 工具 schema 的抽象（集成层实现；测试用 StaticToolSchemaSource）。
pub trait ToolSchemaSource: Send + Sync {
    /// 按 capability_ids 顺序返回已解析的 schema；未知 id 跳过。
    fn tool_schemas(&self, capability_ids: &[String]) -> Vec<ToolSchema>;

    /// 单条查询（动态加载的便利方法）；未知返回 None。
    fn tool_schema(&self, capability_id: &str) -> Option<ToolSchema> {
        let ids = [capability_id.to_string()];
        self.tool_schemas(&ids).into_iter().next()
    }
}

/// 默认：没有任何工具 schema（纯文本模型请求可用）。
#[derive(Clone, Copy, Debug, Default)]
pub struct NoToolSchemas;

impl ToolSchemaSource for NoToolSchemas {
    fn tool_schemas(&self, _capability_ids: &[String]) -> Vec<ToolSchema> {
        Vec::new()
    }
}

/// 内存静态实现：确定性测试与集成夹具。
#[derive(Clone, Debug, Default)]
pub struct StaticToolSchemaSource {
    schemas: Vec<ToolSchema>,
}

impl StaticToolSchemaSource {
    pub fn new(schemas: Vec<ToolSchema>) -> Self {
        Self { schemas }
    }

    pub fn add(&mut self, schema: ToolSchema) {
        self.schemas.push(schema);
    }

    pub fn schemas(&self) -> &[ToolSchema] {
        &self.schemas
    }
}

impl ToolSchemaSource for StaticToolSchemaSource {
    fn tool_schemas(&self, capability_ids: &[String]) -> Vec<ToolSchema> {
        capability_ids
            .iter()
            .filter_map(|capability_id| {
                self.schemas
                    .iter()
                    .find(|schema| &schema.capability_id == capability_id)
                    .cloned()
            })
            .collect()
    }

    fn tool_schema(&self, capability_id: &str) -> Option<ToolSchema> {
        self.schemas
            .iter()
            .find(|schema| schema.capability_id == capability_id)
            .cloned()
    }
}
