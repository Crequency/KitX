//! issuer 限定的账户标识、issuer 根信任与账户服务侧发证密钥。
//!
//! `AccountScope { issuer_id, account_id }` 把 accountId 限定在 issuer 的信任域内：
//! 不同 issuer 的同名 accountId 不相等，任何账户相等/授权判断都必须使用两个字段。

use std::fmt;
use std::str::FromStr;

use ed25519_dalek::SigningKey;
use rand_core::{OsRng, RngCore};
use zeroize::Zeroize;

use crate::error::{IdentityError, IdentityErrorKind};
use crate::keys::{Ed25519PublicKey, Ed25519Signature};

/// 单个标识字段的最大 Unicode 标量数。
pub const MAX_IDENTIFIER_CHARS: usize = 256;

fn validate_identifier(field: &str, value: &str) -> Result<(), IdentityError> {
    let length = value.chars().count();
    if length == 0 || length > MAX_IDENTIFIER_CHARS {
        return Err(IdentityError::new(
            IdentityErrorKind::InvalidField,
            format!("{field} length must be in 1..={MAX_IDENTIFIER_CHARS}"),
        ));
    }
    if value
        .chars()
        .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return Err(IdentityError::new(
            IdentityErrorKind::InvalidField,
            format!("{field} must not contain whitespace or control characters"),
        ));
    }
    Ok(())
}

