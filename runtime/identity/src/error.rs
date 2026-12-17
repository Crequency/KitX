//! 身份层结构化错误。
//!
//! 错误只携带稳定 kind 与单行英文 message，不包含私钥、签名原文或账户隐私。

use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IdentityErrorKind {
    InvalidNodeId,
    NodeIdMismatch,
    InvalidPublicKey,
    InvalidSignature,
    InvalidDomain,
    InvalidField,
    InvalidCertificateVersion,
    InvalidValidityWindow,
    IssuerMismatch,
    CertificateNotYetValid,
    CertificateExpired,
    CertificateRevoked,
    RevocationStale,
    RevocationUnknown,
    InvalidRegistrationProof,
    InvalidKeyMaterial,
    KeyAgreementFailed,
    RandomnessUnavailable,
}

impl IdentityErrorKind {
    /// 稳定的机器可读错误码（lower_snake_case，前缀 `identity.`）。
    pub const fn code(self) -> &'static str {
        match self {
            Self::InvalidNodeId => "identity.invalid_node_id",
            Self::NodeIdMismatch => "identity.node_id_mismatch",
            Self::InvalidPublicKey => "identity.invalid_public_key",
            Self::InvalidSignature => "identity.invalid_signature",
            Self::InvalidDomain => "identity.invalid_domain",
            Self::InvalidField => "identity.invalid_field",
            Self::InvalidCertificateVersion => "identity.certificate_version_unsupported",
            Self::InvalidValidityWindow => "identity.invalid_validity_window",
            Self::IssuerMismatch => "identity.issuer_mismatch",
            Self::CertificateNotYetValid => "identity.certificate_not_yet_valid",
            Self::CertificateExpired => "identity.certificate_expired",
            Self::CertificateRevoked => "identity.certificate_revoked",
            Self::RevocationStale => "identity.revocation_stale",
            Self::RevocationUnknown => "identity.revocation_unknown",
            Self::InvalidRegistrationProof => "identity.invalid_registration_proof",
            Self::InvalidKeyMaterial => "identity.invalid_key_material",
            Self::KeyAgreementFailed => "identity.key_agreement_failed",
            Self::RandomnessUnavailable => "identity.randomness_unavailable",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdentityError {
    kind: IdentityErrorKind,
    message: String,
}

impl IdentityError {
    pub fn new(kind: IdentityErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    pub fn kind(&self) -> IdentityErrorKind {
        self.kind
    }

    pub fn code(&self) -> &'static str {
        self.kind.code()
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for IdentityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.kind.code(), self.message)
    }
}

impl std::error::Error for IdentityError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_are_stable_and_display_the_kind_code() {
        let error = IdentityError::new(IdentityErrorKind::NodeIdMismatch, "nodeId does not match");
        assert_eq!(error.kind(), IdentityErrorKind::NodeIdMismatch);
        assert_eq!(error.code(), "identity.node_id_mismatch");
        assert_eq!(error.message(), "nodeId does not match");
        assert!(error.to_string().contains("identity.node_id_mismatch"));
    }
}
