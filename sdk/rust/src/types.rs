//! KTM 类型表达式校验与值校验（spec/02、spec/03、spec/11 §5）。

use crate::datetime;
use crate::error::KitxError;
use crate::json::JsonValue;
use crate::regex_lite;
use crate::resource_ref;

pub const MAX_TYPE_DEPTH: usize = 32;

/// 命名类型表：契约文档的 types[] 或内建 kitx.core.*。
#[derive(Debug, Clone, Default)]
pub struct TypeEnv {
    pub named: Vec<(String, JsonValue)>,
}

impl TypeEnv {
    pub fn new() -> Self {
        TypeEnv { named: Vec::new() }
    }

    pub fn with_named(named: Vec<(String, JsonValue)>) -> Self {
        TypeEnv { named }
    }

    pub fn lookup(&self, name: &str) -> Option<&JsonValue> {
        for (n, t) in self.named.iter() {
            if n == name {
                return Some(t);
            }
        }
        None
    }
}

const PRIMITIVES: &[&str] = &[
    "Bool", "Int32", "Int64", "UInt32", "UInt64", "Float32", "Float64", "Decimal", "String",
    "Bytes", "DateTime", "Duration", "Uuid", "Url", "FsPath", "Json",
];

/// 递归查找保留类型（stream / handle / result）。用于 contract 的“保留类型先于 schema”扫描。
pub fn find_reserved_kind(v: &JsonValue) -> Option<String> {
    match v {
        JsonValue::Object(pairs) => {
            if let Some(k) = v.lookup("kind").and_then(|x| x.as_str()) {
                if k == "stream" || k == "handle" || k == "result" {
                    return Some(k.to_string());
                }
            }
            for (_, val) in pairs.iter() {
                if let Some(k) = find_reserved_kind(val) {
                    return Some(k);
                }
            }
            None
        }
        JsonValue::Array(items) => {
            for val in items.iter() {
                if let Some(k) = find_reserved_kind(val) {
                    return Some(k);
                }
            }
            None
        }
        _ => None,
    }
}

fn check_allowed_keys(v: &JsonValue, allowed: &[&str]) -> Result<(), KitxError> {
    if let Some(pairs) = v.as_object() {
        for (k, _) in pairs.iter() {
            if !allowed.contains(&k.as_str()) {
                return Err(KitxError::unknown_field(k));
            }
        }
    }
    Ok(())
}

fn require_string<'a>(v: &'a JsonValue, key: &str) -> Result<&'a str, KitxError> {
    match v.lookup(key) {
        None => Err(KitxError::missing(key)),
        Some(x) => x
            .as_str()
            .ok_or_else(|| KitxError::type_mismatch(format!("{} must be a string", key))),
    }
}

fn require_bool_field(v: &JsonValue, key: &str) -> Result<bool, KitxError> {
    match v.lookup(key) {
        None => Err(KitxError::missing(key)),
        Some(x) => x
            .as_bool()
            .ok_or_else(|| KitxError::type_mismatch(format!("{} must be a boolean", key))),
    }
}

fn check_int_field(v: &JsonValue, key: &str, min: i128, max: i128) -> Result<(), KitxError> {
    if let Some(x) = v.lookup(key) {
        let val = match x.as_integer() {
            Some(n) => n,
            None => {
                return Err(KitxError::type_mismatch(format!(
                    "{} must be an integer",
                    key
                )))
            }
        };
        if val < min || val > max {
            return Err(KitxError::out_of_range(format!("{} out of range", key)));
        }
    }
    Ok(())
}

/// 类型表达式（kitx-type.schema.json）的元校验。
pub fn validate_type_expr(t: &JsonValue) -> Result<(), KitxError> {
    validate_type_expr_depth(t, 0)
}

