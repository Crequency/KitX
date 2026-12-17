//! KitX Standard M1 (`1.0.0-draft.1`) 的 Rust 参考实现。
//!
//! 零第三方依赖：JSON 解析 / KCJ 规范化 / SHA-256 / KTM 类型校验 / 契约、manifest、
//! invocation、error、resourceRef、grant 校验均在本 crate 内实现。
//! 入口：`kitx-adapter` 可执行（NDJSON stdin/stdout，协议见
//! `standard/conformance/runner-contract.md`）。

pub mod adapter;
pub mod contract;
pub mod datetime;
pub mod error;
pub mod error_object;
pub mod grant;
pub mod invocation;
pub mod json;
pub mod kcj;
pub mod manifest;
pub mod regex_lite;
pub mod resource_ref;
pub mod sha256;
pub mod types;

pub use error::KitxError;

/// 本 crate 实施的标准版本。
pub const STANDARD_VERSION: &str = "1.0.0-draft.1";
