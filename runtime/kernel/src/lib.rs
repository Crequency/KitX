//! KitX Node 的 Kernel（M0 最小实现）。
//!
//! 职责只有三件事：
//! 1. 定义调用接口：`InvocationRequest` / `InvocationOutcome` / `Provider` / `CallControl`；
//! 2. 维护 Provider 注册表，按「能力标识 + 契约主版本」路由；
//! 3. 把错误结构化为 7 个稳定 wire code。
//!
//! Kernel **不**负责进程启动、线程池、传输、日志与生命周期；那些属于 `kitx-node`。
//! 本 crate 只依赖标准库，M0 无第三方依赖、无网络要求。

#![forbid(unsafe_code)]

mod control;
mod error;
mod invocation;
mod json;
mod kernel;
mod provider;

pub use control::{CallControl, ControlWait};
pub use error::{ErrorCode, InvocationError};
pub use invocation::{format_target, parse_target, InvocationOutcome, InvocationRequest};
pub use json::{parse_json, JsonError, JsonValue};
pub use kernel::Kernel;
pub use provider::{CapabilityDescriptor, Provider, ProviderCall, ProviderDescriptor};

/// M0 传输/协议版本。桌面与移动端握手时使用；与构建版本无关。
pub const PROTOCOL_VERSION: u32 = 1;
