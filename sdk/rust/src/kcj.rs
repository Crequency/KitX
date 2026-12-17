//! KCJ（KitX Canonical JSON）= RFC 8785 (JCS) + KitX 限制（spec/03 §4）。
//!
//! - 对象键按 UTF-16 码元升序；
//! - 字符串：\" \\ \b \t \n \f \r 用短转义，其余控制字符用 \u00xx 小写；非 ASCII 原样 UTF-8；
//! - 整数：纯十进制字面量原样输出（-0 -> 0）；
//! - 浮点：按 ECMAScript Number::toString 规则的最短往返十进制。

use crate::error::KitxError;
use crate::json::{self, JsonValue, Number};
use crate::sha256;

pub fn canonicalize(value: &JsonValue) -> Result<String, KitxError> {
    let mut out = String::new();
    write_canonical(value, &mut out)?;
    Ok(out)
}

fn write_canonical(value: &JsonValue, out: &mut String) -> Result<(), KitxError> {
    match value {
        JsonValue::Null => out.push_str("null"),
        JsonValue::Bool(true) => out.push_str("true"),
        JsonValue::Bool(false) => out.push_str("false"),
        JsonValue::Number(n) => write_canonical_number(n, out)?,
        JsonValue::String(s) => json::write_json_string(s, out),
        JsonValue::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_canonical(item, out)?;
            }
            out.push(']');
        }
        JsonValue::Object(pairs) => {
            let mut order: Vec<usize> = (0..pairs.len()).collect();
            order.sort_by(|&a, &b| pairs[a].0.encode_utf16().cmp(pairs[b].0.encode_utf16()));
            out.push('{');
            for (i, idx) in order.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                let (k, val) = &pairs[*idx];
                json::write_json_string(k, out);
                out.push(':');
                write_canonical(val, out)?;
            }
            out.push('}');
        }
    }
    Ok(())
}

fn write_canonical_number(n: &Number, out: &mut String) -> Result<(), KitxError> {
    let raw = &n.raw;
    let has_frac_or_exp = raw.bytes().any(|b| b == b'.' || b == b'e' || b == b'E');
    if !has_frac_or_exp {
        if raw == "-0" {
            out.push('0');
        } else {
            out.push_str(raw);
        }
        return Ok(());
    }
    let v: f64 = raw
        .parse::<f64>()
        .map_err(|_| KitxError::type_mismatch("invalid number literal"))?;
    out.push_str(&format_f64_es6(v)?);
    Ok(())
}

/// ECMAScript Number::toString / RFC 8785 §3.2.2.3。
pub fn format_f64_es6(v: f64) -> Result<String, KitxError> {
    if !v.is_finite() {
        return Err(KitxError::out_of_range("number is not finite"));
    }
    if v == 0.0 {
        return Ok("0".to_string());
    }
    let sign = if v < 0.0 { "-" } else { "" };
    let s = format!("{:e}", v.abs());
    let epos = match s.find('e') {
        Some(p) => p,
        None => return Err(KitxError::internal("unexpected float format")),
    };
    let mant = &s[..epos];
    let exp: i32 = s[epos + 1..]
        .parse::<i32>()
        .map_err(|_| KitxError::internal("unexpected float exponent"))?;
    let mut digits: String = mant.chars().filter(|c| *c != '.').collect();
    while digits.len() > 1 && digits.ends_with('0') {
        digits.pop();
    }
    let k = digits.len() as i32;
    let n = exp + 1;
    let mut out = String::from(sign);
    if k <= n && n <= 21 {
        out.push_str(&digits);
        for _ in 0..(n - k) {
            out.push('0');
        }
    } else if 0 < n && n <= 21 {
        let nn = n as usize;
        out.push_str(&digits[..nn]);
        out.push('.');
        out.push_str(&digits[nn..]);
    } else if -6 < n && n <= 0 {
        out.push_str("0.");
        for _ in 0..(-n) {
            out.push('0');
        }
        out.push_str(&digits);
    } else if k == 1 {
        out.push_str(&digits);
        out.push('e');
        if n - 1 >= 0 {
            out.push('+');
        } else {
            out.push('-');
        }
        out.push_str(&(n - 1).abs().to_string());
    } else {
        out.push_str(&digits[..1]);
        out.push('.');
        out.push_str(&digits[1..]);
        out.push('e');
        if n - 1 >= 0 {
            out.push('+');
        } else {
            out.push('-');
        }
        out.push_str(&(n - 1).abs().to_string());
    }
    Ok(out)
}

/// digest(文档) = "sha256:" || hex(SHA-256(UTF8(KCJ(文档去掉顶层 digest)))).
pub fn document_digest(value: &JsonValue) -> Result<String, KitxError> {
    let stripped: JsonValue = match value {
        JsonValue::Object(pairs) => JsonValue::Object(
            pairs
                .iter()
                .filter(|(k, _)| k != "digest")
                .cloned()
                .collect(),
        ),
        other => other.clone(),
    };
    let canon = canonicalize(&stripped)?;
    Ok(format!("sha256:{}", sha256::sha256_hex(canon.as_bytes())))
}

/// 对任意已规范化的 KCJ 文本求摘要。
pub fn digest_canonical(canonical: &str) -> String {
    format!("sha256:{}", sha256::sha256_hex(canonical.as_bytes()))
}
