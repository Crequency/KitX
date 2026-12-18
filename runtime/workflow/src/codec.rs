//! IR 的 JSON 编解码。
//!
//! 取舍：仓库内没有 serde（M1 标准实现是零依赖手写 JSON），IR 也沿用同一套。
//! 编解码要求：from_json(to_json(w)) == w；空数组与缺省字段等价（省略输出，读回为空）。
//!
//! 节点的 JSON 是**扁平**的（kind + 该 kind 的专属字段 + 通用字段），便于人读、AI 生成
//! 与蓝图编辑；不嵌套成 { kind: {...} } 那种两层结构。

use kitx_standard::json::{parse_json, JsonValue};

use crate::error::IrError;
use crate::ir::{
    BindingDecl, BindingPolicy, CapabilityRef, CompareOp, Edge, InputDecl, Node, NodeKind,
    NodeSignature, OnError, OutputDecl, PortBinding, Provenance, RetryPolicy, RunPolicy, Source,
    VariableDecl, Workflow, WORKFLOW_SCHEMA,
};
use crate::json_util::{
    expect_array, get_str, get_u64, num_i64, num_u64, req_object, req_str, to_text, Obj,
};
use crate::ports::Budget;
use crate::types::PortType;

// ---------------------------------------------------------------------------
// 小工具
// ---------------------------------------------------------------------------

fn opt_json_array(items: Vec<JsonValue>) -> Option<JsonValue> {
    if items.is_empty() {
        None
    } else {
        Some(JsonValue::Array(items))
    }
}

