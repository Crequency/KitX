//! Principal / Grant 校验与 spec/09 §5 的有效范围判定（纯函数部分，步骤 1–5）。

use std::time::{SystemTime, UNIX_EPOCH};

use crate::error::KitxError;
use crate::json::JsonValue;
use crate::regex_lite;

const CAP_PATTERN: &str = "^kitx(\\.[a-z]([a-z0-9-]*[a-z0-9])?)+$";
const CAP_PATTERN_IN_GRANT: &str =
    "^(\\*|[a-z]([a-z0-9-]*[a-z0-9])?)(\\.([a-z]([a-z0-9-]*[a-z0-9])?|\\*))*(@([1-9][0-9]*|\\*))?$";

fn gs<'a>(v: &'a JsonValue, key: &str) -> Result<&'a str, KitxError> {
    match v.lookup(key) {
        None => Err(KitxError::missing(key)),
        Some(x) => x
            .as_str()
            .ok_or_else(|| KitxError::type_mismatch(format!("{} must be a string", key))),
    }
}

fn keys(v: &JsonValue, allowed: &[&str]) -> Result<(), KitxError> {
    if let Some(pairs) = v.as_object() {
        for (k, _) in pairs.iter() {
            if !allowed.contains(&k.as_str()) {
                return Err(KitxError::unknown_field(k));
            }
        }
    }
    Ok(())
}

fn validate_principal(v: &JsonValue) -> Result<(), KitxError> {
    if v.as_object().is_none() {
        return Err(KitxError::type_mismatch("principal must be an object"));
    }
    keys(v, &["kind", "id", "accountId", "deviceId", "onBehalfOf"])?;
    let kind = gs(v, "kind")?;
    if !matches!(
        kind,
        "account"
            | "device"
            | "local_user"
            | "provider_instance"
            | "workflow_instance"
            | "agent_session"
    ) {
        return Err(KitxError::type_mismatch("invalid principal.kind"));
    }
    let id = gs(v, "id")?;
    let n = id.chars().count();
    if n < 1 || n > 128 {
        return Err(KitxError::out_of_range(
            "principal.id length must be 1..=128",
        ));
    }
    for k in ["accountId", "deviceId"] {
        if let Some(x) = v.lookup(k) {
            if x.as_str().is_none() {
                return Err(KitxError::type_mismatch(format!(
                    "principal.{} must be a string",
                    k
                )));
            }
        }
    }
    if let Some(ob) = v.lookup("onBehalfOf") {
        validate_principal(ob)?;
    }
    Ok(())
}

