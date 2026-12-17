//! NDJSON 适配器：stdin 每行一条请求，stdout 每行一条结论（runner-contract.md）。
//!
//! 请求形状：
//!   {"caseId":"...","subject":"...","input":{"kind":"value","value":...}}
//!   {"caseId":"...","subject":"...","type":{...},"input":{"kind":"text","text":"..."}}
//! 可选的标准目录通过环境变量 KITX_STANDARD / KITX_STANDARD_DIR 或 CLI --standard 给出。

use std::io::{BufRead, Write};
use std::path::PathBuf;

use crate::contract::{self, Standard};
use crate::error::KitxError;
use crate::error_object;
use crate::grant;
use crate::invocation;
use crate::json::{self, JsonValue};
use crate::kcj;
use crate::manifest;
use crate::resource_ref;
use crate::types::{self, TypeEnv};

pub const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Default)]
pub struct Outcome {
    pub canonical: Option<String>,
    pub digest: Option<String>,
}

fn ok_outcome() -> Outcome {
    Outcome::default()
}

fn parse_text(text: &str) -> Result<JsonValue, KitxError> {
    if text.len() > MAX_FRAME_BYTES {
        return Err(KitxError::protocol(
            "protocol.frame_too_large",
            "frame exceeds 4 MiB",
        ));
    }
    json::parse_json(text).map_err(|e| e.to_kitx_error())
}

fn message_value(input: &JsonValue) -> Result<JsonValue, KitxError> {
    if input.as_object().is_none() {
        return Err(KitxError::protocol(
            "protocol.error",
            "input must be an object",
        ));
    }
    let kind = input.lookup("kind").and_then(|v| v.as_str());
    match kind {
        Some("value") => input
            .lookup("value")
            .cloned()
            .ok_or_else(|| KitxError::protocol("protocol.error", "missing input.value")),
        Some("text") => {
            let t = input
                .lookup("text")
                .and_then(|v| v.as_str())
                .ok_or_else(|| KitxError::protocol("protocol.error", "missing input.text"))?;
            parse_text(t)
        }
        Some("ref") => {
            // runner 应已把 ref 展开为 text；若没展开而直接给了 text 仍可处理。
            let t = input
                .lookup("text")
                .and_then(|v| v.as_str())
                .ok_or_else(|| KitxError::protocol("protocol.error", "unexpanded input.ref"))?;
            parse_text(t)
        }
        _ => {
            if let Some(v) = input.lookup("value") {
                Ok(v.clone())
            } else if let Some(t) = input.lookup("text").and_then(|v| v.as_str()) {
                parse_text(t)
            } else {
                Err(KitxError::protocol(
                    "protocol.error",
                    "input.kind must be value or text",
                ))
            }
        }
    }
}

fn encode_subject(type_opt: Option<&JsonValue>, value: &JsonValue) -> Result<Outcome, KitxError> {
    match type_opt {
        Some(ty) => {
            types::validate_type_expr(ty)?;
            let env = TypeEnv::new();
            types::validate_value(ty, value, &env, 0)?;
            let canonical = kcj::canonicalize(value)?;
            Ok(Outcome {
                canonical: Some(canonical),
                digest: None,
            })
        }
        None => {
            // 无 type 的 encoding = 帧层用例：根必须是对象；protocol 若存在必须为 1。
            if value.as_object().is_none() {
                return Err(KitxError::protocol(
                    "protocol.error",
                    "root must be an object",
                ));
            }
            if let Some(p) = value.lookup("protocol") {
                match p.as_integer() {
                    Some(1) => {}
                    Some(_) => {
                        return Err(KitxError::protocol(
                            "protocol.version_unsupported",
                            "protocol version is not supported",
                        ))
                    }
                    None => return Err(KitxError::type_mismatch("protocol must be an integer")),
                }
            }
            let canonical = kcj::canonicalize(value)?;
            Ok(Outcome {
                canonical: Some(canonical),
                digest: None,
            })
        }
    }
}

fn digest_subject(type_opt: Option<&JsonValue>, value: &JsonValue) -> Result<Outcome, KitxError> {
    if let Some(ty) = type_opt {
        types::validate_type_expr(ty)?;
        let env = TypeEnv::new();
        types::validate_value(ty, value, &env, 0)?;
    }
    let canonical = kcj::canonicalize(value)?;
    let digest = kcj::digest_canonical(&canonical);
    Ok(Outcome {
        canonical: Some(canonical),
        digest: Some(digest),
    })
}