fn parse_u32_field(
    value: &JsonValue,
    key: &str,
    what: &str,
    fallback: u32,
) -> Result<u32, IrError> {
    match get_u64(value, key) {
        Some(number) => {
            if number > u32::MAX as u64 {
                Err(IrError::new(
                    "ir.out_of_range",
                    format!("{}.{} is out of range", what, key),
                ))
            } else {
                Ok(number as u32)
            }
        }
        None => {
            if value.lookup(key).is_some() {
                Err(IrError::new(
                    "ir.type_mismatch",
                    format!("{}.{} must be a non-negative integer", what, key),
                ))
            } else {
                Ok(fallback)
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Source
// ---------------------------------------------------------------------------

impl Source {
    pub fn to_json(&self) -> JsonValue {
        match self {
            Source::Literal(value) => Obj::new()
                .str("kind", "literal")
                .value("value", value.clone())
                .build(),
            Source::Ref { node, port } => Obj::new()
                .str("kind", "ref")
                .str("node", node.clone())
                .str("port", port.clone())
                .build(),
            Source::Var { name } => Obj::new()
                .str("kind", "var")
                .str("name", name.clone())
                .build(),
            Source::Input { name } => Obj::new()
                .str("kind", "input")
                .str("name", name.clone())
                .build(),
            Source::Template { template } => Obj::new()
                .str("kind", "template")
                .str("template", template.clone())
                .build(),
            Source::Default => Obj::new().str("kind", "default").build(),
        }
    }

    pub fn from_json(value: &JsonValue) -> Result<Self, IrError> {
        let kind = req_str(value, "kind", "source")?;
        match kind.as_str() {
            "literal" => Ok(Source::Literal(
                value.lookup("value").cloned().unwrap_or(JsonValue::Null),
            )),
            "ref" => Ok(Source::Ref {
                node: req_str(value, "node", "source.ref")?,
                port: req_str(value, "port", "source.ref")?,
            }),
            "var" => Ok(Source::Var {
                name: req_str(value, "name", "source.var")?,
            }),
            "input" => Ok(Source::Input {
                name: req_str(value, "name", "source.input")?,
            }),
            "template" => Ok(Source::Template {
                template: req_str(value, "template", "source.template")?,
            }),
            "default" => Ok(Source::Default),
            other => Err(IrError::new(
                "ir.unknown_variant",
                format!("unknown source kind: {}", other),
            )),
        }
    }
}

// ---------------------------------------------------------------------------
// PortBinding / RetryPolicy / NodeSignature
// ---------------------------------------------------------------------------

impl PortBinding {
    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .str("port", self.port.clone())
            .value("source", self.source.to_json())
            .build()
    }

    pub fn from_json(value: &JsonValue) -> Result<Self, IrError> {
        let port = req_str(value, "port", "binding")?;
        let source_object = req_object(value, "source", "binding")?;
        Ok(PortBinding {
            port,
            source: Source::from_json(source_object)?,
        })
    }
}

impl RetryPolicy {
    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .u32("maxAttempts", self.max_attempts)
            .u64("backoffMs", self.backoff_ms)
            .build()
    }

    pub fn from_json(value: &JsonValue) -> Result<Self, IrError> {
        Ok(RetryPolicy {
            max_attempts: parse_u32_field(value, "maxAttempts", "retry", 1)?,
            backoff_ms: get_u64(value, "backoffMs").unwrap_or(0),
        })
    }
}

impl NodeSignature {
    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .value("request", self.request.to_json())
            .value("response", self.response.to_json())
            .build()
    }

    pub fn from_json(value: &JsonValue) -> Result<Self, IrError> {
        Ok(NodeSignature {
            request: PortType::from_json(req_object(value, "request", "signature")?)?,
            response: PortType::from_json(req_object(value, "response", "signature")?)?,
        })
    }
}

fn bindings_to_json(bindings: &[PortBinding]) -> Option<JsonValue> {
    opt_json_array(bindings.iter().map(|binding| binding.to_json()).collect())
}

fn bindings_from_json(value: &JsonValue, key: &str) -> Result<Vec<PortBinding>, IrError> {
    match value.lookup(key) {
        Some(items) => {
            let array = expect_array(items, key)?;
            let mut out = Vec::new();
            for item in array.iter() {
                out.push(PortBinding::from_json(item)?);
            }
            Ok(out)
        }
        None => Ok(Vec::new()),
    }
}

// ---------------------------------------------------------------------------
// Node
// ---------------------------------------------------------------------------

impl Node {
    pub fn to_json(&self) -> JsonValue {
        let mut obj = Obj::new()
            .str("id", self.id.clone())
            .opt_str("label", self.label.clone())
            .str("kind", self.kind.kind_str().to_string());

        obj = match &self.kind {
            NodeKind::Capability {
                capability,
                signature,
                bindings,
                binding_policy,
            } => obj
                .str("capability", capability.key())
                .opt_value("signature", signature.as_ref().map(|s| s.to_json()))
                .opt_value("bindings", bindings_to_json(bindings))
                .str("bindingPolicy", binding_policy.as_str()),
            NodeKind::Branch { condition } => obj.value("condition", condition.to_json()),
            NodeKind::Compare { op, left, right } => obj
                .str("op", op.as_str())
                .value("left", left.to_json())
                .opt_value("right", right.as_ref().map(|s| s.to_json())),
            NodeKind::Map {
                over,
                item_port,
                body_capability,
                body_signature,
                body_bindings,
                max_items,
                concurrency,
            } => obj
                .value("over", over.to_json())
                .str("itemPort", item_port.clone())
                .str("bodyCapability", body_capability.key())
                .opt_value(
                    "bodySignature",
                    body_signature.as_ref().map(|s| s.to_json()),
                )
                .opt_value("bodyBindings", bindings_to_json(body_bindings))
                .u32("maxItems", *max_items)
                .u32("concurrency", *concurrency),
            NodeKind::Select {
                condition,
                if_true,
                if_false,
                ty,
            } => obj
                .value("condition", condition.to_json())
                .value("ifTrue", if_true.to_json())
                .value("ifFalse", if_false.to_json())
                .opt_value("type", ty.as_ref().map(|t| t.to_json())),
            NodeKind::Constant { value, ty } => obj
                .value("value", value.clone())
                .opt_value("type", ty.as_ref().map(|t| t.to_json())),
            NodeKind::Approval { prompt, capability } => obj
                .str("prompt", prompt.clone())
                .opt_str("approvalCapability", capability.as_ref().map(|c| c.key())),
        };

        obj.opt_value("when", self.when_.as_ref().map(|source| source.to_json()))
            .opt_value("timeoutMs", self.timeout_ms.map(num_u64))
            .opt_value("retry", self.retry.map(|policy| policy.to_json()))
            .str("onError", self.on_error.as_str())
            .opt_value(
                "position",
                self.position
                    .map(|(x, y)| JsonValue::Array(vec![num_i64(x as i64), num_i64(y as i64)])),
            )
            .build()
    }

    pub fn from_json(value: &JsonValue) -> Result<Self, IrError> {
        let id = req_str(value, "id", "node")?;
        let kind_text = req_str(value, "kind", "node")?;
        let kind = match kind_text.as_str() {
            "capability" => {
                let capability_text = req_str(value, "capability", "node.capability")?;
                let capability = CapabilityRef::parse(&capability_text)?;
                let signature = match value.lookup("signature") {
                    Some(inner) => Some(NodeSignature::from_json(inner)?),
                    None => None,
                };
                let bindings = bindings_from_json(value, "bindings")?;
                let binding_policy = match get_str(value, "bindingPolicy") {
                    Some(text) => BindingPolicy::parse(&text).ok_or_else(|| {
                        IrError::new(
                            "ir.unknown_variant",
                            format!("unknown binding policy: {}", text),
                        )
                    })?,
                    None => BindingPolicy::Compatible,
                };
                NodeKind::Capability {
                    capability,
                    signature,
                    bindings,
                    binding_policy,
                }
            }
            "branch" => NodeKind::Branch {
                condition: Source::from_json(req_object(value, "condition", "node.branch")?)?,
            },
            "compare" => {
                let op_text = req_str(value, "op", "node.compare")?;
                let op = CompareOp::parse(&op_text).ok_or_else(|| {
                    IrError::new(
                        "ir.unknown_variant",
                        format!("unknown compare op: {}", op_text),
                    )
                })?;
                let left = Source::from_json(req_object(value, "left", "node.compare")?)?;
                let right = match value.lookup("right") {
                    Some(inner) => Some(Source::from_json(inner)?),
                    None => None,
                };
                NodeKind::Compare { op, left, right }
            }
            "select" => NodeKind::Select {
                condition: Source::from_json(req_object(value, "condition", "node.select")?)?,
                if_true: Source::from_json(req_object(value, "ifTrue", "node.select")?)?,
                if_false: Source::from_json(req_object(value, "ifFalse", "node.select")?)?,
                ty: match value.lookup("type") {
                    Some(inner) => Some(PortType::from_json(inner)?),
                    None => None,
                },
            },
            "map" => {
                let body_text = req_str(value, "bodyCapability", "node.map")?;
                NodeKind::Map {
                    over: Source::from_json(req_object(value, "over", "node.map")?)?,
                    item_port: req_str(value, "itemPort", "node.map")?,
                    body_capability: CapabilityRef::parse(&body_text)?,
                    body_signature: match value.lookup("bodySignature") {
                        Some(inner) => Some(NodeSignature::from_json(inner)?),
                        None => None,
                    },
                    body_bindings: bindings_from_json(value, "bodyBindings")?,
                    max_items: parse_u32_field(value, "maxItems", "node.map", 64)?,
                    concurrency: parse_u32_field(value, "concurrency", "node.map", 1)?,
                }
            }
            "constant" => NodeKind::Constant {
                value: value.lookup("value").cloned().unwrap_or(JsonValue::Null),
                ty: match value.lookup("type") {
                    Some(inner) => Some(PortType::from_json(inner)?),
                    None => None,
                },
            },
            "approval" => {
                let capability = match get_str(value, "approvalCapability") {
                    Some(text) => Some(CapabilityRef::parse(&text)?),
                    None => None,
                };
                NodeKind::Approval {
                    prompt: req_str(value, "prompt", "node.approval")?,
                    capability,
                }
            }
            other => {
                return Err(IrError::new(
                    "ir.unknown_variant",
                    format!("unknown node kind: {}", other),
                ))
            }
        };

        let when_ = match value.lookup("when") {
            Some(inner) => Some(Source::from_json(inner)?),
            None => None,
        };
        let timeout_ms = get_u64(value, "timeoutMs");
        let retry = match value.lookup("retry") {
            Some(inner) => Some(RetryPolicy::from_json(inner)?),
            None => None,
        };
        let on_error = match get_str(value, "onError") {
            Some(text) => OnError::parse(&text).ok_or_else(|| {
                IrError::new("ir.unknown_variant", format!("unknown onError: {}", text))
            })?,
            None => OnError::Fail,
        };
        let position = match value.lookup("position").and_then(|inner| inner.as_array()) {
            Some(items) if items.len() == 2 => {
                match (items[0].as_integer(), items[1].as_integer()) {
                    (Some(x), Some(y)) => Some((x as i32, y as i32)),
                    _ => None,
                }
            }
            _ => None,
        };

        Ok(Node {
            id,
            label: get_str(value, "label"),
            kind,
            when_,
            timeout_ms,
            retry,
            on_error,
            position,
        })
    }
}

// ---------------------------------------------------------------------------
// Edge
// ---------------------------------------------------------------------------

impl Edge {
    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .str("id", self.id.clone())
            .str("fromNode", self.from_node.clone())
            .str("fromPort", self.from_port.clone())
            .str("toNode", self.to_node.clone())
            .str("toPort", self.to_port.clone())
            .build()
    }

    pub fn from_json(value: &JsonValue, index: usize) -> Result<Self, IrError> {
        let id = match get_str(value, "id") {
            Some(text) if !text.trim().is_empty() => text,
            _ => format!("e{}", index + 1),
        };
        Ok(Edge {
            id,
            from_node: req_str(value, "fromNode", "edge")?,
            from_port: req_str(value, "fromPort", "edge")?,
            to_node: req_str(value, "toNode", "edge")?,
            to_port: req_str(value, "toPort", "edge")?,
        })
    }
}

