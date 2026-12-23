//! 参考 CLI：`kitx-hello invoke <capability>[@<major>] --name <姓名>`。
//!
//! 正式入口仍由 `clients/cli` 提供（命令为 `kitx invoke …`）；这个二进制的作用是：
//! 1. 在没有完整 Node 之前先跑通「解析 → 路由 → 结构化结果」全链路；
//! 2. 用可执行的方式证明「CLI 不拼问候语」—— 成功输出只能是响应里的 `message` 字段。
//!
//! 退出码与记录格式是对外约定，见 `examples/hello-kitx/README.md` 与 records。

use std::thread;
use std::time::Duration;

use hello_kitx_contract::{
    ErrorCode, Invocation, InvocationResult, Params, WorkControl, GREET_SLOW_CAPABILITY,
};

use crate::Client;

/// 二进制名，用于在自动剥掉 `argv[0]` 时识别。
pub const BINARY_NAME: &str = "kitx-hello";

/// 等待提供者进入长时样例的保护上限。
///
/// 只用于「实现有 bug 时不要永久挂住」；取消语义靠显式信号，不靠这个时长。
pub const ENTER_GUARD: Duration = Duration::from_secs(10);

/// 用法说明。
pub const USAGE: &str = "\
kitx-hello · hello-kitx 示例调用端（M0 实验；正式入口见 clients/cli 的 kitx invoke）

用法:
  kitx-hello invoke <capability>[@<major>] [--name <姓名>] [--outcome release|fail]
                     [--simulate-cancel] [--without-provider] [--json]

选项:
  --name <姓名>            传给能力的 name 参数；省略即「缺参」场景
  --outcome release|fail   仅 kitx.example.greet.slow 使用：释放后返回成功或失败
  --simulate-cancel        仅 kitx.example.greet.slow 使用：进入等待点后立即取消
  --without-provider       不注册样例 Provider，用于验证「能力不可用」
  --json                   输出结构化调用载荷（含 id / status / code）

退出码:
  0  成功
  2  invalid_argument        参数错误
  3  capability_unavailable  能力不可用（含 Provider 已被移除）
  4  version_not_supported   能力不支持该契约主版本
  5  execution_failed        执行失败
  6  cancelled               已取消
  7  timed_out               超过调用方截止时间（M0 保留码，示例无产生方）
  70 internal                宿主内部错误
";

/// 一次 CLI 运行的结果。
///
/// 把 stdout / stderr / 退出码分开返回，测试无需真实进程也能断言输出。
#[derive(Clone, Debug)]
pub struct CliOutcome {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    /// 结构化调用结果；参数解析阶段就失败时为空。
    pub result: Option<InvocationResult>,
}

impl CliOutcome {
    fn from_error(code: ErrorCode, message: impl Into<String>) -> Self {
        let message = message.into();
        Self {
            exit_code: code.exit_code(),
            stdout: String::new(),
            stderr: format!("error [{}]: {}\n", code.as_str(), message),
            result: None,
        }
    }

    fn help() -> Self {
        Self {
            exit_code: 0,
            stdout: format!("{USAGE}\n"),
            stderr: String::new(),
            result: None,
        }
    }
}

