//! RemoteClient 的 nonce 随机源接口。
//!
//! P1-08：生产 nonce 必须是 CSPRNG（操作系统熵源），不能从 nodeId/sessionId/counter 派生，
//! 也不能因重建 RemoteClient 而重放已用 nonce。`RemoteClient::new` 默认使用
//! `OsNonceSource`（走 `kitx-network` 的 SoftwareCrypto → getrandom）。
//! 单测可通过 `RemoteClient::with_nonce_source` 注入确定性源。

use std::sync::Arc;

use kitx_network::CryptoSuite;

use crate::error::RemoteError;
use crate::util::hex_encode;

/// 每次调用返回一个 32 位小写 hex 的新随机 nonce（16 字节）。
/// 实现必须线程安全；返回重复 nonce 的实现会破坏重放防护，由调用方/服务端拒绝。
pub trait NonceSource: Send + Sync {
    fn next_nonce(&self) -> Result<String, RemoteError>;
}

/// OS CSPRNG nonce 源：`CryptoSuite::random_bytes`（SoftwareCrypto → getrandom）。
pub struct OsNonceSource {
    crypto: Arc<dyn CryptoSuite>,
}

impl OsNonceSource {
    pub fn new() -> Self {
        Self {
            crypto: Arc::new(kitx_network::crypto::software::SoftwareCrypto::new()),
        }
    }

    /// 使用调用方提供的套件（例如已在握手中使用的 SoftwareCrypto 实例）。
    pub fn from_crypto(crypto: Arc<dyn CryptoSuite>) -> Self {
        Self { crypto }
    }
}

impl Default for OsNonceSource {
    fn default() -> Self {
        Self::new()
    }
}

impl NonceSource for OsNonceSource {
    fn next_nonce(&self) -> Result<String, RemoteError> {
        let bytes = self
            .crypto
            .random_bytes(16)
            .map_err(|error| crate::network_bridge::map_network_error(&error))?;
        if bytes.len() != 16 {
            return Err(RemoteError::internal(
                "the nonce CSPRNG returned an unexpected number of bytes",
            ));
        }
        Ok(hex_encode(&bytes))
    }
}
