//! 签名域（domain）名称与校验。
//!
//! 约定：ASCII 小写、点分、以 `.v<digits>` 结尾，总长 ≤ 128。
//! 同一份 payload 在不同 domain 下的签名不可互换。

use std::fmt;
use std::str::FromStr;

use crate::error::{IdentityError, IdentityErrorKind};

/// 证书：issuer 根密钥对证书正文的签名。
pub const DOMAIN_DEVICE_CERTIFICATE: &str = "kitx.device-certificate.v1";
/// 设备向账户服务提交的持有证明（注册 / 续期挑战）。
pub const DOMAIN_DEVICE_REGISTRATION: &str = "kitx.device-registration.v1";
/// 局域网发现 Announce 的签名（只作线索，不代表信任）。
pub const DOMAIN_NODE_ANNOUNCE: &str = "kitx.node-announce.v1";
/// 会话握手认证 / 挑战签名。
pub const DOMAIN_SESSION_AUTH: &str = "kitx.session.auth.v1";
/// 账户操作日志签名（payload 布局由 CAP / m3-account-service 定义）。
pub const DOMAIN_ACCOUNT_OPERATION: &str = "kitx.account.operation.v1";
/// ResourceRef 元数据签名（payload 布局由资源传输层定义）。
pub const DOMAIN_RESOURCE_REF: &str = "kitx.resource.ref.v1";

pub const MAX_SIGNATURE_DOMAIN_LEN: usize = 128;

/// 校验签名域名称；不合法返回 `InvalidDomain`。
pub fn validate_signature_domain(domain: &str) -> Result<(), IdentityError> {
    let invalid = |reason: &str| IdentityError::new(IdentityErrorKind::InvalidDomain, reason);
    if domain.is_empty() || domain.len() > MAX_SIGNATURE_DOMAIN_LEN {
        return Err(invalid("signature domain length must be in 1..=128"));
    }
    if !domain.is_ascii() {
        return Err(invalid("signature domain must be ASCII"));
    }
    let mut segment_count = 0usize;
    for segment in domain.split('.') {
        if segment.is_empty() {
            return Err(invalid("signature domain must not contain empty labels"));
        }
        if !segment
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return Err(invalid(
                "signature domain labels allow only a-z, 0-9 and hyphen",
            ));
        }
        segment_count += 1;
    }
    if segment_count < 2 {
        return Err(invalid("signature domain must have at least two labels"));
    }
    let last = domain.rsplit('.').next().unwrap_or("");
    let Some(version) = last.strip_prefix('v') else {
        return Err(invalid("signature domain must end with .v<digits>"));
    };
    if version.is_empty() || !version.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid("signature domain must end with .v<digits>"));
    }
    Ok(())
}

/// 已校验的签名域名称。
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SignatureDomain(String);

impl SignatureDomain {
    pub fn parse(value: &str) -> Result<Self, IdentityError> {
        validate_signature_domain(value)?;
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SignatureDomain {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for SignatureDomain {
    type Err = IdentityError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::parse(value)
    }
}

impl AsRef<str> for SignatureDomain {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_domains_are_valid_and_distinct() {
        let known = [
            DOMAIN_DEVICE_CERTIFICATE,
            DOMAIN_DEVICE_REGISTRATION,
            DOMAIN_NODE_ANNOUNCE,
            DOMAIN_SESSION_AUTH,
            DOMAIN_ACCOUNT_OPERATION,
            DOMAIN_RESOURCE_REF,
        ];
        for domain in known {
            validate_signature_domain(domain).unwrap();
        }
        for (index, domain) in known.iter().enumerate() {
            for other in known.iter().skip(index + 1) {
                assert_ne!(domain, other);
            }
        }
    }

    #[test]
    fn invalid_domains_are_rejected() {
        for bad in [
            "",
            "kitx",
            "Kitx.session.v1",
            "kitx.session",
            "kitx.session.v",
            "kitx.session.v1x",
            "kitx..session.v1",
            ".kitx.session.v1",
            "kitx.session.v1.",
            "kitx.session.v1 ",
            "kitx.session_auth.v1",
            "kitx.会话.v1",
        ] {
            assert!(
                validate_signature_domain(bad).is_err(),
                "should reject {bad:?}"
            );
        }
        assert!(SignatureDomain::parse("kitx.session.auth.v1").is_ok());
        assert!(SignatureDomain::parse("kitx.session.auth.v2").is_ok());
        assert!(validate_signature_domain(&"a".repeat(129)).is_err());
    }
}
