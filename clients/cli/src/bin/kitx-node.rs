//! `kitx-node`：无头 stdio NDJSON Node 进程（M2 协议 1）。
//!
//! 等价于 `kitx node`；组合根注册标准契约、内置 Provider 与 governance 授权器。

fn main() {
    std::process::exit(kitx_cli::cli::node_main());
}
