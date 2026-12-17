//! Capability Contract 校验（spec/04）+ 从标准目录解析契约文件。

use std::path::{Path, PathBuf};

use crate::error::{is_declarable_in_contract, is_known_code, KitxError};
use crate::json::{self, JsonValue};
use crate::kcj;
use crate::regex_lite;
use crate::types::{self, TypeEnv};

const REQUIRED_TOP: &[&str] = &[
    "schema",
    "capability",
    "major",
    "minor",
    "status",
    "summary",
    "request",
    "response",
    "errors",
    "semantics",
    "examples",
    "digest",
];

fn get_str<'a>(v: &'a JsonValue, key: &str) -> Result<&'a str, KitxError> {
    match v.lookup(key) {
        None => Err(KitxError::missing(key)),
        Some(x) => x
            .as_str()
            .ok_or_else(|| KitxError::type_mismatch(format!("{} must be a string", key))),
    }
}

fn forbid_unknown_keys(v: &JsonValue, allowed: &[&str]) -> Result<(), KitxError> {
    if let Some(pairs) = v.as_object() {
        for (k, _) in pairs.iter() {
            if !allowed.contains(&k.as_str()) {
                return Err(KitxError::unknown_field(k));
            }
        }
    }
    Ok(())
}

/// 只扫契约文档中“类型表达式”所在的子树：request / response / types[].type。
fn contract_reserved_kind(doc: &JsonValue) -> Option<String> {
    if let Some(r) = doc.lookup("request") {
        if let Some(k) = types::find_reserved_kind(r) {
            return Some(k);
        }
    }
    if let Some(r) = doc.lookup("response") {
        if let Some(k) = types::find_reserved_kind(r) {
            return Some(k);
        }
    }
    if let Some(arr) = doc.lookup("types").and_then(|v| v.as_array()) {
        for entry in arr.iter() {
            if let Some(t) = entry.lookup("type") {
                if let Some(k) = types::find_reserved_kind(t) {
                    return Some(k);
                }
            }
        }
    }
    None
}

