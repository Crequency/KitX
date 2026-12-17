//! M0 的最小 JSON 值、解析器与序列化器。
//!
//! 只用标准库。M0 只承诺：
//! - 对象键保持插入顺序（便于稳定输出与测试）；
//! - 数字只支持 `i64`，浮点/指数在 M0 返回明确错误；
//! - 字符串支持标准 JSON 转义，包括 `\uXXXX` 代理对。
//!
//! M1 引入正式 IDL 后，这个模块整体被生成代码替换。

use std::fmt;

/// 有序 JSON 值。
#[derive(Clone, Debug, PartialEq)]
pub enum JsonValue {
    Null,
    Bool(bool),
    Integer(i64),
    String(String),
    Array(Vec<JsonValue>),
    Object(Vec<(String, JsonValue)>),
}

impl JsonValue {
    pub fn object() -> Self {
        JsonValue::Object(Vec::new())
    }

    /// 追加一个对象字段；对非对象值是无操作（便于构造信封）。
    pub fn with(mut self, key: &str, value: JsonValue) -> Self {
        if let JsonValue::Object(entries) = &mut self {
            entries.push((key.to_string(), value));
        }
        self
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            JsonValue::Bool(value) => Some(*value),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            JsonValue::String(value) => Some(value.as_str()),
            _ => None,
        }
    }

    pub fn as_object(&self) -> Option<&[(String, JsonValue)]> {
        match self {
            JsonValue::Object(entries) => Some(entries.as_slice()),
            _ => None,
        }
    }

    pub fn as_object_mut(&mut self) -> Option<&mut Vec<(String, JsonValue)>> {
        match self {
            JsonValue::Object(entries) => Some(entries),
            _ => None,
        }
    }

    pub fn get(&self, key: &str) -> Option<&JsonValue> {
        match self {
            JsonValue::Object(entries) => entries
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value),
            _ => None,
        }
    }

    pub fn type_name(&self) -> &'static str {
        match self {
            JsonValue::Null => "null",
            JsonValue::Bool(_) => "boolean",
            JsonValue::Integer(_) => "integer",
            JsonValue::String(_) => "string",
            JsonValue::Array(_) => "array",
            JsonValue::Object(_) => "object",
        }
    }

    /// 序列化为紧凑 JSON 文本。
    pub fn to_json_string(&self) -> String {
        let mut out = String::new();
        self.write_to(&mut out);
        out
    }

    fn write_to(&self, out: &mut String) {
        match self {
            JsonValue::Null => out.push_str("null"),
            JsonValue::Bool(true) => out.push_str("true"),
            JsonValue::Bool(false) => out.push_str("false"),
            JsonValue::Integer(value) => out.push_str(&value.to_string()),
            JsonValue::String(value) => push_quoted(out, value),
            JsonValue::Array(items) => {
                out.push('[');
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    item.write_to(out);
                }
                out.push(']');
            }
            JsonValue::Object(entries) => {
                out.push('{');
                for (index, (key, value)) in entries.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    push_quoted(out, key);
                    out.push(':');
                    value.write_to(out);
                }
                out.push('}');
            }
        }
    }
}

impl fmt::Display for JsonValue {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.to_json_string())
    }
}

/// 把字符串写成 JSON 字符串字面量。
pub fn push_quoted(out: &mut String, value: &str) {
    out.push(char::from(34));
    for ch in value.chars() {
        match ch {
            '"' => {
                out.push(char::from(92));
                out.push(char::from(34));
            }
            '/' => out.push('/'),
            _ if ch as u32 == 92 => {
                out.push(char::from(92));
                out.push(char::from(92));
            }
            _ if ch as u32 == 8 => {
                out.push(char::from(92));
                out.push('b');
            }
            _ if ch as u32 == 12 => {
                out.push(char::from(92));
                out.push('f');
            }
            _ if ch as u32 == 10 => {
                out.push(char::from(92));
                out.push('n');
            }
            _ if ch as u32 == 13 => {
                out.push(char::from(92));
                out.push('r');
            }
            _ if ch as u32 == 9 => {
                out.push(char::from(92));
                out.push('t');
            }
            _ if (ch as u32) < 0x20 => {
                out.push(char::from(92));
                out.push('u');
                out.push_str(&format!("{:04x}", ch as u32));
            }
            other => out.push(other),
        }
    }
    out.push(char::from(34));
}