// ---------------------------------------------------------------------------
// 声明
// ---------------------------------------------------------------------------

impl InputDecl {
    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .str("name", self.name.clone())
            .value("type", self.ty.to_json())
            .bool("required", self.required)
            .opt_value("default", self.default.clone())
            .opt_str("description", self.description.clone())
            .build()
    }

    pub fn from_json(value: &JsonValue) -> Result<Self, IrError> {
        Ok(InputDecl {
            name: req_str(value, "name", "input")?,
            ty: PortType::from_json(req_object(value, "type", "input")?)?,
            required: value
                .lookup("required")
                .and_then(|inner| inner.as_bool())
                .unwrap_or(true),
            default: value.lookup("default").cloned(),
            description: get_str(value, "description"),
        })
    }
}

impl VariableDecl {
    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .str("name", self.name.clone())
            .value("type", self.ty.to_json())
            .value("initial", self.initial.clone())
            .opt_str("description", self.description.clone())
            .build()
    }

    pub fn from_json(value: &JsonValue) -> Result<Self, IrError> {
        Ok(VariableDecl {
            name: req_str(value, "name", "variable")?,
            ty: PortType::from_json(req_object(value, "type", "variable")?)?,
            initial: value.lookup("initial").cloned().unwrap_or(JsonValue::Null),
            description: get_str(value, "description"),
        })
    }
}