/// 契约文档校验。顺序：保留类型 -> schema 结构 -> 类型表达式 -> examples -> digest 重算。
pub fn validate_contract_document(doc: &JsonValue) -> Result<(), KitxError> {
    // 0. 保留类型先于其它 schema 约束（Lead 裁决；对应 incompatible/version/reserved-stream）。
    if let Some(kind) = contract_reserved_kind(doc) {
        return Err(KitxError::new(
            "version_not_supported",
            Some("stream_not_supported"),
            format!("reserved type kind in contract: {}", kind),
        ));
    }
    if doc.as_object().is_none() {
        return Err(KitxError::type_mismatch(
            "contract document must be an object",
        ));
    }
    for key in REQUIRED_TOP {
        if !doc.has(key) {
            return Err(KitxError::missing(key));
        }
    }

    let schema = get_str(doc, "schema")?;
    if schema != "kitx.capability-contract/1" {
        return Err(KitxError::type_mismatch(
            "schema must be kitx.capability-contract/1",
        ));
    }
    let capability = get_str(doc, "capability")?;
    if !regex_lite::is_match("^kitx(\\.[a-z]([a-z0-9-]*[a-z0-9])?)+$", capability) {
        return Err(KitxError::type_mismatch("invalid capability id"));
    }
    let major = match doc.lookup("major").and_then(|v| v.as_integer()) {
        Some(n) => n,
        None => return Err(KitxError::type_mismatch("major must be an integer")),
    };
    if major < 1 {
        return Err(KitxError::out_of_range("major must be >= 1"));
    }
    let minor = match doc.lookup("minor").and_then(|v| v.as_integer()) {
        Some(n) => n,
        None => return Err(KitxError::type_mismatch("minor must be an integer")),
    };
    if minor < 0 {
        return Err(KitxError::out_of_range("minor must be >= 0"));
    }
    let status = get_str(doc, "status")?;
    if !matches!(status, "draft" | "stable" | "deprecated" | "removed") {
        return Err(KitxError::type_mismatch("invalid status"));
    }
    let summary = get_str(doc, "summary")?;
    let slen = summary.chars().count();
    if slen < 1 || slen > 200 {
        return Err(KitxError::out_of_range("summary length must be 1..=200"));
    }
    if let Some(d) = doc.lookup("description") {
        let s = d
            .as_str()
            .ok_or_else(|| KitxError::type_mismatch("description must be a string"))?;
        if s.chars().count() > 8192 {
            return Err(KitxError::out_of_range(
                "description exceeds 8192 characters",
            ));
        }
    }

    // request / response
    for root_key in ["request", "response"] {
        let root = doc
            .lookup(root_key)
            .ok_or_else(|| KitxError::missing(root_key))?;
        types::validate_type_expr(root)?;
        if root.lookup("kind").and_then(|v| v.as_str()) != Some("record") {
            return Err(KitxError::type_mismatch(format!(
                "{} root must be a record",
                root_key
            )));
        }
    }

    // types
    let mut named: Vec<(String, JsonValue)> = Vec::new();
    if let Some(tv) = doc.lookup("types") {
        let arr = tv
            .as_array()
            .ok_or_else(|| KitxError::type_mismatch("types must be an array"))?;
        for item in arr.iter() {
            if item.as_object().is_none() {
                return Err(KitxError::type_mismatch("types item must be an object"));
            }
            forbid_unknown_keys(item, &["name", "type"])?;
            let name = get_str(item, "name")?;
            if !regex_lite::is_match("^kitx(\\.[A-Za-z][A-Za-z0-9]*)+$", name) {
                return Err(KitxError::type_mismatch("invalid type name"));
            }
            if named.iter().any(|(n, _)| n == name) {
                return Err(KitxError::type_mismatch("duplicate type name"));
            }
            let tt = item
                .lookup("type")
                .ok_or_else(|| KitxError::missing("type"))?;
            types::validate_type_expr(tt)?;
            named.push((name.to_string(), tt.clone()));
        }
    }

    // errors
    let errors = doc
        .lookup("errors")
        .and_then(|v| v.as_array())
        .ok_or_else(|| KitxError::type_mismatch("errors must be an array"))?;
    let mut err_seen: Vec<String> = Vec::new();
    for e in errors.iter() {
        let code = match e.as_str() {
            Some(s) => s,
            None => return Err(KitxError::type_mismatch("errors must be strings")),
        };
        if !is_declarable_in_contract(code) {
            return Err(KitxError::new(
                "invalid_argument",
                None,
                format!(
                    "contract errors may only declare invalid_argument/execution_failed: {}",
                    code
                ),
            ));
        }
        if err_seen.iter().any(|x| x == code) {
            return Err(KitxError::type_mismatch("duplicate error code in errors"));
        }
        err_seen.push(code.to_string());
    }

    // semantics
    let sem = doc
        .lookup("semantics")
        .ok_or_else(|| KitxError::missing("semantics"))?;
    if sem.as_object().is_none() {
        return Err(KitxError::type_mismatch("semantics must be an object"));
    }
    let sem_enums: &[(&str, &[&str])] = &[
        (
            "effects",
            &["pure", "reads", "writes", "external", "destructive"][..],
        ),
        ("idempotency", &["natural", "caller_key", "none"][..]),
        ("cancellation", &["immediate", "cooperative", "none"][..]),
        (
            "concurrency",
            &["any", "single_per_subject", "single_per_resource"][..],
        ),
        ("approval", &["never", "optional", "required"][..]),
        ("cost", &["free", "metered"][..]),
        ("restore", &["none", "snapshot", "trash", "compensate"][..]),
    ];
    for (key, allowed) in sem_enums.iter() {
        if let Some(v) = sem.lookup(key) {
            let s = v.as_str().ok_or_else(|| {
                KitxError::type_mismatch(format!("semantics.{} must be a string", key))
            })?;
            if !allowed.contains(&s) {
                return Err(KitxError::type_mismatch(format!(
                    "invalid semantics.{}",
                    key
                )));
            }
        }
    }
    if let Some(v) = sem.lookup("deterministic") {
        if v.as_bool().is_none() {
            return Err(KitxError::type_mismatch(
                "semantics.deterministic must be a boolean",
            ));
        }
    }
    for key in ["defaultDeadlineMs", "maxDeadlineMs"] {
        if let Some(v) = sem.lookup(key) {
            match v.as_integer() {
                Some(n) if n >= 1 => {}
                Some(_) => {
                    return Err(KitxError::out_of_range(format!(
                        "semantics.{} must be >= 1",
                        key
                    )))
                }
                None => {
                    return Err(KitxError::type_mismatch(format!(
                        "semantics.{} must be an integer",
                        key
                    )))
                }
            }
        }
    }

    // permissions
    if let Some(pv) = doc.lookup("permissions") {
        let arr = pv
            .as_array()
            .ok_or_else(|| KitxError::type_mismatch("permissions must be an array"))?;
        for p in arr.iter() {
            if p.as_object().is_none() {
                return Err(KitxError::type_mismatch(
                    "permission item must be an object",
                ));
            }
            forbid_unknown_keys(p, &["scope", "resource", "reason"])?;
            let scope = get_str(p, "scope")?;
            if !regex_lite::is_match("^[a-z][a-z0-9]*(\\.[a-z][a-z0-9]*)+$", scope) {
                return Err(KitxError::type_mismatch("invalid permission scope"));
            }
            if let Some(r) = p.lookup("resource") {
                let s = r.as_str().ok_or_else(|| {
                    KitxError::type_mismatch("permission.resource must be a string")
                })?;
                if s.chars().count() > 512 {
                    return Err(KitxError::out_of_range("permission.resource too long"));
                }
            }
            if let Some(r) = p.lookup("reason") {
                let s = r.as_str().ok_or_else(|| {
                    KitxError::type_mismatch("permission.reason must be a string")
                })?;
                if s.chars().count() > 200 {
                    return Err(KitxError::out_of_range("permission.reason too long"));
                }
            }
        }
    }

    // resources
    if let Some(rv) = doc.lookup("resources") {
        let arr = rv
            .as_array()
            .ok_or_else(|| KitxError::type_mismatch("resources must be an array"))?;
        for r in arr.iter() {
            if r.as_object().is_none() {
                return Err(KitxError::type_mismatch("resource item must be an object"));
            }
            forbid_unknown_keys(r, &["role", "kind", "mediaType", "immutable", "ttlMs"])?;
            let role = get_str(r, "role")?;
            if role != "consumes" && role != "produces" {
                return Err(KitxError::type_mismatch("invalid resource role"));
            }
            let kind = get_str(r, "kind")?;
            if !regex_lite::is_match("^[a-z][a-z0-9_]*$", kind) {
                return Err(KitxError::type_mismatch("invalid resource kind"));
            }
            let mt = get_str(r, "mediaType")?;
            if mt.chars().count() > 255 {
                return Err(KitxError::out_of_range("resource mediaType too long"));
            }
            if let Some(im) = r.lookup("immutable") {
                if im.as_bool().is_none() {
                    return Err(KitxError::type_mismatch(
                        "resource.immutable must be a boolean",
                    ));
                }
            }
            if let Some(ttl) = r.lookup("ttlMs") {
                match ttl.as_integer() {
                    Some(n) if n >= 0 => {}
                    Some(_) => return Err(KitxError::out_of_range("resource.ttlMs must be >= 0")),
                    None => {
                        return Err(KitxError::type_mismatch(
                            "resource.ttlMs must be an integer",
                        ))
                    }
                }
            }
        }
    }

    // examples
    let examples = doc
        .lookup("examples")
        .and_then(|v| v.as_array())
        .ok_or_else(|| KitxError::type_mismatch("examples must be an array"))?;
    if examples.len() < 2 {
        return Err(KitxError::type_mismatch(
            "examples must contain at least 2 entries",
        ));
    }
    let mut has_success = false;
    let mut has_failure = false;
    for ex in examples.iter() {
        if ex.as_object().is_none() {
            return Err(KitxError::type_mismatch("example item must be an object"));
        }
        forbid_unknown_keys(ex, &["name", "request", "response", "error", "description"])?;
        let name = get_str(ex, "name")?;
        if !regex_lite::is_match("^[a-z0-9][a-z0-9-]{0,63}$", name) {
            return Err(KitxError::type_mismatch("invalid example name"));
        }
        if ex
            .lookup("request")
            .map(|v| v.as_object().is_none())
            .unwrap_or(true)
        {
            return Err(KitxError::type_mismatch(
                "example.request must be an object",
            ));
        }
        let has_response = ex.lookup("response").is_some();
        let has_error = ex.lookup("error").is_some();
        if has_response == has_error {
            return Err(KitxError::type_mismatch(
                "example must have exactly one of response or error",
            ));
        }
        if has_response {
            if ex
                .lookup("response")
                .map(|v| v.as_object().is_none())
                .unwrap_or(true)
            {
                return Err(KitxError::type_mismatch(
                    "example.response must be an object",
                ));
            }
            has_success = true;
        }
        if has_error {
            let e = ex.lookup("error").unwrap();
            if e.as_object().is_none() {
                return Err(KitxError::type_mismatch("example.error must be an object"));
            }
            let code = get_str(e, "code")?;
            if !is_known_code(code) {
                return Err(KitxError::type_mismatch("example.error.code is unknown"));
            }
            has_failure = true;
        }
        if let Some(d) = ex.lookup("description") {
            let s = d
                .as_str()
                .ok_or_else(|| KitxError::type_mismatch("example.description must be a string"))?;
            if s.chars().count() > 500 {
                return Err(KitxError::out_of_range("example.description too long"));
            }
        }
    }
    if !has_success || !has_failure {
        return Err(KitxError::type_mismatch(
            "examples must include at least one success and one failure",
        ));
    }

    // digest
    let digest = get_str(doc, "digest")?;
    if !regex_lite::is_match("^sha256:[0-9a-f]{64}$", digest) {
        return Err(KitxError::type_mismatch(
            "digest must be sha256:<64 lowercase hex>",
        ));
    }

    // examples 按声明的 request/response 类型校验（成功样例）
    let env = TypeEnv::with_named(named);
    let request_ty = doc.lookup("request").unwrap();
    let response_ty = doc.lookup("response").unwrap();
    for ex in examples.iter() {
        if ex.lookup("response").is_some() {
            let req = ex.lookup("request").unwrap();
            types::validate_value(request_ty, req, &env, 0)?;
            let resp = ex.lookup("response").unwrap();
            types::validate_value(response_ty, resp, &env, 0)?;
        }
    }

    // 摘要重算
    let computed = kcj::document_digest(doc)?;
    if computed != digest {
        return Err(KitxError::new(
            "contract_mismatch",
            None,
            "contract digest does not match document content",
        ));
    }
    Ok(())
}

