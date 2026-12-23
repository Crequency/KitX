//! KitX Node · M3 移动端 FFI（C ABI v1）crate `kitx-node-ffi`。
//!
//! 本 crate 是 Android/iOS 进程内嵌入的小 Node：C ABI 导出在 [`abi`]，内嵌 Kernel/Provider 在
//! `embedded`，config 解析在 `config`。它是**普通 workspace 成员**（由 M3 集成 owner 加入根
//! Cargo.toml members）；本 crate 使用 unsafe 做 FFI 边界，不能继承根 workspace.lints 的 forbid。
//!
//! 导出符号（C 头文件 `include/kitx_node.h` 一一对应）：
//! - `kitx_node_abi_version`
//! - `kitx_node_create` / `kitx_node_start`
//! - `kitx_node_submit` / `kitx_node_cancel`
//! - `kitx_node_suspend` / `kitx_node_resume`（M3 仍返回 3）
//! - `kitx_node_shutdown` / `kitx_node_destroy`
//! - **M3 additive** `kitx_node_release_completion`（v1 内追加导出；见 abi-v1.md）
//! - **M3 WP2 additive** `kitx_node_network_start/stop/status`（KSH-1/RemoteService/Governance；见 abi-v1.md §13）
//!
//! **Cargo feature `test-support`（非默认，test-only）**：只有启用它才编译 test-only 的
//! slow/模拟相机 provider 与 `AllowAllAuthorizer`；`config.testSupport` 在未启用时会被拒绝为
//! `lifecycle.invalid_config`。该 feature 不得用于 release/发布产物（`--release` + feature 会
//! 在编译期被拒绝）。
//!
//! 设计/契约与未实现项见同目录 `abi-v1.md`、`README.md`；进度记录见
//! 仓库外 relaunch 记录。

#![allow(clippy::missing_safety_doc)]

#[cfg(all(feature = "test-support", not(debug_assertions)))]
compile_error!(
    "the `test-support` Cargo feature is for local/CI debug tests only and must not be enabled in release/publish builds"
);

mod abi;
mod config;
mod embedded;
mod network;
mod payload;
pub mod revocation;

pub use abi::*;
pub use config::{FfiConfig, ProviderSelection};
pub use network::{GrantSpec, IdentitySource, NetworkConfig, NetworkError, NetworkRuntime};
