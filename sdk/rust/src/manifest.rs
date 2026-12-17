//! Provider Manifest 校验（spec/05）：schema + provides[].contractDigest 与本地契约摘要比对。

use crate::contract::{contract_digest, Standard};
use crate::error::KitxError;
use crate::json::JsonValue;
use crate::regex_lite;

const SHA_PATTERN: &str = "^sha256:[0-9a-f]{64}$";
const CAP_PATTERN: &str = "^kitx(\\.[a-z]([a-z0-9-]*[a-z0-9])?)+$";
const SEMVER_PATTERN: &str =
    "^(0|[1-9]\\d*)\\.(0|[1-9]\\d*)\\.(0|[1-9]\\d*)(-[0-9A-Za-z.-]+)?(\\+[0-9A-Za-z.-]+)?$";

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

fn int_ge(v: &JsonValue, key: &str, min: i128) -> Result<(), KitxError> {
    if let Some(x) = v.lookup(key) {
        match x.as_integer() {
            Some(n) if n >= min => {}
            Some(_) => {
                return Err(KitxError::out_of_range(format!(
                    "{} must be >= {}",
                    key, min
                )))
            }
            None => {
                return Err(KitxError::type_mismatch(format!(
                    "{} must be an integer",
                    key
                )))
            }
        }
    }
    Ok(())
}

fn check_principal_like_object(_v: &JsonValue, _what: &str) -> Result<(), KitxError> {
    Ok(())
}