/// Grant 结构校验（principal-grant.schema.json 的 grant 分支）。
pub fn validate_grant(g: &JsonValue) -> Result<(), KitxError> {
    if g.as_object().is_none() {
        return Err(KitxError::type_mismatch("grant must be an object"));
    }
    keys(
        g,
        &[
            "grantId",
            "issuer",
            "subject",
            "capabilities",
            "resources",
            "constraints",
            "delegable",
            "delegationChain",
            "revokedAt",
        ],
    )?;
    let gid = gs(g, "grantId")?;
    if !regex_lite::is_match("^grant-[A-Za-z0-9._-]{1,64}$", gid) {
        return Err(KitxError::type_mismatch("invalid grantId"));
    }
    let issuer = g
        .lookup("issuer")
        .ok_or_else(|| KitxError::missing("issuer"))?;
    validate_principal(issuer)?;
    let subject = g
        .lookup("subject")
        .ok_or_else(|| KitxError::missing("subject"))?;
    validate_principal(subject)?;
    let caps = g
        .lookup("capabilities")
        .and_then(|v| v.as_array())
        .ok_or_else(|| KitxError::missing("capabilities"))?;
    if caps.is_empty() {
        return Err(KitxError::type_mismatch("capabilities must not be empty"));
    }
    for c in caps.iter() {
        let s = c
            .as_str()
            .ok_or_else(|| KitxError::type_mismatch("capabilities items must be strings"))?;
        if !regex_lite::is_match(CAP_PATTERN_IN_GRANT, s) {
            return Err(KitxError::type_mismatch("invalid capability pattern"));
        }
    }
    let resources = g
        .lookup("resources")
        .and_then(|v| v.as_array())
        .ok_or_else(|| KitxError::missing("resources"))?;
    for r in resources.iter() {
        if r.as_object().is_none() {
            return Err(KitxError::type_mismatch(
                "resource pattern must be an object",
            ));
        }
        keys(r, &["kind", "pattern"])?;
        let kind = gs(r, "kind")?;
        if !matches!(
            kind,
            "path" | "display" | "media" | "device" | "resource" | "network"
        ) {
            return Err(KitxError::type_mismatch("invalid resource pattern kind"));
        }
        let pat = gs(r, "pattern")?;
        let n = pat.chars().count();
        if n < 1 || n > 512 {
            return Err(KitxError::out_of_range(
                "resource pattern length must be 1..=512",
            ));
        }
    }
    if let Some(c) = g.lookup("constraints") {
        if c.as_object().is_none() {
            return Err(KitxError::type_mismatch("constraints must be an object"));
        }
        keys(
            c,
            &[
                "expiresAt",
                "maxCalls",
                "maxConcurrency",
                "maxBytes",
                "costUnits",
                "timeWindow",
                "requireApproval",
            ],
        )?;
        if let Some(e) = c.lookup("expiresAt") {
            if e.as_str().is_none() {
                return Err(KitxError::type_mismatch(
                    "constraints.expiresAt must be a string",
                ));
            }
        }
        for (k, minv) in [
            ("maxCalls", 0i128),
            ("maxConcurrency", 1i128),
            ("maxBytes", 0i128),
            ("costUnits", 0i128),
        ] {
            if let Some(x) = c.lookup(k) {
                match x.as_integer() {
                    Some(n) if n >= minv => {}
                    Some(_) => {
                        return Err(KitxError::out_of_range(format!(
                            "constraints.{} out of range",
                            k
                        )))
                    }
                    None => {
                        return Err(KitxError::type_mismatch(format!(
                            "constraints.{} must be an integer",
                            k
                        )))
                    }
                }
            }
        }
        if let Some(tw) = c.lookup("timeWindow") {
            if tw.as_object().is_none() {
                return Err(KitxError::type_mismatch("timeWindow must be an object"));
            }
            keys(tw, &["from", "to", "timeZone"])?;
            for k in ["from", "to"] {
                let s = gs(tw, k)?;
                if !regex_lite::is_match("^([01][0-9]|2[0-3]):[0-5][0-9]$", s) {
                    return Err(KitxError::type_mismatch("invalid timeWindow time"));
                }
            }
            if let Some(tz) = tw.lookup("timeZone") {
                if tz.as_str().is_none() {
                    return Err(KitxError::type_mismatch(
                        "timeWindow.timeZone must be a string",
                    ));
                }
            }
        }
        if let Some(x) = c.lookup("requireApproval") {
            if x.as_bool().is_none() {
                return Err(KitxError::type_mismatch(
                    "requireApproval must be a boolean",
                ));
            }
        }
    }
    if g.lookup("delegable").and_then(|v| v.as_bool()).is_none() {
        return Err(KitxError::missing("delegable"));
    }
    if let Some(chain) = g.lookup("delegationChain") {
        let arr = chain
            .as_array()
            .ok_or_else(|| KitxError::type_mismatch("delegationChain must be an array"))?;
        for x in arr.iter() {
            if x.as_str().is_none() {
                return Err(KitxError::type_mismatch(
                    "delegationChain items must be strings",
                ));
            }
        }
    }
    if let Some(r) = g.lookup("revokedAt") {
        if r.as_str().is_none() {
            return Err(KitxError::type_mismatch("revokedAt must be a string"));
        }
    }
    Ok(())
}

