//! 严格 JSON 解析 / 序列化（零依赖）。
//!
//! - 保留对象键的插入顺序；解析时检测重复键。
//! - 数值保留原始字面量（Number.raw），供 KTM 的形态/范围检查与 KCJ 规范化使用。
//! - 解析只接受 RFC 8259 JSON：不允许注释、尾随逗号、前导零、+1、NaN。
//! - 孤立代理项、未转义控制字符、BOM 一律拒绝。
//! - 嵌套深度超过 32 记为 Limit（映射为 invalid_argument / limit_exceeded）。

use std::collections::HashSet;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Number {
    /// 原始 JSON 数字字面量（已通过 RFC 8259 语法检查）。
    pub raw: String,
}

impl Number {
    pub fn new(raw: impl Into<String>) -> Self {
        Number { raw: raw.into() }
    }

    /// 是否为纯整数字面量（没有小数点、没有指数）。
    pub fn is_integer_form(&self) -> bool {
        !self
            .raw
            .bytes()
            .any(|b| b == b'.' || b == b'e' || b == b'E')
    }

    /// -0 / -0.0 / -0e3 这类负零字面量。
    pub fn is_negative_zero(&self) -> bool {
        self.raw.starts_with('-') && !self.raw.bytes().any(|b| (b'1'..=b'9').contains(&b))
    }

    pub fn as_i128(&self) -> Option<i128> {
        if !self.is_integer_form() {
            return None;
        }
        self.raw.parse::<i128>().ok()
    }

    pub fn as_i64(&self) -> Option<i64> {
        if !self.is_integer_form() {
            return None;
        }
        self.raw.parse::<i64>().ok()
    }