impl OutputDecl {
    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .str("name", self.name.clone())
            .value("type", self.ty.to_json())
            .str("fromNode", self.from_node.clone())
            .str("fromPort", self.from_port.clone())
            .opt_str("description", self.description.clone())
            .build()
    }

    pub fn from_json(value: &JsonValue) -> Result<Self, IrError> {
        Ok(OutputDecl {
            name: req_str(value, "name", "output")?,
            ty: PortType::from_json(req_object(value, "type", "output")?)?,
            from_node: req_str(value, "fromNode", "output")?,
            from_port: req_str(value, "fromPort", "output")?,
            description: get_str(value, "description"),
        })
    }
}

impl BindingDecl {
    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .str("capability", self.capability.key())
            .str("policy", self.policy.as_str())
            .opt_str("providerId", self.provider_id.clone())
            .opt_str("providerVersion", self.provider_version.clone())
            .opt_str("deviceId", self.device_id.clone())
            .opt_str("contractDigest", self.contract_digest.clone())
            .bool("frozen", self.frozen)
            .build()
    }

    pub fn from_json(value: &JsonValue) -> Result<Self, IrError> {
        let capability_text = req_str(value, "capability", "binding")?;
        let capability = CapabilityRef::parse(&capability_text)?;
        let policy = match get_str(value, "policy") {
            Some(text) => BindingPolicy::parse(&text).ok_or_else(|| {
                IrError::new(
                    "ir.unknown_variant",
                    format!("unknown binding policy: {}", text),
                )
            })?,
            None => BindingPolicy::Compatible,
        };
        Ok(BindingDecl {
            capability,
            policy,
            provider_id: get_str(value, "providerId"),
            provider_version: get_str(value, "providerVersion"),
            device_id: get_str(value, "deviceId"),
            contract_digest: get_str(value, "contractDigest"),
            frozen: value
                .lookup("frozen")
                .and_then(|inner| inner.as_bool())
                .unwrap_or(false),
        })
    }
}

