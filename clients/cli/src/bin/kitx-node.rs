//! M0 的 stdio NDJSON Node 进程（桌面宿主启动它）。
//!
//! 该二进制的组合根只注册 hello-kitx 样例 Provider；M2 由 Provider Runtime 与能力目录替换。

fn main() {
    std::process::exit(kitx_cli::cli::node_server());
}