/// 能力模式匹配（spec/09 §3.1）。缺省 @major 等价于 @*。
pub fn capability_pattern_matches(pattern: &str, capability: &str, major: i64) -> bool {
    let (cap_pat, major_pat) = match pattern.rfind('@') {
        Some(i) => (&pattern[..i], Some(&pattern[i + 1..])),
        None => (pattern, None),
    };
    if let Some(mp) = major_pat {
        if mp != "*" {
            match mp.parse::<i64>() {
                Ok(n) if n == major => {}
                _ => return false,
            }
        }
    }
    if cap_pat == "*" {
        return true;
    }
    let pp: Vec<&str> = cap_pat.split('.').collect();
    let cc: Vec<&str> = capability.split('.').collect();
    if pp.len() != cc.len() {
        return false;
    }
    for i in 0..pp.len() {
        if pp[i] == "*" {
            continue;
        }
        if pp[i] != cc[i] {
            return false;
        }
    }
    true
}

/// grant 资源模式是否覆盖请求的资源模式。
pub fn resource_covers(grant_res: &JsonValue, req_res: &JsonValue) -> bool {
    let gk = grant_res
        .lookup("kind")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let rk = req_res
        .lookup("kind")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if gk != rk {
        return false;
    }
    let gp = grant_res
        .lookup("pattern")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let rp = req_res
        .lookup("pattern")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if gp == "*" || gp == rp {
        return true;
    }
    if gk == "media" {
        if let Some(prefix) = gp.strip_suffix('*') {
            if prefix.ends_with('/') && rp.starts_with(prefix) {
                return true;
            }
        }
    }
    if gk == "path" {
        if let Some(prefix) = gp.strip_suffix("/**") {
            let pfx = format!("{}/", prefix);
            if rp == prefix || rp.starts_with(&pfx) {
                return true;
            }
            if let Some(stem) = rp.strip_suffix("/**") {
                if stem == prefix || stem.starts_with(&pfx) {
                    return true;
                }
            }
        }
    }
    false
}

fn parse_time_to_minutes(s: &str) -> Option<u32> {
    let mut parts = s.split(':');
    let h: u32 = parts.next()?.parse().ok()?;
    let m: u32 = parts.next()?.parse().ok()?;
    Some(h * 60 + m)
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let yy = if m <= 2 { y - 1 } else { y };
    let era = if yy >= 0 { yy } else { yy - 399 } / 400;
    let yoe = yy - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn parse_utc_secs(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 20
        || b[4] != b'-'
        || b[7] != b'-'
        || b[10] != b'T'
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    let num = |a: usize, z: usize| -> Option<i64> { s.get(a..z)?.parse::<i64>().ok() };
    let y = num(0, 4)?;
    let m = num(5, 7)?;
    let d = num(8, 10)?;
    let hh = num(11, 13)?;
    let mm = num(14, 16)?;
    let ss = num(17, 19)?;
    Some(days_from_civil(y, m, d) * 86400 + hh * 3600 + mm * 60 + ss)
}

fn now_secs() -> i64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_secs() as i64,
        Err(_) => 0,
    }
}

fn validate_grant_request(req: &JsonValue) -> Result<(), KitxError> {
    if req.as_object().is_none() {
        return Err(KitxError::type_mismatch("grant request must be an object"));
    }
    let cap = gs(req, "capability")?;
    if !regex_lite::is_match(CAP_PATTERN, cap) {
        return Err(KitxError::type_mismatch("invalid request.capability"));
    }
    match req.lookup("major").and_then(|v| v.as_integer()) {
        Some(n) if n >= 1 => {}
        Some(_) => return Err(KitxError::out_of_range("request.major must be >= 1")),
        None => return Err(KitxError::missing("major")),
    }
    let resources = req
        .lookup("resources")
        .and_then(|v| v.as_array())
        .ok_or_else(|| KitxError::missing("resources"))?;
    for r in resources.iter() {
        if r.as_object().is_none() {
            return Err(KitxError::type_mismatch(
                "request resource must be an object",
            ));
        }
        keys(r, &["kind", "pattern"])?;
        let _ = gs(r, "kind")?;
        let _ = gs(r, "pattern")?;
    }
    Ok(())
}

