//! 值模型：Workflow 引脚上流动的类型化值，以及资源引用（ResourceRef）。
//!
//! 与 M1/M2 的对应关系：
//! - `ResourceRef` 对应 `kitx_standard` / governance 的 `ResourceRef`；正式实现用 `sha256:` + KCJ。
//! - 本 crate 用 FNV-1a 64 位摘要，只为在内存假实现里得到**稳定、可断言**的引用，**不是**密码学摘要；
//!   `DIGEST_SCHEME` 显式写出来，避免被误当成 sha256（`Value::to_json` 也会输出 scheme）。

use crate::json::Json;

pub const DIGEST_SCHEME: &str = "fnv1a64";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceRef {
    pub digest: String,
    pub size: u64,
    pub media_type: String,
    /// 资源当前所在 Node（用户态来源）。工作流**不**把它写成目标设备；只作 Trace 证据。
    pub origin_node: Option<String>,
}

impl ResourceRef {
    pub fn new(digest: impl Into<String>, size: u64, media_type: impl Into<String>) -> Self {
        Self {
            digest: digest.into(),
            size,
            media_type: media_type.into(),
            origin_node: None,
        }
    }

    pub fn with_origin(mut self, node: impl Into<String>) -> Self {
        self.origin_node = Some(node.into());
        self
    }

    /// 媒体大类：`image/jpeg` → `image`。类型检查按大类而非具体编码，
    /// 与 Workflow IR「不做隐式转换、但同大类可直连」的约定一致。
    pub fn media_family(&self) -> &str {
        match self.media_type.split_once('/') {
            Some((family, _)) => family,
            None => self.media_type.as_str(),
        }
    }

    pub fn type_name(&self) -> String {
        format!("ResourceRef<{}>", self.media_family())
    }

    pub fn short_digest(&self) -> String {
        let tail = self
            .digest
            .split_once(':')
            .map(|(_, tail)| tail)
            .unwrap_or(&self.digest);
        tail.chars().take(12).collect()
    }

    pub fn describe(&self) -> String {
        format!(
            "{} {}（{} B）",
            self.media_type,
            self.short_digest(),
            self.size
        )
    }

    pub fn to_json(&self) -> Json {
        let mut obj = Json::obj(vec![
            ("digest", Json::str(self.digest.clone())),
            ("digestScheme", Json::str(DIGEST_SCHEME)),
            ("size", Json::int(self.size as i64)),
            ("mediaType", Json::str(self.media_type.clone())),
        ]);
        if let Some(node) = &self.origin_node {
            obj = obj.put("originNode", Json::str(node.clone()));
        }
        obj
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Unit,
    Text(String),
    Float(f64),
    Int(i64),
    Bool(bool),
    Resource(ResourceRef),
    Record(Vec<(String, Value)>),
    /// 数组值（来自引擎运行的 JSON 数组；草稿里按不透明列表处理）。
    List(Vec<Value>),
    /// 脱敏后的占位值：保留「这里原本是什么类别」，不保留原值。
    Redacted {
        kind: String,
        hint: String,
    },
}

impl Value {
    pub fn text(value: impl Into<String>) -> Self {
        Value::Text(value.into())
    }

    pub fn resource(value: ResourceRef) -> Self {
        Value::Resource(value)
    }

    pub fn record(items: Vec<(&str, Value)>) -> Self {
        Value::Record(
            items
                .into_iter()
                .map(|(key, value)| (key.to_string(), value))
                .collect(),
        )
    }

    pub fn type_name(&self) -> String {
        match self {
            Value::Unit => "Unit".to_string(),
            Value::Text(_) => "Text".to_string(),
            Value::Float(_) => "Float".to_string(),
            Value::Int(_) => "Int".to_string(),
            Value::Bool(_) => "Bool".to_string(),
            Value::Record(_) => "Record".to_string(),
            Value::List(_) => "List".to_string(),
            Value::Redacted { .. } => "Redacted".to_string(),
            Value::Resource(resource) => resource.type_name(),
        }
    }

    pub fn as_text(&self) -> Option<&str> {
        match self {
            Value::Text(text) => Some(text),
            _ => None,
        }
    }

    pub fn as_resource(&self) -> Option<&ResourceRef> {
        match self {
            Value::Resource(resource) => Some(resource),
            _ => None,
        }
    }

    pub fn as_float(&self) -> Option<f64> {
        match self {
            Value::Float(value) => Some(*value),
            Value::Int(value) => Some(*value as f64),
            _ => None,
        }
    }

    pub fn is_redacted(&self) -> bool {
        matches!(self, Value::Redacted { .. })
    }

    /// 递归判断是否含脱敏占位。脱敏值不能作为常量/字面量进入可确认的 Workflow。
    pub fn contains_redacted(&self) -> bool {
        match self {
            Value::Redacted { .. } => true,
            Value::Record(items) => items.iter().any(|(_, value)| value.contains_redacted()),
            Value::List(items) => items.iter().any(Value::contains_redacted),
            _ => false,
        }
    }

    /// 人类可读摘要（可安全放进演示输出）。
    pub fn describe(&self) -> String {
        match self {
            Value::Unit => "()".to_string(),
            Value::Text(text) => format!("\"{text}\""),
            Value::Float(value) => format!("{value}"),
            Value::Int(value) => format!("{value}"),
            Value::Bool(value) => format!("{value}"),
            Value::Resource(resource) => resource.describe(),
            Value::Record(items) => {
                let fields = items
                    .iter()
                    .map(|(key, value)| format!("{key}={}", value.describe()))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("{{{fields}}}")
            }
            Value::List(items) => {
                let values = items
                    .iter()
                    .map(Value::describe)
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("[{values}]")
            }
            Value::Redacted { kind, hint } => format!("<已脱敏：{kind}；{hint}>"),
        }
    }