impl Provenance {
    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .str("origin", self.origin.clone())
            .opt_str("traceId", self.trace_id.clone())
            .opt_str("runId", self.run_id.clone())
            .opt_str("sessionId", self.session_id.clone())
            .opt_str("createdAt", self.created_at.clone())
            .build()
    }

    pub fn from_json(value: &JsonValue) -> Result<Self, IrError> {
        Ok(Provenance {
            origin: req_str(value, "origin", "provenance")?,
            trace_id: get_str(value, "traceId"),
            run_id: get_str(value, "runId"),
            session_id: get_str(value, "sessionId"),
            created_at: get_str(value, "createdAt"),
        })
    }
}

impl RunPolicy {
    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .opt_value("maxDurationMs", self.max_duration_ms.map(num_u64))
            .u32("maxConcurrency", self.max_concurrency)
            .str("onNodeError", self.on_node_error.as_str())
            .value("budget", self.budget.to_json())
            .build()
    }

    pub fn from_json(value: &JsonValue) -> Result<Self, IrError> {
        let on_node_error = match get_str(value, "onNodeError") {
            Some(text) => OnError::parse(&text).ok_or_else(|| {
                IrError::new(
                    "ir.unknown_variant",
                    format!("unknown onNodeError: {}", text),
                )
            })?,
            None => OnError::Fail,
        };
        let budget = match value.lookup("budget") {
            Some(inner) => Budget::from_json(inner)?,
            None => Budget::unlimited(),
        };
        Ok(RunPolicy {
            max_duration_ms: get_u64(value, "maxDurationMs"),
            max_concurrency: parse_u32_field(value, "maxConcurrency", "policy", 1)?,
            on_node_error,
            budget,
        })
    }
}

// ---------------------------------------------------------------------------
// Workflow
// ---------------------------------------------------------------------------

impl Workflow {
    pub fn to_json(&self) -> JsonValue {
        Obj::new()
            .str("schema", self.schema.clone())
            .str("id", self.id.clone())
            .str("title", self.title.clone())
            .opt_str("description", self.description.clone())
            .u32("revision", self.revision)
            .opt_value(
                "inputs",
                opt_json_array(self.inputs.iter().map(|input| input.to_json()).collect()),
            )
            .opt_value(
                "variables",
                opt_json_array(
                    self.variables
                        .iter()
                        .map(|variable| variable.to_json())
                        .collect(),
                ),
            )
            .opt_value(
                "nodes",
                opt_json_array(self.nodes.iter().map(|node| node.to_json()).collect()),
            )
            .opt_value(
                "edges",
                opt_json_array(self.edges.iter().map(|edge| edge.to_json()).collect()),
            )
            .opt_value(
                "outputs",
                opt_json_array(self.outputs.iter().map(|output| output.to_json()).collect()),
            )
            .value("policy", self.policy.to_json())
            .opt_value(
                "bindings",
                opt_json_array(
                    self.bindings
                        .iter()
                        .map(|binding| binding.to_json())
                        .collect(),
                ),
            )
            .opt_value(
                "provenance",
                self.provenance.as_ref().map(|inner| inner.to_json()),
            )
            .build()
    }

