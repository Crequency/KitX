//! `kitx` 命令行：解析输入、显示结果、映射退出码。
//!
//! 业务语义完全来自 Node/Kernel/Provider；这里不拼接问候语，也不伪造消息。
//! 退出码与 7 个 wire code 对齐 `examples/hello-kitx` 的 M0 约定。

use std::io::{self, Write};
use std::sync::Arc;
use std::time::Duration;

use kitx_kernel::{
    parse_json, parse_target, InvocationError, InvocationOutcome, InvocationRequest, JsonValue,
};
use kitx_node::{Node, NodeError};

use crate::hello_provider::HelloKitxProvider;

pub const USAGE: &str = r#"kitx · KitX M0 命令行

用法:
  kitx invoke <capability>[@<major>] [选项]
  kitx node                     启动 stdio NDJSON 服务（桌面宿主用；等价于 kitx-node 二进制）
  kitx --help

选项:
  --name <姓名>            写入 input.name（hello-kitx 兼容形式）
  --outcome release|fail   写入 input.outcome（hello-kitx 长时样例使用）
  --input <json-object>    直接提供完整输入对象（必须为 JSON 对象）
  --json                   输出 M0 结构化信封（stdout）
  --simulate-cancel        调用方在 Provider 进入等待点后立即取消（需配合可取消能力）
  --without-provider       不注册 hello-kitx Provider（验证 capability_unavailable）
  --help, -h               显示本说明

退出码:
  0   成功
  2   invalid_argument        参数错误
  3   capability_unavailable  能力不可用
  4   version_not_supported   能力不支持该契约主版本
  5   execution_failed        执行失败
  6   cancelled               已取消
  7   timed_out               超时（M0 保留码，Node 不产生）
  70  internal                宿主内部错误；Node 不可用时也是 70

调用记录固定输出到 stderr：
  [kitx-record] id=call-0001 capability=kitx.example.greet@1 status=ok
"#;

#[derive(Clone, Debug)]
pub struct CliOutcome {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl CliOutcome {
    fn error(code: i32, message: impl Into<String>) -> Self {
        Self {
            exit_code: code,
            stdout: String::new(),
            stderr: message.into(),
        }
    }

