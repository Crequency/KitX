//! ResourceRef（spec/08）：结构校验与派生 URI。

use crate::datetime;
use crate::error::KitxError;
use crate::json::JsonValue;
use crate::regex_lite;

const ALLOWED: &[&str] = &[
    "owner",
    "fileId",
    "revision",
    "digest",
    "size",
    "mediaType",
    "immutable",
    "uploadedAt",
    "expiresAt",
    "storage",
];

fn require_str<'a>(v: &'a JsonValue, field: &str) -> Result<&'a str, KitxError> {
    match v.lookup(field) {
        None => Err(KitxError::missing(field)),
        Some(x) => x
            .as_str()
            .ok_or_else(|| KitxError::type_mismatch(format!("{} must be a string", field))),
    }
}

fn require_bool(v: &JsonValue, field: &str) -> Result<bool, KitxError> {
    match v.lookup(field) {
        None => Err(KitxError::missing(field)),
        Some(x) => x
            .as_bool()
            .ok_or_else(|| KitxError::type_mismatch(format!("{} must be a boolean", field))),
    }
}

/// 规范 UInt64 字符串；revision 还需从 1 起。
fn validate_uint64_string(s: &str, field: &str, min_one: bool) -> Result<(), KitxError> {
    if s == "0" && min_one {
        return Err(KitxError::out_of_range(format!("{} must be >= 1", field)));
    }
    let canonical = if min_one {
        regex_lite::is_match("^[1-9][0-9]{0,19}$", s)
    } else {
        regex_lite::is_match("^(0|[1-9][0-9]{0,19})$", s)
    };
    if !canonical {
        let all_digits = !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        if all_digits {
            // 前导零或其他数字形态：用范围错误表达（值域/规范形态不确定）。
            return Err(KitxError::out_of_range(format!(
                "{} is not a canonical UInt64",
                field
            )));
        }
        return Err(KitxError::type_mismatch(format!(
            "{} must be a canonical UInt64 string",
            field
        )));
    }
    if s.parse::<u64>().is_err() {
        return Err(KitxError::out_of_range(format!(
            "{} out of UInt64 range",
            field
        )));
    }
    Ok(())
}

pub fn validate_media_type(s: &str) -> Result<(), KitxError> {
    if s.chars().count() > 255 {
        return Err(KitxError::out_of_range("mediaType exceeds 255 characters"));
    }
    let pat =
        "^[a-z0-9][a-z0-9!#$&^_.+-]{0,63}/[a-z0-9][a-z0-9!#$&^_.+-]{0,63}(;[a-zA-Z0-9=._-]+)*$";
    if regex_lite::is_match(pat, s) {
        Ok(())
    } else {
        Err(KitxError::type_mismatch(
            "mediaType must be a lowercase type/subtype",
        ))
    }
}

/// requirement 形如 image/* 或 image/png；actual 可带参数。
pub fn media_type_matches(requirement: &str, actual: &str) -> bool {
    let actual_base = actual.split(';').next().unwrap_or(actual);
    if requirement == "*" {
        return true;
    }
    if let Some(prefix) = requirement.strip_suffix('*') {
        return actual_base.starts_with(prefix);
    }
    actual_base == requirement
}

pub fn validate_resource_ref(v: &JsonValue) -> Result<(), KitxError> {
    let pairs = match v.as_object() {
        Some(p) => p,
        None => return Err(KitxError::type_mismatch("ResourceRef must be an object")),
    };
    for (k, _) in pairs.iter() {
        if !ALLOWED.contains(&k.as_str()) {
            return Err(KitxError::unknown_field(k));
        }
    }

    let owner = v
        .lookup("owner")
        .ok_or_else(|| KitxError::missing("owner"))?;
    let opairs = owner
        .as_object()
        .ok_or_else(|| KitxError::type_mismatch("owner must be an object"))?;
    for (k, _) in opairs.iter() {
        if k != "account" && k != "device" {
            return Err(KitxError::unknown_field(k));
        }
    }
    let account = require_str(owner, "account")?;
    let device = require_str(owner, "device")?;
    if !regex_lite::is_match("^acct-[A-Za-z0-9._-]{1,64}$", account) {
        return Err(KitxError::type_mismatch(
            "owner.account must match acct-...",
        ));
    }
    if !regex_lite::is_match("^dev-[A-Za-z0-9._-]{1,64}$", device) {
        return Err(KitxError::type_mismatch("owner.device must match dev-..."));
    }

    let file_id = require_str(v, "fileId")?;
    if !regex_lite::is_match(
        "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        file_id,
    ) {
        return Err(KitxError::type_mismatch(
            "fileId must be a lowercase hyphenated UUID",
        ));
    }

    let revision = require_str(v, "revision")?;
    validate_uint64_string(revision, "revision", true)?;

    let digest = require_str(v, "digest")?;
    if !regex_lite::is_match("^sha256:[0-9a-f]{64}$", digest) {
        return Err(KitxError::type_mismatch(
            "digest must be sha256:<64 lowercase hex>",
        ));
    }

    let size = require_str(v, "size")?;
    validate_uint64_string(size, "size", false)?;

    let media_type = require_str(v, "mediaType")?;
    validate_media_type(media_type)?;

    let _immutable = require_bool(v, "immutable")?;

    let uploaded = require_str(v, "uploadedAt")?;
    datetime::validate_datetime(uploaded, None)?;

    if let Some(exp) = v.lookup("expiresAt") {
        let s = exp
            .as_str()
            .ok_or_else(|| KitxError::type_mismatch("expiresAt must be a string"))?;
        datetime::validate_datetime(s, None)?;
    }

    if let Some(storage) = v.lookup("storage") {
        if storage.as_object().is_none() {
            return Err(KitxError::type_mismatch("storage must be an object"));
        }
        if let Some(kind) = storage.lookup("kind") {
            let ok = match kind.as_str() {
                Some("node") | Some("object") | Some("disk") => true,
                _ => false,
            };
            if !ok {
                return Err(KitxError::type_mismatch(
                    "storage.kind must be node|object|disk",
                ));
            }
        }
        if let Some(id) = storage.lookup("id") {
            if id.as_str().is_none() {
                return Err(KitxError::type_mismatch("storage.id must be a string"));
            }
        }
    }
    Ok(())
}

/// kitx-tmpfs://<owner.account>/<owner.device>/<fileId>@<revision>
pub fn derive_uri(v: &JsonValue) -> Result<String, KitxError> {
    validate_resource_ref(v)?;
    let owner = v
        .lookup("owner")
        .ok_or_else(|| KitxError::missing("owner"))?;
    let account = require_str(owner, "account")?;
    let device = require_str(owner, "device")?;
    let file_id = require_str(v, "fileId")?;
    let revision = require_str(v, "revision")?;
    Ok(format!(
        "kitx-tmpfs://{}/{}/{}@{}",
        account, device, file_id, revision
    ))
}
