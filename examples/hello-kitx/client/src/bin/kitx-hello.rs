//! hello-kitx 参考 CLI 入口：只做参数转交、输出与退出码，不参与任何业务拼接。

#![forbid(unsafe_code)]

use std::process::ExitCode;

fn main() -> ExitCode {
    let outcome = hello_kitx_client::cli::run(std::env::args().skip(1));
    print!("{}", outcome.stdout);
    eprint!("{}", outcome.stderr);
    ExitCode::from(u8::try_from(outcome.exit_code).unwrap_or(70))
}
