//! `kitx` 命令行（M2）：能力枚举、调用、对账、包管理与无头 Node 服务。
//!
//! 业务语义全部来自 Node/Kernel/Provider；CLI 不拼接任何响应内容，只做参数解析、
//! 传输（进程内嵌 Node 或 `--ipc` stdio NDJSON 客户端）与退出码映射。
//!
//! 退出码按 `standard/spec/07-error-model.md` §8：0 成功；2–13 见码表；70 内部错误。

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use kitx_node::protocol::{self, CancelTarget, Request, StatusWire};
use kitx_node::wire::{self, WireError};
use kitx_node::{AccountResolver, Node};
use kitx_standard::json::JsonValue;

use crate::assembly::{self, HeadlessOptions};
use crate::ipc::{IpcClient, IpcError};

pub const USAGE: &str = r#"kitx · KitX M2 命令行（无头 Node / 本地 IPC）

用法:
  kitx capabilities [选项]
  kitx invoke <capability>@<major> [选项]
  kitx status --idempotency-key <key> [选项]
  kitx status --invocation-id <id> [选项]
  kitx ping [选项]
  kitx packages list|install <path>|remove <packageId> <version> [选项]
  kitx account show|devices|changes|submit|sync|init [选项]   最小 Account Resolver（AccountReplica）
  kitx node [--stdio] [--listen <addr>] [选项]   启动 stdio NDJSON Node；可选 TCP 监听入口

node --listen 选项:
  --listen <addr>              监听 KSH-1 会话（如 127.0.0.1:56895；127.0.0.1:0 由 OS 分配端口）
  --identity-file <path>       identity bundle（issuerId/issuerRootPublicKey/keyMaterial/certificate）
                               非 loopback 必填；loopback 缺省用临时测试身份（重启即变）
  --peer-policy <p>            same-account（默认）| same-or-shared | any-verified
  --revocations-url <base>     CAP 基础 URL（GET /v1/revocations?since= 的吊销源；后台刷新）
  --revocations-token <t>      可选 Bearer（/v1/revocations 是公开端点，通常不需要）
  --tls-ca <pem>               --revocations-url 为 https:// 时的 CA PEM 信任锚（rustls，验证链+主机名）
  --tls-webpki-roots           --revocations-url 为 https:// 时用内建 Mozilla CA bundle
  --revocations-interval-ms <ms> 刷新间隔（缺省 min(maxRevocationAgeMs/2, 60000)）
                               --identity-file 必须配 --revocations-url（含 loopback）；仅无 identity-file 的 loopback 临时身份用 local-fresh
  --listen-e2e-grant-peer <accountScope>|<nodeId>  仅测试 fixture：给远程 peer 下 Grant（cap *，Resource acct-photo）
  --listen-e2e-resource <text> 仅测试 fixture：发布 text/plain 资源并打印 "[kitx-cli] e2e resource <ResourceRef JSON>"

account 选项:
  --state <file>               账户状态 JSON（也读 KITX_ACCOUNT_STATE）；init 时创建
  --after <revision>           changes：只返回 revision 大于该值的 change
  --url <base> --token <t>     sync：HttpAccountAuthority（CAP /v1/sync；https 需配 --tls-ca 或 --tls-webpki-roots）
  --tls-ca <pem>               sync：CA PEM 信任锚（rustls，验证链+主机名；https:// 必需其一）
  --tls-webpki-roots           sync：使用编译内 Mozilla CA bundle（公共 CA；https://）
  --issuer-id/--account-id/--node-id  init 新建副本时的 scope / 本机 NodeId
  kitx --help | --version

连接选项（所有命令）:
  --ipc <command>              经 stdio NDJSON 连接外部 Node 进程（如 "kitx-node"）
                               缺省：在进程内组装无头 Node（无 UI、无网络）
  --identity <label>           使用隔离测试身份（u-kitx-test-<label>；只显式启用）
  --grant <pattern>            该身份的能力模式（可重复；缺省 "*"；"none" 表示不授予）
  --state-dir <dir>            隔离状态目录（包存储默认 <dir>/kxp-store）
  --store <dir>                包 store 根（覆盖 state-dir 推导；也读 KITX_STORE_DIR）
  --without-provider           M0 兼容：不注册任何 Provider（验证 capability_unavailable）
  --json                       单行 JSON 输出：invoke 为完整 M1 结果信封，其余为结果对象/错误对象

invoke 选项:
  --input <json>               完整输入对象（JSON object）
  --input-file <path>          从文件读输入对象（"-" 读 stdin）
  --name <text>                写 input.name（M0 hello-kitx 兼容）
  --outcome <text>             写 input.outcome（M0 hello-kitx 兼容）
  --timeout-ms <ms>            调用期限（相对毫秒）
  --deadline <rfc3339>         调用期限（绝对 UTC，如 2026-12-18T00:00:00Z）
  --idempotency-key <key>      幂等键（是否合法由契约决定）
  --trace-id <id>              跨段追踪 id
  --expected-contract-digest <sha256:...>
  --principal <kind:id|json>   显式调用主体（须有对应 Grant）
  --cancel-after-ms <ms>       调用发出后等待 ms，再发 cancel 请求，最后取结果
  --simulate-cancel            M0 兼容，等价 --cancel-after-ms 50

capabilities 选项:
  --all | --include-test-only  包含 flags.testOnly 的能力（默认不显示）

packages 选项:
  --require-signature          M2 未验签：任何包都会被拒装（lifecycle.package_signature_required）
  --manifest-digest <sha256:...>  remove 时用于消歧同版本多摘要

退出码（spec/07 §8）:
  0 成功 | 2 invalid_argument | 3 capability_unavailable | 4 version/contract_mismatch
  5 execution_failed/budget_exceeded | 6 cancelled | 7 timed_out | 8 permission.*
  9 resource.* | 10 protocol.*/transport.* | 11 lifecycle.* | 12 idempotency_conflict
  13 outcome_unknown | 70 internal
  包管理（M2 本地约定）: lifecycle.package_invalid→2, unsupported_version→4,
    digest_mismatch/conflict→5, signature_required→8, not_found→9, io_error→70
调用记录走 stderr：[kitx-record] id=<invocationId> capability=<cap>@<major> status=<status> code=<code|->
"#;

