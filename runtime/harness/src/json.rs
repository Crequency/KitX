//! 极简 JSON 编码（零依赖）。
//!
//! harness 只把 Trace / WorkflowDraft / 运行结果导出成可读文本与 JSON。
//! 正式实现应复用 `kitx-standard` 的 `JsonValue`（KCJ 规范化、稳定键序等语义属于标准）；
//! 这里刻意不做规范化，对象按插入顺序输出，仅供预览与测试断言。

use std::fmt::Write as _;

#[derive(Clone, Debug, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

impl Json {
    pub fn str(value: impl Into<String>) -> Self {
        Json::Str(value.into())
    }

    pub fn int(value: i64) -> Self {
        Json::Int(value)
    }

    pub fn float(value: f64) -> Self {
        Json::Float(value)
    }

    pub fn bool(value: bool) -> Self {
        Json::Bool(value)
    }

    pub fn arr(items: Vec<Json>) -> Self {
        Json::Arr(items)
    }

    pub fn object(items: Vec<(String, Json)>) -> Self {
        Json::Obj(items)
    }

    /// 便捷构造：键为静态字符串。
    pub fn obj(items: Vec<(&str, Json)>) -> Self {
        Json::Obj(
            items
                .into_iter()
                .map(|(key, value)| (key.to_string(), value))
                .collect(),
        )
    }

    pub fn put(mut self, key: &str, value: Json) -> Self {
        if let Json::Obj(items) = &mut self {
            items.push((key.to_string(), value));
        }
        self
    }

    pub fn render(&self) -> String {
        let mut out = String::new();
        self.write(&mut out, None, 0);
        out
    }

    pub fn render_pretty(&self) -> String {
        let mut out = String::new();
        self.write(&mut out, Some(2), 0);
        out
    }

    fn write(&self, out: &mut String, indent: Option<usize>, depth: usize) {
        match self {
            Json::Null => out.push_str("null"),
            Json::Bool(true) => out.push_str("true"),
            Json::Bool(false) => out.push_str("false"),
            Json::Int(value) => {
                let _ = write!(out, "{value}");
            }
            Json::Float(value) => {
                let _ = write!(out, "{value:?}");
            }
            Json::Str(text) => Json::escape(out, text),
            Json::Arr(items) => {
                if items.is_empty() {
                    out.push_str("[]");
                    return;
                }
                out.push('[');
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    Json::newline(out, indent, depth + 1);
                    item.write(out, indent, depth + 1);
                }
                Json::newline(out, indent, depth);
                out.push(']');
            }
            Json::Obj(items) => {
                if items.is_empty() {
                    out.push_str("{}");
                    return;
                }
                out.push('{');
                for (index, (key, item)) in items.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    Json::newline(out, indent, depth + 1);
                    Json::escape(out, key);
                    out.push(':');
                    if indent.is_some() {
                        out.push(' ');
                    }
                    item.write(out, indent, depth + 1);
                }
                Json::newline(out, indent, depth);
                out.push('}');
            }
        }
    }

    fn newline(out: &mut String, indent: Option<usize>, depth: usize) {
        if let Some(width) = indent {
            out.push('\n');
            for _ in 0..(width * depth) {
                out.push(' ');
            }
        }
    }

    fn escape(out: &mut String, text: &str) {
        out.push('"');
        for ch in text.chars() {
            match ch {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                c if (c as u32) < 0x20 => {
                    let _ = write!(out, "\\u{:04x}", c as u32);
                }
                c => out.push(c),
            }
        }
        out.push('"');
    }
}
