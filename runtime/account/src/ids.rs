//! 标识与账户范围（`(issuerId, accountId)` 是账户的唯一身份，不能只比 accountId）。

use std::fmt;

use crate::error::ReplicaError;

/// 单个标识字段的最大字符数。与 m3-identity 的 `MAX_IDENTIFIER_CHARS` 对齐。
pub const MAX_IDENTIFIER_CHARS: usize = 256;

/// 校验账户 / 节点 / 操作标识：1..=256 个非空白、非控制 Unicode 字符。
pub fn validate_identifier(field: &str, value: &str) -> Result<(), ReplicaError> {
    let length = value.chars().count();
    if length == 0 || length > MAX_IDENTIFIER_CHARS {
        return Err(ReplicaError::InvalidIdentifier {
            field: field.to_string(),
            detail: format!("length must be in 1..={MAX_IDENTIFIER_CHARS}"),
        });
    }
    if value
        .chars()
        .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return Err(ReplicaError::InvalidIdentifier {
            field: field.to_string(),
            detail: "must not contain whitespace or control characters".to_string(),
        });
    }
    Ok(())
}

/// `(issuerId, accountId)` 二元组；账户身份只在 issuer 信任域内有效。
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AccountScope {
    pub issuer_id: String,
    pub account_id: String,
}

impl AccountScope {
    pub fn new(issuer_id: impl Into<String>, account_id: impl Into<String>) -> Self {
        Self {
            issuer_id: issuer_id.into(),
            account_id: account_id.into(),
        }
    }

    pub fn validate(&self) -> Result<(), ReplicaError> {
        validate_identifier("issuerId", &self.issuer_id)?;
        validate_identifier("accountId", &self.account_id)?;
        Ok(())
    }

    pub fn matches(&self, issuer_id: &str, account_id: &str) -> bool {
        self.issuer_id == issuer_id && self.account_id == account_id
    }

    /// 仅用于展示 / 日志的规范化键：`{issuerId}/{accountId}`。
    pub fn key(&self) -> String {
        format!("{}/{}", self.issuer_id, self.account_id)
    }

    pub fn same_as(&self, other: &AccountScope) -> bool {
        self.issuer_id == other.issuer_id && self.account_id == other.account_id
    }
}

impl fmt::Display for AccountScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.issuer_id, self.account_id)
    }
}