    pub fn as_f64(&self) -> Option<f64> {
        self.raw.parse::<f64>().ok()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum JsonValue {
    Null,
    Bool(bool),
    Number(Number),
    String(String),
    Array(Vec<JsonValue>),
    Object(Vec<(String, JsonValue)>),
}

impl JsonValue {
    pub fn string(s: impl Into<String>) -> Self {
        JsonValue::String(s.into())
    }

    pub fn bool_value(b: bool) -> Self {
        JsonValue::Bool(b)
    }

    pub fn lookup(&self, key: &str) -> Option<&JsonValue> {
        if let JsonValue::Object(pairs) = self {
            for (k, v) in pairs {
                if k == key {
                    return Some(v);
                }
            }
        }
        None
    }

    pub fn has(&self, key: &str) -> bool {
        self.lookup(key).is_some()
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            JsonValue::String(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            JsonValue::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_number(&self) -> Option<&Number> {
        match self {
            JsonValue::Number(n) => Some(n),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&Vec<JsonValue>> {
        match self {
            JsonValue::Array(a) => Some(a),
            _ => None,
        }
    }

    pub fn as_object(&self) -> Option<&Vec<(String, JsonValue)>> {
        match self {
            JsonValue::Object(o) => Some(o),
            _ => None,
        }
    }

    pub fn is_null(&self) -> bool {
        matches!(self, JsonValue::Null)
    }

    pub fn is_object(&self) -> bool {
        matches!(self, JsonValue::Object(_))
    }

    pub fn type_name(&self) -> &'static str {
        match self {
            JsonValue::Null => "null",
            JsonValue::Bool(_) => "boolean",
            JsonValue::Number(_) => "number",
            JsonValue::String(_) => "string",
            JsonValue::Array(_) => "array",
            JsonValue::Object(_) => "object",
        }
    }

    /// 纯整数字面量 -> i128；小数/指数形态返回 None。
    pub fn as_integer(&self) -> Option<i128> {
        match self {
            JsonValue::Number(n) => n.as_i128(),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ParseError {
    Syntax(String),
    DuplicateKey(String),
    Limit(String),
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ParseError::Syntax(m) => write!(f, "syntax error: {}", m),
            ParseError::DuplicateKey(k) => write!(f, "duplicate key: {}", k),
            ParseError::Limit(what) => write!(f, "limit exceeded: {}", what),
        }
    }
}

impl ParseError {
    pub fn to_kitx_error(&self) -> crate::error::KitxError {
        match self {
            ParseError::Syntax(m) => crate::error::KitxError::protocol("protocol.error", m.clone()),
            ParseError::DuplicateKey(k) => crate::error::KitxError::protocol(
                "protocol.duplicate_key",
                format!("duplicate object key: {}", k),
            ),
            ParseError::Limit(what) => crate::error::KitxError::invalid(
                "limit_exceeded",
                format!("limit exceeded: {}", what),
            ),
        }
    }
}

pub const MAX_DEPTH: usize = 32;

struct Parser {
    chars: Vec<char>,
    pos: usize,
}

pub fn parse_json(text: &str) -> Result<JsonValue, ParseError> {
    if text.starts_with('\u{feff}') {
        return Err(ParseError::Syntax("UTF-8 BOM is not allowed".to_string()));
    }
    let chars: Vec<char> = text.chars().collect();
    let mut p = Parser { chars, pos: 0 };
    p.skip_ws();
    let v = p.parse_value(0)?;
    p.skip_ws();
    if p.pos != p.chars.len() {
        return Err(ParseError::Syntax(
            "trailing content after JSON value".to_string(),
        ));
    }
    Ok(v)
}

impl Parser {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn next(&mut self) -> Option<char> {
        let c = self.chars.get(self.pos).copied();
        if c.is_some() {
            self.pos += 1;
        }
        c
    }

    fn skip_ws(&mut self) {
        while let Some(c) = self.peek() {
            if c == ' ' || c == '\t' || c == '\n' || c == '\r' {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn expect_literal(&mut self, lit: &str) -> Result<(), ParseError> {
        for expected in lit.chars() {
            if self.next() != Some(expected) {
                return Err(ParseError::Syntax(format!(
                    "invalid literal, expected {}",
                    lit
                )));
            }
        }
        Ok(())
    }

    fn parse_value(&mut self, depth: usize) -> Result<JsonValue, ParseError> {
        if depth > MAX_DEPTH {
            return Err(ParseError::Limit("depth".to_string()));
        }
        self.skip_ws();
        match self.peek() {
            None => Err(ParseError::Syntax("unexpected end of input".to_string())),
            Some('{') => self.parse_object(depth),
            Some('[') => self.parse_array(depth),
            Some('"') => {
                let s = self.parse_string()?;
                Ok(JsonValue::String(s))
            }
            Some('t') => {
                self.expect_literal("true")?;
                Ok(JsonValue::Bool(true))
            }
            Some('f') => {
                self.expect_literal("false")?;
                Ok(JsonValue::Bool(false))
            }
            Some('n') => {
                self.expect_literal("null")?;
                Ok(JsonValue::Null)
            }
            Some(c) if c == '-' || c.is_ascii_digit() => {
                let n = self.parse_number()?;
                Ok(JsonValue::Number(n))
            }
            Some(c) => Err(ParseError::Syntax(format!("unexpected character: {}", c))),
        }
    }

    fn parse_object(&mut self, depth: usize) -> Result<JsonValue, ParseError> {
        self.pos += 1; // '{'
        let mut pairs: Vec<(String, JsonValue)> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        self.skip_ws();
        if self.peek() == Some('}') {
            self.pos += 1;
            return Ok(JsonValue::Object(pairs));
        }
        loop {
            self.skip_ws();
            if self.peek() != Some('"') {
                return Err(ParseError::Syntax("expected object key string".to_string()));
            }
            let key = self.parse_string()?;
            if !seen.insert(key.clone()) {
                return Err(ParseError::DuplicateKey(key));
            }
            self.skip_ws();
            if self.peek() != Some(':') {
                return Err(ParseError::Syntax("expected ':'".to_string()));
            }
            self.pos += 1;
            let val = self.parse_value(depth + 1)?;
            pairs.push((key, val));
            self.skip_ws();
            match self.peek() {
                Some(',') => {
                    self.pos += 1;
                }
                Some('}') => {
                    self.pos += 1;
                    break;
                }
                _ => return Err(ParseError::Syntax("expected ',' or '}'".to_string())),
            }
        }
        Ok(JsonValue::Object(pairs))
    }

    fn parse_array(&mut self, depth: usize) -> Result<JsonValue, ParseError> {
        self.pos += 1; // '['
        let mut items: Vec<JsonValue> = Vec::new();
        self.skip_ws();
        if self.peek() == Some(']') {
            self.pos += 1;
            return Ok(JsonValue::Array(items));
        }
        loop {
            let v = self.parse_value(depth + 1)?;
            items.push(v);
            self.skip_ws();
            match self.peek() {
                Some(',') => {
                    self.pos += 1;
                }
                Some(']') => {
                    self.pos += 1;
                    break;
                }
                _ => return Err(ParseError::Syntax("expected ',' or ']'".to_string())),
            }
        }
        Ok(JsonValue::Array(items))
    }

    fn parse_hex4(&mut self) -> Result<u16, ParseError> {
        let mut v: u16 = 0;
        for _ in 0..4 {
            let c = self
                .next()
                .ok_or_else(|| ParseError::Syntax("truncated \\u escape".to_string()))?;
            let d = c
                .to_digit(16)
                .ok_or_else(|| ParseError::Syntax("invalid hex digit in \\u escape".to_string()))?;
            v = (v << 4) | (d as u16);
        }
        Ok(v)
    }

    fn parse_string(&mut self) -> Result<String, ParseError> {
        self.pos += 1; // opening quote
        let mut out = String::new();
        loop {
            let c = match self.next() {
                Some(c) => c,
                None => return Err(ParseError::Syntax("unterminated string".to_string())),
            };
            match c {
                '"' => return Ok(out),
                '\\' => {
                    let e = match self.next() {
                        Some(e) => e,
                        None => return Err(ParseError::Syntax("truncated escape".to_string())),
                    };
                    match e {
                        '"' => out.push('"'),
                        '\\' => out.push('\\'),
                        '/' => out.push('/'),
                        'b' => out.push('\u{0008}'),
                        'f' => out.push('\u{000c}'),
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        'u' => {
                            let u = self.parse_hex4()?;
                            if (0xD800..=0xDBFF).contains(&u) {
                                if self.next() != Some('\\') || self.next() != Some('u') {
                                    return Err(ParseError::Syntax(
                                        "lone high surrogate".to_string(),
                                    ));
                                }
                                let lo = self.parse_hex4()?;
                                if !(0xDC00..=0xDFFF).contains(&lo) {
                                    return Err(ParseError::Syntax(
                                        "invalid low surrogate".to_string(),
                                    ));
                                }
                                let cp = 0x10000u32
                                    + (((u as u32) - 0xD800) << 10)
                                    + ((lo as u32) - 0xDC00);
                                match char::from_u32(cp) {
                                    Some(ch) => out.push(ch),
                                    None => {
                                        return Err(ParseError::Syntax(
                                            "invalid surrogate pair".to_string(),
                                        ))
                                    }
                                }
                            } else if (0xDC00..=0xDFFF).contains(&u) {
                                return Err(ParseError::Syntax("lone low surrogate".to_string()));
                            } else {
                                match char::from_u32(u as u32) {
                                    Some(ch) => out.push(ch),
                                    None => {
                                        return Err(ParseError::Syntax(
                                            "invalid unicode escape".to_string(),
                                        ))
                                    }
                                }
                            }
                        }
                        other => {
                            return Err(ParseError::Syntax(format!("invalid escape: \\{}", other)))
                        }
                    }
                }
                c if (c as u32) < 0x20 => {
                    return Err(ParseError::Syntax(
                        "unescaped control character in string".to_string(),
                    ));
                }
                c => out.push(c),
            }
        }
    }

    fn parse_number(&mut self) -> Result<Number, ParseError> {
        let start = self.pos;
        if self.peek() == Some('-') {
            self.pos += 1;
        }
        match self.peek() {
            Some('0') => {
                self.pos += 1;
            }
            Some(c) if ('1'..='9').contains(&c) => {
                while matches!(self.peek(), Some(d) if d.is_ascii_digit()) {
                    self.pos += 1;
                }
            }
            _ => return Err(ParseError::Syntax("invalid number".to_string())),
        }
        if self.peek() == Some('.') {
            self.pos += 1;
            if !matches!(self.peek(), Some(d) if d.is_ascii_digit()) {
                return Err(ParseError::Syntax("invalid fraction".to_string()));
            }
            while matches!(self.peek(), Some(d) if d.is_ascii_digit()) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some('e') | Some('E')) {
            self.pos += 1;
            if matches!(self.peek(), Some('+') | Some('-')) {
                self.pos += 1;
            }
            if !matches!(self.peek(), Some(d) if d.is_ascii_digit()) {
                return Err(ParseError::Syntax("invalid exponent".to_string()));
            }
            while matches!(self.peek(), Some(d) if d.is_ascii_digit()) {
                self.pos += 1;
            }
        }
        let raw: String = self.chars[start..self.pos].iter().collect();
        Ok(Number { raw })
    }
}

/// 普通（非规范）紧凑 JSON 文本：保留对象插入顺序，标准转义。
pub fn to_json_string(v: &JsonValue) -> String {
    let mut out = String::new();
    write_json(v, &mut out);
    out
}

pub fn write_json(v: &JsonValue, out: &mut String) {
    match v {
        JsonValue::Null => out.push_str("null"),
        JsonValue::Bool(true) => out.push_str("true"),
        JsonValue::Bool(false) => out.push_str("false"),
        JsonValue::Number(n) => out.push_str(&n.raw),
        JsonValue::String(s) => write_json_string(s, out),
        JsonValue::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_json(item, out);
            }
            out.push(']');
        }
        JsonValue::Object(pairs) => {
            out.push('{');
            for (i, (k, val)) in pairs.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_json_string(k, out);
                out.push(':');
                write_json(val, out);
            }
            out.push('}');
        }
    }
}

/// 通用 JSON 字符串转义（非 ASCII 原样输出；控制字符用短转义或 \\u00xx 小写）。
pub fn write_json_string(s: &str, out: &mut String) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str("\\u00");
                let hi = ((c as u32) >> 4) & 0xF;
                let lo = (c as u32) & 0xF;
                out.push(char::from_digit(hi, 16).unwrap_or('0'));
                out.push(char::from_digit(lo, 16).unwrap_or('0'));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}