    /// 脱敏：文本路径类值与「个人信息」标记的值替换为占位值；资源引用保留摘要（内容哈希，不含原值）。
    pub fn redact(&self, kind: &str) -> Value {
        match self {
            Value::Text(_) => Value::Redacted {
                kind: kind.to_string(),
                hint: "原值未进入工作流草稿".to_string(),
            },
            Value::Record(items) => Value::Record(
                items
                    .iter()
                    .map(|(key, value)| (key.clone(), value.redact(kind)))
                    .collect(),
            ),
            Value::List(items) => {
                Value::List(items.iter().map(|value| value.redact(kind)).collect())
            }
            other => other.clone(),
        }
    }

    pub fn to_json(&self) -> Json {
        match self {
            Value::Unit => Json::Null,
            Value::Text(text) => Json::obj(vec![
                ("type", Json::str("Text")),
                ("value", Json::str(text.clone())),
            ]),
            Value::Float(value) => Json::obj(vec![
                ("type", Json::str("Float")),
                ("value", Json::Float(*value)),
            ]),
            Value::Int(value) => Json::obj(vec![
                ("type", Json::str("Int")),
                ("value", Json::Int(*value)),
            ]),
            Value::Bool(value) => Json::obj(vec![
                ("type", Json::str("Bool")),
                ("value", Json::Bool(*value)),
            ]),
            Value::Resource(resource) => Json::obj(vec![
                ("type", Json::str(resource.type_name())),
                ("resource", resource.to_json()),
            ]),
            Value::Record(items) => Json::obj(vec![
                ("type", Json::str("Record")),
                (
                    "fields",
                    Json::object(
                        items
                            .iter()
                            .map(|(key, value)| (key.clone(), value.to_json()))
                            .collect(),
                    ),
                ),
            ]),
            Value::List(items) => Json::obj(vec![
                ("type", Json::str("List")),
                (
                    "items",
                    Json::arr(items.iter().map(Value::to_json).collect()),
                ),
            ]),
            Value::Redacted { kind, hint } => Json::obj(vec![
                ("type", Json::str("Redacted")),
                ("kind", Json::str(kind.clone())),
                ("hint", Json::str(hint.clone())),
            ]),
        }
    }

    /// 裸值 JSON（不带 harness 自己的 `{type,value}` 包装）：导出到引擎 IR 字面量用。
    pub fn to_plain_json(&self) -> Json {
        match self {
            Value::Unit => Json::Null,
            Value::Text(text) => Json::str(text.clone()),
            Value::Float(value) => Json::Float(*value),
            Value::Int(value) => Json::Int(*value),
            Value::Bool(value) => Json::Bool(*value),
            Value::Resource(resource) => resource.to_json(),
            Value::Record(items) => Json::object(
                items
                    .iter()
                    .map(|(key, value)| (key.clone(), value.to_plain_json()))
                    .collect(),
            ),
            Value::List(items) => Json::arr(items.iter().map(Value::to_plain_json).collect()),
            Value::Redacted { kind, .. } => Json::obj(vec![("redacted", Json::str(kind.clone()))]),
        }
    }
}

/// FNV-1a 64：稳定、无依赖的引用摘要（**不是**密码学哈希）。
pub fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

pub fn digest_bytes(bytes: &[u8]) -> String {
    format!("{}:{:016x}", DIGEST_SCHEME, fnv1a64(bytes))
}

pub fn digest_text(text: &str) -> String {
    digest_bytes(text.as_bytes())
}

/// 路径启发式：用于「不要把本机绝对路径带进工作流草稿」的兜底脱敏。
pub fn looks_like_path(text: &str) -> bool {
    text.contains(":\\")
        || text.starts_with('/')
        || text.starts_with("\\\\")
        || text.starts_with("kitx-fs://")
}

/// 引脚类型兼容：完全相同，或同为 `ResourceRef<同类媒体>`。
pub fn types_compatible(output_ty: &str, input_ty: &str) -> bool {
    if output_ty == input_ty {
        return true;
    }
    // harness 的值类型是 Float/Int；引擎契约用 Float64/Int64/UInt64。
    // 它们在线形状上都是 JSON number，草稿阶段按家族兼容。
    if primitive_family(output_ty) == primitive_family(input_ty) {
        return true;
    }
    match (resource_family(output_ty), resource_family(input_ty)) {
        // 裸 `ResourceRef`（例如引擎 `PortType::describe()` 的 resourceRef）视为任意媒体大类的通配。
        (Some(left), Some(right)) => left.is_empty() || right.is_empty() || left == right,
        _ => false,
    }
}

fn primitive_family(ty: &str) -> &str {
    match ty {
        "Float" | "Float32" | "Float64" => "Float",
        "Int" | "Int8" | "Int16" | "Int32" | "Int64" | "UInt8" | "UInt16" | "UInt32" | "UInt64" => {
            "Int"
        }
        _ => ty,
    }
}

fn resource_family(ty: &str) -> Option<&str> {
    if ty == "ResourceRef" {
        return Some("");
    }
    let rest = ty.strip_prefix("ResourceRef<")?.strip_suffix('>')?;
    Some(rest.split('/').next().unwrap_or(rest))
}