    pub fn from_json(value: &JsonValue) -> Result<Self, IrError> {
        if let Some(schema) = get_str(value, "schema") {
            if schema != WORKFLOW_SCHEMA {
                return Err(IrError::new(
                    "workflow.schema",
                    format!("unsupported workflow schema: {}", schema),
                ));
            }
        }

        let mut inputs = Vec::new();
        if let Some(items) = value.lookup("inputs") {
            for item in expect_array(items, "inputs")?.iter() {
                inputs.push(InputDecl::from_json(item)?);
            }
        }

        let mut variables = Vec::new();
        if let Some(items) = value.lookup("variables") {
            for item in expect_array(items, "variables")?.iter() {
                variables.push(VariableDecl::from_json(item)?);
            }
        }

        let mut nodes = Vec::new();
        if let Some(items) = value.lookup("nodes") {
            for item in expect_array(items, "nodes")?.iter() {
                nodes.push(Node::from_json(item)?);
            }
        }

        let mut edges = Vec::new();
        if let Some(items) = value.lookup("edges") {
            for (index, item) in expect_array(items, "edges")?.iter().enumerate() {
                edges.push(Edge::from_json(item, index)?);
            }
        }

        let mut outputs = Vec::new();
        if let Some(items) = value.lookup("outputs") {
            for item in expect_array(items, "outputs")?.iter() {
                outputs.push(OutputDecl::from_json(item)?);
            }
        }

        let mut bindings = Vec::new();
        if let Some(items) = value.lookup("bindings") {
            for item in expect_array(items, "bindings")?.iter() {
                bindings.push(BindingDecl::from_json(item)?);
            }
        }

        Ok(Workflow {
            schema: WORKFLOW_SCHEMA.to_string(),
            id: req_str(value, "id", "workflow")?,
            title: match get_str(value, "title") {
                Some(title) => title,
                None => "untitled".to_string(),
            },
            description: get_str(value, "description"),
            revision: parse_u32_field(value, "revision", "workflow", 1)?,
            inputs,
            variables,
            nodes,
            edges,
            outputs,
            policy: match value.lookup("policy") {
                Some(inner) => RunPolicy::from_json(inner)?,
                None => RunPolicy::default(),
            },
            bindings,
            provenance: match value.lookup("provenance") {
                Some(inner) => Some(Provenance::from_json(inner)?),
                None => None,
            },
        })
    }

    /// 紧凑 JSON 文本（IR 的唯一持久化形态）。
    pub fn to_json_text(&self) -> String {
        to_text(&self.to_json())
    }

    pub fn from_json_text(text: &str) -> Result<Self, IrError> {
        let value = parse_json(text).map_err(|e| IrError::new("ir.parse", e.to_string()))?;
        Workflow::from_json(&value)
    }