/// 解析命令行并执行；`args` 不含程序名（也可以同时容忍包含）。
pub fn run<I, S>(args: I) -> CliOutcome
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut args: Vec<String> = args
        .into_iter()
        .map(|arg| arg.as_ref().to_string())
        .collect();
    if let Some(first) = args.first() {
        let lowered = first.to_ascii_lowercase();
        if lowered.ends_with(BINARY_NAME) || lowered.ends_with(&format!("{BINARY_NAME}.exe")) {
            args.remove(0);
        }
    }

    if args.is_empty() {
        return CliOutcome::help();
    }

    match args[0].as_str() {
        "--help" | "-h" | "help" => return CliOutcome::help(),
        "invoke" => {}
        other => {
            return CliOutcome::from_error(
                ErrorCode::InvalidArgument,
                format!("未知子命令：{other}（只支持 invoke）"),
            );
        }
    }

    let target = match args.get(1) {
        Some(target) if !target.starts_with("--") => target.clone(),
        Some(other) => {
            return CliOutcome::from_error(
                ErrorCode::InvalidArgument,
                format!("缺少能力标识（收到了选项 {other}）"),
            );
        }
        None => {
            return CliOutcome::from_error(
                ErrorCode::InvalidArgument,
                "缺少能力标识：用法为 kitx-hello invoke <capability>[@<major>]",
            );
        }
    };

    let (capability, major) = match target.rsplit_once('@') {
        Some((capability, version)) => match version.parse::<u32>() {
            Ok(major) => (capability.to_string(), major),
            Err(_) => {
                return CliOutcome::from_error(
                    ErrorCode::InvalidArgument,
                    format!("能力主版本不是非负整数：@{version}"),
                );
            }
        },
        None => (target.clone(), 1u32),
    };

    if capability.is_empty() {
        return CliOutcome::from_error(ErrorCode::InvalidArgument, "能力标识为空");
    }

    let mut name: Option<String> = None;
    let mut outcome_flag: Option<String> = None;
    let mut simulate_cancel = false;
    let mut without_provider = false;
    let mut as_json = false;

    let mut index = 2;
    while index < args.len() {
        let flag = args[index].as_str();
        match flag {
            "--name" | "--outcome" => {
                let value = match args.get(index + 1) {
                    Some(value) => value.clone(),
                    None => {
                        return CliOutcome::from_error(
                            ErrorCode::InvalidArgument,
                            format!("{flag} 缺少取值"),
                        );
                    }
                };
                if flag == "--name" {
                    name = Some(value);
                } else {
                    outcome_flag = Some(value);
                }
                index += 2;
            }
            "--simulate-cancel" => {
                simulate_cancel = true;
                index += 1;
            }
            "--without-provider" => {
                without_provider = true;
                index += 1;
            }
            "--json" => {
                as_json = true;
                index += 1;
            }
            "--help" | "-h" => return CliOutcome::help(),
            other => {
                return CliOutcome::from_error(
                    ErrorCode::InvalidArgument,
                    format!("未知选项：{other}"),
                );
            }
        }
    }

    if simulate_cancel && without_provider {
        return CliOutcome::from_error(
            ErrorCode::InvalidArgument,
            "--without-provider 与 --simulate-cancel 不能同时使用",
        );
    }
    if simulate_cancel && capability != GREET_SLOW_CAPABILITY {
        return CliOutcome::from_error(
            ErrorCode::InvalidArgument,
            format!("--simulate-cancel 只适用于 {GREET_SLOW_CAPABILITY}"),
        );
    }

    let mut params = Params::new();
    if let Some(name) = &name {
        params = params.with_str("name", name.clone());
    }
    if let Some(outcome) = &outcome_flag {
        params = params.with_str("outcome", outcome.clone());
    }

    let result = if simulate_cancel {
        run_with_cancel(capability.clone(), major, params)
    } else {
        let mut client = Client::new();
        if !without_provider {
            client.register(hello_kitx_provider::GreetProvider::shared());
        }
        client.invoke(&capability, major, params)
    };

    render(&capability, major, result, as_json)
}

/// 取消路径：工作线程跑长时样例，主线程等到「已进入」后发取消信号。
fn run_with_cancel(capability: String, major: u32, params: Params) -> InvocationResult {
    let control = WorkControl::new();
    let worker_control = control.clone();
    let worker = thread::spawn(move || {
        let mut client = Client::with_example_provider();
        let invocation = Invocation::new("call-cancel-0001", capability, major, params);
        client.invoke_invocation(&invocation, &worker_control)
    });

    if control.wait_entered(ENTER_GUARD) {
        control.cancel();
    } else {
        // 没有进入等待点说明样例没跑起来；释放以免工作线程永久阻塞。
        control.release();
    }

    match worker.join() {
        Ok(result) => result,
        Err(_) => InvocationResult::failed(
            "call-cancel-0001",
            hello_kitx_contract::InvocationError::internal("工作线程 panic"),
        ),
    }
}

/// 输出：成功打印响应里的 `message` 字段；失败打印结构化错误码。
fn render(capability: &str, major: u32, result: InvocationResult, as_json: bool) -> CliOutcome {
    let mut stdout = String::new();
    let mut stderr = String::new();
    let mut exit_code = result.exit_code();

    stderr.push_str(&format!(
        "[kitx-record] id={} capability={}@{} status={}\n",
        result.id(),
        capability,
        major,
        if result.is_ok() { "ok" } else { "error" }
    ));

    if as_json {
        stdout.push_str(&result.to_wire());
        stdout.push('\n');
    } else {
        match result.outcome() {
            Ok(body) => match body.require_string("message") {
                Ok(message) => {
                    stdout.push_str(message);
                    stdout.push('\n');
                }
                Err(error) => {
                    exit_code = ErrorCode::Internal.exit_code();
                    stderr.push_str(&format!(
                        "error [internal]: 响应缺少字符串字段 message（{}）\n",
                        error.message()
                    ));
                }
            },
            Err(error) => {
                stderr.push_str(&format!(
                    "error [{}]: {}\n",
                    error.code().as_str(),
                    error.message()
                ));
            }
        }
    }

    CliOutcome {
        exit_code,
        stdout,
        stderr,
        result: Some(result),
    }
}