/// 标准目录：--standard 指向含 samples/contracts/ 的根。
#[derive(Debug, Clone)]
pub struct Standard {
    pub root: PathBuf,
}

impl Standard {
    pub fn new(root: PathBuf) -> Self {
        Standard { root }
    }

    /// 环境变量 KITX_STANDARD -> KITX_STANDARD_DIR -> 相对当前目录的 standard。
    pub fn from_env() -> Standard {
        if let Ok(p) = std::env::var("KITX_STANDARD") {
            if !p.is_empty() {
                return Standard::new(PathBuf::from(p));
            }
        }
        if let Ok(p) = std::env::var("KITX_STANDARD_DIR") {
            if !p.is_empty() {
                return Standard::new(PathBuf::from(p));
            }
        }
        Standard::new(PathBuf::from("standard"))
    }

    pub fn contracts_dir(&self) -> PathBuf {
        self.root.join("samples").join("contracts")
    }

    pub fn contract_path(&self, capability: &str, major: i64) -> PathBuf {
        self.contracts_dir()
            .join(format!("{}@{}.contract.json", capability, major))
    }

    pub fn has_contract(&self, capability: &str, major: i64) -> bool {
        self.contract_path(capability, major).is_file()
    }

    pub fn has_capability_any_major(&self, capability: &str) -> bool {
        let dir = self.contracts_dir();
        let prefix = format!("{}@", capability);
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for entry in rd.flatten() {
                if let Some(name) = entry.file_name().to_str() {
                    if name.starts_with(&prefix) && name.ends_with(".contract.json") {
                        return true;
                    }
                }
            }
        }
        false
    }

    /// 解析契约。精确文件不存在时：同 capability 有其它 major -> version_not_supported；
    /// 否则 capability_unavailable。
    pub fn load_contract(&self, capability: &str, major: i64) -> Result<JsonValue, KitxError> {
        let path = self.contract_path(capability, major);
        if !path.is_file() {
            if self.has_capability_any_major(capability) {
                return Err(KitxError::new(
                    "version_not_supported",
                    Some("major_not_supported"),
                    format!("no contract for {}@{}", capability, major),
                ));
            }
            return Err(KitxError::new(
                "capability_unavailable",
                None,
                format!("no contract for capability {}", capability),
            ));
        }
        let text = std::fs::read_to_string(&path).map_err(|e| {
            KitxError::new(
                "version_not_supported",
                None,
                format!("cannot read contract: {}", e),
            )
        })?;
        let doc = json::parse_json(&text).map_err(|e| {
            KitxError::new(
                "version_not_supported",
                None,
                format!("cannot parse contract: {}", e.to_string()),
            )
        })?;
        if let Err(e) = validate_contract_document(&doc) {
            if e.code == "version_not_supported" || e.code == "contract_mismatch" {
                return Err(e);
            }
            return Err(KitxError::new(
                "version_not_supported",
                None,
                format!("contract is invalid: {}", e.message),
            ));
        }
        let cap_ok = doc.lookup("capability").and_then(|v| v.as_str()) == Some(capability);
        let major_ok = doc.lookup("major").and_then(|v| v.as_integer()) == Some(major as i128);
        if !cap_ok || !major_ok {
            return Err(KitxError::new(
                "version_not_supported",
                None,
                "contract identity does not match requested capability/major",
            ));
        }
        Ok(doc)
    }
}

/// 便于宿主：给定契约文档取摘要。
pub fn contract_digest(doc: &JsonValue) -> Option<String> {
    doc.lookup("digest")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
}

/// 显式占位以表明 Path 被用到（供未来扩展）。
pub fn _path_exists(p: &Path) -> bool {
    p.exists()
}