#[derive(Clone, Debug)]
pub struct CliOutcome {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl CliOutcome {
    fn error(exit_code: i32, message: impl Into<String>) -> Self {
        Self {
            exit_code,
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

/// `kitx-node` 二进制入口：读 argv，启动 stdio NDJSON Node。
pub fn node_main() -> i32 {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(first) = args.first() {
        let lowered = first.to_ascii_lowercase();
        if lowered.ends_with("kitx-node") || lowered.ends_with("kitx-node.exe") {
            args.remove(0);
        }
    }
    let outcome = run_node(&args);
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
        "--version" | "-V" | "version" => CliOutcome {
            exit_code: 0,
            stdout: format!("kitx {}\n", env!("CARGO_PKG_VERSION")),
            stderr: String::new(),
        },
        "invoke" => run_invoke(&args[1..]),
        "capabilities" => run_capabilities(&args[1..]),
        "status" => run_status(&args[1..]),
        "ping" => run_ping(&args[1..]),
        "packages" => run_packages(&args[1..]),
        "account" => run_account(&args[1..]),
        "node" => run_node(&args[1..]),
        other => CliOutcome::error(
            2,
            format!("error [invalid_argument]: 未知子命令：{other}\n"),
        ),
    }
}

// ---------------------------------------------------------------------------
// 失败载体与渲染
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct Failure {
    exit_code: i32,
    error: JsonValue,
}

impl Failure {
    fn from_wire(error: &WireError) -> Self {
        let exit_code = kitx_standard::error::exit_code_for(&error.code)
            .map(i32::from)
            .unwrap_or(70);
        Self {
            exit_code,
            error: error.to_json(),
        }
    }

    fn from_error_json(error: JsonValue) -> Self {
        let exit_code = error
            .lookup("code")
            .and_then(JsonValue::as_str)
            .and_then(kitx_standard::error::exit_code_for)
            .map(i32::from)
            .unwrap_or(70);
        Self { exit_code, error }
    }

    fn transport(message: impl Into<String>) -> Self {
        Self::from_wire(&WireError::from_code("transport.closed", message))
    }

    fn internal(message: impl Into<String>) -> Self {
        Self::from_wire(&WireError::from_code("internal", message))
    }

    fn invalid_argument(message: impl Into<String>) -> Self {
        Self::from_wire(&WireError::from_code("invalid_argument", message))
    }

    fn package(error: kitx_packages::PackageError) -> Self {
        let json = error.to_json_value();
        let exit_code = package_exit_code(
            json.lookup("code")
                .and_then(JsonValue::as_str)
                .unwrap_or(""),
        );
        Self {
            exit_code,
            error: json,
        }
    }
}

fn package_exit_code(code: &str) -> i32 {
    match code {
        "lifecycle.package_invalid" => 2,
        "lifecycle.package_unsupported_version" => 4,
        "lifecycle.package_digest_mismatch" | "lifecycle.package_conflict" => 5,
        "lifecycle.package_signature_required" => 8,
        "lifecycle.package_not_found" => 9,
        "lifecycle.package_io_error" => 70,
        _ => 70,
    }
}

fn render_failure(failure: Failure, as_json: bool) -> CliOutcome {
    if as_json {
        return CliOutcome {
            exit_code: failure.exit_code,
            stdout: format!("{}\n", wire::to_line(&failure.error)),
            stderr: String::new(),
        };
    }
    let code = failure
        .error
        .lookup("code")
        .and_then(JsonValue::as_str)
        .unwrap_or("internal");
    let message = failure
        .error
        .lookup("message")
        .and_then(JsonValue::as_str)
        .unwrap_or("");
    let mut stderr = format!("error [{code}]: {message}\n");
    if let Some(details) = failure.error.lookup("details") {
        stderr.push_str(&format!("details: {}\n", wire::to_line(details)));
    }
    CliOutcome {
        exit_code: failure.exit_code,
        stdout: String::new(),
        stderr,
    }
}

fn ipc_failure(error: IpcError) -> Failure {
    match error {
        IpcError::Transport(message) => Failure::transport(message),
        IpcError::Remote { error, .. } => Failure::from_error_json(error),
    }
}

// ---------------------------------------------------------------------------
// 公共选项
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
struct CommonOptions {
    json: bool,
    ipc: Option<String>,
    identity: Option<String>,
    grants: Vec<String>,
    state_dir: Option<PathBuf>,
    store_dir: Option<PathBuf>,
    without_providers: bool,
}

fn headless_options(common: &CommonOptions) -> HeadlessOptions {
    HeadlessOptions {
        identity: common.identity.clone(),
        grant_patterns: common.grants.clone(),
        without_providers: common.without_providers,
        state_dir: common.state_dir.clone(),
        store_dir: common.store_dir.clone(),
        listen_e2e_grants: Vec::new(),
        listen_e2e_resource: None,
    }
}

fn next_value(args: &[String], index: &mut usize, flag: &str) -> Result<String, Failure> {
    *index += 1;
    match args.get(*index) {
        Some(value) => {
            *index += 1;
            Ok(value.clone())
        }
        None => Err(Failure::invalid_argument(format!("{flag} 缺少取值"))),
    }
}

/// 尝试消费公共选项；返回 `Ok(true)` 表示已消费。
fn consume_common_flag(
    common: &mut CommonOptions,
    args: &[String],
    index: &mut usize,
) -> Result<bool, Failure> {
    let flag = args[*index].as_str();
    match flag {
        "--json" => {
            common.json = true;
            *index += 1;
        }
        "--ipc" => common.ipc = Some(next_value(args, index, "--ipc")?),
        "--identity" => common.identity = Some(next_value(args, index, "--identity")?),
        "--grant" => common.grants.push(next_value(args, index, "--grant")?),
        "--state-dir" => {
            common.state_dir = Some(PathBuf::from(next_value(args, index, "--state-dir")?))
        }
        "--store" => common.store_dir = Some(PathBuf::from(next_value(args, index, "--store")?)),
        "--without-provider" => {
            common.without_providers = true;
            *index += 1;
        }
        _ => return Ok(false),
    }
    Ok(true)
}

// ---------------------------------------------------------------------------
// Session：嵌入式 Node 或 IPC 客户端（两条路径返回同一形状）
// ---------------------------------------------------------------------------

enum Session {
    Embedded(Node),
    Ipc(IpcClient),
}

impl Session {
    fn open(common: &CommonOptions) -> Result<Session, Failure> {
        if let Some(command_line) = &common.ipc {
            let client = IpcClient::spawn_command_line(command_line).map_err(ipc_failure)?;
            return Ok(Session::Ipc(client));
        }
        let options = headless_options(common);
        let node = assembly::build_node(&options).map_err(|error| {
            let exit_code = error.exit_code;
            let code = error.code.clone();
            let layer = layer_for_code(&code);
            Failure {
                exit_code,
                error: WireError::new(code, layer, false, error.message).to_json(),
            }
        })?;
        node.start()
            .map_err(|error| Failure::internal(format!("node failed to start: {error}")))?;
        Ok(Session::Embedded(node))
    }

    fn capabilities(&mut self, include_test_only: bool) -> Result<JsonValue, Failure> {
        match self {
            Session::Embedded(node) => Ok(node.capabilities_payload(include_test_only)),
            Session::Ipc(client) => {
                let params =
                    wire::object(vec![("includeTestOnly", wire::boolean(include_test_only))]);
                let frame = client
                    .request("capabilities", Some(params))
                    .map_err(ipc_failure)?;
                Ok(frame.lookup("result").cloned().unwrap_or(frame))
            }
        }
    }

    fn ping(&mut self) -> Result<JsonValue, Failure> {
        match self {
            Session::Embedded(node) => Ok(wire::object(vec![
                ("pong", wire::boolean(true)),
                ("state", wire::string(node.state().as_str())),
                ("nodeVersion", wire::string(node.node_version())),
                ("instanceId", wire::string(node.instance_id())),
                ("standardVersion", wire::string(wire::STANDARD_VERSION)),
            ])),
            Session::Ipc(client) => {
                let frame = client.request("ping", None).map_err(ipc_failure)?;
                Ok(frame.lookup("result").cloned().unwrap_or(frame))
            }
        }
    }

    fn status(&mut self, query: &StatusWire) -> Result<JsonValue, Failure> {
        match self {
            Session::Embedded(node) => node
                .status(query)
                .map_err(|error| Failure::from_wire(&error)),
            Session::Ipc(client) => {
                let mut object: Vec<(&str, JsonValue)> = Vec::new();
                if let Some(id) = &query.invocation_id {
                    object.push(("invocationId", wire::string(id)));
                }
                if let Some(key) = &query.idempotency_key {
                    object.push(("idempotencyKey", wire::string(key)));
                }
                let frame = client
                    .request("status", Some(wire::object(object)))
                    .map_err(ipc_failure)?;
                Ok(frame.lookup("result").cloned().unwrap_or(frame))
            }
        }
    }

    fn invoke(
        &mut self,
        params: JsonValue,
        cancel_after_ms: Option<u64>,
    ) -> Result<(JsonValue, Option<JsonValue>), Failure> {
        match self {
            Session::Embedded(node) => {
                let frame = wire::object(vec![
                    ("protocol", wire::number(wire::PROTOCOL_VERSION as i64)),
                    ("id", wire::string("cli-invoke-1")),
                    ("method", wire::string("invoke")),
                    ("params", params),
                ]);
                let line = wire::to_line(&frame);
                let envelope = protocol::parse_request(&line)
                    .map_err(|rejection| Failure::from_wire(&rejection.error))?;
                let Request::Invoke(invoke) = envelope.request else {
                    return Err(Failure::internal("internal CLI dispatch error"));
                };
                match cancel_after_ms {
                    None => {
                        let result = node
                            .invoke_blocking(&envelope.id, invoke)
                            .map_err(|error| Failure::from_wire(&error))?;
                        Ok((result, None))
                    }
                    Some(delay) => {
                        let pending = node
                            .begin_invoke(&envelope.id, invoke)
                            .map_err(|error| Failure::from_wire(&error))?;
                        std::thread::sleep(Duration::from_millis(delay));
                        let outcome = node.cancel(&CancelTarget::RequestId(envelope.id.clone()));
                        let mut pairs: Vec<(&str, JsonValue)> = vec![
                            ("protocol", wire::number(wire::PROTOCOL_VERSION as i64)),
                            ("id", wire::string("cli-cancel-1")),
                        ];
                        if let Some(id) = &outcome.invocation_id {
                            pairs.push(("invocationId", wire::string(id)));
                        }
                        pairs.push(("cancelled", wire::boolean(outcome.cancelled)));
                        pairs.push(("reason", wire::string(&outcome.reason)));
                        let cancel_frame = wire::object(pairs);
                        let result = pending.wait();
                        Ok((result, Some(cancel_frame)))
                    }
                }
            }
            Session::Ipc(client) => client.invoke(params, cancel_after_ms).map_err(ipc_failure),
        }
    }

    fn package_call(&mut self, method: &str, params: JsonValue) -> Result<JsonValue, Failure> {
        match self {
            Session::Embedded(node) => node
                .package_call(method, Some(&params))
                .map_err(|error| Failure::from_wire(&error)),
            Session::Ipc(client) => {
                let frame = client.request(method, Some(params)).map_err(ipc_failure)?;
                Ok(frame.lookup("result").cloned().unwrap_or(frame))
            }
        }
    }

    fn close(self) {
        match self {
            Session::Embedded(node) => {
                let _ = node.shutdown(Duration::from_secs(2));
            }
            Session::Ipc(client) => {
                let _ = client.shutdown();
            }
        }
    }
}

fn layer_for_code(code: &str) -> &'static str {
    match kitx_standard::error::lookup_code(code) {
        Some(info) => info.layer,
        None => {
            if code.starts_with("lifecycle.") {
                "lifecycle"
            } else if code.starts_with("permission.") {
                "permission"
            } else if code.starts_with("resource.") {
                "resource"
            } else {
                "contract"
            }
        }
    }
}

// ---------------------------------------------------------------------------
// capabilities
// ---------------------------------------------------------------------------

fn run_capabilities(args: &[String]) -> CliOutcome {
    let mut common = CommonOptions::default();
    let mut include_test_only = false;
    let mut index = 0usize;
    while index < args.len() {
        match args[index].as_str() {
            "--all" | "--include-test-only" => {
                include_test_only = true;
                index += 1;
            }
            "--help" | "-h" => return CliOutcome::help(),
            _ => match consume_common_flag(&mut common, args, &mut index) {
                Ok(true) => {}
                Ok(false) => {
                    return CliOutcome::error(
                        2,
                        format!("error [invalid_argument]: 未知选项：{}\n", args[index]),
                    );
                }
                Err(failure) => return render_failure(failure, false),
            },
        }
    }
    let as_json = common.json;
    let result = (|| -> Result<JsonValue, Failure> {
        let mut session = Session::open(&common)?;
        let payload = session.capabilities(include_test_only);
        session.close();
        payload
    })();
    match result {
        Ok(payload) => {
            if as_json {
                CliOutcome {
                    exit_code: 0,
                    stdout: format!("{}\n", wire::to_line(&payload)),
                    stderr: String::new(),
                }
            } else {
                CliOutcome {
                    exit_code: 0,
                    stdout: render_capabilities(&payload),
                    stderr: String::new(),
                }
            }
        }
        Err(failure) => render_failure(failure, as_json),
    }
}

fn render_capabilities(payload: &JsonValue) -> String {
    let mut output = String::new();
    let Some(entries) = payload.lookup("capabilities").and_then(JsonValue::as_array) else {
        return "(no capability payload)\n".to_string();
    };
    if entries.is_empty() {
        return "(no capabilities)\n".to_string();
    }
    for entry in entries {
        let id = entry
            .lookup("id")
            .and_then(JsonValue::as_str)
            .unwrap_or("?");
        let provider = match (
            entry.lookup("providerId").and_then(JsonValue::as_str),
            entry.lookup("providerVersion").and_then(JsonValue::as_str),
        ) {
            (Some(id), Some(version)) => format!("{id} {version}"),
            (Some(id), None) => id.to_string(),
            (None, _) => "(unavailable)".to_string(),
        };
        let summary = entry
            .lookup("summary")
            .and_then(JsonValue::as_str)
            .unwrap_or("");
        output.push_str(&format!("{id}\t{provider}\t{summary}\n"));
    }
    output
}

// ---------------------------------------------------------------------------
// invoke
// ---------------------------------------------------------------------------

fn split_target(target: &str) -> Result<(String, u32), Failure> {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return Err(Failure::invalid_argument("能力标识为空"));
    }
    let Some((capability, major_text)) = trimmed.rsplit_once('@') else {
        return Err(Failure::invalid_argument(format!(
            "能力标识必须带主版本（如 {trimmed}@1）"
        )));
    };
    if capability.is_empty() {
        return Err(Failure::invalid_argument(format!(
            "能力标识缺少名称：{trimmed}"
        )));
    }
    let major: u32 = major_text
        .parse()
        .map_err(|_| Failure::invalid_argument(format!("能力主版本不是正整数：@{major_text}")))?;
    if major == 0 {
        return Err(Failure::invalid_argument("能力主版本必须 ≥ 1"));
    }
    Ok((capability.to_string(), major))
}

fn parse_principal_arg(text: &str) -> Result<JsonValue, Failure> {
    if text.trim_start().starts_with('{') {
        let value = kitx_standard::json::parse_json(text)
            .map_err(|_| Failure::invalid_argument("--principal 不是合法 JSON"))?;
        if value.as_object().is_none() {
            return Err(Failure::invalid_argument("--principal JSON 必须是对象"));
        }
        return Ok(value);
    }
    let Some((kind, id)) = text.split_once(':') else {
        return Err(Failure::invalid_argument(
            "--principal 形式为 <kind>:<id>（kind 为 account/device/local_user/provider_instance/workflow_instance/agent_session）",
        ));
    };
    if id.is_empty() {
        return Err(Failure::invalid_argument("--principal 的 id 不能为空"));
    }
    Ok(wire::object(vec![
        ("kind", wire::string(kind)),
        ("id", wire::string(id)),
    ]))
}

fn read_input_json(path: &str) -> Result<JsonValue, Failure> {
    let text = if path == "-" {
        let mut buffer = String::new();
        io::stdin()
            .read_to_string(&mut buffer)
            .map_err(|error| Failure::invalid_argument(format!("无法读取 stdin：{error}")))?;
        buffer
    } else {
        std::fs::read_to_string(path)
            .map_err(|error| Failure::invalid_argument(format!("无法读取输入文件：{error}")))?
    };
    let value = kitx_standard::json::parse_json(text.trim()).map_err(|error| {
        Failure::invalid_argument(format!("--input-file 不是合法 JSON：{error}"))
    })?;
    if value.as_object().is_none() {
        return Err(Failure::invalid_argument(
            "--input-file 的内容必须是 JSON 对象",
        ));
    }
    Ok(value)
}

fn set_field(object: &mut JsonValue, key: &str, value: JsonValue) {
    if let JsonValue::Object(entries) = object {
        match entries.iter_mut().find(|(existing, _)| existing == key) {
            Some((_, slot)) => *slot = value,
            None => entries.push((key.to_string(), value)),
        }
    }
}

fn run_invoke(args: &[String]) -> CliOutcome {
    let Some(target) = args.first() else {
        return CliOutcome::error(
            2,
            "error [invalid_argument]: 缺少能力标识；用法为 kitx invoke <capability>@<major>\n",
        );
    };
    if target.starts_with("--") {
        if target == "--help" || target == "-h" {
            return CliOutcome::help();
        }
        return CliOutcome::error(
            2,
            "error [invalid_argument]: 缺少能力标识；用法为 kitx invoke <capability>@<major>\n",
        );
    }
    let (capability, major) = match split_target(target) {
        Ok(parsed) => parsed,
        Err(failure) => return render_failure(failure, false),
    };

    let mut common = CommonOptions::default();
    let mut input_text: Option<String> = None;
    let mut input_file: Option<String> = None;
    let mut name: Option<String> = None;
    let mut outcome_flag: Option<String> = None;
    let mut timeout_ms: Option<u64> = None;
    let mut deadline: Option<String> = None;
    let mut idempotency_key: Option<String> = None;
    let mut trace_id: Option<String> = None;
    let mut expected_contract_digest: Option<String> = None;
    let mut principal: Option<JsonValue> = None;
    let mut cancel_after_ms: Option<u64> = None;

    let mut index = 1usize;
    while index < args.len() {
        let flag = args[index].as_str();
        match flag {
            "--input" => match next_value(args, &mut index, flag) {
                Ok(value) => input_text = Some(value),
                Err(failure) => return render_failure(failure, false),
            },
            "--input-file" => match next_value(args, &mut index, flag) {
                Ok(value) => input_file = Some(value),
                Err(failure) => return render_failure(failure, false),
            },
            "--name" => match next_value(args, &mut index, flag) {
                Ok(value) => name = Some(value),
                Err(failure) => return render_failure(failure, false),
            },
            "--outcome" => match next_value(args, &mut index, flag) {
                Ok(value) => outcome_flag = Some(value),
                Err(failure) => return render_failure(failure, false),
            },
            "--timeout-ms" => match next_value(args, &mut index, flag) {
                Ok(value) => match value.parse::<u64>() {
                    Ok(parsed) => timeout_ms = Some(parsed),
                    Err(_) => {
                        return CliOutcome::error(
                            2,
                            "error [invalid_argument]: --timeout-ms 必须是非负整数\n",
                        );
                    }
                },
                Err(failure) => return render_failure(failure, false),
            },
            "--deadline" => match next_value(args, &mut index, flag) {
                Ok(value) => deadline = Some(value),
                Err(failure) => return render_failure(failure, false),
            },
            "--idempotency-key" => match next_value(args, &mut index, flag) {
                Ok(value) => idempotency_key = Some(value),
                Err(failure) => return render_failure(failure, false),
            },
            "--trace-id" => match next_value(args, &mut index, flag) {
                Ok(value) => trace_id = Some(value),
                Err(failure) => return render_failure(failure, false),
            },
            "--expected-contract-digest" => match next_value(args, &mut index, flag) {
                Ok(value) => expected_contract_digest = Some(value),
                Err(failure) => return render_failure(failure, false),
            },
            "--principal" => match next_value(args, &mut index, flag) {
                Ok(value) => match parse_principal_arg(&value) {
                    Ok(parsed) => principal = Some(parsed),
                    Err(failure) => return render_failure(failure, false),
                },
                Err(failure) => return render_failure(failure, false),
            },
            "--cancel-after-ms" => match next_value(args, &mut index, flag) {
                Ok(value) => match value.parse::<u64>() {
                    Ok(parsed) => cancel_after_ms = Some(parsed),
                    Err(_) => {
                        return CliOutcome::error(
                            2,
                            "error [invalid_argument]: --cancel-after-ms 必须是非负整数\n",
                        );
                    }
                },
                Err(failure) => return render_failure(failure, false),
            },
            "--simulate-cancel" => {
                // M0 兼容：M0 会等 Provider 进入等待点；M2 没有等待点观察面，固定等 50ms 后发 cancel。
                cancel_after_ms = Some(50);
                index += 1;
            }
            "--help" | "-h" => return CliOutcome::help(),
            _ => match consume_common_flag(&mut common, args, &mut index) {
                Ok(true) => {}
                Ok(false) => {
                    return CliOutcome::error(
                        2,
                        format!("error [invalid_argument]: 未知选项：{flag}\n"),
                    );
                }
                Err(failure) => return render_failure(failure, false),
            },
        }
    }

    let as_json = common.json;
    let result = (|| -> Result<(JsonValue, Option<JsonValue>), Failure> {
        let mut input = match (input_text, input_file) {
            (Some(_), Some(_)) => {
                return Err(Failure::invalid_argument(
                    "--input 与 --input-file 只能给一个",
                ));
            }
            (Some(text), None) => {
                let value = kitx_standard::json::parse_json(text.trim()).map_err(|error| {
                    Failure::invalid_argument(format!("--input 不是合法 JSON：{error}"))
                })?;
                if value.as_object().is_none() {
                    return Err(Failure::invalid_argument("--input 必须是 JSON 对象"));
                }
                value
            }
            (None, Some(path)) => read_input_json(&path)?,
            (None, None) => JsonValue::Object(Vec::new()),
        };
        if let Some(name) = name {
            set_field(&mut input, "name", JsonValue::String(name));
        }
        if let Some(outcome) = outcome_flag {
            set_field(&mut input, "outcome", JsonValue::String(outcome));
        }

        let mut pairs: Vec<(&str, JsonValue)> = vec![
            ("capability", wire::string(&capability)),
            ("major", wire::number(major as i64)),
            ("input", input),
        ];
        if let Some(timeout) = timeout_ms {
            pairs.push(("timeoutMs", wire::number(timeout as i64)));
        }
        if let Some(deadline) = &deadline {
            pairs.push(("deadline", wire::string(deadline)));
        }
        if let Some(key) = &idempotency_key {
            pairs.push(("idempotencyKey", wire::string(key)));
        }
        if let Some(trace) = &trace_id {
            pairs.push(("traceId", wire::string(trace)));
        }
        if let Some(digest) = &expected_contract_digest {
            pairs.push(("expectedContractDigest", wire::string(digest)));
        }
        if let Some(principal) = &principal {
            pairs.push(("principal", principal.clone()));
        }
        let params = wire::object(pairs);

        let mut session = Session::open(&common)?;
        let result = session.invoke(params, cancel_after_ms);
        session.close();
        result
    })();

    match result {
        Ok((frame, cancel_frame)) => {
            if let Some(cancel) = &cancel_frame {
                let cancelled = cancel
                    .lookup("cancelled")
                    .and_then(JsonValue::as_bool)
                    .unwrap_or(false);
                let reason = cancel
                    .lookup("reason")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("-");
                eprintln!("[kitx-cli] cancel: cancelled={cancelled} reason={reason}");
            }
            render_invoke_result(&frame, as_json)
        }
        Err(failure) => render_failure(failure, as_json),
    }
}

fn render_invoke_result(frame: &JsonValue, as_json: bool) -> CliOutcome {
    let status = frame
        .lookup("status")
        .and_then(JsonValue::as_str)
        .unwrap_or("failed");
    let succeeded = status == "succeeded";
    let exit_code = if succeeded {
        0
    } else {
        frame
            .lookup("error")
            .and_then(|error| error.lookup("code"))
            .and_then(JsonValue::as_str)
            .and_then(kitx_standard::error::exit_code_for)
            .map(i32::from)
            .unwrap_or(70)
    };
    if as_json {
        return CliOutcome {
            exit_code,
            stdout: format!("{}\n", wire::to_line(frame)),
            stderr: String::new(),
        };
    }
    if succeeded {
        if let Some(output) = frame.lookup("output") {
            if let Some(message) = output.lookup("message").and_then(JsonValue::as_str) {
                return CliOutcome {
                    exit_code,
                    stdout: format!("{message}\n"),
                    stderr: String::new(),
                };
            }
            return CliOutcome {
                exit_code,
                stdout: format!("{}\n", wire::to_line(output)),
                stderr: String::new(),
            };
        }
        return CliOutcome {
            exit_code,
            stdout: "{}\n".to_string(),
            stderr: String::new(),
        };
    }
    let error = frame.lookup("error").cloned().unwrap_or(JsonValue::Null);
    let mut rendered = render_failure(Failure::from_error_json(error), false);
    rendered.exit_code = exit_code;
    rendered
}

// ---------------------------------------------------------------------------
// status / ping
// ---------------------------------------------------------------------------

fn run_status(args: &[String]) -> CliOutcome {
    let mut common = CommonOptions::default();
    let mut invocation_id: Option<String> = None;
    let mut idempotency_key: Option<String> = None;
    let mut index = 0usize;
    while index < args.len() {
        let flag = args[index].as_str();
        match flag {
            "--invocation-id" => match next_value(args, &mut index, flag) {
                Ok(value) => invocation_id = Some(value),
                Err(failure) => return render_failure(failure, false),
            },
            "--idempotency-key" => match next_value(args, &mut index, flag) {
                Ok(value) => idempotency_key = Some(value),
                Err(failure) => return render_failure(failure, false),
            },
            "--help" | "-h" => return CliOutcome::help(),
            _ => match consume_common_flag(&mut common, args, &mut index) {
                Ok(true) => {}
                Ok(false) => {
                    return CliOutcome::error(
                        2,
                        format!("error [invalid_argument]: 未知选项：{flag}\n"),
                    );
                }
                Err(failure) => return render_failure(failure, false),
            },
        }
    }
    let as_json = common.json;
    if invocation_id.is_some() == idempotency_key.is_some() {
        return CliOutcome::error(
            2,
            "error [invalid_argument]: kitx status 需要 --invocation-id <id> 或 --idempotency-key <key>（二选一）\n",
        );
    }
    let query = StatusWire {
        invocation_id: invocation_id.clone(),
        idempotency_key: idempotency_key.clone(),
    };
    let result = (|| -> Result<JsonValue, Failure> {
        let mut session = Session::open(&common)?;
        let result = session.status(&query);
        session.close();
        result
    })();
    match result {
        Ok(payload) => {
            let stdout = if as_json {
                format!("{}\n", wire::to_line(&payload))
            } else if payload.lookup("found").and_then(JsonValue::as_bool) == Some(true) {
                format!("{}\n", wire::to_line(&payload))
            } else {
                "not found\n".to_string()
            };
            CliOutcome {
                exit_code: 0,
                stdout,
                stderr: String::new(),
            }
        }
        Err(failure) => render_failure(failure, as_json),
    }
}

fn run_ping(args: &[String]) -> CliOutcome {
    let mut common = CommonOptions::default();
    let mut index = 0usize;
    while index < args.len() {
        match args[index].as_str() {
            "--help" | "-h" => return CliOutcome::help(),
            _ => match consume_common_flag(&mut common, args, &mut index) {
                Ok(true) => {}
                Ok(false) => {
                    return CliOutcome::error(
                        2,
                        format!("error [invalid_argument]: 未知选项：{}\n", args[index]),
                    );
                }
                Err(failure) => return render_failure(failure, false),
            },
        }
    }
    let as_json = common.json;
    let result = (|| -> Result<JsonValue, Failure> {
        let mut session = Session::open(&common)?;
        let result = session.ping();
        session.close();
        result
    })();
    match result {
        Ok(payload) => CliOutcome {
            exit_code: 0,
            stdout: format!("{}\n", wire::to_line(&payload)),
            stderr: String::new(),
        },
        Err(failure) => render_failure(failure, as_json),
    }
}

// ---------------------------------------------------------------------------
// packages（直接经 kitx_packages::PackageStore；Node 的 package.* 方法使用同一 API）
// ---------------------------------------------------------------------------

fn run_packages(args: &[String]) -> CliOutcome {
    let Some(subcommand) = args.first() else {
        return CliOutcome::error(2, "error [invalid_argument]: 用法 kitx packages list|install <path>|remove <packageId> <version>\n");
    };
    let subcommand = subcommand.as_str();
    let mut as_json = false;
    let mut store_dir: Option<PathBuf> = None;
    let mut standard_dir: Option<PathBuf> = None;
    let mut require_signature = false;
    let mut manifest_digest: Option<String> = None;
    let mut positionals: Vec<String> = Vec::new();
    let mut index = 1usize;
    while index < args.len() {
        let flag = args[index].as_str();
        match flag {
            "--json" => {
                as_json = true;
                index += 1;
            }
            "--store" => match next_value(args, &mut index, flag) {
                Ok(value) => store_dir = Some(PathBuf::from(value)),
                Err(failure) => return render_failure(failure, as_json),
            },
            "--standard" => match next_value(args, &mut index, flag) {
                Ok(value) => standard_dir = Some(PathBuf::from(value)),
                Err(failure) => return render_failure(failure, as_json),
            },
            "--require-signature" => {
                require_signature = true;
                index += 1;
            }
            "--manifest-digest" => match next_value(args, &mut index, flag) {
                Ok(value) => manifest_digest = Some(value),
                Err(failure) => return render_failure(failure, as_json),
            },
            "--help" | "-h" => return CliOutcome::help(),
            other if other.starts_with("--") => {
                return CliOutcome::error(
                    2,
                    format!("error [invalid_argument]: 未知选项：{other}\n"),
                );
            }
            other => {
                positionals.push(other.to_string());
                index += 1;
            }
        }
    }

    let Some(store_root) = store_override(store_dir) else {
        return CliOutcome::error(
            2,
            "error [invalid_argument]: 需要 --store <dir> 或 KITX_STORE_DIR\n",
        );
    };
    let Some(standard_root) = standard_dir.or_else(assembly::locate_standard_root) else {
        return CliOutcome::error(
            70,
            "error [internal]: 找不到 standard 目录（设置 KITX_STANDARD 或在仓库根运行）\n",
        );
    };
    let result = (|| -> Result<JsonValue, Failure> {
        let store = kitx_packages::PackageStore::open(store_root, standard_root)
            .map_err(Failure::package)?;
        let store = if require_signature {
            store.with_signature_policy(kitx_packages::SignaturePolicy::RequireSignature)
        } else {
            store
        };
        match subcommand {
            "list" => {
                let packages = store.list().map_err(Failure::package)?;
                let values: Vec<JsonValue> = packages
                    .iter()
                    .map(|package| package.to_json_value())
                    .collect();
                Ok(wire::object(vec![("packages", JsonValue::Array(values))]))
            }
            "install" => {
                let Some(path) = positionals.first() else {
                    return Err(Failure::invalid_argument(
                        "用法：kitx packages install <path> [--store <dir>]",
                    ));
                };
                let installed = store
                    .install_path(Path::new(path))
                    .map_err(Failure::package)?;
                Ok(installed.to_json_value())
            }
            "remove" => {
                let Some(package_id) = positionals.first() else {
                    return Err(Failure::invalid_argument(
                        "用法：kitx packages remove <packageId> <version>",
                    ));
                };
                let Some(version) = positionals.get(1) else {
                    return Err(Failure::invalid_argument(
                        "用法：kitx packages remove <packageId> <version>",
                    ));
                };
                let removed = store
                    .remove(package_id, version, manifest_digest.as_deref())
                    .map_err(Failure::package)?;
                Ok(removed.to_json_value())
            }
            other => Err(Failure::invalid_argument(format!(
                "未知 packages 子命令：{other}"
            ))),
        }
    })();
    match result {
        Ok(payload) => {
            if as_json {
                CliOutcome {
                    exit_code: 0,
                    stdout: format!("{}\n", wire::to_line(&payload)),
                    stderr: String::new(),
                }
            } else {
                CliOutcome {
                    exit_code: 0,
                    stdout: format!("{}\n", render_packages_human(subcommand, &payload)),
                    stderr: String::new(),
                }
            }
        }
        Err(failure) => render_failure(failure, as_json),
    }
}

fn store_override(explicit: Option<PathBuf>) -> Option<PathBuf> {
    if explicit.is_some() {
        return explicit;
    }
    for key in ["KITX_STORE_DIR", "KITX_PACKAGE_STORE"] {
        if let Ok(value) = std::env::var(key) {
            if !value.is_empty() {
                return Some(PathBuf::from(value));
            }
        }
    }
    None
}

fn render_packages_human(subcommand: &str, payload: &JsonValue) -> String {
    match subcommand {
        "list" => {
            let mut output = String::new();
            let packages = payload.lookup("packages").and_then(JsonValue::as_array);
            let Some(packages) = packages else {
                return "(no packages)\n".to_string();
            };
            if packages.is_empty() {
                return "(no packages)\n".to_string();
            }
            for package in packages {
                let id = package
                    .lookup("packageId")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("?");
                let version = package
                    .lookup("version")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("?");
                output.push_str(&format!("{id}\t{version}\n"));
            }
            output
        }
        "install" => {
            let id = payload
                .lookup("packageId")
                .and_then(JsonValue::as_str)
                .unwrap_or("?");
            let version = payload
                .lookup("version")
                .and_then(JsonValue::as_str)
                .unwrap_or("?");
            let already = payload
                .lookup("alreadyInstalled")
                .and_then(JsonValue::as_bool)
                .unwrap_or(false);
            format!(
                "{id}\t{version}\t{}\n",
                if already {
                    "already installed"
                } else {
                    "installed"
                }
            )
        }
        "remove" => "removed\n".to_string(),
        _ => format!("{}\n", wire::to_line(payload)),
    }
}

// ---------------------------------------------------------------------------
// node（stdio NDJSON 服务）
// ---------------------------------------------------------------------------

fn run_node(args: &[String]) -> CliOutcome {
    let mut common = CommonOptions::default();
    let mut listen: Option<String> = None;
    let mut identity_file: Option<PathBuf> = None;
    let mut peer_policy: Option<String> = None;
    let mut revocations_url: Option<String> = None;
    let mut revocations_token: Option<String> = None;
    let mut revocations_interval_ms: Option<u64> = None;
    let mut revocations_tls_ca: Option<PathBuf> = None;
    let mut revocations_webpki_roots = false;
    let mut listen_e2e_grant_peers: Vec<(String, String)> = Vec::new();
    let mut listen_e2e_resource: Option<String> = None;
    let mut index = 0usize;
    while index < args.len() {
        let flag = args[index].as_str();
        match flag {
            "--stdio" => index += 1,
            "--listen" => match next_value(args, &mut index, flag) {
                Ok(value) => listen = Some(value),
                Err(failure) => return render_failure(failure, false),
            },
            "--identity-file" => match next_value(args, &mut index, flag) {
                Ok(value) => identity_file = Some(PathBuf::from(value)),
                Err(failure) => return render_failure(failure, false),
            },
            "--peer-policy" => match next_value(args, &mut index, flag) {
                Ok(value) => peer_policy = Some(value),
                Err(failure) => return render_failure(failure, false),
            },
            "--revocations-url" => match next_value(args, &mut index, flag) {
                Ok(value) => revocations_url = Some(value),
                Err(failure) => return render_failure(failure, false),
            },
            "--revocations-token" => match next_value(args, &mut index, flag) {
                Ok(value) => revocations_token = Some(value),
                Err(failure) => return render_failure(failure, false),
            },
            "--revocations-interval-ms" => {
                match next_value(args, &mut index, flag) {
                    Ok(value) => match value.parse::<u64>() {
                        Ok(parsed) => revocations_interval_ms = Some(parsed),
                        Err(_) => return CliOutcome::error(
                            2,
                            "error [invalid_argument]: --revocations-interval-ms 必须是非负整数\n",
                        ),
                    },
                    Err(failure) => return render_failure(failure, false),
                }
            }
            "--tls-ca" => match next_value(args, &mut index, flag) {
                Ok(value) => revocations_tls_ca = Some(PathBuf::from(value)),
                Err(failure) => return render_failure(failure, false),
            },
            "--tls-webpki-roots" => {
                revocations_webpki_roots = true;
                index += 1;
            }
            "--listen-e2e-grant-peer" => match next_value(args, &mut index, flag) {
                Ok(value) => match value.split_once('|') {
                    Some((scope, node)) if !scope.is_empty() && !node.is_empty() => {
                        listen_e2e_grant_peers.push((scope.to_string(), node.to_string()));
                    }
                    _ => {
                        return CliOutcome::error(
                            2,
                            "error [invalid_argument]: --listen-e2e-grant-peer 需要 <accountScope>|<nodeId>\n",
                        )
                    }
                },
                Err(failure) => return render_failure(failure, false),
            },
            "--listen-e2e-resource" => match next_value(args, &mut index, flag) {
                Ok(value) => listen_e2e_resource = Some(value),
                Err(failure) => return render_failure(failure, false),
            },
            "--help" | "-h" => return CliOutcome::help(),
            _ => match consume_common_flag(&mut common, args, &mut index) {
                Ok(true) => {}
                Ok(false) => {
                    return CliOutcome::error(
                        2,
                        format!("error [invalid_argument]: 未知选项：{}\n", args[index]),
                    );
                }
                Err(failure) => return render_failure(failure, false),
            },
        }
    }
    let mut options = headless_options(&common);
    options.listen_e2e_grants = listen_e2e_grant_peers;
    options.listen_e2e_resource = listen_e2e_resource;
    let assembled = match assembly::build_assembled(&options) {
        Ok(assembled) => assembled,
        Err(error) => {
            return CliOutcome::error(
                error.exit_code,
                format!("error [{}]: {}\n", error.code, error.message),
            );
        }
    };
    let node = assembled.node;
    if let Err(error) = node.start() {
        return CliOutcome::error(70, format!("[kitx-cli] node unavailable: {error}\n"));
    }

    // M3：可选 TCP 监听入口（KSH-1 握手 → NetworkTransport → 同一个 RemoteService）。
    let mut listener: Option<kitx_node::NodeListener> = None;
    let mut rev_refresher: Option<crate::revocation::RevocationRefresher> = None;
    if let Some(addr_text) = &listen {
        let addr: std::net::SocketAddr = match addr_text.parse() {
            Ok(addr) => addr,
            Err(_) => {
                return CliOutcome::error(
                    2,
                    format!(
                        "error [invalid_argument]: --listen 不是合法 socket 地址：{addr_text}\n"
                    ),
                );
            }
        };
        let revocations_source: Option<std::sync::Arc<dyn crate::revocation::RevocationSource>> =
            match revocations_url.as_ref() {
                Some(url) => {
                    let mut source = crate::revocation::HttpRevocationSource::new(
                        url.clone(),
                        revocations_token.clone(),
                    );
                    if let Some(ca_path) = &revocations_tls_ca {
                        match kitx_account::TlsClientConfig::from_ca_pem_file(ca_path) {
                            Ok(tls) => source = source.with_tls(tls),
                            Err(error) => {
                                return CliOutcome::error(
                                    2,
                                    format!(
                                        "error [invalid_argument]: --tls-ca: {}\n",
                                        error.message
                                    ),
                                )
                            }
                        }
                    }
                    if revocations_webpki_roots {
                        match kitx_account::TlsClientConfig::with_webpki_roots() {
                            Ok(tls) => source = source.with_tls(tls),
                            Err(error) => {
                                return CliOutcome::error(
                                    2,
                                    format!(
                                        "error [invalid_argument]: --tls-webpki-roots: {}\n",
                                        error.message
                                    ),
                                )
                            }
                        }
                    }
                    Some(std::sync::Arc::new(source)
                        as std::sync::Arc<dyn crate::revocation::RevocationSource>)
                }
                None => None,
            };
        if identity_file.is_some() && revocations_source.is_none() {
            return CliOutcome::error(
                2,
                "error [invalid_argument]: --listen with --identity-file requires --revocations-url <CAP base URL> (pinned issuer signature verification); only the ephemeral loopback identity (no identity-file) uses local-fresh\n".to_string(),
            );
        }
        let identity = match &identity_file {
            Some(path) => crate::identity::load_identity_file(path, revocations_source.clone()),
            None if addr.ip().is_loopback() => {
                crate::identity::ephemeral_loopback_identity("node-listen")
            }
            None => Err("non-loopback --listen requires --identity-file".to_string()),
        };
        let identity = match identity {
            Ok(identity) => identity,
            Err(message) => {
                return CliOutcome::error(2, format!("error [invalid_argument]: {message}\n"))
            }
        };
        let node_id = identity.node_id.clone();
        let adapter = std::sync::Arc::clone(&identity.adapter);
        let oracle = std::sync::Arc::clone(&identity.oracle);
        // trust check 需要 trait object；保持 oracle 具体类型供 has_source/refresher 使用。
        let oracle_for_trust: std::sync::Arc<dyn kitx_identity::RevocationOracle + Send + Sync> =
            oracle.clone();
        let max_revocation_age_ms = identity.max_revocation_age_ms;
        eprintln!(
            "[kitx-cli] listen addr={} nodeId={} identity={}",
            addr,
            node_id,
            if identity_file.is_some() {
                "bundle"
            } else {
                "ephemeral-loopback"
            }
        );
        let signer = match kitx_remote::IdentityAdapterEnvelopeSigner::new(std::sync::Arc::clone(
            &adapter,
        )) {
            Ok(signer) => std::sync::Arc::new(signer),
            Err(error) => {
                return CliOutcome::error(70, format!("[kitx-cli] envelope signer: {error}\n"))
            }
        };
        let verifier = std::sync::Arc::new(kitx_remote::IdentityEnvelopeVerifier);
        let trust_check = std::sync::Arc::new(kitx_remote::IdentityAdapterTrustCheck::new(
            std::sync::Arc::clone(&adapter),
            std::sync::Arc::clone(&oracle_for_trust),
            max_revocation_age_ms,
        ));
        let listener_resources = std::sync::Arc::new(kitx_remote::ResourceBytes::new());
        if let Some(text) = options.listen_e2e_resource.as_deref() {
            let owner = kitx_governance::ResourceOwner::new("acct-photo", format!("dev-{node_id}"));
            match listener_resources.publish_bytes(
                owner,
                "11111111-2222-4333-8444-555555555555",
                1,
                "text/plain",
                text.as_bytes(),
                now_unix_ms(),
                Some(600_000),
            ) {
                Ok(reference) => eprintln!(
                    "[kitx-cli] e2e resource {}",
                    kitx_standard::json::to_json_string(&kitx_remote::resource_ref_to_json(
                        &reference
                    ))
                ),
                Err(error) => {
                    return CliOutcome::error(
                        70,
                        format!("[kitx-cli] e2e resource publish failed: {error}\n"),
                    )
                }
            }
        }
        let service = std::sync::Arc::new(kitx_remote::RemoteService::new(
            node_id.clone(),
            std::sync::Arc::clone(&assembled.kernel),
            std::sync::Arc::clone(&assembled.governance),
            signer,
            verifier,
            listener_resources,
            trust_check,
        ));
        let mut config = kitx_node::ListenerConfig::new(addr);
        if let Some(policy_text) = &peer_policy {
            match crate::identity::parse_peer_policy(policy_text) {
                Some(policy) => config.handshake.peer_policy = policy,
                None => {
                    return CliOutcome::error(
                        2,
                        format!(
                            "error [invalid_argument]: --peer-policy 取值无效：{policy_text}\n"
                        ),
                    );
                }
            }
        }
        let provider: std::sync::Arc<dyn kitx_network::IdentityProvider> =
            std::sync::Arc::new(crate::identity::LearningIdentityProvider::new(
                std::sync::Arc::clone(&adapter),
                std::sync::Arc::clone(&oracle),
            ));
        match kitx_node::NodeListener::start(
            config,
            service,
            provider,
            std::sync::Arc::new(kitx_network::crypto::software::SoftwareCrypto::new()),
            std::sync::Arc::new(kitx_network::SystemClock),
        ) {
            Ok(started) => {
                eprintln!("[kitx-cli] listener bound on {}", started.local_addr());
                listener = Some(started);
                if oracle.has_source() {
                    let interval = revocations_interval_ms.unwrap_or_else(|| {
                        let half = (max_revocation_age_ms / 2).max(1_000);
                        (half as u64).min(60_000)
                    });
                    rev_refresher = Some(crate::revocation::RevocationRefresher::start(
                        std::sync::Arc::clone(&oracle),
                        interval,
                    ));
                    eprintln!("[kitx-cli] revocation refresher started interval_ms={interval}");
                } else {
                    eprintln!("[kitx-cli] revocation oracle: local-fresh (loopback test mode; no external revocations)");
                }
            }
            Err(error) => {
                return CliOutcome::error(70, format!("[kitx-cli] listener failed: {error}\n"))
            }
        }
    }

    let serve = kitx_node::server::serve_stdio(node);
    if let Some(mut refresher) = rev_refresher.take() {
        refresher.stop();
    }
    if let Some(started) = &mut listener {
        let report = started.shutdown();
        eprintln!(
            "[kitx-cli] listener closed accepted={} handshake_failures={} rejected={} closed_sessions={}",
            report.accepted_sessions,
            report.handshake_failures,
            report.rejected_over_limit,
            report.closed_sessions
        );
    }
    match serve {
        Ok(()) => CliOutcome {
            exit_code: 0,
            stdout: String::new(),
            stderr: String::new(),
        },
        Err(error) => CliOutcome::error(70, format!("[kitx-cli] node unavailable: {error}\n")),
    }
}

// ---------------------------------------------------------------------------
// account（最小 Account Resolver：AccountReplica + HttpAccountAuthority）
// ---------------------------------------------------------------------------

fn run_account(args: &[String]) -> CliOutcome {
    let Some(subcommand) = args.first() else {
        return CliOutcome::error(
            2,
            "error [invalid_argument]: 用法 kitx account show|devices|changes|submit|sync|init [选项]\n",
        );
    };
    let sub = subcommand.as_str();
    let mut as_json = false;
    let mut state: Option<PathBuf> = None;
    let mut after: Option<u64> = None;
    let mut url: Option<String> = None;
    let mut token: Option<String> = None;
    let mut issuer_id: Option<String> = None;
    let mut account_id: Option<String> = None;
    let mut node_id: Option<String> = None;
    let mut tls_ca: Option<PathBuf> = None;
    let mut tls_webpki_roots = false;
    let mut positionals: Vec<String> = Vec::new();
    let mut index = 1usize;
    while index < args.len() {
        let flag = args[index].as_str();
        match flag {
            "--json" => {
                as_json = true;
                index += 1;
            }
            "--state" => match next_value(args, &mut index, flag) {
                Ok(value) => state = Some(PathBuf::from(value)),
                Err(failure) => return render_failure(failure, as_json),
            },
            "--after" => match next_value(args, &mut index, flag) {
                Ok(value) => match value.parse::<u64>() {
                    Ok(parsed) => after = Some(parsed),
                    Err(_) => {
                        return CliOutcome::error(
                            2,
                            "error [invalid_argument]: --after 必须是非负整数\n",
                        )
                    }
                },
                Err(failure) => return render_failure(failure, as_json),
            },
            "--url" => match next_value(args, &mut index, flag) {
                Ok(value) => url = Some(value),
                Err(failure) => return render_failure(failure, as_json),
            },
            "--token" => match next_value(args, &mut index, flag) {
                Ok(value) => token = Some(value),
                Err(failure) => return render_failure(failure, as_json),
            },
            "--issuer-id" => match next_value(args, &mut index, flag) {
                Ok(value) => issuer_id = Some(value),
                Err(failure) => return render_failure(failure, as_json),
            },
            "--account-id" => match next_value(args, &mut index, flag) {
                Ok(value) => account_id = Some(value),
                Err(failure) => return render_failure(failure, as_json),
            },
            "--node-id" => match next_value(args, &mut index, flag) {
                Ok(value) => node_id = Some(value),
                Err(failure) => return render_failure(failure, as_json),
            },
            "--tls-ca" => match next_value(args, &mut index, flag) {
                Ok(value) => tls_ca = Some(PathBuf::from(value)),
                Err(failure) => return render_failure(failure, as_json),
            },
            "--tls-webpki-roots" => {
                tls_webpki_roots = true;
                index += 1;
            }
            "--help" | "-h" => return CliOutcome::help(),
            other if other.starts_with("--") => {
                return CliOutcome::error(
                    2,
                    format!("error [invalid_argument]: 未知选项：{other}\n"),
                );
            }
            other => {
                positionals.push(other.to_string());
                index += 1;
            }
        }
    }
    let state = state.or_else(|| {
        std::env::var("KITX_ACCOUNT_STATE")
            .ok()
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    });

    let result = (|| -> Result<JsonValue, Failure> {
        if sub == "init" {
            let Some(state_path) = state else {
                return Err(Failure::invalid_argument(
                    "kitx account init 需要 --state <file>",
                ));
            };
            let Some(issuer) = issuer_id else {
                return Err(Failure::invalid_argument(
                    "kitx account init 需要 --issuer-id <id>",
                ));
            };
            let Some(account) = account_id else {
                return Err(Failure::invalid_argument(
                    "kitx account init 需要 --account-id <id>",
                ));
            };
            let Some(node) = node_id else {
                return Err(Failure::invalid_argument(
                    "kitx account init 需要 --node-id <nodeId>",
                ));
            };
            let scope = kitx_account::AccountScope::new(issuer, account);
            let replica = kitx_account::AccountReplica::new(scope, node);
            kitx_node::ReplicaAccountResolver::save_replica(&state_path, &replica)
                .map_err(|error| Failure::from_wire(&error))?;
            return Ok(wire::object(vec![
                ("state", wire::string(&state_path.to_string_lossy())),
                ("created", wire::boolean(true)),
            ]));
        }

        let Some(state_path) = state else {
            return Err(Failure::invalid_argument(
                "kitx account 需要 --state <file>（或 KITX_ACCOUNT_STATE）",
            ));
        };
        let replica = kitx_node::ReplicaAccountResolver::load_replica(&state_path)
            .map_err(|error| Failure::from_wire(&error))?;

        match sub {
            "show" => kitx_node::ReplicaAccountResolver::new(replica)
                .get_account()
                .map_err(|error| Failure::from_wire(&error)),
            "devices" => kitx_node::ReplicaAccountResolver::new(replica)
                .get_devices()
                .map_err(|error| Failure::from_wire(&error)),
            "changes" => kitx_node::ReplicaAccountResolver::new(replica)
                .get_changes(after)
                .map_err(|error| Failure::from_wire(&error)),
            "submit" => {
                let Some(envelope_path) = positionals.first() else {
                    return Err(Failure::invalid_argument(
                        "用法：kitx account submit <envelope.json|-> --state <file>",
                    ));
                };
                let envelope = read_input_json(envelope_path)?;
                kitx_node::ReplicaAccountResolver::new(replica)
                    .with_persist_path(state_path.to_string_lossy().to_string())
                    .submit_operation(&envelope)
                    .map_err(|error| Failure::from_wire(&error))
            }
            "sync" => {
                let Some(url) = url else {
                    return Err(Failure::invalid_argument(
                        "kitx account sync 需要 --url <base>",
                    ));
                };
                let token = token.unwrap_or_default();
                let scope = replica.scope().clone();
                let actor = replica.node_id().to_string();
                let mut transport = kitx_account::StdHttpTransport::with_default_timeout();
                if let Some(ca_path) = &tls_ca {
                    transport = match transport.with_tls_ca_pem_file(ca_path) {
                        Ok(transport) => transport,
                        Err(error) => {
                            return Err(Failure::invalid_argument(format!(
                                "--tls-ca: {}",
                                error.message
                            )))
                        }
                    };
                }
                if tls_webpki_roots {
                    transport = match transport.with_webpki_roots() {
                        Ok(transport) => transport,
                        Err(error) => {
                            return Err(Failure::invalid_argument(format!(
                                "--tls-webpki-roots: {}",
                                error.message
                            )))
                        }
                    };
                }
                let authority =
                    kitx_account::HttpAccountAuthority::new(transport, url, scope, actor, token);
                kitx_node::ReplicaAccountResolver::new(replica)
                    .with_authority(Box::new(authority))
                    .with_persist_path(state_path.to_string_lossy().to_string())
                    .sync_now(now_unix_ms())
                    .map_err(|error| Failure::from_wire(&error))
            }
            other => Err(Failure::invalid_argument(format!(
                "未知 account 子命令：{other}"
            ))),
        }
    })();

    match result {
        Ok(payload) => CliOutcome {
            exit_code: 0,
            stdout: format!("{}\n", wire::to_line(&payload)),
            stderr: String::new(),
        },
        Err(failure) => render_failure(failure, as_json),
    }
}

fn now_unix_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

/// `kitx-node` 二进制（无参数调用）：等价于 `kitx node`。
pub fn node_server() -> i32 {
    node_main()
}
