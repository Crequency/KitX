//! 扁平 JSON 编解码（M0 临时传输表示）。
//!
//! 只支持 `{"键": 标量, ...}` 形式的扁平对象：字符串、整数、布尔、null。
//! 不支持嵌套对象、数组与浮点数 —— 这些留给 M1 的正式 IDL 与绑定生成。
//!
//! 只依赖标准库，因此离线环境也能构建与测试。

use crate::{Params, Value};

/// 载荷解析失败的位置与原因。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseError {
    /// 字符下标（不是字节下标）。
    pub position: usize,
    pub message: String,
}

impl ParseError {
    pub(crate) fn new(position: usize, message: impl Into<String>) -> Self {
        Self {
            position,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "非法载荷（字符下标 {}）：{}",
            self.position, self.message
        )
    }
}

impl std::error::Error for ParseError {}

/// 解析扁平 JSON 对象。
pub fn parse_flat_object(input: &str) -> Result<Params, ParseError> {
    Parser::new(input).parse_params()
}
/// 把 `value` 作为带引号的 JSON 字符串追加到 `out`。
pub fn push_quoted(out: &mut String, value: &str) {
    out.push('"');
    for character in value.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other if (other as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", other as u32));
            }
            other => out.push(other),
        }
    }
    out.push('"');
}

struct Parser {
    characters: Vec<char>,
    position: usize,
}

impl Parser {
    fn new(input: &str) -> Self {
        Self {
            characters: input.chars().collect(),
            position: 0,
        }
    }

    fn peek(&self) -> Option<char> {
        self.characters.get(self.position).copied()
    }

    fn advance(&mut self) -> Option<char> {
        let current = self.peek();
        if current.is_some() {
            self.position += 1;
        }
        current
    }

    fn skip_whitespace(&mut self) {
        while matches!(self.peek(), Some(character) if character.is_whitespace()) {
            self.position += 1;
        }
    }

    fn error<T>(&self, message: impl Into<String>) -> Result<T, ParseError> {
        Err(ParseError::new(self.position, message))
    }

    fn expect(&mut self, expected: char) -> Result<(), ParseError> {
        match self.advance() {
            Some(found) if found == expected => Ok(()),
            Some(found) => self.error(format!("期望 '{expected}'，实际是 '{found}'")),
            None => self.error(format!("期望 '{expected}'，实际已到输入末尾")),
        }
    }

    fn parse_params(&mut self) -> Result<Params, ParseError> {
        self.skip_whitespace();
        self.expect('{')?;
        let mut params = Params::new();
        self.skip_whitespace();
        if self.peek() == Some('}') {
            self.position += 1;
            self.skip_whitespace();
            return self.finish(params);
        }
        loop {
            self.skip_whitespace();
            let key = self.parse_string()?;
            self.skip_whitespace();
            self.expect(':')?;
            self.skip_whitespace();
            let value = self.parse_scalar()?;
            if params.contains(&key) {
                return self.error(format!("重复的键：{key}"));
            }
            params.push(&key, value);
            self.skip_whitespace();
            match self.advance() {
                Some(',') => continue,
                Some('}') => break,
                Some(found) => {
                    return self.error(format!("期望 ',' 或 '}}'，实际是 '{found}'"));
                }
                None => return self.error("期望 ',' 或 '}'，实际已到输入末尾"),
            }
        }
        self.skip_whitespace();
        self.finish(params)
    }

    fn finish(&mut self, params: Params) -> Result<Params, ParseError> {
        if self.peek().is_some() {
            return self.error("对象之后还有多余字符");
        }
        Ok(params)
    }

    fn parse_string(&mut self) -> Result<String, ParseError> {
        self.expect('"')?;
        let mut out = String::new();
        loop {
            match self.advance() {
                None => return self.error("字符串没有闭合"),
                Some('"') => return Ok(out),
                Some('\\') => {
                    let escaped = self.parse_escape()?;
                    out.push(escaped);
                }
                Some(character) => out.push(character),
            }
        }
    }

    fn parse_escape(&mut self) -> Result<char, ParseError> {
        match self.advance() {
            Some('"') => Ok('"'),
            Some('\\') => Ok('\\'),
            Some('/') => Ok('/'),
            Some('b') => Ok('\u{8}'),
            Some('f') => Ok('\u{c}'),
            Some('n') => Ok('\n'),
            Some('r') => Ok('\r'),
            Some('t') => Ok('\t'),
            Some('u') => self.parse_unicode_escape(),
            Some(other) => self.error(format!("非法转义：\\{other}")),
            None => self.error("转义没有完成"),
        }
    }

    fn parse_unicode_escape(&mut self) -> Result<char, ParseError> {
        let high = self.parse_hex4()?;
        if (0xD800..=0xDBFF).contains(&high) {
            self.expect('\\')?;
            self.expect('u')?;
            let low = self.parse_hex4()?;
            if !(0xDC00..=0xDFFF).contains(&low) {
                return self.error("代理对不完整");
            }
            let code_point = 0x10000 + ((high - 0xD800) << 10) + (low - 0xDC00);
            return match char::from_u32(code_point) {
                Some(character) => Ok(character),
                None => self.error("非法码点"),
            };
        }
        if (0xDC00..=0xDFFF).contains(&high) {
            return self.error("出现了孤立的低位代理");
        }
        match char::from_u32(high) {
            Some(character) => Ok(character),
            None => self.error("非法码点"),
        }
    }

    fn parse_hex4(&mut self) -> Result<u32, ParseError> {
        let mut value: u32 = 0;
        for _ in 0..4 {
            match self.advance() {
                Some(character) => match character.to_digit(16) {
                    Some(digit) => value = value * 16 + digit,
                    None => return self.error(format!("非法十六进制字符：{character}")),
                },
                None => return self.error("Unicode 转义没有完成"),
            }
        }
        Ok(value)
    }

    fn parse_scalar(&mut self) -> Result<Value, ParseError> {
        match self.peek() {
            Some('"') => {
                let text = self.parse_string()?;
                Ok(Value::String(text))
            }
            Some('t') => {
                self.expect_keyword("true")?;
                Ok(Value::Bool(true))
            }
            Some('f') => {
                self.expect_keyword("false")?;
                Ok(Value::Bool(false))
            }
            Some('n') => {
                self.expect_keyword("null")?;
                Ok(Value::Null)
            }
            Some(character) if character == '-' || character.is_ascii_digit() => {
                self.parse_integer()
            }
            Some(character) => self.error(format!("期望标量值，实际是 '{character}'")),
            None => self.error("期望标量值，实际已到输入末尾"),
        }
    }

    fn expect_keyword(&mut self, keyword: &str) -> Result<(), ParseError> {
        for expected in keyword.chars() {
            match self.advance() {
                Some(found) if found == expected => {}
                _ => return self.error(format!("期望关键字 {keyword}")),
            }
        }
        Ok(())
    }

    fn parse_integer(&mut self) -> Result<Value, ParseError> {
        let start = self.position;
        if self.peek() == Some('-') {
            self.position += 1;
        }
        while matches!(self.peek(), Some(character) if character.is_ascii_digit()) {
            self.position += 1;
        }
        if self.position == start {
            return self.error("期望整数");
        }
        let text: String = self.characters[start..self.position].iter().collect();
        match text.parse::<i64>() {
            Ok(number) => Ok(Value::Integer(number)),
            Err(_) => Err(ParseError::new(
                start,
                format!("只支持 i64 范围内的整数：{text}"),
            )),
        }
    }
}
