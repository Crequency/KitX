//! KitX M2 命令行与无头 Node 的组合根。
//!
//! 依赖方向：CLI → Node → Kernel；CLI 组合根另外接 provider runtime / governance / packages。
//! `runtime/kernel` 与 `runtime/node` 都不依赖示例 Provider 或 governance。

#![forbid(unsafe_code)]

pub mod assembly;
pub mod cli;
pub mod identity;
pub mod ipc;
pub mod lap_cli;
pub mod providers;
pub mod revocation;
