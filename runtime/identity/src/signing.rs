//! 带域分离的 Ed25519 签名与验证。
//!
//! 调用方只传 `domain` 与 `payload`；域前缀由本模块统一套上，调用方不要再自行拼接。

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};

use crate::encoding::signature_input;
use crate::error::{IdentityError, IdentityErrorKind};
use crate::keys::{Ed25519PublicKey, Ed25519Signature};

pub(crate) fn sign_with_signing_key(
    signing_key: &SigningKey,
    domain: &str,
    payload: &[u8],
) -> Result<Ed25519Signature, IdentityError> {
    let input = signature_input(domain, payload)?;
    let signature: Signature = signing_key.sign(&input);
    Ok(Ed25519Signature::from_bytes(signature.to_bytes()))
}

fn verify_input(
    public_key: &Ed25519PublicKey,
    input: &[u8],
    signature: &Ed25519Signature,
) -> Result<(), IdentityError> {
    let verifying_key = VerifyingKey::from_bytes(public_key.as_bytes()).map_err(|_| {
        IdentityError::new(
            IdentityErrorKind::InvalidPublicKey,
            "ed25519 public key is not a valid curve point",
        )
    })?;
    let parsed = Signature::from_bytes(signature.as_bytes());
    verifying_key.verify_strict(input, &parsed).map_err(|_| {
        IdentityError::new(
            IdentityErrorKind::InvalidSignature,
            "Ed25519 signature verification failed",
        )
    })
}

/// 验证 `signature` 是否为 `public_key` 对 `domain` 下 `payload` 的签名。
///
/// 使用 `verify_strict`（拒绝弱公钥 / 非规范签名分量），并使用统一的域分离前缀。
pub fn verify_signature(
    public_key: &Ed25519PublicKey,
    domain: &str,
    payload: &[u8],
    signature: &Ed25519Signature,
) -> Result<(), IdentityError> {
    let input = signature_input(domain, payload)?;
    verify_input(public_key, &input, signature)
}
