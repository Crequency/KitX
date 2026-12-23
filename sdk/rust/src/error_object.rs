//! Error 对象校验（spec/07）：结构 + 码表 + layer/retryable 一致性。

use crate::error::{lookup_code, KitxError};
use crate::json::JsonValue;

pub fn validate_error_object(v: &JsonValue) -> Result<(), KitxError> {
    if v.as_object().is_none() {
        return Err(KitxError::type_mismatch("error object must be an object"));
    }
    for k in ["code", "layer", "retryable", "message"] {
        if !v.has(k) {
            return Err(KitxError::missing(k));
        }
    }
    let code = match v.lookup("code").and_then(|x| x.as_str()) {
        Some(s) => s,
        None => return Err(KitxError::type_mismatch("error.code must be a string")),
    };
    let layer = match v.lookup("layer").and_then(|x| x.as_str()) {
        Some(s) => s,
        None => return Err(KitxError::type_mismatch("error.layer must be a string")),
    };
    if !matches!(
        layer,
        "contract" | "protocol" | "lifecycle" | "permission" | "resource" | "transport"
    ) {
        return Err(KitxError::type_mismatch("invalid error.layer"));
    }
    let retryable = match v.lookup("retryable").and_then(|x| x.as_bool()) {
        Some(b) => b,
        None => {
            return Err(KitxError::type_mismatch(
                "error.retryable must be a boolean",
            ))
        }
    };
    let message = match v.lookup("message").and_then(|x| x.as_str()) {
        Some(s) => s,
        None => return Err(KitxError::type_mismatch("error.message must be a string")),
    };
    let mlen = message.chars().count();
    if mlen < 1 || mlen > 512 {
        return Err(KitxError::out_of_range(
            "error.message length must be 1..=512",
        ));
    }
    if message.contains('\n') || message.contains('\r') {
        return Err(KitxError::type_mismatch(
            "error.message must be a single line",
        ));
    }
    if let Some(details) = v.lookup("details") {
        if details.as_object().is_none() {
            return Err(KitxError::type_mismatch("error.details must be an object"));
        }
    }
    if let Some(ra) = v.lookup("retryAfterMs") {
        match ra.as_integer() {
            Some(n) if n >= 0 => {}
            Some(_) => return Err(KitxError::out_of_range("retryAfterMs must be >= 0")),
            None => return Err(KitxError::type_mismatch("retryAfterMs must be an integer")),
        }
    }

    let info = match lookup_code(code) {
        Some(i) => i,
        None => {
            return Err(KitxError::invalid_plain(format!(
                "unknown error code: {}",
                code
            )))
        }
    };
    if info.layer != layer {
        return Err(KitxError::invalid_plain(format!(
            "error.layer '{}' does not match layer of code '{}'",
            layer, code
        )));
    }
    if info.retryable != retryable {
        return Err(KitxError::invalid_plain(format!(
            "error.retryable does not match code '{}'",
            code
        )));
    }
    Ok(())
}
