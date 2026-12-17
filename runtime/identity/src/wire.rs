//! JSON wire 的公共取值助手（仅本 crate 内部使用）。

use serde_json::{Map, Value};

use crate::error::{IdentityError, IdentityErrorKind};

pub(crate) fn object<'a>(
    value: &'a Value,
    what: &str,
) -> Result<&'a Map<String, Value>, IdentityError> {
    value.as_object().ok_or_else(|| {
        IdentityError::new(
            IdentityErrorKind::InvalidField,
            format!("{what} must be a JSON object"),
        )
    })
}

pub(crate) fn reject_unknown_fields(
    object: &Map<String, Value>,
    allowed: &[&str],
    what: &str,
) -> Result<(), IdentityError> {
    for key in object.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(IdentityError::new(
                IdentityErrorKind::InvalidField,
                format!("{what} has an unknown field: {key}"),
            ));
        }
    }
    Ok(())
}

pub(crate) fn required_str<'a>(
    object: &'a Map<String, Value>,
    field: &str,
    what: &str,
) -> Result<&'a str, IdentityError> {
    match object.get(field) {
        Some(Value::String(text)) => Ok(text.as_str()),
        Some(_) => Err(IdentityError::new(
            IdentityErrorKind::InvalidField,
            format!("{what} field {field} must be a string"),
        )),
        None => Err(IdentityError::new(
            IdentityErrorKind::InvalidField,
            format!("{what} is missing field {field}"),
        )),
    }
}

pub(crate) fn required_u64(
    object: &Map<String, Value>,
    field: &str,
    what: &str,
) -> Result<u64, IdentityError> {
    match object.get(field) {
        Some(value) => value.as_u64().ok_or_else(|| {
            IdentityError::new(
                IdentityErrorKind::InvalidField,
                format!("{what} field {field} must be an unsigned integer"),
            )
        }),
        None => Err(IdentityError::new(
            IdentityErrorKind::InvalidField,
            format!("{what} is missing field {field}"),
        )),
    }
}

/// Unix epoch 毫秒：wire 只接受 JSON 整数（不接受字符串 / 浮点）。
pub(crate) fn required_i64(
    object: &Map<String, Value>,
    field: &str,
    what: &str,
) -> Result<i64, IdentityError> {
    match object.get(field) {
        Some(value) => {
            if let Some(number) = value.as_i64() {
                return Ok(number);
            }
            Err(IdentityError::new(
                IdentityErrorKind::InvalidField,
                format!("{what} field {field} must be an i64 epoch-millisecond timestamp"),
            ))
        }
        None => Err(IdentityError::new(
            IdentityErrorKind::InvalidField,
            format!("{what} is missing field {field}"),
        )),
    }
}