fn dispatch(
    subject: &str,
    type_opt: Option<&JsonValue>,
    input: &JsonValue,
    standard: &Standard,
) -> Result<Outcome, KitxError> {
    let value = message_value(input)?;
    match subject {
        "encoding" => encode_subject(type_opt, &value),
        "digest" => digest_subject(type_opt, &value),
        "contract" => {
            contract::validate_contract_document(&value)?;
            Ok(ok_outcome())
        }
        "manifest" => {
            manifest::validate_manifest(&value, standard)?;
            Ok(ok_outcome())
        }
        "invocation" => {
            invocation::validate_invocation_request(&value, standard)?;
            Ok(ok_outcome())
        }
        "result" => {
            invocation::validate_invocation_result(&value, standard)?;
            Ok(ok_outcome())
        }
        "error" => {
            error_object::validate_error_object(&value)?;
            Ok(ok_outcome())
        }
        "resourceRef" => {
            resource_ref::validate_resource_ref(&value)?;
            Ok(ok_outcome())
        }
        "grant" => {
            grant::evaluate_grant_subject(&value)?;
            Ok(ok_outcome())
        }
        other => Err(KitxError::internal(format!("unknown subject: {}", other))),
    }
}

fn ok_response(case_id: &str, outcome: Outcome) -> JsonValue {
    let mut pairs: Vec<(String, JsonValue)> = Vec::new();
    pairs.push(("caseId".to_string(), JsonValue::string(case_id)));
    pairs.push(("accepted".to_string(), JsonValue::bool_value(true)));
    if let Some(c) = outcome.canonical {
        pairs.push(("canonical".to_string(), JsonValue::string(c)));
    }
    if let Some(d) = outcome.digest {
        pairs.push(("digest".to_string(), JsonValue::string(d)));
    }
    JsonValue::Object(pairs)
}

fn err_response(case_id: &str, err: &KitxError) -> JsonValue {
    let mut pairs: Vec<(String, JsonValue)> = Vec::new();
    pairs.push(("caseId".to_string(), JsonValue::string(case_id)));
    pairs.push(("accepted".to_string(), JsonValue::bool_value(false)));
    pairs.push(("code".to_string(), JsonValue::string(err.code.clone())));
    if let Some(r) = &err.reason {
        pairs.push(("reason".to_string(), JsonValue::string(r.clone())));
    }
    JsonValue::Object(pairs)
}

/// 处理一行 NDJSON（不含换行）并返回一条响应对象。
pub fn handle_line(line: &str, standard: &Standard) -> JsonValue {
    let msg = match json::parse_json(line) {
        Ok(v) => v,
        Err(e) => return err_response("", &e.to_kitx_error()),
    };
    let case_id = msg
        .lookup("caseId")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let subject = match msg.lookup("subject").and_then(|v| v.as_str()) {
        Some(s) => s.to_string(),
        None => return err_response(&case_id, &KitxError::invalid_plain("missing subject")),
    };
    let input = match msg.lookup("input") {
        Some(i) => i,
        None => return err_response(&case_id, &KitxError::invalid_plain("missing input")),
    };
    let type_opt = msg.lookup("type");
    match dispatch(&subject, type_opt, input, standard) {
        Ok(o) => ok_response(&case_id, o),
        Err(e) => err_response(&case_id, &e),
    }
}

/// 主循环：逐行读取 stdin，逐行写 stdout 并 flush；EOF 返回 0。
pub fn run(standard: Standard) -> i32 {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut reader = std::io::BufReader::new(stdin.lock());
    let mut out = stdout.lock();
    let mut buf: Vec<u8> = Vec::new();
    loop {
        buf.clear();
        let n = match reader.read_until(b'\n', &mut buf) {
            Ok(n) => n,
            Err(_) => break,
        };
        if n == 0 {
            break;
        }
        // 去除行尾 \n / \r
        while matches!(buf.last(), Some(b'\n')) || matches!(buf.last(), Some(b'\r')) {
            buf.pop();
        }
        if buf.iter().all(|b| b.is_ascii_whitespace()) {
            continue; // 空行忽略
        }
        let response = match std::str::from_utf8(&buf) {
            Ok(line) => handle_line(line, &standard),
            Err(_) => err_response(
                "",
                &KitxError::protocol("protocol.error", "input is not valid UTF-8"),
            ),
        };
        let text = json::to_json_string(&response);
        if writeln!(out, "{}", text).is_err() {
            break;
        }
        let _ = out.flush();
    }
    0
}

/// 允许嵌入方直接指定标准目录。
pub fn standard_from_root(root: PathBuf) -> Standard {
    Standard::new(root)
}
