//! 设备长期密钥的存储抽象：实现必须落到 OS 安全存储（DPAPI/CNG、Keychain、Keystore 等）。
//!
//! 本 crate 不提供文件 JSON 存储，也不把私钥写入配置；OS 适配器由平台层实现。
//! `MemoryKeyStore` 只为测试 / 演示，开启 `test-support` feature 可见，禁止在生产启用。

use std::fmt;

use crate::keys::DeviceKeyMaterial;

/// 设备密钥的持久化接口。实现者负责访问控制、加密与原子写入。
///
/// 约定：
/// - `load` 只在首次启动（无保存的密钥材料）时返回 `Ok(None)`；读不到/损坏/拒绝访问必须返回 `Err`，
///   绝不能当作「没有密钥」而在启动时静默生成新身份（`NodeId` 改变会破坏既有信任）。
/// - `store` 只在生成新身份时调用一次；写入失败必须让调用方失败，不得继续使用未持久化的身份提供服务。
/// - 实现不得记录传入的密钥材料。
pub trait DeviceKeyStore {
    fn load(&self) -> Result<Option<DeviceKeyMaterial>, KeyStoreError>;
    fn store(&self, material: &DeviceKeyMaterial) -> Result<(), KeyStoreError>;
    fn delete(&self) -> Result<(), KeyStoreError>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum KeyStoreErrorKind {
    Unavailable,
    AccessDenied,
    Corrupt,
    Unsupported,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyStoreError {
    kind: KeyStoreErrorKind,
    message: String,
}

impl KeyStoreError {
    pub fn new(kind: KeyStoreErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    pub fn kind(&self) -> KeyStoreErrorKind {
        self.kind
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for KeyStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "key store error ({:?}): {}", self.kind, self.message)
    }
}

impl std::error::Error for KeyStoreError {}

/// 方便调用方处理「先读，没有则生成并保存」的流程错误。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeviceKeyInitError {
    Store(KeyStoreError),
    Identity(crate::IdentityError),
}

impl From<KeyStoreError> for DeviceKeyInitError {
    fn from(error: KeyStoreError) -> Self {
        Self::Store(error)
    }
}

impl From<crate::IdentityError> for DeviceKeyInitError {
    fn from(error: crate::IdentityError) -> Self {
        Self::Identity(error)
    }
}

impl fmt::Display for DeviceKeyInitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store(error) => error.fmt(f),
            Self::Identity(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for DeviceKeyInitError {}

/// 读已有密钥；仅当 store 明确返回 `None` 时生成新密钥并立即持久化。
///
/// 返回 `(keys, created)`。任何 store 错误（含损坏）都向上传播，不自动覆盖旧身份。
pub fn load_or_create_device_keys(
    store: &dyn DeviceKeyStore,
) -> Result<(crate::DeviceSecretKeys, bool), DeviceKeyInitError> {
    match store.load()? {
        Some(material) => Ok((crate::DeviceSecretKeys::from_key_material(&material), false)),
        None => {
            let keys = crate::DeviceSecretKeys::generate()?;
            store.store(&keys.to_key_material())?;
            Ok((keys, true))
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod memory {
    //! 仅供测试 / 显式演示的内存 keystore。**不是** OS 安全存储。
    use std::sync::Mutex;

    use super::{DeviceKeyStore, KeyStoreError, KeyStoreErrorKind};
    use crate::keys::DeviceKeyMaterial;

    #[derive(Default)]
    pub struct MemoryKeyStore {
        inner: Mutex<Option<DeviceKeyMaterial>>,
    }

    impl MemoryKeyStore {
        pub fn new() -> Self {
            Self {
                inner: Mutex::new(None),
            }
        }
    }

    impl DeviceKeyStore for MemoryKeyStore {
        fn load(&self) -> Result<Option<DeviceKeyMaterial>, KeyStoreError> {
            let guard = self.inner.lock().map_err(|_| {
                KeyStoreError::new(
                    KeyStoreErrorKind::Unavailable,
                    "in-memory key store lock poisoned",
                )
            })?;
            Ok((*guard).clone())
        }

        fn store(&self, material: &DeviceKeyMaterial) -> Result<(), KeyStoreError> {
            let mut guard = self.inner.lock().map_err(|_| {
                KeyStoreError::new(
                    KeyStoreErrorKind::Unavailable,
                    "in-memory key store lock poisoned",
                )
            })?;
            *guard = Some(material.clone());
            Ok(())
        }

        fn delete(&self) -> Result<(), KeyStoreError> {
            let mut guard = self.inner.lock().map_err(|_| {
                KeyStoreError::new(
                    KeyStoreErrorKind::Unavailable,
                    "in-memory key store lock poisoned",
                )
            })?;
            *guard = None;
            Ok(())
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
pub use memory::MemoryKeyStore;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_or_create_persists_and_reuses_the_same_identity() {
        let store = MemoryKeyStore::new();
        let (first, created) = load_or_create_device_keys(&store).unwrap();
        assert!(created);
        let public = first.public_keys();
        let node_id = first.node_id();
        drop(first);
        let (second, created_again) = load_or_create_device_keys(&store).unwrap();
        assert!(!created_again);
        assert_eq!(second.public_keys(), public);
        assert_eq!(second.node_id(), node_id);
        store.delete().unwrap();
        assert!(store.load().unwrap().is_none());
    }
}