pub fn validate_manifest(doc: &JsonValue, standard: &Standard) -> Result<(), KitxError> {
    if doc.as_object().is_none() {
        return Err(KitxError::type_mismatch("manifest must be an object"));
    }
    for k in [
        "schema", "provider", "provides", "requires", "runtime", "platform", "trust", "limits",
        "flags",
    ] {
        if !doc.has(k) {
            return Err(KitxError::missing(k));
        }
    }
    if gs(doc, "schema")? != "kitx.provider-manifest/1" {
        return Err(KitxError::type_mismatch(
            "schema must be kitx.provider-manifest/1",
        ));
    }

    // provider
    let provider = doc
        .lookup("provider")
        .ok_or_else(|| KitxError::missing("provider"))?;
    if provider.as_object().is_none() {
        return Err(KitxError::type_mismatch("provider must be an object"));
    }
    keys(provider, &["id", "version", "publisher", "distribution"])?;
    let pid = gs(provider, "id")?;
    if !regex_lite::is_match(CAP_PATTERN, pid) {
        return Err(KitxError::type_mismatch("invalid provider.id"));
    }
    // spec/05 §2：kitx.host.unbound 是宿主保留身份，任何真实 Provider 都不得使用（errata E7）。
    if pid == crate::invocation::KITX_HOST_UNBOUND {
        return Err(KitxError::invalid_plain(
            "provider.id kitx.host.unbound is reserved for the host (pre-binding only)",
        ));
    }
    let pver = gs(provider, "version")?;
    if !regex_lite::is_match(SEMVER_PATTERN, pver) {
        return Err(KitxError::type_mismatch(
            "provider.version must be SemVer 2.0.0",
        ));
    }
    let publisher = provider
        .lookup("publisher")
        .ok_or_else(|| KitxError::missing("publisher"))?;
    if publisher.as_object().is_none() {
        return Err(KitxError::type_mismatch("publisher must be an object"));
    }
    keys(publisher, &["kind", "id"])?;
    let pkind = gs(publisher, "kind")?;
    if !matches!(pkind, "repository" | "account" | "organization" | "builtin") {
        return Err(KitxError::type_mismatch("invalid publisher.kind"));
    }
    let pubid = gs(publisher, "id")?;
    let pubid_len = pubid.chars().count();
    if pubid_len < 1 || pubid_len > 128 {
        return Err(KitxError::out_of_range(
            "publisher.id length must be 1..=128",
        ));
    }
    let dist = provider
        .lookup("distribution")
        .ok_or_else(|| KitxError::missing("distribution"))?;
    if dist.as_object().is_none() {
        return Err(KitxError::type_mismatch("distribution must be an object"));
    }
    keys(dist, &["kind", "path", "packageDigest"])?;
    let dkind = gs(dist, "kind")?;
    if !matches!(dkind, "in_repo" | "kxp" | "builtin") {
        return Err(KitxError::type_mismatch("invalid distribution.kind"));
    }
    if let Some(p) = dist.lookup("path") {
        let s = p
            .as_str()
            .ok_or_else(|| KitxError::type_mismatch("distribution.path must be a string"))?;
        if s.chars().count() > 512 {
            return Err(KitxError::out_of_range("distribution.path too long"));
        }
    }
    if let Some(d) = dist.lookup("packageDigest") {
        let s = d.as_str().ok_or_else(|| {
            KitxError::type_mismatch("distribution.packageDigest must be a string")
        })?;
        if !regex_lite::is_match(SHA_PATTERN, s) {
            return Err(KitxError::type_mismatch(
                "invalid distribution.packageDigest",
            ));
        }
    } else if dkind == "kxp" {
        return Err(KitxError::missing("distribution.packageDigest"));
    }

    // provides
    let provides = doc
        .lookup("provides")
        .and_then(|v| v.as_array())
        .ok_or_else(|| KitxError::type_mismatch("provides must be an array"))?;
    if provides.is_empty() {
        return Err(KitxError::type_mismatch("provides must not be empty"));
    }
    let mut seen_caps: Vec<String> = Vec::new();
    for p in provides.iter() {
        if p.as_object().is_none() {
            return Err(KitxError::type_mismatch("provides item must be an object"));
        }
        keys(p, &["capability", "major", "minor", "contractDigest"])?;
        let cap = gs(p, "capability")?;
        if !regex_lite::is_match(CAP_PATTERN, cap) {
            return Err(KitxError::type_mismatch("invalid provides.capability"));
        }
        let major = match p.lookup("major").and_then(|v| v.as_integer()) {
            Some(n) if n >= 1 => n,
            Some(_) => return Err(KitxError::out_of_range("provides.major must be >= 1")),
            None => return Err(KitxError::missing("major")),
        };
        if let Some(mn) = p.lookup("minor") {
            match mn.as_integer() {
                Some(n) if n >= 0 => {}
                _ => {
                    return Err(KitxError::type_mismatch(
                        "provides.minor must be a non-negative integer",
                    ))
                }
            }
        }
        let cd = gs(p, "contractDigest")?;
        if !regex_lite::is_match(SHA_PATTERN, cd) {
            return Err(KitxError::type_mismatch("invalid provides.contractDigest"));
        }
        let key = format!("{}@{}", cap, major);
        if seen_caps.iter().any(|x| x == &key) {
            return Err(KitxError::type_mismatch("duplicate provides capability"));
        }
        seen_caps.push(key);
    }

    // requires
    let req = doc
        .lookup("requires")
        .ok_or_else(|| KitxError::missing("requires"))?;
    if req.as_object().is_none() {
        return Err(KitxError::type_mismatch("requires must be an object"));
    }
    keys(req, &["capabilities", "permissions"])?;
    if let Some(caps) = req.lookup("capabilities") {
        let arr = caps
            .as_array()
            .ok_or_else(|| KitxError::type_mismatch("requires.capabilities must be an array"))?;
        for c in arr.iter() {
            let s = c.as_str().ok_or_else(|| {
                KitxError::type_mismatch("requires.capabilities items must be strings")
            })?;
            if !regex_lite::is_match("^kitx(\\.[a-z]([a-z0-9-]*[a-z0-9])?)+@[1-9][0-9]*$", s) {
                return Err(KitxError::type_mismatch(
                    "invalid requires.capabilities item",
                ));
            }
        }
    }
    if let Some(perms) = req.lookup("permissions") {
        let arr = perms
            .as_array()
            .ok_or_else(|| KitxError::type_mismatch("requires.permissions must be an array"))?;
        for p in arr.iter() {
            if p.as_object().is_none() {
                return Err(KitxError::type_mismatch(
                    "requires.permissions item must be an object",
                ));
            }
            keys(p, &["scope", "resource"])?;
            let _ = gs(p, "scope")?;
            if let Some(r) = p.lookup("resource") {
                let s = r.as_str().ok_or_else(|| {
                    KitxError::type_mismatch("requires.permissions.resource must be a string")
                })?;
                if s.chars().count() > 512 {
                    return Err(KitxError::out_of_range(
                        "requires.permissions.resource too long",
                    ));
                }
            }
        }
    }

    // runtime
    let runtime = doc
        .lookup("runtime")
        .ok_or_else(|| KitxError::missing("runtime"))?;
    if runtime.as_object().is_none() {
        return Err(KitxError::type_mismatch("runtime must be an object"));
    }
    keys(runtime, &["kind", "entry", "adapterVersion"])?;
    let rk = gs(runtime, "kind")?;
    if !matches!(rk, "rust-native" | "dotnet" | "python" | "wasm") {
        return Err(KitxError::type_mismatch("invalid runtime.kind"));
    }
    let av = gs(runtime, "adapterVersion")?;
    if !regex_lite::is_match("^[1-9][0-9]*$", av) {
        return Err(KitxError::type_mismatch("invalid runtime.adapterVersion"));
    }
    if let Some(e) = runtime.lookup("entry") {
        let s = e
            .as_str()
            .ok_or_else(|| KitxError::type_mismatch("runtime.entry must be a string"))?;
        if s.chars().count() > 512 {
            return Err(KitxError::out_of_range("runtime.entry too long"));
        }
    }

    // platform
    let platform = doc
        .lookup("platform")
        .ok_or_else(|| KitxError::missing("platform"))?;
    if platform.as_object().is_none() {
        return Err(KitxError::type_mismatch("platform must be an object"));
    }
    keys(platform, &["os", "arch"])?;
    for (key, allowed) in [
        ("os", &["windows", "linux", "macos", "android", "ios"][..]),
        ("arch", &["x86_64", "aarch64", "x86", "armv7"][..]),
    ] {
        let arr = match platform.lookup(key).and_then(|v| v.as_array()) {
            Some(a) => a,
            None => return Err(KitxError::missing(key)),
        };
        if arr.is_empty() {
            return Err(KitxError::type_mismatch(format!(
                "platform.{} must not be empty",
                key
            )));
        }
        let mut seen: Vec<&str> = Vec::new();
        for item in arr.iter() {
            let s = match item.as_str() {
                Some(s) => s,
                None => return Err(KitxError::type_mismatch("platform entries must be strings")),
            };
            if !allowed.contains(&s) {
                return Err(KitxError::type_mismatch(format!(
                    "invalid platform.{} value",
                    key
                )));
            }
            if seen.contains(&s) {
                return Err(KitxError::type_mismatch(format!(
                    "duplicate platform.{} value",
                    key
                )));
            }
            seen.push(s);
        }
    }

    // trust
    let trust = doc
        .lookup("trust")
        .ok_or_else(|| KitxError::missing("trust"))?;
    if trust.as_object().is_none() {
        return Err(KitxError::type_mismatch("trust must be an object"));
    }
    keys(trust, &["level", "justification"])?;
    let level = gs(trust, "level")?;
    if !matches!(level, "restricted" | "isolated" | "trusted") {
        return Err(KitxError::type_mismatch("invalid trust.level"));
    }
    if let Some(j) = trust.lookup("justification") {
        let s = j
            .as_str()
            .ok_or_else(|| KitxError::type_mismatch("trust.justification must be a string"))?;
        if s.chars().count() > 1024 {
            return Err(KitxError::out_of_range("trust.justification too long"));
        }
    }

    // limits
    let limits = doc
        .lookup("limits")
        .ok_or_else(|| KitxError::missing("limits"))?;
    if limits.as_object().is_none() {
        return Err(KitxError::type_mismatch("limits must be an object"));
    }
    keys(
        limits,
        &["maxConcurrency", "memoryMiB", "cpuMs", "gpuMemoryMiB"],
    )?;
    for k in ["maxConcurrency", "memoryMiB", "cpuMs", "gpuMemoryMiB"] {
        int_ge(limits, k, 1)?;
    }

    // lifecycle (optional)
    if let Some(lc) = doc.lookup("lifecycle") {
        if lc.as_object().is_none() {
            return Err(KitxError::type_mismatch("lifecycle must be an object"));
        }
        keys(
            lc,
            &[
                "startMode",
                "readyTimeoutMs",
                "stopTimeoutMs",
                "healthCheck",
            ],
        )?;
        if let Some(sm) = lc.lookup("startMode") {
            if sm.as_str() != Some("in_process") && sm.as_str() != Some("child_process") {
                return Err(KitxError::type_mismatch("invalid lifecycle.startMode"));
            }
        }
        int_ge(lc, "readyTimeoutMs", 1)?;
        int_ge(lc, "stopTimeoutMs", 0)?;
        if let Some(hc) = lc.lookup("healthCheck") {
            if hc.as_object().is_none() {
                return Err(KitxError::type_mismatch(
                    "lifecycle.healthCheck must be an object",
                ));
            }
            if let Some(c) = hc.lookup("capability") {
                if c.as_str().is_none() {
                    return Err(KitxError::type_mismatch(
                        "healthCheck.capability must be a string",
                    ));
                }
            }
            int_ge(hc, "intervalMs", 100)?;
        }
    }

    // flags
    let flags = doc
        .lookup("flags")
        .ok_or_else(|| KitxError::missing("flags"))?;
    if flags.as_object().is_none() {
        return Err(KitxError::type_mismatch("flags must be an object"));
    }
    keys(
        flags,
        &["testOnly", "deprecated", "experimental", "replacedBy"],
    )?;
    for k in ["testOnly", "deprecated", "experimental"] {
        if let Some(v) = flags.lookup(k) {
            if v.as_bool().is_none() {
                return Err(KitxError::type_mismatch(format!(
                    "flags.{} must be a boolean",
                    k
                )));
            }
        }
    }
    if let Some(r) = flags.lookup("replacedBy") {
        let s = r
            .as_str()
            .ok_or_else(|| KitxError::type_mismatch("flags.replacedBy must be a string"))?;
        if s.chars().count() > 256 {
            return Err(KitxError::out_of_range("flags.replacedBy too long"));
        }
    }

    // provides[].contractDigest 与本地契约库一致（spec/05 §9 step 3）
    for p in provides.iter() {
        let cap = p
            .lookup("capability")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let major = p.lookup("major").and_then(|v| v.as_integer()).unwrap_or(0);
        let declared = p
            .lookup("contractDigest")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let contract = standard.load_contract(cap, major as i64)?;
        let actual = contract_digest(&contract).unwrap_or_default();
        if actual.as_str() != declared {
            return Err(KitxError::new(
                "contract_mismatch",
                None,
                format!("contractDigest mismatch for {}@{}", cap, major),
            ));
        }
    }

    let _ = check_principal_like_object(doc, "manifest");
    Ok(())
}