macro_rules! identifier_newtype {
    ($(#[$meta:meta])* $name:ident, $label:literal) => {
        $(#[$meta])*
        #[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name(String);

        impl $name {
            /// 校验并构造（1..=256 个非空白/控制字符；允许任意其它可见 Unicode）。
            pub fn parse(value: &str) -> Result<Self, IdentityError> {
                validate_identifier($label, value)?;
                Ok(Self(value.to_owned()))
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }

        impl FromStr for $name {
            type Err = IdentityError;

            fn from_str(value: &str) -> Result<Self, Self::Err> {
                Self::parse(value)
            }
        }
    };
}

identifier_newtype!(
    /// 账户实例（信任域）标识；例如 `kitx.official` 或自部署实例的稳定 id。与 issuer 根公钥一起 pin。
    IssuerId,
    "issuerId"
);
identifier_newtype!(
    /// 账户标识；只在所属 issuer 内唯一，不得跨 issuer 复用身份。
    AccountId,
    "accountId"
);
identifier_newtype!(
    /// 证书标识；在同一 issuer 内唯一定位一张已签发证书。续期产生新 certId。
    CertId,
    "certId"
);

/// `(issuerId, accountId)` 二元组：账户身份只在 issuer 信任域内有意义。
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AccountScope {
    pub issuer_id: IssuerId,
    pub account_id: AccountId,
}

impl AccountScope {
    pub fn new(issuer_id: IssuerId, account_id: AccountId) -> Self {
        Self {
            issuer_id,
            account_id,
        }
    }

    /// 两个字段都相等才视为同一账户（绝不能只比 accountId）。
    pub fn matches(&self, issuer_id: &IssuerId, account_id: &AccountId) -> bool {
        &self.issuer_id == issuer_id && &self.account_id == account_id
    }
}

/// 账户文档里 `issuerId/accountId` 的强类型版本。
pub type IssuerScopedAccountId = AccountScope;

/// 账户服务首次配置时 pin 的 issuer 信任锚：issuerId + 根 Ed25519 公钥。
///
/// 验证证书时必须把这里存的 issuerId 与公钥一起使用；证书里的 issuerId 只是声明，
/// 不能凭证书自称某个 issuerId 就接受它。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrustedIssuer {
    pub issuer_id: IssuerId,
    pub root_public_key: Ed25519PublicKey,
}

impl TrustedIssuer {
    pub fn new(issuer_id: IssuerId, root_public_key: Ed25519PublicKey) -> Self {
        Self {
            issuer_id,
            root_public_key,
        }
    }
}

/// 账户服务（CAP）侧用于签发 DeviceCertificate 的 issuer 根密钥。
///
/// 只应在账户服务中使用，不得下发到设备。`Debug` 脱敏；不实现 `Clone`/`Serialize`。
pub struct IssuerSigningKey {
    issuer_id: IssuerId,
    signing_key: SigningKey,
}

impl IssuerSigningKey {
    /// 开发/测试便利：由固定种子构造。生产应由 OS 安全存储或 HSM 适配器加载。
    pub fn from_seed(issuer_id: IssuerId, seed: &[u8; 32]) -> Self {
        Self {
            issuer_id,
            signing_key: SigningKey::from_bytes(seed),
        }
    }

    pub fn generate(issuer_id: IssuerId) -> Result<Self, IdentityError> {
        let mut seed = [0u8; 32];
        let mut rng = OsRng;
        rng.try_fill_bytes(&mut seed).map_err(|_| {
            IdentityError::new(
                IdentityErrorKind::RandomnessUnavailable,
                "OS CSPRNG is unavailable",
            )
        })?;
        let key = Self::from_seed(issuer_id, &seed);
        seed.zeroize();
        Ok(key)
    }

    pub fn issuer_id(&self) -> &IssuerId {
        &self.issuer_id
    }

    pub fn public_key(&self) -> Ed25519PublicKey {
        Ed25519PublicKey::from_verifying_key(&self.signing_key.verifying_key())
    }

    /// 可安全交给设备的信任锚视图（issuerId + 根公钥）。
    pub fn trusted_issuer(&self) -> TrustedIssuer {
        TrustedIssuer::new(self.issuer_id.clone(), self.public_key())
    }

    /// 域分离签名；同样由本方法套 `kitx-signature-v1` 前缀。
    pub fn sign(&self, domain: &str, payload: &[u8]) -> Result<Ed25519Signature, IdentityError> {
        crate::signing::sign_with_signing_key(&self.signing_key, domain, payload)
    }
}

impl fmt::Debug for IssuerSigningKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IssuerSigningKey")
            .field("issuer_id", &self.issuer_id)
            .field("signing_key", &"<redacted>")
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifiers_are_validated() {
        let issuer = IssuerId::parse("kitx.official").unwrap();
        assert_eq!(issuer.as_str(), "kitx.official");
        for bad in ["", "has space", "line\nbreak", "tab\t"] {
            assert!(IssuerId::parse(bad).is_err(), "should reject {bad:?}");
            assert!(AccountId::parse(bad).is_err());
            assert!(CertId::parse(bad).is_err());
        }
        assert!(AccountId::parse(&"a".repeat(257)).is_err());
        assert!(CertId::parse(&"a".repeat(256)).is_ok());
        assert!(AccountId::parse("account-001").is_ok());
    }

    #[test]
    fn account_scope_is_issuer_qualified() {
        let issuer_a = IssuerId::parse("issuer.example.a").unwrap();
        let issuer_b = IssuerId::parse("issuer.example.b").unwrap();
        let account = AccountId::parse("account-001").unwrap();
        let scope_a = AccountScope::new(issuer_a.clone(), account.clone());
        let scope_b = AccountScope::new(issuer_b.clone(), account.clone());
        assert_ne!(scope_a, scope_b);
        assert!(scope_a.matches(&issuer_a, &account));
        assert!(!scope_b.matches(&issuer_a, &account));
    }

    #[test]
    fn issuer_signing_key_derives_a_stable_public_key() {
        let issuer = IssuerId::parse("kitx.test.issuer").unwrap();
        let first = IssuerSigningKey::from_seed(issuer.clone(), &[9u8; 32]);
        let second = IssuerSigningKey::from_seed(issuer.clone(), &[9u8; 32]);
        assert_eq!(first.public_key(), second.public_key());
        assert_eq!(first.trusted_issuer().issuer_id, issuer);
        assert_eq!(first.trusted_issuer().root_public_key, first.public_key());
        assert!(format!("{:?}", first).contains("<redacted>"));
    }
}