    /// 读入后按需要规范化（补边、补 id），供编辑器与执行引擎使用。
    pub fn load(text: &str) -> Result<Self, IrError> {
        let mut workflow = Workflow::from_json_text(text)?;
        workflow.normalize();
        Ok(workflow)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::RecordField;

    fn sample() -> Workflow {
        Workflow::new("wf-photo", "手机照片转水彩壁纸")
            .with_description("M4 验收场景的最小图")
            .with_input(
                InputDecl::new("name", PortType::string())
                    .with_default(JsonValue::String("Alice".to_string())),
            )
            .with_variable(VariableDecl::new("attempt", PortType::u32_(), num_u64(1)))
            .with_node(
                Node::capability("n1", CapabilityRef::new("kitx.system.info", 1))
                    .with_binding("includeProcess", Source::literal(JsonValue::Bool(true)))
                    .with_label("读取本机信息")
                    .with_timeout_ms(5000)
                    .with_position(40, 80),
            )
            .with_node(
                Node::capability("n2", CapabilityRef::new("kitx.example.greet", 1))
                    .with_binding("name", Source::input("name"))
                    .with_retry(2, 100)
                    .with_on_error(OnError::Fail),
            )
            .with_node(Node::constant(
                "k1",
                JsonValue::String("windows".to_string()),
            ))
            .with_node(Node::compare(
                "c1",
                CompareOp::Equals,
                Source::reference("n1", "os"),
                Some(Source::reference("k1", "value")),
            ))
            .with_node(Node::branch("b1", Source::reference("c1", "result")))
            .with_node(
                Node::approval("a1", "允许把结果设为桌面壁纸？")
                    .with_signature(NodeSignature::new(PortType::unit(), PortType::json())),
            )
            .with_node(Node::map(
                "m1",
                Source::input("name"),
                "name",
                CapabilityRef::new("kitx.example.greet", 1),
            ))
            .with_edge(Edge::new("e1", "n1", "os", "c1", "left"))
            .with_output(OutputDecl::new(
                "message",
                PortType::string(),
                "n2",
                "message",
            ))
            .with_binding(BindingDecl::pinned(CapabilityRef::new(
                "kitx.example.greet",
                1,
            )))
            .with_provenance(Provenance::from_trace("trace-1", "run-1"))
    }

    #[test]
    fn workflow_round_trips_through_json() {
        let workflow = sample();
        let text = workflow.to_json_text();
        let parsed = Workflow::from_json_text(&text).expect("parses");
        assert_eq!(parsed, workflow);
        assert_eq!(parsed.to_json_text(), text);
    }

    #[test]
    fn empty_collections_are_omitted_but_read_back_empty() {
        let workflow = Workflow::new("wf-empty", "empty");
        let json = workflow.to_json();
        assert!(json.lookup("nodes").is_none());
        assert!(json.lookup("edges").is_none());
        let parsed = Workflow::from_json(&json).expect("parses");
        assert!(parsed.nodes.is_empty());
        assert!(parsed.edges.is_empty());
        assert_eq!(parsed.revision, 1);
    }

    #[test]
    fn rejects_unknown_node_kind_and_schema() {
        let bad_schema = Obj::new()
            .str("schema", "kitx.workflow/99")
            .str("id", "wf")
            .build();
        assert_eq!(
            Workflow::from_json(&bad_schema).unwrap_err().code,
            "workflow.schema"
        );

        let bad_node = Obj::new().str("id", "n1").str("kind", "teleport").build();
        assert_eq!(
            Node::from_json(&bad_node).unwrap_err().code,
            "ir.unknown_variant"
        );
    }

    #[test]
    fn select_node_round_trips() {
        let node = Node::select(
            "pick",
            Source::reference("provided", "result"),
            Source::input("photo"),
            Source::literal(JsonValue::String("latest".to_string())),
        )
        .with_select_type(PortType::string());
        let json = node.to_json();
        assert_eq!(
            json.lookup("kind").and_then(|value| value.as_str()),
            Some("select")
        );
        assert_eq!(Node::from_json(&json).expect("parses"), node);
    }

    #[test]
    fn is_provided_compare_round_trips() {
        let node = Node::compare(
            "provided",
            CompareOp::IsProvided,
            Source::input("photo"),
            None,
        );
        let json = node.to_json();
        assert_eq!(
            json.lookup("op").and_then(|value| value.as_str()),
            Some("is_provided")
        );
        assert_eq!(Node::from_json(&json).expect("parses"), node);
    }

    #[test]
    fn record_ports_survive_round_trip() {
        let ty = PortType::record(vec![
            RecordField::new("image", PortType::resource_ref(Some("image/*"))),
            RecordField::optional("format", PortType::enum_of(&["png", "jpeg"]).unwrap()),
        ])
        .unwrap();
        let decl = InputDecl::new("photo", ty);
        let parsed = InputDecl::from_json(&decl.to_json()).expect("parses");
        assert_eq!(parsed, decl);
    }

    #[test]
    fn load_normalizes_derived_edges() {
        let workflow = Workflow::new("wf-load", "load").with_node(
            Node::capability("n2", CapabilityRef::new("kitx.example.greet", 1))
                .with_binding("name", Source::reference("n1", "os")),
        );
        let text = workflow.to_json_text();
        let loaded = Workflow::load(&text).expect("loads");
        assert_eq!(loaded.edges.len(), 1);
        assert_eq!(loaded.edges[0].from_node, "n1");
        assert_eq!(loaded.edges[0].to_port, "name");
    }
}
