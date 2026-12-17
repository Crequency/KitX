//! # kitx-identity（M3 · 设备身份与证书）
//!
//! 本 crate 是 KitX Network 身份层的最小、可独立测试的参考实现：
//!
//! - [`NodeId`]：`base64url_nopad(SHA-256(b"kitx-node-v1" || Ed25519 公钥 32B))`，43 字符；
//! - 设备长期密钥 [`DeviceSecretKeys`]：Ed25519（签名）+ X25519（协商）分开生成；
//!   私钥不实现 `Serialize`，`Debug` 脱敏，Drop 时 zeroize；
//! - [`DeviceCertificate`]：issuer 根 Ed25519 密钥签发的设备证书，issuer 限定账户；
//! - [`verify_device_certificate`] / [`check_revocation`]：根签名、NodeId 绑定、有效期、吊销接口；
//! - [`DeviceRegistrationProof`]：设备向账户服务提交公钥时的持有证明；
//! - [`DeviceKeyStore`]：OS 安全存储适配接口（本 crate 不提供文件/keychain 实现）；
//! - [`signing::verify_signature`] 与 `DeviceSecretKeys::sign`：统一的域分离签名入口。
//!
//! ## 统一签名域（wire 契约，跨语言一致）
//!
//! Ed25519 签名输入：
//!
//! ```text
//! b"kitx-signature-v1\0" || u16be(domain.len()) || domain || payload
//! ```
//!
//! domain 为 ASCII 小写点分 / 连字符的标签并以 `.v<digits>` 结尾，最长 128；
//! 预定义常量见 [`DOMAIN_DEVICE_CERTIFICATE`]、[`DOMAIN_DEVICE_REGISTRATION`]、
//! [`DOMAIN_NODE_ANNOUNCE`]、[`DOMAIN_SESSION_AUTH`]、[`DOMAIN_ACCOUNT_OPERATION`]、
//! [`DOMAIN_RESOURCE_REF`]。**域前缀由本 crate 的签名/验证函数统一套上，调用方传 payload 即可**。
//!
//! ## DeviceCertificate v1 字节布局
//!
//! 证书 body payload（不含 signature）：
//!
//! ```text
//! u16be(1) || lp(certId) || lp(issuerId) || lp(accountId) || lp(nodeId)
//!          || lp(signingPublicKey) || lp(keyAgreementPublicKey)
//!          || i64be(issuedAt) || i64be(expiresAt)
//! ```
//!
//! `lp(x) = u32be(len(x)) || UTF-8(x)`；nodeId / 公钥是 canonical 无填充 base64url 的文本字节；
//! `issuedAt` / `expiresAt` 是 Unix epoch 毫秒（i64）。外层再套 domain=`kitx.device-certificate.v1`
//! 的签名输入前缀，由 issuer 根 Ed25519 密钥签名。JSON 仅是 Transport 外壳（见 `certificate.rs`），
//! 验签从字段重建 payload，不依赖 JSON 空白或键序；JSON 对象封闭 10 字段（未知字段拒绝）。
//!
//! ## 依赖与集成状态
//!
//! 根 workspace 未纳入本 crate（由 M3 集成 owner 统一添加 `members` / `workspace.dependencies`）。
//! 本轮只落代码，未下载/编译/测试（见 `records/m3-identity.md` 的排期命令）。
//! 使用标准 crate：`ed25519-dalek`、`x25519-dalek`、`sha2`、`base64`、`serde_json`、`rand_core`、`zeroize`；
//! 不自行发明密码学原语，不实现 TLS / Noise / 会话密钥派生（归 `runtime/network`）。

#![forbid(unsafe_code)]

pub mod account;
pub mod certificate;
pub mod domain;
pub mod encoding;
pub mod error;
pub mod keys;
pub mod keystore;
pub mod node_id;
pub mod registration;
pub mod signing;
mod wire;

pub use account::{
    AccountId, AccountScope, CertId, IssuerId, IssuerScopedAccountId, IssuerSigningKey,
    TrustedIssuer, MAX_IDENTIFIER_CHARS,
};
pub use certificate::{
    check_revocation, issue_device_certificate, verify_device_certificate,
    verify_device_certificate_with_revocation, DeviceCertificate, DeviceCertificateDraft,
    MemoryRevocationOracle, RevocationKey, RevocationObservation, RevocationOracle,
    RevocationStatus, VerifiedDevice, CERTIFICATE_VERSION,
};
pub use domain::{
    validate_signature_domain, SignatureDomain, DOMAIN_ACCOUNT_OPERATION,
    DOMAIN_DEVICE_CERTIFICATE, DOMAIN_DEVICE_REGISTRATION, DOMAIN_NODE_ANNOUNCE,
    DOMAIN_RESOURCE_REF, DOMAIN_SESSION_AUTH, MAX_SIGNATURE_DOMAIN_LEN,
};
pub use encoding::{
    base64url_decode, base64url_decode_array, base64url_encode, push_length_prefixed,
    signature_input, SIGNATURE_CONTEXT,
};
pub use error::{IdentityError, IdentityErrorKind};
pub use keys::{
    DeviceKeyMaterial, DevicePublicKeys, DeviceSecretKeys, Ed25519PublicKey, Ed25519Signature,
    KeyAgreementPublicKey, SharedSecret, SigningPublicKey, X25519PublicKey,
    DEVICE_KEY_MATERIAL_LEN, ED25519_PUBLIC_KEY_LEN, ED25519_SEED_LEN, ED25519_SIGNATURE_LEN,
    X25519_PUBLIC_KEY_LEN,
};
#[cfg(any(test, feature = "test-support"))]
pub use keystore::MemoryKeyStore;
pub use keystore::{
    load_or_create_device_keys, DeviceKeyInitError, DeviceKeyStore, KeyStoreError,
    KeyStoreErrorKind,
};
pub use node_id::{
    node_id_for_public_key, NodeId, NODE_ID_BYTES, NODE_ID_HASH_DOMAIN, NODE_ID_LEN,
};
pub use registration::{
    DeviceRegistrationProof, MAX_REGISTRATION_CHALLENGE_LEN, REGISTRATION_PROOF_VERSION,
};
pub use signing::verify_signature;

/// 本 crate 对应的 M3 模块版本。
pub const IDENTITY_VERSION: &str = "0.1.0-m3";
