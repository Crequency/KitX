//! kitx-adapter：KitX Standard M1 的 Rust 一致性适配器（NDJSON stdin/stdout）。
//!
//! 用法：
//!   kitx-adapter [--standard <dir>]
//! 也可用环境变量 KITX_STANDARD / KITX_STANDARD_DIR 指定标准目录。

use std::path::PathBuf;

use kitx_standard::adapter;
use kitx_standard::contract::Standard;

fn main() {
    let mut args = std::env::args().skip(1);
    let mut standard_root: Option<PathBuf> = None;
    while let Some(a) = args.next() {
        match a.as_str() {
            "--standard" => match args.next() {
                Some(v) => standard_root = Some(PathBuf::from(v)),
                None => {
                    eprintln!("--standard requires a directory");
                    std::process::exit(2);
                }
            },
            "--help" | "-h" => {
                println!("kitx-adapter [--standard <dir>]");
                println!("Reads NDJSON requests from stdin and writes one NDJSON verdict per line to stdout.");
                return;
            }
            "--version" => {
                println!("kitx-adapter {}", env!("CARGO_PKG_VERSION"));
                return;
            }
            other => {
                eprintln!("unknown argument: {}", other);
                std::process::exit(2);
            }
        }
    }
    let standard = match standard_root {
        Some(p) => Standard::new(p),
        None => Standard::from_env(),
    };
    let code = adapter::run(standard);
    std::process::exit(code);
}