fn validate_type_expr_depth(t: &JsonValue, depth: usize) -> Result<(), KitxError> {
    if depth > MAX_TYPE_DEPTH {
        return Err(KitxError::invalid(
            "limit_exceeded",
            "type expression nesting exceeds 32",
        ));
    }
    if t.as_object().is_none() {
        return Err(KitxError::type_mismatch(
            "type expression must be an object",
        ));
    }
    let kind = match t.lookup("kind").and_then(|v| v.as_str()) {
        Some(k) => k,
        None => return Err(KitxError::missing("kind")),
    };
    match kind {
        "stream" | "handle" | "result" => Err(KitxError::new(
            "version_not_supported",
            Some(match kind {
                "stream" => "stream_not_supported",
                "handle" => "handle_not_supported",
                _ => "result_not_supported",
            }),
            format!("reserved type kind: {}", kind),
        )),
        "primitive" => {
            check_allowed_keys(t, &["kind", "name", "description", "constraints"])?;
            let name = require_string(t, "name")?;
            if !PRIMITIVES.contains(&name) {
                return Err(KitxError::type_mismatch(format!(
                    "unknown primitive: {}",
                    name
                )));
            }
            if let Some(d) = t.lookup("description") {
                if d.as_str().is_none() {
                    return Err(KitxError::type_mismatch("description must be a string"));
                }
            }
            if let Some(c) = t.lookup("constraints") {
                if c.as_object().is_none() {
                    return Err(KitxError::type_mismatch("constraints must be an object"));
                }
                check_int_field(c, "minLength", 0, i128::MAX)?;
                check_int_field(c, "maxLength", 0, i128::MAX)?;
                check_int_field(c, "minSize", 0, i128::MAX)?;
                check_int_field(c, "maxSize", 0, i128::MAX)?;
                check_int_field(c, "scale", 0, 18)?;
                check_int_field(c, "precision", 1, 38)?;
            }
            Ok(())
        }
        "list" => {
            check_allowed_keys(t, &["kind", "items", "description", "constraints"])?;
            let items = t
                .lookup("items")
                .ok_or_else(|| KitxError::missing("items"))?;
            validate_type_expr_depth(items, depth + 1)?;
            if let Some(c) = t.lookup("constraints") {
                if c.as_object().is_none() {
                    return Err(KitxError::type_mismatch("constraints must be an object"));
                }
                check_int_field(c, "minItems", 0, i128::MAX)?;
                check_int_field(c, "maxItems", 0, 4096)?;
            }
            Ok(())
        }
        "map" => {
            check_allowed_keys(t, &["kind", "values", "description", "constraints"])?;
            let values = t
                .lookup("values")
                .ok_or_else(|| KitxError::missing("values"))?;
            validate_type_expr_depth(values, depth + 1)?;
            if let Some(c) = t.lookup("constraints") {
                if c.as_object().is_none() {
                    return Err(KitxError::type_mismatch("constraints must be an object"));
                }
                check_int_field(c, "maxEntries", 0, 1024)?;
            }
            Ok(())
        }
        "optional" => {
            check_allowed_keys(t, &["kind", "inner", "description"])?;
            let inner = t
                .lookup("inner")
                .ok_or_else(|| KitxError::missing("inner"))?;
            if inner.lookup("kind").and_then(|v| v.as_str()) == Some("optional") {
                return Err(KitxError::type_mismatch(
                    "optional.inner must not be optional",
                ));
            }
            validate_type_expr_depth(inner, depth + 1)
        }
        "record" => {
            check_allowed_keys(t, &["kind", "fields", "closed", "description"])?;
            let fields = match t.lookup("fields").and_then(|v| v.as_array()) {
                Some(f) => f,
                None => return Err(KitxError::missing("fields")),
            };
            if fields.is_empty() || fields.len() > 256 {
                return Err(KitxError::invalid(
                    "limit_exceeded",
                    "record must have 1..=256 fields",
                ));
            }
            if let Some(c) = t.lookup("closed") {
                if c.as_bool().is_none() {
                    return Err(KitxError::type_mismatch("closed must be a boolean"));
                }
            }
            let mut names: Vec<String> = Vec::new();
            for f in fields.iter() {
                if f.as_object().is_none() {
                    return Err(KitxError::type_mismatch("record field must be an object"));
                }
                check_allowed_keys(f, &["name", "type", "required", "description", "default"])?;
                let fname = require_string(f, "name")?;
                if !regex_lite::is_match("^[a-z][a-zA-Z0-9]{0,63}$", fname) {
                    return Err(KitxError::type_mismatch(format!(
                        "invalid field name: {}",
                        fname
                    )));
                }
                if names.iter().any(|n| n == fname) {
                    return Err(KitxError::type_mismatch(format!(
                        "duplicate field name: {}",
                        fname
                    )));
                }
                names.push(fname.to_string());
                let req = require_bool_field(f, "required")?;
                let ft = f.lookup("type").ok_or_else(|| KitxError::missing("type"))?;
                validate_type_expr_depth(ft, depth + 1)?;
                if !req && ft.lookup("kind").and_then(|v| v.as_str()) != Some("optional") {
                    return Err(KitxError::type_mismatch(
                        "required=false fields must be wrapped in optional",
                    ));
                }
                if let Some(d) = f.lookup("description") {
                    if d.as_str().is_none() {
                        return Err(KitxError::type_mismatch("description must be a string"));
                    }
                }
            }
            Ok(())
        }
        "enum" => {
            check_allowed_keys(t, &["kind", "values", "description"])?;
            let values = match t.lookup("values").and_then(|v| v.as_array()) {
                Some(v) => v,
                None => return Err(KitxError::missing("values")),
            };
            if values.is_empty() {
                return Err(KitxError::type_mismatch("enum.values must not be empty"));
            }
            let mut seen: Vec<String> = Vec::new();
            for val in values.iter() {
                let s = match val.as_str() {
                    Some(s) => s,
                    None => return Err(KitxError::type_mismatch("enum value must be a string")),
                };
                if !regex_lite::is_match("^[a-z][a-z0-9_]{0,63}$", s) {
                    return Err(KitxError::type_mismatch("invalid enum value"));
                }
                if seen.iter().any(|x| x == s) {
                    return Err(KitxError::type_mismatch("duplicate enum value"));
                }
                seen.push(s.to_string());
            }
            Ok(())
        }
        "union" => {
            check_allowed_keys(t, &["kind", "tag", "variants", "description"])?;
            if let Some(tag) = t.lookup("tag") {
                let s = tag
                    .as_str()
                    .ok_or_else(|| KitxError::type_mismatch("tag must be a string"))?;
                if !regex_lite::is_match("^[a-z][a-zA-Z0-9]{0,63}$", s) {
                    return Err(KitxError::type_mismatch("invalid union tag field name"));
                }
            }
            let variants = match t.lookup("variants").and_then(|v| v.as_array()) {
                Some(v) => v,
                None => return Err(KitxError::missing("variants")),
            };
            if variants.len() < 2 {
                return Err(KitxError::type_mismatch(
                    "union requires at least 2 variants",
                ));
            }
            let mut tags: Vec<String> = Vec::new();
            for var in variants.iter() {
                if var.as_object().is_none() {
                    return Err(KitxError::type_mismatch("union variant must be an object"));
                }
                check_allowed_keys(var, &["tag", "type", "description"])?;
                let vtag = require_string(var, "tag")?;
                if !regex_lite::is_match("^[a-z][a-z0-9_]{0,63}$", vtag) {
                    return Err(KitxError::type_mismatch("invalid union variant tag"));
                }
                if tags.iter().any(|x| x == vtag) {
                    return Err(KitxError::type_mismatch("duplicate union variant tag"));
                }
                tags.push(vtag.to_string());
                let vt = var
                    .lookup("type")
                    .ok_or_else(|| KitxError::missing("type"))?;
                validate_type_expr_depth(vt, depth + 1)?;
                let mut inner_kind = vt.lookup("kind").and_then(|v| v.as_str()).unwrap_or("");
                if inner_kind == "optional" {
                    inner_kind = vt
                        .lookup("inner")
                        .and_then(|v| v.lookup("kind"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                }
                if inner_kind != "record" {
                    return Err(KitxError::type_mismatch(
                        "union variant type must be a record (or optional record)",
                    ));
                }
            }
            Ok(())
        }
        "ref" => {
            check_allowed_keys(t, &["kind", "name", "description"])?;
            let name = require_string(t, "name")?;
            if !regex_lite::is_match("^kitx(\\.[A-Za-z][A-Za-z0-9]*)+$", name) {
                return Err(KitxError::type_mismatch("invalid ref name"));
            }
            Ok(())
        }
        "resourceRef" => {
            check_allowed_keys(t, &["kind", "description", "constraints"])?;
            if let Some(c) = t.lookup("constraints") {
                if c.as_object().is_none() {
                    return Err(KitxError::type_mismatch("constraints must be an object"));
                }
                if let Some(m) = c.lookup("mediaType") {
                    if m.as_str().is_none() {
                        return Err(KitxError::type_mismatch("mediaType must be a string"));
                    }
                }
                if let Some(i) = c.lookup("immutable") {
                    if i.as_bool().is_none() {
                        return Err(KitxError::type_mismatch("immutable must be a boolean"));
                    }
                }
                if let Some(d) = c.lookup("digestRequired") {
                    if d.as_bool().is_none() {
                        return Err(KitxError::type_mismatch("digestRequired must be a boolean"));
                    }
                }
            }
            Ok(())
        }
        "json" => {
            check_allowed_keys(t, &["kind", "description"])?;
            Ok(())
        }
        other => Err(KitxError::invalid(
            "unknown_type_kind",
            format!("unknown type kind: {}", other),
        )),
    }
}

// ---------------------------------------------------------------------------
// 值校验
// ---------------------------------------------------------------------------

fn int_constraint(c: &JsonValue, key: &str) -> Option<i128> {
    match c.lookup(key) {
        Some(JsonValue::Number(n)) => n.as_i128(),
        Some(JsonValue::String(s)) => s.parse::<i128>().ok(),
        _ => None,
    }
}

fn check_int_bounds(v: i128, constraints: Option<&JsonValue>) -> Result<(), KitxError> {
    if let Some(c) = constraints {
        if let Some(minv) = int_constraint(c, "minimum") {
            if v < minv {
                return Err(KitxError::out_of_range("value below minimum"));
            }
        }
        if let Some(maxv) = int_constraint(c, "maximum") {
            if v > maxv {
                return Err(KitxError::out_of_range("value above maximum"));
            }
        }
        if let Some(m) = int_constraint(c, "multipleOf") {
            if m != 0 && v % m != 0 {
                return Err(KitxError::out_of_range("value is not a multipleOf step"));
            }
        }
    }
    Ok(())
}

fn validate_plain_int(value: &JsonValue, min: i128, max: i128) -> Result<i128, KitxError> {
    match value {
        JsonValue::Number(n) => {
            if n.is_negative_zero() {
                return Err(KitxError::invalid(
                    "negative_zero",
                    "negative zero is not allowed",
                ));
            }
            if !n.is_integer_form() {
                return Err(KitxError::type_mismatch(
                    "expected a plain JSON integer literal",
                ));
            }
            let v = n
                .as_i128()
                .ok_or_else(|| KitxError::out_of_range("integer literal out of range"))?;
            if v < min || v > max {
                return Err(KitxError::out_of_range("integer out of range"));
            }
            Ok(v)
        }
        _ => Err(KitxError::type_mismatch("expected a JSON integer")),
    }
}

fn validate_int64_string(s: &str) -> Result<i64, KitxError> {
    if s == "-0" {
        return Err(KitxError::invalid(
            "negative_zero",
            "negative zero is not allowed",
        ));
    }
    if !regex_lite::is_match("^-?(0|[1-9][0-9]*)$", s) {
        return Err(KitxError::type_mismatch(
            "Int64 must be a canonical decimal string",
        ));
    }
    s.parse::<i64>()
        .map_err(|_| KitxError::out_of_range("Int64 out of range"))
}

fn validate_uint64_string_value(s: &str) -> Result<u64, KitxError> {
    if s == "-0" {
        return Err(KitxError::invalid(
            "negative_zero",
            "negative zero is not allowed",
        ));
    }
    if !regex_lite::is_match("^(0|[1-9][0-9]*)$", s) {
        return Err(KitxError::type_mismatch(
            "UInt64 must be a canonical decimal string",
        ));
    }
    s.parse::<u64>()
        .map_err(|_| KitxError::out_of_range("UInt64 out of range"))
}

fn validate_base64(s: &str) -> Result<usize, KitxError> {
    let bytes = s.as_bytes();
    if bytes.is_empty() {
        return Ok(0);
    }
    if bytes.len() % 4 != 0 {
        return Err(KitxError::type_mismatch(
            "Bytes must be padded standard base64",
        ));
    }
    let mut pad = 0usize;
    for (i, &b) in bytes.iter().enumerate() {
        let is_alpha = b.is_ascii_alphanumeric() || b == b'+' || b == b'/';
        if b == b'=' {
            if i < bytes.len() - 2 {
                return Err(KitxError::type_mismatch("invalid base64 padding"));
            }
            pad += 1;
        } else if !is_alpha {
            return Err(KitxError::type_mismatch("invalid base64 character"));
        } else if pad > 0 {
            return Err(KitxError::type_mismatch("base64 data after padding"));
        }
    }
    if pad > 2 {
        return Err(KitxError::type_mismatch("invalid base64 padding"));
    }
    Ok(bytes.len() / 4 * 3 - pad)
}

fn decimal_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    fn split(s: &str) -> (bool, String, String) {
        let (neg, rest) = if let Some(r) = s.strip_prefix('-') {
            (true, r)
        } else {
            (false, s)
        };
        let mut parts = rest.splitn(2, '.');
        let intp = parts
            .next()
            .unwrap_or("0")
            .trim_start_matches('0')
            .to_string();
        let frac = parts.next().unwrap_or("").to_string();
        (neg, intp, frac)
    }
    let (an, ai, af) = split(a);
    let (bn, bi, bf) = split(b);
    let a_zero = ai.is_empty() && af.bytes().all(|c| c == b'0');
    let b_zero = bi.is_empty() && bf.bytes().all(|c| c == b'0');
    if a_zero && b_zero {
        return Ordering::Equal;
    }
    if an != bn {
        return if an {
            Ordering::Less
        } else {
            Ordering::Greater
        };
    }
    let mag = || -> Ordering {
        if ai.len() != bi.len() {
            return ai.len().cmp(&bi.len());
        }
        let c = ai.cmp(&bi);
        if c != Ordering::Equal {
            return c;
        }
        let n = af.len().max(bf.len());
        for i in 0..n {
            let ac = af.as_bytes().get(i).copied().unwrap_or(b'0');
            let bc = bf.as_bytes().get(i).copied().unwrap_or(b'0');
            if ac != bc {
                return ac.cmp(&bc);
            }
        }
        Ordering::Equal
    };
    let m = mag();
    if an {
        m.reverse()
    } else {
        m
    }
}

fn validate_decimal(s: &str, constraints: Option<&JsonValue>) -> Result<(), KitxError> {
    if s == "-0" || s == "-0.0" || s.starts_with("-0.") && s[3..].bytes().all(|c| c == b'0') {
        return Err(KitxError::invalid(
            "negative_zero",
            "negative zero is not allowed",
        ));
    }
    if !regex_lite::is_match("^-?(0|[1-9][0-9]*)(\\.[0-9]+)?$", s) {
        return Err(KitxError::type_mismatch(
            "Decimal must be a canonical fixed-point string",
        ));
    }
    if let Some(c) = constraints {
        if let Some(scale) = int_constraint(c, "scale") {
            let frac = match s.split_once('.') {
                Some((_, f)) => f.len() as i128,
                None => 0,
            };
            if frac != scale {
                return Err(KitxError::invalid(
                    "constraint_violation",
                    "Decimal fraction digits do not match scale",
                ));
            }
        }
        if let Some(prec) = int_constraint(c, "precision") {
            let digits: String = s
                .trim_start_matches('-')
                .chars()
                .filter(|ch| ch.is_ascii_digit())
                .collect();
            let significant: String = digits.trim_start_matches('0').to_string();
            let sig = if significant.is_empty() {
                0
            } else {
                significant.len() as i128
            };
            if sig > prec {
                return Err(KitxError::invalid(
                    "constraint_violation",
                    "Decimal exceeds precision",
                ));
            }
        }
        if let Some(minv) = c.lookup("minimum").and_then(|v| v.as_str()) {
            if decimal_cmp(s, minv) == std::cmp::Ordering::Less {
                return Err(KitxError::out_of_range("Decimal below minimum"));
            }
        }
        if let Some(maxv) = c.lookup("maximum").and_then(|v| v.as_str()) {
            if decimal_cmp(s, maxv) == std::cmp::Ordering::Greater {
                return Err(KitxError::out_of_range("Decimal above maximum"));
            }
        }
    }
    Ok(())
}

fn validate_duration(value: &JsonValue) -> Result<(), KitxError> {
    let pairs = match value.as_object() {
        Some(p) => p,
        None => return Err(KitxError::type_mismatch("Duration must be an object")),
    };
    for (k, _) in pairs.iter() {
        if k != "seconds" && k != "nanos" {
            return Err(KitxError::unknown_field(k));
        }
    }
    let sec_val = value
        .lookup("seconds")
        .ok_or_else(|| KitxError::missing("seconds"))?;
    let nanos_val = value
        .lookup("nanos")
        .ok_or_else(|| KitxError::missing("nanos"))?;
    let sec_str = sec_val
        .as_str()
        .ok_or_else(|| KitxError::type_mismatch("Duration.seconds must be an Int64 string"))?;
    let seconds = validate_int64_string(sec_str)?;

    let nanos: i64 = match nanos_val {
        JsonValue::Number(n) => {
            if n.is_negative_zero() {
                return Err(KitxError::invalid(
                    "negative_zero",
                    "negative zero is not allowed",
                ));
            }
            if !n.is_integer_form() {
                return Err(KitxError::type_mismatch(
                    "Duration.nanos must be a JSON integer",
                ));
            }
            let v = n
                .as_i128()
                .ok_or_else(|| KitxError::out_of_range("Duration.nanos out of range"))?;
            if v < -999_999_999 || v > 999_999_999 {
                return Err(KitxError::out_of_range(
                    "Duration.nanos must be within +-999999999",
                ));
            }
            v as i64
        }
        _ => {
            return Err(KitxError::type_mismatch(
                "Duration.nanos must be a JSON integer",
            ))
        }
    };

    if nanos != 0 && seconds != 0 {
        let ss = if seconds > 0 { 1i64 } else { -1i64 };
        let ns = if nanos > 0 { 1i64 } else { -1i64 };
        if ss != ns {
            return Err(KitxError::invalid(
                "duration_sign_mismatch",
                "Duration seconds and nanos must have the same sign",
            ));
        }
    }
    Ok(())
}

/// KTM 值校验（spec/11 §5 的顺序：null -> 形状 -> 必填/未知字段 -> 形态 -> 范围）。
pub fn validate_value(
    ty: &JsonValue,
    value: &JsonValue,
    env: &TypeEnv,
    depth: usize,
) -> Result<(), KitxError> {
    if depth > MAX_TYPE_DEPTH {
        return Err(KitxError::invalid(
            "limit_exceeded",
            "value nesting exceeds 32",
        ));
    }
    if value.is_null() {
        return Err(KitxError::null_not_allowed());
    }
    let kind = ty
        .lookup("kind")
        .and_then(|v| v.as_str())
        .ok_or_else(|| KitxError::type_mismatch("type expression missing kind"))?;

    match kind {
        "optional" => {
            let inner = ty
                .lookup("inner")
                .ok_or_else(|| KitxError::missing("inner"))?;
            validate_value(inner, value, env, depth + 1)
        }
        "primitive" => {
            let name = ty
                .lookup("name")
                .and_then(|v| v.as_str())
                .ok_or_else(|| KitxError::missing("name"))?;
            let constraints = ty.lookup("constraints");
            match name {
                "Bool" => match value {
                    JsonValue::Bool(_) => Ok(()),
                    _ => Err(KitxError::type_mismatch("expected boolean")),
                },
                "Int32" => {
                    let v = validate_plain_int(value, -2147483648, 2147483647)?;
                    check_int_bounds(v, constraints)
                }
                "UInt32" => {
                    let v = validate_plain_int(value, 0, 4294967295)?;
                    check_int_bounds(v, constraints)
                }
                "Int64" => match value {
                    JsonValue::Number(_) => Err(KitxError::invalid(
                        "int64_must_be_string",
                        "Int64 must be a JSON string",
                    )),
                    JsonValue::String(s) => {
                        let v = validate_int64_string(s)?;
                        check_int_bounds(v as i128, constraints)
                    }
                    _ => Err(KitxError::type_mismatch("Int64 must be a JSON string")),
                },
                "UInt64" => match value {
                    JsonValue::Number(_) => Err(KitxError::invalid(
                        "int64_must_be_string",
                        "UInt64 must be a JSON string",
                    )),
                    JsonValue::String(s) => {
                        let v = validate_uint64_string_value(s)?;
                        check_int_bounds(v as i128, constraints)
                    }
                    _ => Err(KitxError::type_mismatch("UInt64 must be a JSON string")),
                },
                "Float32" | "Float64" => match value {
                    JsonValue::Number(n) => {
                        if n.is_negative_zero() {
                            return Err(KitxError::invalid(
                                "negative_zero",
                                "negative zero is not allowed",
                            ));
                        }
                        let v = n
                            .as_f64()
                            .ok_or_else(|| KitxError::out_of_range("invalid float literal"))?;
                        if !v.is_finite() {
                            return Err(KitxError::out_of_range("float is not finite"));
                        }
                        if name == "Float32" {
                            let f = v as f32;
                            if !f.is_finite() {
                                return Err(KitxError::out_of_range("Float32 is not finite"));
                            }
                            let shortest = format!("{}", f);
                            match shortest.parse::<f32>() {
                                Ok(rt) => {
                                    if rt.to_bits() != f.to_bits() {
                                        return Err(KitxError::type_mismatch(
                                            "Float32 does not round-trip through binary32",
                                        ));
                                    }
                                }
                                Err(_) => {
                                    return Err(KitxError::type_mismatch(
                                        "Float32 does not round-trip through binary32",
                                    ))
                                }
                            }
                        }
                        if let Some(minv) = constraints
                            .and_then(|c| c.lookup("minimum"))
                            .and_then(|m| m.as_number())
                            .and_then(|n| n.as_f64())
                        {
                            if v < minv {
                                return Err(KitxError::out_of_range("value below minimum"));
                            }
                        }
                        if let Some(maxv) = constraints
                            .and_then(|c| c.lookup("maximum"))
                            .and_then(|m| m.as_number())
                            .and_then(|n| n.as_f64())
                        {
                            if v > maxv {
                                return Err(KitxError::out_of_range("value above maximum"));
                            }
                        }
                        Ok(())
                    }
                    _ => Err(KitxError::type_mismatch("expected JSON number")),
                },
                "Decimal" => match value {
                    JsonValue::String(s) => validate_decimal(s, constraints),
                    _ => Err(KitxError::type_mismatch("Decimal must be a JSON string")),
                },
                "String" => match value {
                    JsonValue::String(s) => {
                        let n = s.chars().count() as i128;
                        if let Some(c) = constraints {
                            if let Some(minl) = int_constraint(c, "minLength") {
                                if n < minl {
                                    return Err(KitxError::invalid(
                                        "constraint_violation",
                                        "string below minLength",
                                    ));
                                }
                            }
                            if let Some(maxl) = int_constraint(c, "maxLength") {
                                if n > maxl {
                                    return Err(KitxError::invalid(
                                        "constraint_violation",
                                        "string above maxLength",
                                    ));
                                }
                            }
                            if let Some(p) = c.lookup("pattern").and_then(|v| v.as_str()) {
                                if !regex_lite::is_match(p, s) {
                                    return Err(KitxError::invalid(
                                        "constraint_violation",
                                        "string does not match pattern",
                                    ));
                                }
                            }
                        }
                        Ok(())
                    }
                    _ => Err(KitxError::type_mismatch("expected string")),
                },
                "Bytes" => match value {
                    JsonValue::String(s) => {
                        let decoded = validate_base64(s)?;
                        if decoded > 2 * 1024 * 1024 {
                            return Err(KitxError::invalid(
                                "limit_exceeded",
                                "Bytes exceeds 2 MiB",
                            ));
                        }
                        if let Some(c) = constraints {
                            if let Some(mins) = int_constraint(c, "minSize") {
                                if (decoded as i128) < mins {
                                    return Err(KitxError::invalid(
                                        "constraint_violation",
                                        "Bytes below minSize",
                                    ));
                                }
                            }
                            if let Some(maxs) = int_constraint(c, "maxSize") {
                                if (decoded as i128) > maxs {
                                    return Err(KitxError::invalid(
                                        "constraint_violation",
                                        "Bytes above maxSize",
                                    ));
                                }
                            }
                        }
                        Ok(())
                    }
                    _ => Err(KitxError::type_mismatch("Bytes must be a base64 string")),
                },
                "DateTime" => match value {
                    JsonValue::String(s) => {
                        let gran = constraints
                            .and_then(|c| c.lookup("granularity"))
                            .and_then(|v| v.as_str());
                        datetime::validate_datetime(s, gran)
                    }
                    _ => Err(KitxError::type_mismatch("DateTime must be a string")),
                },
                "Duration" => validate_duration(value),
                "Uuid" => match value {
                    JsonValue::String(s) => {
                        if regex_lite::is_match(
                            "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
                            s,
                        ) {
                            Ok(())
                        } else {
                            Err(KitxError::type_mismatch(
                                "Uuid must be lowercase hyphenated",
                            ))
                        }
                    }
                    _ => Err(KitxError::type_mismatch("Uuid must be a string")),
                },
                "Url" => match value {
                    JsonValue::String(s) => {
                        let schemes_ok = match constraints.and_then(|c| c.lookup("schemes")) {
                            Some(JsonValue::Array(items)) => {
                                let scheme = s.split(':').next().unwrap_or("");
                                items.iter().any(|x| x.as_str() == Some(scheme))
                            }
                            _ => s.starts_with("https:"),
                        };
                        if schemes_ok && s.contains(':') {
                            Ok(())
                        } else {
                            Err(KitxError::type_mismatch(
                                "Url scheme not allowed or not absolute",
                            ))
                        }
                    }
                    _ => Err(KitxError::type_mismatch("Url must be a string")),
                },
                "FsPath" => match value {
                    JsonValue::String(s) => {
                        let scope = constraints
                            .and_then(|c| c.lookup("scope"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("kitx-fs");
                        if scope == "host" {
                            let b = s.as_bytes();
                            let abs = s.starts_with('/')
                                || (b.len() >= 3
                                    && b[0].is_ascii_alphabetic()
                                    && b[1] == b':'
                                    && b[2] == b'/');
                            if abs && !s.contains('\\') {
                                Ok(())
                            } else {
                                Err(KitxError::type_mismatch(
                                    "FsPath(host) must be an absolute / path",
                                ))
                            }
                        } else if s.starts_with("kitx-fs://") {
                            Ok(())
                        } else {
                            Err(KitxError::type_mismatch(
                                "FsPath must start with kitx-fs://",
                            ))
                        }
                    }
                    _ => Err(KitxError::type_mismatch("FsPath must be a string")),
                },
                "Json" => Ok(()),
                other => Err(KitxError::type_mismatch(format!(
                    "unknown primitive: {}",
                    other
                ))),
            }
        }
        "record" => match value {
            JsonValue::Object(pairs) => {
                let fields = match ty.lookup("fields").and_then(|v| v.as_array()) {
                    Some(f) => f,
                    None => return Err(KitxError::type_mismatch("record type missing fields")),
                };
                let closed = ty
                    .lookup("closed")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true);
                let mut declared: Vec<&str> = Vec::new();
                // 4.1 必填先于 4.2 未知字段；字段值校验放最后（阶段 5/6）
                for f in fields.iter() {
                    let name = match f.lookup("name").and_then(|v| v.as_str()) {
                        Some(n) => n,
                        None => continue,
                    };
                    declared.push(name);
                    let required = f
                        .lookup("required")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    if required && value.lookup(name).is_none() {
                        return Err(KitxError::missing(name));
                    }
                }
                if closed {
                    for (k, _) in pairs.iter() {
                        if !declared.contains(&k.as_str()) {
                            return Err(KitxError::unknown_field(k));
                        }
                    }
                }
                for f in fields.iter() {
                    let name = match f.lookup("name").and_then(|v| v.as_str()) {
                        Some(n) => n,
                        None => continue,
                    };
                    if let Some(fv) = value.lookup(name) {
                        let ft = f.lookup("type").ok_or_else(|| KitxError::missing("type"))?;
                        validate_value(ft, fv, env, depth + 1)?;
                    }
                }
                Ok(())
            }
            _ => Err(KitxError::type_mismatch("record value must be an object")),
        },
        "enum" => match value {
            JsonValue::String(s) => {
                let values = ty
                    .lookup("values")
                    .and_then(|v| v.as_array())
                    .ok_or_else(|| KitxError::type_mismatch("enum type missing values"))?;
                if values.iter().any(|x| x.as_str() == Some(s.as_str())) {
                    Ok(())
                } else {
                    Err(KitxError::invalid(
                        "unknown_enum_value",
                        format!("unknown enum value: {}", s),
                    ))
                }
            }
            _ => Err(KitxError::type_mismatch("enum value must be a string")),
        },
        "list" => match value {
            JsonValue::Array(items) => {
                let constraints = ty.lookup("constraints");
                let max_items: usize = constraints
                    .and_then(|c| c.lookup("maxItems"))
                    .and_then(|v| v.as_integer())
                    .map(|n| n as usize)
                    .unwrap_or(4096);
                let min_items: usize = constraints
                    .and_then(|c| c.lookup("minItems"))
                    .and_then(|v| v.as_integer())
                    .map(|n| n as usize)
                    .unwrap_or(0);
                if items.len() > max_items {
                    return Err(KitxError::invalid(
                        "limit_exceeded",
                        "list has too many items",
                    ));
                }
                if items.len() < min_items {
                    return Err(KitxError::invalid(
                        "constraint_violation",
                        "list has too few items",
                    ));
                }
                let item_ty = ty
                    .lookup("items")
                    .ok_or_else(|| KitxError::missing("items"))?;
                for item in items.iter() {
                    validate_value(item_ty, item, env, depth + 1)?;
                }
                Ok(())
            }
            _ => Err(KitxError::type_mismatch("list value must be an array")),
        },
        "map" => match value {
            JsonValue::Object(pairs) => {
                let constraints = ty.lookup("constraints");
                let max_entries: usize = constraints
                    .and_then(|c| c.lookup("maxEntries"))
                    .and_then(|v| v.as_integer())
                    .map(|n| n as usize)
                    .unwrap_or(1024);
                if pairs.len() > max_entries {
                    return Err(KitxError::invalid(
                        "limit_exceeded",
                        "map has too many entries",
                    ));
                }
                let val_ty = ty
                    .lookup("values")
                    .ok_or_else(|| KitxError::missing("values"))?;
                for (k, v) in pairs.iter() {
                    if !regex_lite::is_match("^[A-Za-z0-9_.:@-]{1,128}$", k) {
                        return Err(KitxError::type_mismatch(format!("invalid map key: {}", k)));
                    }
                    validate_value(val_ty, v, env, depth + 1)?;
                }
                Ok(())
            }
            _ => Err(KitxError::type_mismatch("map value must be an object")),
        },
        "union" => {
            let obj = match value.as_object() {
                Some(p) => p,
                None => return Err(KitxError::type_mismatch("union value must be an object")),
            };
            let tag = ty.lookup("tag").and_then(|v| v.as_str()).unwrap_or("kind");
            let tag_val = match value.lookup(tag).and_then(|v| v.as_str()) {
                Some(s) => s,
                None => {
                    return Err(KitxError::invalid(
                        "union_tag_invalid",
                        "union tag missing or not a string",
                    ))
                }
            };
            let variants = ty
                .lookup("variants")
                .and_then(|v| v.as_array())
                .ok_or_else(|| KitxError::type_mismatch("union type missing variants"))?;
            let mut found: Option<&JsonValue> = None;
            for var in variants.iter() {
                if var.lookup("tag").and_then(|v| v.as_str()) == Some(tag_val) {
                    found = Some(var);
                    break;
                }
            }
            let variant = match found {
                Some(v) => v,
                None => {
                    return Err(KitxError::invalid(
                        "union_tag_invalid",
                        "unknown union variant tag",
                    ))
                }
            };
            let mut vtype = variant
                .lookup("type")
                .ok_or_else(|| KitxError::missing("type"))?;
            if vtype.lookup("kind").and_then(|v| v.as_str()) == Some("optional") {
                vtype = vtype.lookup("inner").unwrap_or(vtype);
            }
            let fields = vtype
                .lookup("fields")
                .and_then(|v| v.as_array())
                .ok_or_else(|| KitxError::type_mismatch("union variant must be a record"))?;
            let mut declared: Vec<&str> = Vec::new();
            for f in fields.iter() {
                if let Some(n) = f.lookup("name").and_then(|v| v.as_str()) {
                    declared.push(n);
                }
            }
            // 其它变体的专属字段出现 -> 拒绝
            for (k, _) in obj.iter() {
                if k == tag || declared.contains(&k.as_str()) {
                    continue;
                }
                let mut in_other = false;
                for var in variants.iter() {
                    if var.lookup("tag").and_then(|v| v.as_str()) == Some(tag_val) {
                        continue;
                    }
                    if let Some(mut vt) = var.lookup("type") {
                        let opt_inner;
                        if vt.lookup("kind").and_then(|v| v.as_str()) == Some("optional") {
                            opt_inner = vt.lookup("inner").unwrap_or(vt);
                            vt = opt_inner;
                        }
                        if let Some(of) = vt.lookup("fields").and_then(|v| v.as_array()) {
                            if of.iter().any(|f| {
                                f.lookup("name").and_then(|v| v.as_str()) == Some(k.as_str())
                            }) {
                                in_other = true;
                                break;
                            }
                        }
                    }
                }
                if in_other {
                    return Err(KitxError::invalid(
                        "union_tag_invalid",
                        format!("field {} belongs to another variant", k),
                    ));
                }
            }
            // 4.1 必填先于 4.2 未知字段
            for f in fields.iter() {
                let name = match f.lookup("name").and_then(|v| v.as_str()) {
                    Some(n) => n,
                    None => continue,
                };
                let required = f
                    .lookup("required")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                if required && value.lookup(name).is_none() {
                    return Err(KitxError::missing(name));
                }
            }
            let closed = vtype
                .lookup("closed")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            if closed {
                for (k, _) in obj.iter() {
                    if k != tag && !declared.contains(&k.as_str()) {
                        return Err(KitxError::unknown_field(k));
                    }
                }
            }
            for f in fields.iter() {
                let name = match f.lookup("name").and_then(|v| v.as_str()) {
                    Some(n) => n,
                    None => continue,
                };
                if let Some(fv) = value.lookup(name) {
                    let ft = f.lookup("type").ok_or_else(|| KitxError::missing("type"))?;
                    validate_value(ft, fv, env, depth + 1)?;
                }
            }
            Ok(())
        }
        "ref" => {
            let name = ty
                .lookup("name")
                .and_then(|v| v.as_str())
                .ok_or_else(|| KitxError::missing("name"))?;
            if let Some(target) = env.lookup(name) {
                return validate_value(target, value, env, depth + 1);
            }
            if name == "kitx.core.ResourceRef" {
                return resource_ref::validate_resource_ref(value);
            }
            Err(KitxError::type_mismatch(format!(
                "unresolved ref: {}",
                name
            )))
        }
        "resourceRef" => {
            resource_ref::validate_resource_ref(value)?;
            if let Some(c) = ty.lookup("constraints") {
                if let Some(req) = c.lookup("mediaType").and_then(|v| v.as_str()) {
                    let actual = value
                        .lookup("mediaType")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    if !resource_ref::media_type_matches(req, actual) {
                        return Err(KitxError::invalid(
                            "constraint_violation",
                            "mediaType does not satisfy constraint",
                        ));
                    }
                }
                if let Some(imm) = c.lookup("immutable").and_then(|v| v.as_bool()) {
                    let actual = value.lookup("immutable").and_then(|v| v.as_bool());
                    if actual != Some(imm) {
                        return Err(KitxError::invalid(
                            "constraint_violation",
                            "immutable does not satisfy constraint",
                        ));
                    }
                }
            }
            Ok(())
        }
        "json" => Ok(()),
        other => Err(KitxError::invalid(
            "unknown_type_kind",
            format!("unknown type kind: {}", other),
        )),
    }
}

/// 便捷：无命名类型的 root 校验。
pub fn validate_value_root(ty: &JsonValue, value: &JsonValue) -> Result<(), KitxError> {
    let env = TypeEnv::new();
    validate_value(ty, value, &env, 0)
}
