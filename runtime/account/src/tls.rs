//! TLS 客户端配置（`rustls` 0.23 + `ring` provider，TLS 1.3 / 1.2）。
//!
//! - 信任锚来源：
//!   - [`TlsClientConfig::from_ca_pem`] / [`TlsClientConfig::from_ca_pem_file`]（私有 CA 注入；
//!     PEM 里可以有多张 `CERTIFICATE`，用作 root store）；
//!   - [`TlsClientConfig::from_root_certificates`] / [`TlsClientConfig::from_root_store`]（直接注入 trust anchor）；
//!   - [`TlsClientConfig::with_webpki_roots`]（编译内置的 Mozilla CA bundle，即 `webpki-roots`）；
//!   - 系统证书库（rustls-platform-verifier / OS store）暂未接入：如需可后续加 `from_platform_verifier`。
//! - 服务器证书链 + 主机名校验由 rustls 的 WebPKI verifier 完成（`ServerName::DnsName` / `IpAddress`），
//!   不提供关闭校验的开关。
//! - 仅客户端：不做 mTLS（无客户端证书）、OCSP / CRL。
//!
//! 用法：`StdHttpTransport::default().with_tls(TlsClientConfig::from_ca_pem_file(path)?)`。

use std::path::Path;
use std::sync::Arc;

use rustls::pki_types::pem::PemObject;
use rustls::pki_types::CertificateDer;
use rustls::{ClientConfig, RootCertStore};

use crate::error::AuthorityError;

/// rustls 客户端配置；`Clone` 共享同一 `Arc<ClientConfig>`（可由多个 transport 复用）。
#[derive(Clone)]
pub struct TlsClientConfig {
    inner: Arc<ClientConfig>,
}

impl std::fmt::Debug for TlsClientConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("TlsClientConfig(rustls, ring)")
    }
}

impl TlsClientConfig {
    /// 只用给定 CA PEM 作为信任锚（可包含多个 `-----BEGIN CERTIFICATE-----` 段）。
    pub fn from_ca_pem(pem: &[u8]) -> Result<Self, AuthorityError> {
        let parsed: Result<Vec<CertificateDer<'static>>, _> =
            CertificateDer::pem_slice_iter(pem).collect();
        let certificates = parsed.map_err(|error| {
            AuthorityError::new("invalid_tls_ca", format!("cannot parse CA PEM: {error}"))
        })?;
        if certificates.is_empty() {
            return Err(AuthorityError::new(
                "invalid_tls_ca",
                "CA PEM contains no CERTIFICATE section",
            ));
        }
        Self::from_root_certificates(certificates)
    }

    /// 从 PEM 文件读 CA 信任锚（`--tls-ca <pem>` 的库侧对应物）。
    pub fn from_ca_pem_file(path: impl AsRef<Path>) -> Result<Self, AuthorityError> {
        let path = path.as_ref();
        let bytes = std::fs::read(path).map_err(|error| {
            AuthorityError::new(
                "invalid_tls_ca",
                format!("cannot read CA PEM file {}: {error}", path.display()),
            )
        })?;
        Self::from_ca_pem(&bytes)
    }

    /// trust anchor 注入：把 DER 证书列表加入 root store。
    pub fn from_root_certificates(
        certificates: Vec<CertificateDer<'static>>,
    ) -> Result<Self, AuthorityError> {
        let mut roots = RootCertStore::empty();
        for certificate in certificates {
            roots.add(certificate).map_err(|error| {
                AuthorityError::new(
                    "invalid_tls_ca",
                    format!("CA certificate rejected: {error}"),
                )
            })?;
        }
        Self::from_root_store(roots)
    }

    /// 直接用已构造的 rustls root store（高级注入；空 store 会被拒绝）。
    pub fn from_root_store(roots: RootCertStore) -> Result<Self, AuthorityError> {
        if roots.is_empty() {
            return Err(AuthorityError::new(
                "invalid_tls_ca",
                "TLS trust store has no root certificates",
            ));
        }
        // rustls 0.23.48+ 把 ring default_provider 标为 deprecated（无 post-quantum）；
        // 本轮固定用 ring 以避免 aws-lc 构建面扩大，显式接受这个告警。
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let builder = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|error| {
                AuthorityError::new(
                    "tls_config_error",
                    format!("cannot select TLS protocol versions: {error}"),
                )
            })?;
        let config = builder.with_root_certificates(roots).with_no_client_auth();
        Ok(Self {
            inner: Arc::new(config),
        })
    }

    /// 使用编译内置的 Mozilla CA bundle（`webpki-roots`）；不需要事先知道 CA 文件。
    pub fn with_webpki_roots() -> Result<Self, AuthorityError> {
        let mut roots = RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        Self::from_root_store(roots)
    }

    pub(crate) fn config(&self) -> &Arc<ClientConfig> {
        &self.inner
    }
}
