//! KitX Node（M0 最小实现）。
//!
//! 分层：
//! - `kitx-kernel`：只认识调用接口、注册表与路由；
//! - `kitx-node`（本 crate）：组装 Provider、生命周期、并发调用、取消、关闭与 NDJSON 传输；
//! - `clients/cli`：参数解析、显示与退出码，以及 M0 的 hello-kitx Provider 适配。
//!
//! Node 不做业务判断，不依赖 UI。M0 先提供进程内调用（CLI）与 stdio NDJSON 服务（桌面宿主）。

#![forbid(unsafe_code)]

pub mod node;
pub mod protocol;
pub mod server;

pub use node::{
    Node, NodeBuilder, NodeConfig, NodeError, NodeState, PendingInvocation, ShutdownReport,
};