/// JSON 解析错误。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JsonError {
    message: String,
    offset: usize,
}

impl JsonError {
    pub fn new(message: impl Into<String>, offset: usize) -> Self {
        Self {
            message: message.into(),
            offset,
        }
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    pub fn offset(&self) -> usize {
        self.offset
    }
}

impl fmt::Display for JsonError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "JSON 解析失败（字节 {}）：{}",
            self.offset, self.message
        )
    }
}

impl std::error::Error for JsonError {}

/// 解析一个完整 JSON 值（允许前后空白，不允许尾随内容）。
pub fn parse_json(input: &str) -> Result<JsonValue, JsonError> {
    let mut parser = Parser { input, pos: 0 };
    parser.skip_ws();
    let value = parser.parse_value(0)?;
    parser.skip_ws();
    if parser.pos != input.len() {
        return Err(JsonError::new("值之后存在多余内容", parser.pos));
    }
    Ok(value)
}

const MAX_DEPTH: usize = 64;

struct Parser<'a> {
    input: &'a str,
    pos: usize,
}

impl<'a> Parser<'a> {
    fn error<T>(&self, message: impl Into<String>) -> Result<T, JsonError> {
        Err(JsonError::new(message, self.pos))
    }

    fn peek(&self) -> Option<char> {
        self.input.get(self.pos..)?.chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += ch.len_utf8();
        Some(ch)
    }

    fn skip_ws(&mut self) {
        while let Some(ch) = self.peek() {
            if ch.is_whitespace() {
                self.bump();
            } else {
                break;
            }
        }
    }

    fn expect(&mut self, expected: char) -> Result<(), JsonError> {
        match self.bump() {
            Some(actual) if actual == expected => Ok(()),
            Some(actual) => self.error(format!("期望字符 {expected:?}，实际为 {actual:?}")),
            None => self.error(format!("输入提前结束，期望字符 {expected:?}")),
        }
    }

    fn parse_value(&mut self, depth: usize) -> Result<JsonValue, JsonError> {
        if depth > MAX_DEPTH {
            return self.error(format!("JSON 嵌套超过 {MAX_DEPTH} 层"));
        }
        match self.peek() {
            None => self.error("输入为空或提前结束"),
            Some('"') => self.parse_string().map(JsonValue::String),
            Some('{') => self.parse_object(depth),
            Some('[') => self.parse_array(depth),
            Some('t') => self.parse_literal("true", JsonValue::Bool(true)),
            Some('f') => self.parse_literal("false", JsonValue::Bool(false)),
            Some('n') => self.parse_literal("null", JsonValue::Null),
            Some(ch) if ch == '-' || ch.is_ascii_digit() => self.parse_integer(),
            Some(ch) => self.error(format!("非法 JSON 起始字符 {ch:?}")),
        }
    }

    fn parse_literal(&mut self, text: &str, value: JsonValue) -> Result<JsonValue, JsonError> {
        if self.input[self.pos..].starts_with(text) {
            self.pos += text.len();
            Ok(value)
        } else {
            self.error(format!("非法字面量，期望 {text}"))
        }
    }

    fn parse_integer(&mut self) -> Result<JsonValue, JsonError> {
        let start = self.pos;
        if self.peek() == Some('-') {
            self.bump();
        }
        let digits_start = self.pos;
        while let Some(ch) = self.peek() {
            if ch.is_ascii_digit() {
                self.bump();
            } else {
                break;
            }
        }
        if self.pos == digits_start {
            return self.error("数字缺少整数部分");
        }
        if let Some(ch) = self.peek() {
            if ch == '.' || ch == 'e' || ch == 'E' {
                return self.error("M0 只支持整数，浮点/指数请改用字符串或等 M1");
            }
        }
        let text = &self.input[start..self.pos];
        match text.parse::<i64>() {
            Ok(value) => Ok(JsonValue::Integer(value)),
            Err(_) => self.error("整数超出 i64 范围"),
        }
    }