    fn help() -> Self {
        Self {
            exit_code: 0,
            stdout: format!("{USAGE}\n"),
            stderr: String::new(),
        }
    }
}

/// 进程入口：读 argv、写 stdout/stderr、返回退出码。
pub fn main() -> i32 {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(first) = args.first() {
        let lowered = first.to_ascii_lowercase();
        if lowered.ends_with("kitx") || lowered.ends_with("kitx.exe") {
            args.remove(0);
        }
    }
    let outcome = run(args);
    write_outcome(&outcome);
    outcome.exit_code
}

fn write_outcome(outcome: &CliOutcome) {
    let stdout = io::stdout();
    let mut stdout = stdout.lock();
    let _ = stdout.write_all(outcome.stdout.as_bytes());
    let _ = stdout.flush();
    let stderr = io::stderr();
    let mut stderr = stderr.lock();
    let _ = stderr.write_all(outcome.stderr.as_bytes());
    let _ = stderr.flush();
}

pub fn run(args: Vec<String>) -> CliOutcome {
    if args.is_empty() {
        return CliOutcome::help();
    }
    match args[0].as_str() {
        "--help" | "-h" | "help" => CliOutcome::help(),
        "invoke" => run_invoke(&args[1..]),
        "node" => {
            let exit_code = node_server();
            CliOutcome {
                exit_code,
                stdout: String::new(),
                stderr: String::new(),
            }
        }
        other => CliOutcome::error(
            2,
            format!("error [invalid_argument]: 未知子命令：{other}\n"),
        ),
    }
}

/// `kitx-node` 二进制入口：注册 hello-kitx Provider 并跑 stdio NDJSON 服务。
pub fn node_server() -> i32 {
    match build_node(false) {
        Ok(node) => match kitx_node::server::serve_stdio(node) {
            Ok(()) => 0,
            Err(error) => {
                eprintln!("[kitx-cli] node unavailable: {error}");
                70
            }
        },
        Err(error) => {
            eprintln!("[kitx-cli] node unavailable: {error}");
            70
        }
    }
}

fn parse_error(error: InvocationError) -> CliOutcome {
    CliOutcome::error(
        error.exit_code(),
        format!("error [{}]: {}\n", error.code(), error.message()),
    )
}

fn run_invoke(args: &[String]) -> CliOutcome {
    let target = match args.first() {
        Some(target) if !target.starts_with("--") => target,
        _ => {
            return CliOutcome::error(
                2,
                "error [invalid_argument]: 缺少能力标识；用法为 kitx invoke <capability>[@<major>]\n",
            );
        }
    };
    let (capability, major) = match parse_target(target) {
        Ok(parsed) => parsed,
        Err(error) => return parse_error(error),
    };

    let mut name: Option<String> = None;
    let mut outcome_flag: Option<String> = None;
    let mut input_text: Option<String> = None;
    let mut as_json = false;
    let mut simulate_cancel = false;
    let mut without_provider = false;

    let mut index = 1;
    while index < args.len() {
        let flag = args[index].as_str();
        match flag {
            "--name" | "--outcome" | "--input" => {
                let value = match args.get(index + 1) {
                    Some(value) => value.clone(),
                    None => {
                        return CliOutcome::error(
                            2,
                            format!("error [invalid_argument]: {flag} 缺少取值\n"),
                        );
                    }
                };
                match flag {
                    "--name" => name = Some(value),
                    "--outcome" => outcome_flag = Some(value),
                    _ => input_text = Some(value),
                }
                index += 2;
            }
            "--json" => {
                as_json = true;
                index += 1;
            }
            "--simulate-cancel" => {
                simulate_cancel = true;
                index += 1;
            }
            "--without-provider" => {
                without_provider = true;
                index += 1;
            }
            "--help" | "-h" => return CliOutcome::help(),
            other => {
                return CliOutcome::error(
                    2,
                    format!("error [invalid_argument]: 未知选项：{other}\n"),
                );
            }
        }
    }

    if simulate_cancel && without_provider {
        return CliOutcome::error(
            2,
            "error [invalid_argument]: --without-provider 与 --simulate-cancel 不能同时使用\n",
        );
    }

    let mut input = match input_text {
        None => JsonValue::object(),
        Some(text) => match parse_json(&text) {
            Ok(value) if value.as_object().is_some() => value,
            Ok(_) => {
                return CliOutcome::error(
                    2,
                    "error [invalid_argument]: --input 必须是 JSON 对象\n",
                );
            }
            Err(error) => {
                return CliOutcome::error(
                    2,
                    format!("error [invalid_argument]: --input 不是合法 JSON：{error}\n"),
                );
            }
        },
    };
    if let Some(name) = name {
        set_field(&mut input, "name", JsonValue::String(name));
    }
    if let Some(outcome) = outcome_flag {
        set_field(&mut input, "outcome", JsonValue::String(outcome));
    }

    let node = match build_node(without_provider) {
        Ok(node) => node,
        Err(error) => return node_error(error),
    };

    let request = InvocationRequest::new("", capability, major, input);
    let outcome = if simulate_cancel {
        invoke_with_cancel(&node, request)
    } else {
        node.invoke(request)
    };
    let outcome = match outcome {
        Ok(outcome) => outcome,
        Err(error) => {
            let _ = node.shutdown(Duration::from_secs(2));
            return node_error(error);
        }
    };
    let _ = node.shutdown(Duration::from_secs(2));
    render(outcome, as_json)
}

fn set_field(object: &mut JsonValue, key: &str, value: JsonValue) {
    if let JsonValue::Object(entries) = object {
        match entries.iter_mut().find(|(existing, _)| existing == key) {
            Some((_, slot)) => *slot = value,
            None => entries.push((key.to_string(), value)),
        }
    }
}

fn build_node(without_provider: bool) -> Result<Node, NodeError> {
    let mut builder = Node::builder();
    if !without_provider {
        let provider: Arc<dyn kitx_kernel::Provider> = HelloKitxProvider::shared();
        builder = builder.provider(provider);
    }
    let node = builder.build();
    node.start()?;
    Ok(node)
}

fn invoke_with_cancel(
    node: &Node,
    request: InvocationRequest,
) -> Result<InvocationOutcome, NodeError> {
    let pending = node.submit(request)?;
    let control = pending.control().clone();
    if !control.wait_until_waiting(Duration::from_secs(5)) {
        eprintln!("[kitx-cli] Provider 未在 5 秒内进入等待点；仍发出取消请求");
    }
    let _ = control.cancel();
    Ok(pending.wait())
}

fn node_error(error: NodeError) -> CliOutcome {
    CliOutcome::error(70, format!("[kitx-cli] node unavailable: {error}\n"))
}

fn render(outcome: InvocationOutcome, as_json: bool) -> CliOutcome {
    let mut stdout = String::new();
    let mut stderr = String::new();
    let mut exit_code = outcome.exit_code();

    if as_json {
        stdout.push_str(&outcome.to_json().to_json_string());
        stdout.push_str("\n");
    } else {
        match outcome.result() {
            Ok(body) => match body.get("message").and_then(|value| value.as_str()) {
                Some(message) => {
                    stdout.push_str(message);
                    stdout.push_str("\n");
                }
                None => {
                    exit_code = 70;
                    stderr.push_str("error [internal]: 响应缺少字符串字段 message\n");
                }
            },
            Err(error) => {
                stderr.push_str(&format!("error [{}]: {}\n", error.code(), error.message()));
            }
        }
    }

    CliOutcome {
        exit_code,
        stdout,
        stderr,
    }
}