fn deny(message: impl Into<String>) -> KitxError {
    KitxError::new("permission.denied", None, message)
}

/// spec/09 §5 的纯函数判定（步骤 1–5；审批/撤销新鲜度不在此处执行）。
pub fn evaluate_grant(grant: &JsonValue, request: &JsonValue) -> Result<(), KitxError> {
    // 步骤 1：主体禁用（request 没有禁用字段；省略）
    // 步骤 2：未撤销、未过期
    if grant.lookup("revokedAt").is_some() {
        return Err(KitxError::new(
            "permission.revoked",
            None,
            "grant has been revoked",
        ));
    }
    if let Some(exp) = grant
        .lookup("constraints")
        .and_then(|c| c.lookup("expiresAt"))
        .and_then(|v| v.as_str())
    {
        if let Some(ts) = parse_utc_secs(exp) {
            if ts <= now_secs() {
                return Err(deny("grant has expired"));
            }
        }
    }

    // 步骤 3：能力匹配
    let cap = request
        .lookup("capability")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let major = request
        .lookup("major")
        .and_then(|v| v.as_integer())
        .unwrap_or(0) as i64;
    let caps = grant
        .lookup("capabilities")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let mut matched = false;
    for c in caps.iter() {
        if let Some(pat) = c.as_str() {
            if capability_pattern_matches(pat, cap, major) {
                matched = true;
                break;
            }
        }
    }
    if !matched {
        return Err(deny(format!(
            "no grant matches capability {}@{}",
            cap, major
        )));
    }

    // 步骤 4：资源匹配
    let req_res = request
        .lookup("resources")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let grant_res = grant
        .lookup("resources")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let mut missing: Vec<String> = Vec::new();
    for r in req_res.iter() {
        if !grant_res.iter().any(|g| resource_covers(g, r)) {
            let kind = r.lookup("kind").and_then(|v| v.as_str()).unwrap_or("");
            let pat = r.lookup("pattern").and_then(|v| v.as_str()).unwrap_or("");
            missing.push(format!("{}:{}", kind, pat));
        }
    }
    if !missing.is_empty() {
        return Err(deny(format!(
            "grant does not cover resource requirements: {}",
            missing.join(", ")
        )));
    }

    // 步骤 5：约束（只能检查可纯函数判定的时间窗；次数/并发/字节/费用无用量输入）
    if let Some(tw) = grant
        .lookup("constraints")
        .and_then(|c| c.lookup("timeWindow"))
    {
        let tz_ok = match tw.lookup("timeZone").and_then(|v| v.as_str()) {
            None => true,
            Some("UTC") | Some("Etc/UTC") => true,
            Some(_) => false,
        };
        if tz_ok {
            if let (Some(from), Some(to)) = (
                tw.lookup("from")
                    .and_then(|v| v.as_str())
                    .and_then(parse_time_to_minutes),
                tw.lookup("to")
                    .and_then(|v| v.as_str())
                    .and_then(parse_time_to_minutes),
            ) {
                let now = (now_secs().rem_euclid(86400) / 60) as u32;
                let inside = if from <= to {
                    now >= from && now < to
                } else {
                    now >= from || now < to
                };
                if !inside {
                    return Err(KitxError::new(
                        "permission.denied",
                        Some("outside_time_window"),
                        "current time is outside the grant timeWindow",
                    ));
                }
            }
        }
    }

    Ok(())
}

/// subject=grant 的 input.value：{grant, request:{capability,major,resources}}。
pub fn evaluate_grant_subject(value: &JsonValue) -> Result<(), KitxError> {
    if value.as_object().is_none() {
        return Err(KitxError::type_mismatch(
            "grant subject input must be an object",
        ));
    }
    let grant = value
        .lookup("grant")
        .ok_or_else(|| KitxError::missing("grant"))?;
    let request = value
        .lookup("request")
        .ok_or_else(|| KitxError::missing("request"))?;
    validate_grant(grant)?;
    validate_grant_request(request)?;
    evaluate_grant(grant, request)
}