    fn parse_string(&mut self) -> Result<String, JsonError> {
        self.expect('"')?;
        let mut out = String::new();
        loop {
            match self.bump() {
                None => return self.error("字符串未闭合"),
                Some('"') => return Ok(out),
                Some(ch) if ch as u32 == 92 => {
                    let escape = match self.bump() {
                        Some(value) => value,
                        None => return self.error("转义序列提前结束"),
                    };
                    match escape {
                        '"' => out.push(char::from(34)),
                        '/' => out.push('/'),
                        'b' => out.push(char::from(8)),
                        'f' => out.push(char::from(12)),
                        'n' => out.push(char::from(10)),
                        'r' => out.push(char::from(13)),
                        't' => out.push(char::from(9)),
                        _ if escape as u32 == 92 => out.push(char::from(92)),
                        'u' => {
                            let high = self.parse_hex4()?;
                            let code = if (0xD800..=0xDBFF).contains(&high) {
                                self.expect('\\')?;
                                self.expect('u')?;
                                let low = self.parse_hex4()?;
                                if !(0xDC00..=0xDFFF).contains(&low) {
                                    return self.error("UTF-16 代理项低半部分非法");
                                }
                                0x10000u32
                                    + (((high as u32) - 0xD800) << 10)
                                    + ((low as u32) - 0xDC00)
                            } else {
                                high as u32
                            };
                            match char::from_u32(code) {
                                Some(value) => out.push(value),
                                None => return self.error("非法的 Unicode 码点"),
                            }
                        }
                        other => {
                            return self.error(format!("未知转义序列 \\{other}"));
                        }
                    }
                }
                Some(ch) => {
                    if ch.is_control() {
                        return self.error("字符串里存在未转义的控制字符");
                    }
                    out.push(ch);
                }
            }
        }
    }

    fn parse_hex4(&mut self) -> Result<u16, JsonError> {
        let mut value: u16 = 0;
        for _ in 0..4 {
            let ch = match self.bump() {
                Some(value) => value,
                None => return self.error("\\u 转义提前结束"),
            };
            let digit = match ch.to_digit(16) {
                Some(value) => value as u16,
                None => return self.error("\\u 转义包含非十六进制字符"),
            };
            value = value * 16 + digit;
        }
        Ok(value)
    }

    fn parse_array(&mut self, depth: usize) -> Result<JsonValue, JsonError> {
        self.expect('[')?;
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(']') {
            self.bump();
            return Ok(JsonValue::Array(items));
        }
        loop {
            self.skip_ws();
            items.push(self.parse_value(depth + 1)?);
            self.skip_ws();
            match self.bump() {
                Some(',') => continue,
                Some(']') => return Ok(JsonValue::Array(items)),
                Some(other) => {
                    return self.error(format!("数组元素后期望 ',' 或 ']'，实际为 {other:?}"))
                }
                None => return self.error("数组未闭合"),
            }
        }
    }

    fn parse_object(&mut self, depth: usize) -> Result<JsonValue, JsonError> {
        self.expect('{')?;
        let mut entries: Vec<(String, JsonValue)> = Vec::new();
        self.skip_ws();
        if self.peek() == Some('}') {
            self.bump();
            return Ok(JsonValue::Object(entries));
        }
        loop {
            self.skip_ws();
            if self.peek() != Some('"') {
                return self.error("对象键必须是字符串");
            }
            let key = self.parse_string()?;
            self.skip_ws();
            self.expect(':')?;
            self.skip_ws();
            let value = self.parse_value(depth + 1)?;
            if entries.iter().any(|(existing, _)| existing == &key) {
                return self.error(format!("对象存在重复键 {key}"));
            }
            entries.push((key, value));
            self.skip_ws();
            match self.bump() {
                Some(',') => continue,
                Some('}') => return Ok(JsonValue::Object(entries)),
                Some(other) => {
                    return self.error(format!("对象字段后期望 ',' 或 '}}'，实际为 {other:?}"))
                }
                None => return self.error("对象未闭合"),
            }
        }
    }
}
