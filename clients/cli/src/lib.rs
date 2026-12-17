//! KitX M0 命令行与 hello-kitx 的运行时适配。
//!
//! 依赖方向：CLI → Node → Kernel → Provider。
//! M0 的 hello-kitx Provider 只在这里适配；`kitx-kernel` / `kitx-node` 不依赖示例。

#![forbid(unsafe_code)]

pub mod cli;
pub mod hello_provider;
