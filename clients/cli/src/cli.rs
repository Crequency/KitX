//! `kitx` 命令行（M2）：能力枚举、调用、对账、包管理与无头 Node 服务。
//!
//! 业务语义全部来自 Node/Kernel/Provider；CLI 不拼接任何响应内容，只做参数解析、
//! 传输（进程内嵌 Node 或 `--ipc` stdio NDJSON 客户端）与退出码映射。
//!
//! 退出码按 `standard/spec/07-error-model.md` §8：0 成功；2–13 见码表；70 内部错误。

use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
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
  kitx capabilities search <query> [选项]   按意图检索能力（capability-index）
  kitx invoke <capability>@<major> [选项]
  kitx discover-invoke <capability>@<major> --node <nodeId> --identity-file <path> --discover-peer <udp> [选项]
                                发现→拨号→授权远程调用（snapshot 的 discovered endpoint，KSH-1）
  kitx status --idempotency-key <key> [选项]
  kitx status --invocation-id <id> [选项]
  kitx ping [选项]
  kitx packages list|install <path>|remove <packageId> <version> [选项]
  kitx account show|devices|changes|pending|submit|rename|sync|init [选项]   最小 Account Resolver（AccountReplica）
  kitx lap init|status|elect|lease|recover|submit|sync [选项]   LAP state dir 持久化/选举/租约/recover（kitx lap --help）
  kitx node [--stdio] [--listen <addr>] [选项]   启动 stdio NDJSON Node；可选 TCP 监听入口
  kitx workflow validate <file> [选项]           校验 workflow IR（真实 Kernel 契约 + capability-index）
  kitx workflow run <file> [选项]                在真实 Kernel 上执行（每节点走 governance 授权）
  kitx agent run --goal <text> [选项]            AgentRuntime 最小真实循环（scripted 模型→审批→Kernel 工具）
  kitx draft list|show|create|extract|challenge|confirm [选项]  session MemoryStore 草稿查看/提取与一次性凭证确认

node 通用选项（stdio / --listen）:
  --account-state <file>       可选：加载 AccountReplica 状态 JSON → 注入 devices.list 只读设备快照源
                               （缺省不加载、不读 KITX_ACCOUNT_STATE；只读、不回写状态文件）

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
  --operator-grant-file <json> 显式 operator 配置的 peer Grant 文件（可重复；kitx_node::operator_grant 校验，无缺省 wildcard）
  --listen-e2e-grant-peer <accountScope>|<nodeId>  仅测试 fixture：给远程 peer 下 Grant（cap *，Resource acct-photo）；验收不得依赖
  --listen-e2e-resource <text> 仅测试 fixture：发布 text/plain 资源并打印 "[kitx-cli] e2e resource <ResourceRef JSON>"

node --discover 选项（自发现；需同时 --listen）:
  --discover                   启用 UDP 自发现：后台线程周期发签名 Announce、收/验签/tick；
                               每事件一行 stderr："[discovery] peer <nodeId> discovered endpoints=<tcp> ..."
                               stdio `discovery.list` 返回只读发现表快照（未启用时 available:false）
  --discover-bind <addr>       UDP 绑定地址（缺省跟随 --listen 的 IP + 端口 0：loopback 监听→127.0.0.1:0，
                               否则→0.0.0.0:0 并在 stderr 打 warning；双进程演示请显式指定不同端口）
  --discover-peer <addr>       引导 peer 的 UDP 地址（可重复，如 127.0.0.1:24041）
  --discover-group <ip:port>   可选 IPv4 组播组（注意：同端口多进程需系统允许端口复用）
  --discover-interval-ms <ms>  Announce 间隔，缺省 1000
  --discover-ttl-ms <ms>       发现表 TTL，缺省 7000

discover-invoke 选项（产品路径：DiscoveryRunner::snapshot → discovered endpoint 拨号 → KSH-1 → mark_session_verified → RemoteClient）:
  --node <nodeId>              目标 NodeId（必须在 fresh 的 snapshot 中且 is_dialable）
  --identity-file <path>       本机设备身份 bundle（KSH-1 客户端证书/密钥）；必须配 --revocations-url
  --revocations-url <base>     CAP 吊销源（GET /v1/revocations?since=；启动即 refresh，签名/issuer pin/stale/拉取失败 fail-closed）
  --revocations-token <t>      可选 Bearer
  --tls-ca <pem>               --revocations-url 为 https:// 时的 CA PEM 信任锚（rustls）
  --tls-webpki-roots           --revocations-url 为 https:// 时用内建 Mozilla CA bundle
  --revocations-interval-ms <ms> 刷新间隔（缺省 min(maxRevocationAgeMs/2, 60000)）
  --discover-peer <udp>        UDP 引导 peer（可重复；用它收签名 Announce，不是 TCP 拨号地址）
  --discover-group <ip:port>   可选 IPv4 组播组
  --discover-bind <addr>       UDP 绑定地址（缺省：引导 peer 全 loopback→127.0.0.1:0；否则 0.0.0.0:0 并警告）
  --discover-interval-ms <ms>  Announce 间隔（缺省 1000；被动模式不发 Announce）
  --discover-ttl-ms <ms>       发现表 TTL（缺省 7000）
  --discover-wait-ms <ms>      等目标进入 fresh+dialable snapshot 的最长时间（缺省 8000）
  --input <json> / --input-file <file>   调用输入（缺省 {}）
  --timeout-ms <ms>            RemoteClient 调用超时（缺省 10000）
  --json                       输出 RemoteResult JSON（成功与失败均；带 --resource-out 时额外资源 evidence）
  --resource-out <file>        成功后下载 output.<resource-field> 的 ResourceRef（分块）→ 校验 digest/size → 写文件（--out 同义）
  --resource-field <path>      ResourceRef 所在 output 字段/点路径（缺省 photo；camera 返回 {photo}）
  --chunk-size <bytes>         resource download 分块大小（缺省 65536）
  stderr 日志: snapshot trust=discovered → dialing discovered endpoint ... → KSH-1 OK → mark_session_verified trust=verified → call succeeded
  授权：目标节点须由 operator grant 文件（上）显式授予；无 Grant 返回 permission.denied，计数由 Governance GrantStore 权威执行。

account 选项:
  --state <file>               账户状态 JSON（也读 KITX_ACCOUNT_STATE）；init 时创建
  --state-dir <dir>            账户状态目录：缺省状态文件 <dir>/account/state.json（也读 KITX_ACCOUNT_STATE_DIR）
  --after <revision>           changes：只返回 revision 大于该值的 change
  --url <base> --token <t>     sync：HttpAccountAuthority（CAP /v1/sync；https 需配 --tls-ca 或 --tls-webpki-roots）
  --tls-ca <pem>               sync：CA PEM 信任锚（rustls，验证链+主机名；https:// 必需其一）
  --tls-webpki-roots           sync：使用编译内 Mozilla CA bundle（公共 CA；https://）
  --identity-file <bundle>     rename：本机 identity bundle（keyMaterial）用于 Ed25519 离线签名（不联网）
  --issuer-id/--account-id/--node-id  init 新建副本时的 scope / 本机 NodeId
  account 子命令: show|devices|changes|pending|submit|rename|sync|init
    pending                    列出 pending outbox（operationId/sequence/type/target/payload/baseRevision）
    rename <displayName>       离线发起 Device.Rename：本机 Ed25519 签名 → pending（持久化）；CAP 恢复后 sync 补交
  kitx --help | --version

连接选项（所有命令）:
  --ipc <command>              经 stdio NDJSON 连接外部 Node 进程（如 "kitx-node"）
                               缺省：在进程内组装无头 Node（无 UI、无网络）
  --identity <label>           使用隔离测试身份（u-kitx-test-<label>；只显式启用）
  --grant <pattern>            该身份的能力模式（可重复；缺省 "*"；"none" 表示不授予）
  --grant-resource <spec>     该测试身份 Grant 的资源模式（可重复；如 media:image/*；仅与 --identity 同用）
  --with-scenario-providers   显式启用 testOnly 场景模拟 Provider（gallery/style-transfer/set-wallpaper；默认关）
  --with-simulated-camera     显式启用 testOnly SimulatedCamera（注册 kitx.camera.capture@1 + ResourceBytes；默认关，需配 operator grant）
  --state-dir <dir>            隔离状态目录（包存储默认 <dir>/kxp-store；account 默认 <dir>/account/state.json）
  --store <dir>                包 store 根（覆盖 state-dir 推导；也读 KITX_STORE_DIR）
  --trusted-keys <file>        显式包签名信任根 JSON（kitx.trusted-keys/1；默认不信任任何 key）。
                               启动重放依赖它：已安装带签 Provider 的每条命令都须显式带同一信任根；
                               不带时重验为 present-unverified → 回执不一致 → 包被跳过（stderr 警告）。
                               新增/轮换 trusted key 后，旧的未验证安装可能需重装才能重放。
  --revocation-list <file>     显式 operator 包吊销快照 JSON（kitx.revocation-list/1；默认不检查）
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

capabilities search 选项:
  --limit <n>                 最大匹配数（缺省 8）
  --include-unavailable       把「契约在但当前无可用实现」的能力也列出
  --include-test-only | --all 包含 flags.testOnly 的契约（--with-scenario-providers 时默认包含）

workflow 选项:
  --input <json>              工作流输入对象（键为 workflow 声明的 input 名）
  --input-file <path>         从文件读输入对象（"-" 读 stdin）
  --run-id <id>               显式 runId
  --trace-id <id>             显式 traceId
  --timeout-ms <ms>           运行级相对期限
  --trace-out <file>          追加脱敏 kitx.trace/v1 TraceEnvelope 到 JSONL（逐事件 + workflow.run）
  --approve-node <nodeId>     只批准列出的 Approval 节点（可重复；其余拒绝）
  --approval-script <file>    从 JSON 文件读审批决定：{"default":"deny","nodes":{"approve":"approve"}}
  --approval-env <VAR>        从环境变量读同形状 JSON（只有显式给出变量名才生效）
  --approval-interactive      每个审批节点打印审批卡并读 stdin 一行（y/yes 批准，其余拒绝）
  默认不批准任何 Approval 节点（DenyAll）；以上四种 opt-in 互斥。审批卡从 stderr 打印。
  workflow 仅支持进程内 Node（不支持 --ipc）；--identity/--grant/--without-provider 同 invoke。

 agent run 选项:
   --goal <text>                目标文本（必填）
   --goal-id <id>               goalId（缺省 agent-goal-1）
   --trace-id <id>              traceId（缺省 agent-trace-1）
   --agent-session <id>         AgentSession 主体 id（缺省 as-kitx-test-<identity>）
   --script <file>              scripted ModelDecision JSON 数组（缺省内置 system.info 演示脚本）
   --approve-action <class>     opt-in：声明允许被询问的 ActionClass（可重复；read_only_tool /
                                side_effect_tool / provider_install / grant_request / workflow_save）。
                                未声明的 class 直接拒绝，绝不自动 approve。
   --approve-approval <id>      逐卡批准指定 approvalId（可重复；还须匹配 --approve-action 的 class）。
                                未列出的审批卡默认拒绝；--approve-action 单独不再批准任何卡。
   --candidate-package <path>   显式本地 .kxp 候选包（可重复）；只供宿主 candidate facts + 审批后的真实安装，
                                不能由模型提供路径；需 --store/--state-dir。
   --approval-interactive       对已允许 class 的审批卡在 stderr 展示摘要并读 stdin 一行（y/yes 才批准）。
   --trace-out <file>           追加脱敏 kitx.trace/v1 信封（agent.trace 文档的 envelopes）到 JSONL。
   --autonomy <class>=<level>   覆盖 AgentRuntime 的 AutonomyPolicy（可重复；level=forbidden|ask|
                                model_decides；缺省全 ask）。审批仍由 AgentRuntime::gate 决定。
                                警告：显式 provider_install=model_decides 可让模型自主批准安装而不弹审批卡
                                （保留原策略；如要每次人工确认请保持 ask）；grant_request 始终强制逐次用户批准。
   --gateway-base-url <url>     显式 opt-in 真实 OpenAI-compatible 模型（仅 loopback；默认不启用仍 scripted）
   --gateway-model <model-id>   模型 id（必须与 --gateway-base-url 同时显式给出；不从 env 自动取）
   --gateway-provider-id <id>   可选 providerId（缺省 kitx.openai-compat）
   --gateway-api-key-env <VAR>  可选 api key 的 env 名（缺省 KITX_OPENAI_API_KEY；空串关闭；不接受 CLI token）
   --gateway-timeout-ms <ms>    可选模型请求超时毫秒（正整数；缺省 30000）
   真实 gateway 模式要求 --script 为空；未给 gateway flags 时下面 scripted 模型是默认。
   scripted 模型经 kitx-model-gateway 的 DeterministicMockBackend 运行，simulated，不是真实 LLM。
   agent run 仅支持进程内 Node，且需要 --identity（宿主预置测试身份 Grant；--grant/--grant-resource 同 invoke）。
   governance 拒绝/工具失败使最终状态虽为 completed 时，CLI 仍非零退出并写 completedWithFailures/toolFailures。

draft 选项（session MemoryStore 根：--memory-dir，或 --state-dir <dir> 下的 memory/，或 KITX_MEMORY_DIR）:
  --memory-dir <dir>          直接指定 MemoryStore 根目录
  --status pending|confirmed|rejected   list 过滤
  list / show <draftId> / create <workflow.json> [--draft-id <id>] [--title <text>]
  extract <run.json|trace-out> [--workflow <file>] [--draft-id <id>] [--title <text>] [--json]
                               从真实 kitx workflow run 的 --json 输出或 --trace-out JSONL，经 harness
                               WorkflowDraft::extract 提取草稿并存入 session MemoryStore（pending）。
                               输出 draftId/diagnostics；可用 --workflow 指定原图（输入自带脱敏
                               workflowDefinition 时可省）。
  challenge <draftId> --principal <id> [--acknowledge-review] [--json]
                               宿主签发 ConfirmationChallenge（输出含一次性 token，只应交给宿主）
  confirm <draftId> --principal <id> [--note <text>] [--acknowledge-review] [--out <file>] [--json]
                               展示 pending draft → stdin 输入 y/yes → verify → consume（凭证化确认）
  confirm <draftId> --credential-file <json> [--note <text>] [--out <file>] [--json]
                               校验并消费 challenge 输出的 credential JSON；伪造 token/重放会 session.confirmation_rejected
  --out <file>                 确认成功后把该草稿的 workflow JSON 写到文件，可再喂给 kitx workflow run
  --json                       单行 JSON 输出

packages 选项:
  --require-signature          要求包签名已验证（verified）；未签名/未受信/无效均拒装
  --trusted-keys <file>        显式信任根 JSON（kitx.trusted-keys/1；默认不信任任何 key）
  --revocation-list <file>     显式 operator 包吊销快照（kitx.revocation-list/1；默认不检查）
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
        "discover-invoke" => run_discover_invoke(&args[1..]),
        "capabilities" => run_capabilities(&args[1..]),
        "status" => run_status(&args[1..]),
        "ping" => run_ping(&args[1..]),
        "packages" => run_packages(&args[1..]),
        "account" => run_account(&args[1..]),
        "lap" => crate::lap_cli::run(&args[1..]),
        "node" => run_node(&args[1..]),
        "workflow" => run_workflow(&args[1..]),
        "agent" => run_agent_command(&args[1..]),
        "draft" => run_draft_command(&args[1..]),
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
    grant_resources: Vec<String>,
    with_scenario_providers: bool,
    /// 仅显式 --with-simulated-camera：注册 test-only SimulatedCamera（kitx.camera.capture@1）。
    with_simulated_camera: bool,
    approval_recorder: Option<Arc<kitx_node::approval::RuntimeApprovalRecorder>>,
    /// 第四波：写入 GovernanceAuthorizer 的 run_id（challenge.context 的 run 上下文）。
    approval_run_id: Option<String>,
    /// 仅 `kitx agent run` 用：本次 CLI 进程预置的 AgentSession 主体 id（--identity 宿主给它的测试 Grant）。
    agent_session: Option<String>,
    state_dir: Option<PathBuf>,
    store_dir: Option<PathBuf>,
    without_providers: bool,
    /// Wave10：只来自显式 --trusted-keys <file>（kitx.trusted-keys/1）；None=不信任任何 key。
    trusted_keys: Option<kitx_packages::TrustedKeySet>,
    /// Wave10：只来自显式 --revocation-list <file>（kitx.revocation-list/1）；None=未检查。
    revocation_list: Option<kitx_packages::RevocationList>,
    /// Wave11：用户显式 --candidate-package <path>（可多次）；只供 agent 安装候选，模型不能写路径。
    candidate_packages: Vec<PathBuf>,
    /// AI-G2：仅 `kitx agent run` 显式 gateway model flags 构造；None = 默认 scripted。
    gateway_model: Option<kitx_node::agent::GatewayDecisionModelConfig>,
}

fn headless_options(common: &CommonOptions) -> HeadlessOptions {
    HeadlessOptions {
        identity: common.identity.clone(),
        grant_patterns: common.grants.clone(),
        grant_resources: common.grant_resources.clone(),
        with_scenario_providers: common.with_scenario_providers,
        with_simulated_camera: common.with_simulated_camera,
        approval_recorder: common.approval_recorder.clone(),
        approval_run_id: common.approval_run_id.clone(),
        agent_session: common.agent_session.clone(),
        without_providers: common.without_providers,
        state_dir: common.state_dir.clone(),
        store_dir: common.store_dir.clone(),
        trusted_keys: common.trusted_keys.clone(),
        revocation_list: common.revocation_list.clone(),
        operator_grant_files: Vec::new(),
        listen_e2e_grants: Vec::new(),
        listen_e2e_resource: None,
        gateway_model: common.gateway_model.clone(),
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
        "--grant-resource" => {
            common
                .grant_resources
                .push(next_value(args, index, "--grant-resource")?)
        }
        "--with-scenario-providers" => {
            common.with_scenario_providers = true;
            *index += 1;
        }
        "--with-simulated-camera" => {
            common.with_simulated_camera = true;
            *index += 1;
        }
        "--state-dir" => {
            common.state_dir = Some(PathBuf::from(next_value(args, index, "--state-dir")?))
        }
        "--store" => common.store_dir = Some(PathBuf::from(next_value(args, index, "--store")?)),
        "--trusted-keys" => {
            let path = next_value(args, index, "--trusted-keys")?;
            let trusted = kitx_packages::TrustedKeySet::from_file(Path::new(&path))
                .map_err(Failure::package)?;
            common.trusted_keys = Some(trusted);
        }
        "--revocation-list" => {
            let path = next_value(args, index, "--revocation-list")?;
            let list = kitx_packages::RevocationList::from_file(Path::new(&path))
                .map_err(Failure::package)?;
            common.revocation_list = Some(list);
        }
        "--candidate-package" => common.candidate_packages.push(PathBuf::from(next_value(
            args,
            index,
            "--candidate-package",
        )?)),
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
        Ok(Self::open_with_provider_runtime(common)?.0)
    }

    /// 同 open，但保留 build_assembled 的 ProviderRuntime 快照：`kitx agent run` 的
    /// BaselineGuard 需要它来读已注册 Provider 的真实 manifest（平台/来源事实）。
    fn open_with_provider_runtime(
        common: &CommonOptions,
    ) -> Result<
        (
            Session,
            Option<Arc<kitx_provider_runtime::ProviderRuntime>>,
            Option<Arc<kitx_governance::Authorizer>>,
        ),
        Failure,
    > {
        if let Some(command_line) = &common.ipc {
            let client = IpcClient::spawn_command_line(command_line).map_err(ipc_failure)?;
            return Ok((Session::Ipc(client), None, None));
        }
        let options = headless_options(common);
        let assembled = assembly::build_assembled(&options).map_err(|error| {
            let exit_code = error.exit_code;
            let code = error.code.clone();
            let layer = layer_for_code(&code);
            Failure {
                exit_code,
                error: WireError::new(code, layer, false, error.message).to_json(),
            }
        })?;
        let assembly::AssembledNode {
            node,
            provider_runtime,
            governance,
            ..
        } = assembled;
        node.start()
            .map_err(|error| Failure::internal(format!("node failed to start: {error}")))?;
        Ok((Session::Embedded(node), provider_runtime, Some(governance)))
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
    if args.first().map(String::as_str) == Some("search") {
        return run_capabilities_search(&args[1..]);
    }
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
// capabilities search（capability-index）
// ---------------------------------------------------------------------------

fn capability_string_list(payload: &JsonValue, key: &str) -> Vec<String> {
    payload
        .lookup(key)
        .and_then(JsonValue::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn run_capabilities_search(args: &[String]) -> CliOutcome {
    let mut common = CommonOptions::default();
    let mut include_unavailable = false;
    let mut include_test_only = false;
    let mut limit: usize = 0;
    let mut words: Vec<String> = Vec::new();
    let mut index = 0usize;
    let mut as_json = args.iter().any(|flag| flag == "--json");
    while index < args.len() {
        let flag = args[index].as_str();
        match flag {
            "--help" | "-h" => return CliOutcome::help(),
            "--include-unavailable" => {
                include_unavailable = true;
                index += 1;
            }
            "--include-test-only" | "--all" => {
                include_test_only = true;
                index += 1;
            }
            "--limit" => match next_value(args, &mut index, flag) {
                Ok(value) => match value.parse::<usize>() {
                    Ok(parsed) if parsed > 0 => limit = parsed,
                    _ => {
                        return render_failure(
                            Failure::invalid_argument("--limit 必须是正整数"),
                            as_json,
                        )
                    }
                },
                Err(failure) => return render_failure(failure, as_json),
            },
            _ => {
                if flag.starts_with("--") {
                    match consume_common_flag(&mut common, args, &mut index) {
                        Ok(true) => as_json = common.json,
                        Ok(false) => {
                            return render_failure(
                                Failure::invalid_argument(format!("未知选项：{flag}")),
                                as_json,
                            )
                        }
                        Err(failure) => return render_failure(failure, as_json),
                    }
                } else {
                    words.push(flag.to_string());
                    index += 1;
                }
            }
        }
    }
    let result = (|| -> Result<JsonValue, Failure> {
        if common.ipc.is_some() {
            return Err(Failure::invalid_argument(
                "capabilities search 仅支持进程内 Node（不支持 --ipc）",
            ));
        }
        let intent = words.join(" ");
        if intent.trim().is_empty() {
            return Err(Failure::invalid_argument(
                "缺少检索词；用法为 kitx capabilities search <query>",
            ));
        }
        let session = Session::open(&common)?;
        let kernel = match &session {
            Session::Embedded(node) => node.kernel().clone(),
            Session::Ipc(_) => {
                return Err(Failure::invalid_argument(
                    "capabilities search 仅支持进程内 Node（不支持 --ipc）",
                ))
            }
        };
        let payload = kitx_node::workflow::search_capabilities(
            kernel.as_ref(),
            &intent,
            limit,
            include_unavailable,
            // 显式打开场景模拟 Provider 就是 opt-in 到 testOnly 沙箱；否则要 --include-test-only。
            include_test_only || common.with_scenario_providers,
        )
        .map_err(|message| Failure::internal(format!("capability-index 构建失败：{message}")))?;
        session.close();
        Ok(payload)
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
                let mut output = String::new();
                let matches = payload
                    .lookup("matches")
                    .and_then(JsonValue::as_array)
                    .map(|items| items.len())
                    .unwrap_or(0);
                if matches == 0 {
                    output.push_str("(no capabilities matched)\n");
                }
                if let Some(items) = payload.lookup("matches").and_then(JsonValue::as_array) {
                    for item in items.iter() {
                        let id = item
                            .lookup("capabilityId")
                            .and_then(JsonValue::as_str)
                            .unwrap_or("?");
                        let score = item
                            .lookup("score")
                            .and_then(JsonValue::as_integer)
                            .unwrap_or(0);
                        let available = item
                            .lookup("available")
                            .and_then(JsonValue::as_bool)
                            .unwrap_or(false);
                        let summary = item
                            .lookup("summary")
                            .and_then(JsonValue::as_str)
                            .unwrap_or("");
                        output.push_str(&format!(
                            "{id}\tscore={score}\tavailable={available}\t{summary}\n"
                        ));
                    }
                }
                if let Some(items) = payload.lookup("gaps").and_then(JsonValue::as_array) {
                    for gap in items.iter() {
                        let reason = gap
                            .lookup("reason")
                            .and_then(JsonValue::as_str)
                            .unwrap_or("gap");
                        let description = gap
                            .lookup("description")
                            .and_then(JsonValue::as_str)
                            .unwrap_or("");
                        output.push_str(&format!("gap [{reason}] {description}\n"));
                    }
                }
                CliOutcome {
                    exit_code: 0,
                    stdout: output,
                    stderr: String::new(),
                }
            }
        }
        Err(failure) => render_failure(failure, as_json),
    }
}

// ---------------------------------------------------------------------------
// workflow（M4：kitx_workflow::Engine 的真实 Node 链路）
// ---------------------------------------------------------------------------

fn run_workflow(args: &[String]) -> CliOutcome {
    let Some(subcommand) = args.first() else {
        return CliOutcome::error(
            2,
            "error [invalid_argument]: 缺少 workflow 子命令（validate | run）\n",
        );
    };
    match subcommand.as_str() {
        "validate" => run_workflow_validate(&args[1..]),
        "run" => run_workflow_run(&args[1..]),
        "--help" | "-h" => CliOutcome::help(),
        other => CliOutcome::error(
            2,
            format!("error [invalid_argument]: 未知 workflow 子命令：{other}（validate | run）\n"),
        ),
    }
}

fn workflow_exit_code(code: &str) -> i32 {
    if let Some(exit_code) = kitx_standard::error::exit_code_for(code) {
        return i32::from(exit_code);
    }
    match code {
        "workflow.invalid"
        | "workflow.missing_input"
        | "workflow.input_unresolved"
        | "workflow.input_type_mismatch"
        | "workflow.output_missing"
        | "workflow.output_type_mismatch"
        | "workflow.condition_type"
        | "workflow.condition_unresolved"
        | "workflow.compare_failed"
        | "workflow.map_input_not_list"
        | "workflow.map_input_missing"
        | "workflow.map_limit_exceeded" => 2,
        "capability.unknown" => 4,
        "workflow.node_failed" | "workflow.budget_exceeded" => 5,
        "workflow.cancelled" => 6,
        "workflow.node_deadline_exceeded" | "workflow.deadline_exceeded" => 7,
        "workflow.approval_denied" => 8,
        _ => 70,
    }
}

/// CLI 独立生成 workflow runId：先于 Session::open，保证 approval challenge.context.runId 可用。
fn fresh_workflow_run_id() -> String {
    format!("run-{}-cli", now_unix_ms())
}

fn load_workflow_file(path: &Path) -> Result<kitx_workflow::Workflow, Failure> {
    let text = if path == Path::new("-") {
        let mut buffer = String::new();
        io::stdin()
            .read_to_string(&mut buffer)
            .map_err(|error| Failure::invalid_argument(format!("无法读取 stdin：{error}")))?;
        buffer
    } else {
        std::fs::read_to_string(path).map_err(|error| {
            Failure::invalid_argument(format!("无法读取 workflow 文件：{error}"))
        })?
    };
    kitx_workflow::Workflow::from_json_text(&text)
        .map_err(|error| Failure::invalid_argument(format!("workflow IR 无效：{error}")))
}

fn workflow_inputs(
    input_text: Option<String>,
    input_file: Option<String>,
) -> Result<Vec<(String, JsonValue)>, Failure> {
    let value = match (input_text, input_file) {
        (Some(_), Some(_)) => {
            return Err(Failure::invalid_argument(
                "--input 与 --input-file 只能给一个",
            ))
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
    match value {
        JsonValue::Object(entries) => Ok(entries),
        _ => Err(Failure::invalid_argument("--input 必须是 JSON 对象")),
    }
}

fn run_workflow_validate(args: &[String]) -> CliOutcome {
    let mut common = CommonOptions::default();
    let mut file: Option<String> = None;
    let mut index = 0usize;
    let mut as_json = args.iter().any(|flag| flag == "--json");
    while index < args.len() {
        let flag = args[index].as_str();
        if flag == "--help" || flag == "-h" {
            return CliOutcome::help();
        }
        if !flag.starts_with('-') || flag == "-" {
            if file.is_some() {
                return render_failure(
                    Failure::invalid_argument("只能给一个 workflow 文件"),
                    as_json,
                );
            }
            file = Some(flag.to_string());
            index += 1;
            continue;
        }
        match consume_common_flag(&mut common, args, &mut index) {
            Ok(true) => as_json = common.json,
            Ok(false) => {
                return render_failure(
                    Failure::invalid_argument(format!("未知选项：{flag}")),
                    as_json,
                )
            }
            Err(failure) => return render_failure(failure, as_json),
        }
    }
    let result = (|| -> Result<JsonValue, Failure> {
        let file = file.ok_or_else(|| {
            Failure::invalid_argument(
                "缺少 workflow 文件路径；用法为 kitx workflow validate <file>",
            )
        })?;
        if common.ipc.is_some() {
            return Err(Failure::invalid_argument(
                "workflow 仅支持进程内 Node（不支持 --ipc）",
            ));
        }
        let workflow = load_workflow_file(Path::new(&file))?;
        let session = Session::open(&common)?;
        let kernel = match &session {
            Session::Embedded(node) => node.kernel().clone(),
            Session::Ipc(_) => {
                return Err(Failure::invalid_argument(
                    "workflow 仅支持进程内 Node（不支持 --ipc）",
                ))
            }
        };
        let report = kitx_node::workflow::validate_workflow(kernel.as_ref(), &workflow).map_err(
            |message| Failure::internal(format!("capability-index 构建失败：{message}")),
        )?;
        session.close();
        let valid = report.is_valid();
        let mut entries: Vec<(String, JsonValue)> = vec![
            (
                "workflowId".to_string(),
                JsonValue::String(workflow.id.clone()),
            ),
            (
                "workflowRevision".to_string(),
                wire::number(workflow.revision as i64),
            ),
        ];
        if let JsonValue::Object(report_entries) = report.to_json() {
            entries.extend(report_entries);
        }
        if !valid {
            entries.push((
                "error".to_string(),
                wire::object(vec![
                    ("code", wire::string("workflow.invalid")),
                    (
                        "message",
                        wire::string(
                            &report
                                .first_error()
                                .unwrap_or_else(|| "workflow validation failed".to_string()),
                        ),
                    ),
                ]),
            ));
        }
        Ok(JsonValue::Object(entries))
    })();
    match result {
        Ok(payload) => {
            let valid = payload
                .lookup("valid")
                .and_then(JsonValue::as_bool)
                .unwrap_or(false);
            let exit_code = if valid { 0 } else { 2 };
            if as_json {
                CliOutcome {
                    exit_code,
                    stdout: format!("{}\n", wire::to_line(&payload)),
                    stderr: String::new(),
                }
            } else {
                CliOutcome {
                    exit_code,
                    stdout: render_workflow_validation(&payload),
                    stderr: String::new(),
                }
            }
        }
        Err(failure) => render_failure(failure, as_json),
    }
}

fn render_workflow_validation(payload: &JsonValue) -> String {
    let valid = payload
        .lookup("valid")
        .and_then(JsonValue::as_bool)
        .unwrap_or(false);
    let errors = payload
        .lookup("errorCount")
        .and_then(JsonValue::as_integer)
        .unwrap_or(0);
    let warnings = payload
        .lookup("warningCount")
        .and_then(JsonValue::as_integer)
        .unwrap_or(0);
    let normalized = payload
        .lookup("normalizedEdges")
        .and_then(JsonValue::as_integer)
        .unwrap_or(0);
    let workflow_id = payload
        .lookup("workflowId")
        .and_then(JsonValue::as_str)
        .unwrap_or("?");
    let revision = payload
        .lookup("workflowRevision")
        .and_then(JsonValue::as_integer)
        .unwrap_or(0);
    let mut output = format!(
        "workflow {workflow_id} (revision {revision}): {} (errors={errors}, warnings={warnings}, normalizedEdges={normalized})\n",
        if valid { "valid" } else { "invalid" }
    );
    if let Some(issues) = payload.lookup("issues").and_then(JsonValue::as_array) {
        for issue in issues.iter() {
            let severity = issue
                .lookup("severity")
                .and_then(JsonValue::as_str)
                .unwrap_or("info");
            let code = issue
                .lookup("code")
                .and_then(JsonValue::as_str)
                .unwrap_or("?");
            let message = issue
                .lookup("message")
                .and_then(JsonValue::as_str)
                .unwrap_or("");
            let at = match issue.lookup("nodeId").and_then(JsonValue::as_str) {
                Some(node_id) => format!(" [node {node_id}]"),
                None => match issue.lookup("path").and_then(JsonValue::as_str) {
                    Some(path) => format!(" [{path}]"),
                    None => String::new(),
                },
            };
            output.push_str(&format!("  [{severity}] {code}: {message}{at}\n"));
        }
    }
    let order = capability_string_list(payload, "order");
    if !order.is_empty() {
        output.push_str(&format!("order: {}\n", order.join(" -> ")));
    }
    if let Some(requirements) = payload.lookup("requirements") {
        output.push_str(&format!("requirements: {}\n", wire::to_line(requirements)));
    }
    output
}

fn run_workflow_run(args: &[String]) -> CliOutcome {
    let mut common = CommonOptions::default();
    let mut file: Option<String> = None;
    let mut input_text: Option<String> = None;
    let mut input_file: Option<String> = None;
    let mut run_id: Option<String> = None;
    let mut trace_id: Option<String> = None;
    let mut timeout_ms: Option<u64> = None;
    let mut trace_out: Option<String> = None;
    let mut approve_nodes: Vec<String> = Vec::new();
    let mut approval_interactive = false;
    let mut approval_script: Option<String> = None;
    let mut approval_env: Option<String> = None;
    let mut index = 0usize;
    let mut as_json = args.iter().any(|flag| flag == "--json");
    while index < args.len() {
        let flag = args[index].as_str();
        match flag {
            "--help" | "-h" => return CliOutcome::help(),
            "--input" => match next_value(args, &mut index, flag) {
                Ok(value) => input_text = Some(value),
                Err(failure) => return render_failure(failure, as_json),
            },
            "--input-file" => match next_value(args, &mut index, flag) {
                Ok(value) => input_file = Some(value),
                Err(failure) => return render_failure(failure, as_json),
            },
            "--run-id" => match next_value(args, &mut index, flag) {
                Ok(value) => run_id = Some(value),
                Err(failure) => return render_failure(failure, as_json),
            },
            "--trace-id" => match next_value(args, &mut index, flag) {
                Ok(value) => trace_id = Some(value),
                Err(failure) => return render_failure(failure, as_json),
            },
            "--timeout-ms" => match next_value(args, &mut index, flag) {
                Ok(value) => match value.parse::<u64>() {
                    Ok(parsed) => timeout_ms = Some(parsed),
                    Err(_) => {
                        return render_failure(
                            Failure::invalid_argument("--timeout-ms 必须是非负整数"),
                            as_json,
                        )
                    }
                },
                Err(failure) => return render_failure(failure, as_json),
            },
            "--trace-out" => match next_value(args, &mut index, flag) {
                Ok(value) => trace_out = Some(value),
                Err(failure) => return render_failure(failure, as_json),
            },
            "--approve-node" => match next_value(args, &mut index, flag) {
                Ok(value) => approve_nodes.push(value),
                Err(failure) => return render_failure(failure, as_json),
            },
            "--approval-script" => match next_value(args, &mut index, flag) {
                Ok(value) => approval_script = Some(value),
                Err(failure) => return render_failure(failure, as_json),
            },
            "--approval-env" => match next_value(args, &mut index, flag) {
                Ok(value) => approval_env = Some(value),
                Err(failure) => return render_failure(failure, as_json),
            },
            "--approval-interactive" => {
                approval_interactive = true;
                index += 1;
            }
            _ if flag == "-" || !flag.starts_with('-') => {
                if file.is_some() {
                    return render_failure(
                        Failure::invalid_argument("只能给一个 workflow 文件"),
                        as_json,
                    );
                }
                file = Some(flag.to_string());
                index += 1;
            }
            _ => match consume_common_flag(&mut common, args, &mut index) {
                Ok(true) => as_json = common.json,
                Ok(false) => {
                    return render_failure(
                        Failure::invalid_argument(format!("未知选项：{flag}")),
                        as_json,
                    )
                }
                Err(failure) => return render_failure(failure, as_json),
            },
        }
    }
    let mut approval_modes = 0usize;
    if !approve_nodes.is_empty() {
        approval_modes += 1;
    }
    if approval_interactive {
        approval_modes += 1;
    }
    if approval_script.is_some() {
        approval_modes += 1;
    }
    if approval_env.is_some() {
        approval_modes += 1;
    }
    if approval_modes > 1 {
        return render_failure(
            Failure::invalid_argument(
                "--approve-node / --approval-interactive / --approval-script / --approval-env 只能选一种",
            ),
            as_json,
        );
    }
    let approval_opt_in = approval_modes == 1;
    if approval_interactive && input_file.as_deref() == Some("-") {
        return render_failure(
            Failure::invalid_argument(
                "--approval-interactive 不能与 --input-file - 同时使用（stdin 已被输入 JSON 占用）",
            ),
            as_json,
        );
    }
    let result = (|| -> Result<JsonValue, Failure> {
        let file = file.ok_or_else(|| {
            Failure::invalid_argument("缺少 workflow 文件路径；用法为 kitx workflow run <file>")
        })?;
        if common.ipc.is_some() {
            return Err(Failure::invalid_argument(
                "workflow 仅支持进程内 Node（不支持 --ipc）",
            ));
        }
        let workflow = load_workflow_file(Path::new(&file))?;
        // 第四波：先定下本次 runId，才能把 run 上下文写进 GovernanceAuthorizer 的 challenge.
        // 不再让 engine 在 Session::open 之后才自生成 run id（否则治理 challenge.runId 永远 None）。
        let run_id = run_id.unwrap_or_else(fresh_workflow_run_id);
        if approval_opt_in {
            common.approval_run_id = Some(run_id.clone());
        }
        // P1-R4-C / R5-A 边界：只有「显式 CLI approval opt-in + 本次 scenario providers 启用」
        // 才向 Kernel governance 注入 handler；且 handler 的记录只能来自本次运行 broker
        // 实际 Approved 并有 run/trace/principal/requestId 上下文的批准。
        let approval_recorder = if approval_opt_in && common.with_scenario_providers {
            let recorder = Arc::new(kitx_node::approval::RuntimeApprovalRecorder::new());
            common.approval_recorder = Some(Arc::clone(&recorder));
            Some(recorder)
        } else {
            None
        };
        let inputs = workflow_inputs(input_text, input_file)?;
        let session = Session::open(&common)?;
        let (kernel, principal) = match &session {
            Session::Embedded(node) => (node.kernel().clone(), node.principal_json().clone()),
            Session::Ipc(_) => {
                return Err(Failure::invalid_argument(
                    "workflow 仅支持进程内 Node（不支持 --ipc）",
                ))
            }
        };
        let actor = kitx_node::workflow::actor_from_principal(&principal)
            .ok_or_else(|| Failure::internal("Node 的默认 principal 缺少 kind/id"))?;
        let mut options = kitx_workflow::RunOptions::new(actor);
        for (name, value) in inputs {
            options = options.with_input(name, value);
        }
        options = options.with_run_id(run_id);
        if let Some(id) = trace_id {
            options = options.with_trace_id(id);
        }
        if let Some(ms) = timeout_ms {
            let now_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_millis() as u64)
                .unwrap_or(0);
            options = options.with_deadline_ms(now_ms.saturating_add(ms));
        }
        // 默认仍然是 DenyAllBroker（fail-closed）。只有显式给出以下 opt-in 才会构造别的 broker。
        let broker: Box<dyn kitx_workflow::ApprovalBroker> = if approval_interactive {
            Box::new(kitx_node::approval::InteractiveApprovalBroker)
        } else if let Some(variable) = approval_env {
            let broker = kitx_node::approval::ScriptedApprovalBroker::from_env(&variable)
                .map_err(|message| Failure::invalid_argument(message))?;
            Box::new(broker)
        } else if let Some(path) = approval_script {
            let text = std::fs::read_to_string(&path).map_err(|error| {
                Failure::invalid_argument(format!("无法读取审批脚本 {path:?}：{error}"))
            })?;
            let broker = kitx_node::approval::ScriptedApprovalBroker::from_text(&text)
                .map_err(|message| Failure::invalid_argument(message))?;
            Box::new(broker)
        } else if !approve_nodes.is_empty() {
            Box::new(kitx_node::approval::NodeAllowlistBroker::new(approve_nodes))
        } else {
            Box::new(kitx_workflow::DenyAllBroker)
        };
        // R5-A：包一层 recording broker —— 只有真正 Approved 的 (run, node, capability)
        // 才进入本次 governance bridge 的 allow-list；Denied / skipped / 未执行的节点不进入。
        let broker: Box<dyn kitx_workflow::ApprovalBroker> = match &approval_recorder {
            Some(recorder) => Box::new(kitx_node::approval::RecordingApprovalBroker::new(
                broker,
                Arc::clone(recorder),
            )),
            None => broker,
        };
        let result = kitx_node::workflow::run_workflow_with_broker(
            kernel.as_ref(),
            &workflow,
            &options,
            broker.as_ref(),
        )
        .map_err(|message| Failure::internal(format!("capability-index 构建失败：{message}")))?;
        // 第四波：--json / 文本输出改用 workflow 自带脱敏兼容视图（同一形 + redaction）。
        // 绝不回退到 raw RunResult::to_json()，否则 inputs/outputs 原文会泄露。
        let mut payload = kitx_workflow::sanitized_run_result_json(&result).map_err(|failure| {
            Failure::internal(format!(
                "workflow 结果脱敏失败（fail-closed）：{}（{}）",
                failure.message, failure.code
            ))
        })?;
        // 第五波：为 draft extract 嵌入原始工作流图（再走同一默认脱敏器，绝不回传 raw）。
        let workflow_definition = kitx_node::workflow::sanitized_workflow_definition_json(
            &workflow,
        )
        .map_err(|message| Failure::internal(format!("workflow 定义脱敏失败：{message}")))?;
        if let JsonValue::Object(pairs) = &mut payload {
            pairs.push(("workflowDefinition".to_string(), workflow_definition));
        }
        if let Some(path) = &trace_out {
            // 只写 kitx.trace/v1 TraceEnvelope（逐事件 + 聚合 workflow.run）；写失败按失败处理。
            let written = kitx_node::workflow::write_workflow_trace_jsonl(
                &result,
                &workflow,
                Path::new(path),
            )
            .map_err(|message| Failure::internal(format!("trace-out 写入失败：{message}")))?;
            if let JsonValue::Object(pairs) = &mut payload {
                pairs.push((
                    "traceOutEnvelopes".to_string(),
                    wire::number(written as i64),
                ));
            }
        }
        session.close();
        Ok(payload)
    })();
    match result {
        Ok(payload) => {
            let succeeded =
                payload.lookup("status").and_then(JsonValue::as_str) == Some("succeeded");
            let exit_code = if succeeded {
                0
            } else {
                payload
                    .lookup("error")
                    .and_then(|error| error.lookup("code"))
                    .and_then(JsonValue::as_str)
                    .map(workflow_exit_code)
                    .unwrap_or(70)
            };
            if as_json {
                CliOutcome {
                    exit_code,
                    stdout: format!("{}\n", wire::to_line(&payload)),
                    stderr: String::new(),
                }
            } else {
                let stderr = if succeeded {
                    String::new()
                } else {
                    let error = payload.lookup("error").cloned().unwrap_or(JsonValue::Null);
                    let code = error
                        .lookup("code")
                        .and_then(JsonValue::as_str)
                        .unwrap_or("failed");
                    let message = error
                        .lookup("message")
                        .and_then(JsonValue::as_str)
                        .unwrap_or("");
                    format!("error [{code}]: {message}\n")
                };
                CliOutcome {
                    exit_code,
                    stdout: render_workflow_run(&payload),
                    stderr,
                }
            }
        }
        Err(failure) => render_failure(failure, as_json),
    }
}

fn render_workflow_run(payload: &JsonValue) -> String {
    let status = payload
        .lookup("status")
        .and_then(JsonValue::as_str)
        .unwrap_or("failed");
    let run_id = payload
        .lookup("runId")
        .and_then(JsonValue::as_str)
        .unwrap_or("?");
    let mut output = format!("workflow run {run_id}: {status}\n");
    if let Some(error) = payload.lookup("error") {
        let code = error
            .lookup("code")
            .and_then(JsonValue::as_str)
            .unwrap_or("?");
        let message = error
            .lookup("message")
            .and_then(JsonValue::as_str)
            .unwrap_or("");
        match error.lookup("nodeId").and_then(JsonValue::as_str) {
            Some(node_id) => {
                output.push_str(&format!("error [{code}] at node {node_id}: {message}\n"))
            }
            None => output.push_str(&format!("error [{code}]: {message}\n")),
        }
    }
    if let Some(outputs) = payload.lookup("outputs") {
        output.push_str(&format!("outputs: {}\n", wire::to_line(outputs)));
    }
    if let Some(nodes) = payload
        .lookup("record")
        .and_then(|record| record.lookup("nodes"))
        .and_then(JsonValue::as_array)
    {
        output.push_str("nodes:\n");
        for node in nodes.iter() {
            let id = node
                .lookup("nodeId")
                .and_then(JsonValue::as_str)
                .unwrap_or("?");
            let node_status = node
                .lookup("status")
                .and_then(JsonValue::as_str)
                .unwrap_or("?");
            let attempts = node
                .lookup("attempts")
                .and_then(JsonValue::as_integer)
                .unwrap_or(0);
            let invocation = node
                .lookup("invocationId")
                .and_then(JsonValue::as_str)
                .unwrap_or("-");
            let mut line =
                format!("  {id} {node_status} attempts={attempts} invocation={invocation}");
            if let Some(binding) = node.lookup("binding") {
                let provider = binding
                    .lookup("providerId")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("-");
                let version = binding
                    .lookup("providerVersion")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("-");
                line.push_str(&format!(" provider={provider}@{version}"));
            }
            if let Some(error) = node.lookup("error") {
                let code = error
                    .lookup("code")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("?");
                let message = error
                    .lookup("message")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("");
                line.push_str(&format!(" error=[{code}] {message}"));
            }
            if let Some(reason) = node.lookup("skippedReason").and_then(JsonValue::as_str) {
                line.push_str(&format!(" skipped={reason}"));
            }
            output.push_str(&line);
            output.push('\n');
        }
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
// discover-invoke：产品路径 发现 → 拨号 → 授权调用
// ---------------------------------------------------------------------------

/// discover-invoke --resource-out：把成功 output.<field> 的 ResourceRef 经同一 KSH-1 会话分块下载，
/// verify_resource_bytes + 独立 sha256/size 证据检查通过后写文件，返回可审计 evidence JSON。
fn save_downloaded_resource_from_result(
    remote: &kitx_remote::RemoteClient,
    result: &kitx_remote::RemoteResult,
    field: &str,
    out_path: &Path,
    timeout_ms: u64,
    chunk_size: u32,
) -> Result<JsonValue, Failure> {
    let output = result
        .output()
        .ok_or_else(|| Failure::internal("successful result has no output for --resource-out"))?;
    let mut value = output;
    for segment in field.split('.') {
        value = value.lookup(segment).ok_or_else(|| {
            Failure::invalid_argument(format!("--resource-field 未找到: {field}"))
        })?;
    }
    let reference = kitx_remote::resource_ref_from_json(value)
        .map_err(|error| Failure::from_error_json(error.to_json()))?;
    eprintln!(
        "[discover-invoke] resource download start fileId={} revision={} size={} digest={}",
        reference.file_id, reference.revision, reference.size, reference.digest
    );
    let bytes = remote
        .download_resource(&reference, now_unix_ms(), timeout_ms, chunk_size)
        .map_err(|error| Failure::from_error_json(error.to_json()))?;
    kitx_remote::verify_resource_bytes(&reference, &bytes)
        .map_err(|error| Failure::from_error_json(error.to_json()))?;
    let actual_hex = kitx_standard::sha256::sha256_hex(&bytes);
    let actual_digest = format!("sha256:{actual_hex}");
    let digest_match = actual_digest == reference.digest;
    let size_match = bytes.len() as u64 == reference.size;
    if !digest_match || !size_match {
        return Err(Failure::internal(format!(
            "downloaded resource failed digest/size verification: expected {} / {}, got {} / {}",
            reference.digest,
            reference.size,
            actual_digest,
            bytes.len()
        )));
    }
    std::fs::write(out_path, &bytes).map_err(|error| {
        Failure::internal(format!(
            "写入 --resource-out {} 失败: {error}",
            out_path.display()
        ))
    })?;
    eprintln!(
        "[discover-invoke] resource download OK fileId={} bytes={} digest={} out={}",
        reference.file_id,
        bytes.len(),
        reference.digest,
        out_path.display()
    );
    eprintln!(
        "[discover-invoke] resource verified digestMatch=true sizeMatch=true sha256={actual_hex}"
    );
    Ok(wire::object(vec![
        ("nodeId", wire::string(&result.from_node)),
        ("fileId", wire::string(&reference.file_id)),
        ("digest", wire::string(&reference.digest)),
        ("size", wire::number(reference.size as i64)),
        ("bytes", wire::number(bytes.len() as i64)),
        ("sha256", wire::string(&actual_hex)),
        ("digestMatch", wire::boolean(digest_match)),
        ("sizeMatch", wire::boolean(size_match)),
        ("outFile", wire::string(&out_path.display().to_string())),
        ("resourceRef", kitx_remote::resource_ref_to_json(&reference)),
    ]))
}

fn run_discover_invoke(args: &[String]) -> CliOutcome {
    let Some(target) = args.first() else {
        return CliOutcome::error(
            2,
            "error [invalid_argument]: 缺少能力标识；用法为 kitx discover-invoke <capability>@<major> --node <nodeId> --identity-file <path> --discover-peer <udp-addr>\n",
        );
    };
    if target.starts_with("--") {
        if target == "--help" || target == "-h" {
            return CliOutcome::help();
        }
        return CliOutcome::error(
            2,
            "error [invalid_argument]: 缺少能力标识；用法为 kitx discover-invoke <capability>@<major> ...\n",
        );
    }
    let (capability, major) = match split_target(target) {
        Ok(parsed) => parsed,
        Err(failure) => return render_failure(failure, false),
    };

    let mut as_json = false;
    let mut node_text: Option<String> = None;
    let mut identity_file: Option<PathBuf> = None;
    let mut discover_bind_text: Option<String> = None;
    let mut discover_peer_texts: Vec<String> = Vec::new();
    let mut discover_group_text: Option<String> = None;
    let mut discover_interval_ms: u64 =
        kitx_network::discovery::runner::DEFAULT_ANNOUNCE_INTERVAL_MS;
    let mut discover_ttl_ms: i64 = kitx_network::discovery::runner::DEFAULT_TABLE_TTL_MS;
    let mut discover_wait_ms: u64 = 8_000;
    let mut input_text: Option<String> = None;
    let mut input_file: Option<String> = None;
    let mut timeout_ms: u64 = 10_000;
    let mut revocations_url: Option<String> = None;
    let mut revocations_token: Option<String> = None;
    let mut revocations_interval_ms: Option<u64> = None;
    let mut revocations_tls_ca: Option<PathBuf> = None;
    let mut revocations_webpki_roots = false;
    let mut resource_out: Option<PathBuf> = None;
    let mut resource_field: String = "photo".to_string();
    let mut chunk_size: u32 = 64 * 1024;

    let mut index = 1usize;
    while index < args.len() {
        let flag = args[index].as_str();
        match flag {
            "--json" => {
                as_json = true;
                index += 1;
            }
            "--node" => match next_value(args, &mut index, flag) {
                Ok(value) => node_text = Some(value),
                Err(failure) => return render_failure(failure, false),
            },
            "--identity-file" => match next_value(args, &mut index, flag) {
                Ok(value) => identity_file = Some(PathBuf::from(value)),
                Err(failure) => return render_failure(failure, false),
            },
            "--discover-bind" => match next_value(args, &mut index, flag) {
                Ok(value) => discover_bind_text = Some(value),
                Err(failure) => return render_failure(failure, false),
            },
            "--discover-peer" => match next_value(args, &mut index, flag) {
                Ok(value) => discover_peer_texts.push(value),
                Err(failure) => return render_failure(failure, false),
            },
            "--discover-group" => match next_value(args, &mut index, flag) {
                Ok(value) => discover_group_text = Some(value),
                Err(failure) => return render_failure(failure, false),
            },
            "--discover-interval-ms" => match next_value(args, &mut index, flag) {
                Ok(value) => match value.parse::<u64>() {
                    Ok(parsed) if parsed > 0 => discover_interval_ms = parsed,
                    _ => {
                        return CliOutcome::error(
                            2,
                            "error [invalid_argument]: --discover-interval-ms 必须是正整数\n",
                        )
                    }
                },
                Err(failure) => return render_failure(failure, false),
            },
            "--discover-ttl-ms" => match next_value(args, &mut index, flag) {
                Ok(value) => match value.parse::<i64>() {
                    Ok(parsed) if parsed > 0 => discover_ttl_ms = parsed,
                    _ => {
                        return CliOutcome::error(
                            2,
                            "error [invalid_argument]: --discover-ttl-ms 必须是正整数\n",
                        )
                    }
                },
                Err(failure) => return render_failure(failure, false),
            },
            "--discover-wait-ms" => match next_value(args, &mut index, flag) {
                Ok(value) => match value.parse::<u64>() {
                    Ok(parsed) if parsed > 0 => discover_wait_ms = parsed,
                    _ => {
                        return CliOutcome::error(
                            2,
                            "error [invalid_argument]: --discover-wait-ms 必须是正整数\n",
                        )
                    }
                },
                Err(failure) => return render_failure(failure, false),
            },
            "--input" => match next_value(args, &mut index, flag) {
                Ok(value) => input_text = Some(value),
                Err(failure) => return render_failure(failure, false),
            },
            "--input-file" => match next_value(args, &mut index, flag) {
                Ok(value) => input_file = Some(value),
                Err(failure) => return render_failure(failure, false),
            },
            "--timeout-ms" => match next_value(args, &mut index, flag) {
                Ok(value) => match value.parse::<u64>() {
                    Ok(parsed) if parsed > 0 => timeout_ms = parsed,
                    _ => {
                        return CliOutcome::error(
                            2,
                            "error [invalid_argument]: --timeout-ms 必须是正整数\n",
                        )
                    }
                },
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
            "--resource-out" | "--out" => match next_value(args, &mut index, flag) {
                Ok(value) => resource_out = Some(PathBuf::from(value)),
                Err(failure) => return render_failure(failure, false),
            },
            "--resource-field" => match next_value(args, &mut index, flag) {
                Ok(value) => resource_field = value,
                Err(failure) => return render_failure(failure, false),
            },
            "--chunk-size" => match next_value(args, &mut index, flag) {
                Ok(value) => match value.parse::<u32>() {
                    Ok(parsed) if parsed > 0 => chunk_size = parsed,
                    _ => {
                        return CliOutcome::error(
                            2,
                            "error [invalid_argument]: --chunk-size 必须是正整数\n",
                        )
                    }
                },
                Err(failure) => return render_failure(failure, false),
            },
            "--help" | "-h" => return CliOutcome::help(),
            other => {
                return CliOutcome::error(
                    2,
                    format!("error [invalid_argument]: 未知选项：{other}\n"),
                )
            }
        }
    }

    let Some(node_text) = node_text else {
        return CliOutcome::error(
            2,
            "error [invalid_argument]: discover-invoke 需要 --node <nodeId>\n",
        );
    };
    let target_node = match kitx_network::NodeId::parse(&node_text) {
        Ok(node_id) => node_id,
        Err(_) => {
            return CliOutcome::error(
                2,
                format!("error [invalid_argument]: --node 不是合法 NodeId：{node_text}\n"),
            )
        }
    };
    let Some(identity_file) = identity_file else {
        return CliOutcome::error(
            2,
            "error [invalid_argument]: discover-invoke 需要 --identity-file <path>\n",
        );
    };
    let mut discover_peer_addrs: Vec<std::net::SocketAddr> = Vec::new();
    for text in &discover_peer_texts {
        match parse_discovery_socket_addr("--discover-peer", text) {
            Ok(addr) => discover_peer_addrs.push(addr),
            Err(outcome) => return outcome,
        }
    }
    let discover_group_addr = match discover_group_text.as_deref() {
        Some(text) => {
            let addr = match parse_discovery_socket_addr("--discover-group", text) {
                Ok(addr) => addr,
                Err(outcome) => return outcome,
            };
            if !addr.is_ipv4() {
                return CliOutcome::error(
                    2,
                    format!(
                        "error [invalid_argument]: --discover-group 需要 IPv4 的 ip:port：{text}\n"
                    ),
                );
            }
            Some(addr)
        }
        None => None,
    };
    if discover_peer_addrs.is_empty() && discover_group_addr.is_none() {
        return CliOutcome::error(
            2,
            "error [invalid_argument]: discover-invoke 需要至少一个 --discover-peer <udp-addr>（或 --discover-group）\n",
        );
    }
    let discover_bind_addr = match discover_bind_text.as_deref() {
        Some(text) => match parse_discovery_socket_addr("--discover-bind", text) {
            Ok(addr) => addr,
            Err(outcome) => return outcome,
        },
        None => {
            // 与 node listener 的 loopback-safe 原则一致：引导 peer 全是 loopback 时默认只绑回环；
            // 只要出现非 loopback/组播引导，才退到 0.0.0.0:0 并显式警告（可用 --discover-bind 覆盖）。
            let loopback_only = !discover_peer_addrs.is_empty()
                && discover_peer_addrs
                    .iter()
                    .all(|addr| addr.ip().is_loopback())
                && discover_group_addr
                    .map(|group| group.ip().is_loopback())
                    .unwrap_or(true);
            if loopback_only {
                std::net::SocketAddr::from(([127, 0, 0, 1], 0))
            } else {
                std::net::SocketAddr::from(([0, 0, 0, 0], 0))
            }
        }
    };
    if !discover_bind_addr.ip().is_loopback() {
        eprintln!(
            "[discover-invoke] warning: UDP discovery bind {} is not loopback; signed Announce (nodeId + discovered endpoints only) is visible to reachable networks; pass --discover-bind 127.0.0.1:<port> for local-only",
            discover_bind_addr
        );
    }

    let input = match (input_text, input_file) {
        (Some(_), Some(_)) => {
            return CliOutcome::error(
                2,
                "error [invalid_argument]: --input 与 --input-file 只能给一个\n",
            )
        }
        (Some(text), None) => match kitx_standard::json::parse_json(text.trim()) {
            Ok(value) if value.as_object().is_some() => value,
            Ok(_) => {
                return CliOutcome::error(2, "error [invalid_argument]: --input 必须是 JSON 对象\n")
            }
            Err(error) => {
                return CliOutcome::error(
                    2,
                    format!("error [invalid_argument]: --input 不是合法 JSON：{error}\n"),
                )
            }
        },
        (None, Some(path)) => match read_input_json(&path) {
            Ok(value) if value.as_object().is_some() => value,
            Ok(_) => {
                return CliOutcome::error(
                    2,
                    "error [invalid_argument]: --input-file 必须是 JSON 对象\n",
                )
            }
            Err(failure) => return render_failure(failure, false),
        },
        (None, None) => JsonValue::Object(Vec::new()),
    };

    if resource_out.is_none() && (resource_field != "photo" || chunk_size != 64 * 1024) {
        return CliOutcome::error(
            2,
            "error [invalid_argument]: --resource-field / --chunk-size 需要 --resource-out <file>\n",
        );
    }
    let revocation_source = match revocation_source_from_flags(
        revocations_url.as_deref(),
        revocations_token.as_deref(),
        revocations_tls_ca.as_deref(),
        revocations_webpki_roots,
    ) {
        Ok(source) => source,
        Err(outcome) => return outcome,
    };
    if revocation_source.is_none() {
        return CliOutcome::error(
            2,
            "error [invalid_argument]: discover-invoke 的 --identity-file 需要 --revocations-url <CAP base URL>（pinned issuer signature verification）；不使用 local-fresh 默认\n",
        );
    }
    let identity = match crate::identity::load_identity_file(&identity_file, revocation_source) {
        Ok(identity) => identity,
        Err(message) => {
            return CliOutcome::error(
                2,
                format!("error [invalid_argument]: --identity-file: {message}\n"),
            )
        }
    };
    if identity.node_id == target_node.to_text() {
        return CliOutcome::error(
            2,
            "error [invalid_argument]: --node 指向本机 identity，discover-invoke 只拨号发现到的对端\n",
        );
    }
    eprintln!(
        "[discover-invoke] identity nodeId={} (bundle, handshake certificate)",
        identity.node_id
    );
    eprintln!(
        "[discover-invoke] revocation oracle refreshed from CAP at startup; lastSeq={:?}",
        identity.oracle.last_seq()
    );
    // 与 kitx node 相同的吊销刷新：首次加载 identity 时 load_identity_file 已做一次 refresh
    // （失败即返回 Err → fail-closed）；随后按同一 interval 规则后台刷新。fetch error 不推进
    // checked_at，超过 maxRevocationAgeMs 后 oracle.status 变 Unknown → 握手拒绝。
    let mut rev_refresher: Option<crate::revocation::RevocationRefresher> = None;
    if identity.oracle.has_source() {
        let interval = revocations_interval_ms.unwrap_or_else(|| {
            let half = (identity.max_revocation_age_ms / 2).max(1_000);
            (half as u64).min(60_000)
        });
        rev_refresher = Some(crate::revocation::RevocationRefresher::start(
            std::sync::Arc::clone(&identity.oracle),
            interval,
        ));
        eprintln!("[kitx-cli] revocation refresher started interval_ms={interval}");
    }

    let crypto: std::sync::Arc<dyn kitx_network::CryptoSuite> =
        std::sync::Arc::new(kitx_network::crypto::software::SoftwareCrypto::new());
    let clock: std::sync::Arc<dyn kitx_network::Clock> =
        std::sync::Arc::new(kitx_network::SystemClock);
    let provider: std::sync::Arc<dyn kitx_network::IdentityProvider> =
        std::sync::Arc::new(crate::identity::LearningIdentityProvider::new(
            std::sync::Arc::clone(&identity.adapter),
            std::sync::Arc::clone(&identity.oracle),
        ));
    let mut discovery_config = kitx_network::discovery::runner::DiscoveryRunnerConfig::default();
    discovery_config.bind_addr = discover_bind_addr;
    // 拨号端只收签名 Announce（被动模式）；公告里的 endpoint 仅是线索。
    discovery_config.advertised_endpoints = Vec::new();
    discovery_config.bootstrap_peers = discover_peer_addrs.clone();
    discovery_config.multicast_group = discover_group_addr;
    discovery_config.announce_interval_ms = discover_interval_ms;
    discovery_config.table_ttl_ms = discover_ttl_ms;
    let mut runner = match kitx_network::discovery::runner::spawn_discovery_runner(
        discovery_config,
        crypto.clone(),
        provider.clone(),
        clock.clone(),
        Box::new(|notice| eprintln!("{}", notice.to_line())),
    ) {
        Ok(runner) => runner,
        Err(error) => {
            return CliOutcome::error(70, format!("[discover-invoke] discovery failed: {error}\n"))
        }
    };

    // 显式消费 DiscoveryRunner::snapshot()：只认该 NodeId、fresh 且 is_dialable 的条目。
    let wait_deadline = std::time::Instant::now() + Duration::from_millis(discover_wait_ms);
    let mut last_state: Option<String> = None;
    let selected = loop {
        let now = now_unix_ms();
        let snapshot = runner.snapshot();
        if let Some(entry) = snapshot.iter().find(|entry| entry.node_id == target_node) {
            let fresh = entry.is_fresh(now);
            let dialable = entry.is_dialable();
            let endpoints = entry
                .endpoints
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(",");
            let state = format!(
                "{}|{}|{}|{}",
                entry.trust.as_str(),
                fresh,
                dialable,
                endpoints
            );
            if last_state.as_deref() != Some(state.as_str()) {
                eprintln!(
                    "[discover-invoke] snapshot nodeId={} trust={} fresh={} dialable={} endpoints={}",
                    target_node.to_text(),
                    entry.trust.as_str(),
                    fresh,
                    dialable,
                    endpoints
                );
                last_state = Some(state);
            }
            if fresh && dialable {
                break Some(entry.clone());
            }
        } else if last_state.as_deref() != Some("missing") {
            eprintln!(
                "[discover-invoke] snapshot no entry for nodeId={} (waiting up to {}ms)",
                target_node.to_text(),
                discover_wait_ms
            );
            last_state = Some("missing".to_string());
        }
        if std::time::Instant::now() >= wait_deadline {
            break None;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let Some(selected) = selected else {
        return CliOutcome::error(
            70,
            format!(
                "[discover-invoke] timed out after {}ms waiting for a fresh+is_dialable snapshot entry for nodeId={}\n",
                discover_wait_ms,
                target_node.to_text()
            ),
        );
    };

    let mut handshake_outcome: Option<kitx_network::HandshakeOutcome> = None;
    let mut last_dial_error: Option<String> = None;
    for endpoint in &selected.endpoints {
        eprintln!(
            "[discover-invoke] dialing discovered endpoint {} (nodeId={} trust={})",
            endpoint,
            target_node.to_text(),
            selected.trust.as_str()
        );
        let parts = match kitx_network::TcpFrameParts::connect(
            *endpoint,
            Duration::from_secs(5),
            kitx_network::DEFAULT_FRAME_LIMIT,
        ) {
            Ok(parts) => parts,
            Err(error) => {
                eprintln!(
                    "[discover-invoke] connect failed endpoint={}: {error}",
                    endpoint
                );
                last_dial_error = Some(error.to_string());
                continue;
            }
        };
        match kitx_network::handshake_as_client(
            parts.into_connection(),
            provider.as_ref(),
            crypto.clone(),
            clock.clone(),
            &kitx_network::HandshakeConfig::default(),
        ) {
            Ok(outcome) => {
                let peer_node = outcome.info().peer.node_id;
                if peer_node != target_node {
                    eprintln!(
                        "[discover-invoke] handshake peer mismatch endpoint={} expected={} got={}",
                        endpoint,
                        target_node.to_text(),
                        peer_node.to_text()
                    );
                    last_dial_error = Some(format!(
                        "handshake peer mismatch: expected {}, got {}",
                        target_node.to_text(),
                        peer_node.to_text()
                    ));
                    continue;
                }
                eprintln!(
                    "[discover-invoke] KSH-1 OK endpoint={} nodeId={} sessionId={}",
                    endpoint,
                    peer_node.to_text(),
                    outcome.info().session_id
                );
                handshake_outcome = Some(outcome);
                break;
            }
            Err(error) => {
                eprintln!(
                    "[discover-invoke] KSH-1 failed endpoint={}: {error}",
                    endpoint
                );
                last_dial_error = Some(error.to_string());
            }
        }
    }
    let Some(outcome) = handshake_outcome else {
        return CliOutcome::error(
            70,
            format!(
                "[discover-invoke] no discovered endpoint completed KSH-1: {}\n",
                last_dial_error.unwrap_or_else(|| "snapshot has no endpoint".to_string())
            ),
        );
    };

    // 只有握手成功且对端 NodeId 匹配后，才显式 mark_session_verified。
    let peer_identity = outcome.info().peer.clone();
    if let Err(error) = runner.mark_session_verified(&peer_identity, now_unix_ms()) {
        return CliOutcome::error(
            70,
            format!("[discover-invoke] mark_session_verified failed: {error}\n"),
        );
    }
    let marked_trust = runner
        .peer(&target_node)
        .map(|entry| entry.trust.as_str().to_string())
        .unwrap_or_else(|| "unknown".to_string());
    eprintln!(
        "[discover-invoke] mark_session_verified nodeId={} trust={}",
        target_node.to_text(),
        marked_trust
    );

    let signer = match kitx_remote::IdentityAdapterEnvelopeSigner::new(std::sync::Arc::clone(
        &identity.adapter,
    )) {
        Ok(signer) => std::sync::Arc::new(signer),
        Err(error) => {
            return CliOutcome::error(70, format!("[discover-invoke] envelope signer: {error}\n"))
        }
    };
    let network_transport =
        kitx_remote::NetworkTransport::start(outcome.session, None, clock.clone());
    let transport_dyn: std::sync::Arc<dyn kitx_remote::RemoteTransport> = network_transport.clone();
    let remote = kitx_remote::RemoteClient::new(
        transport_dyn,
        signer,
        std::sync::Arc::new(kitx_remote::IdentityEnvelopeVerifier),
    );
    let request = kitx_remote::CallRequest::new(
        target_node.to_text(),
        capability.clone(),
        major,
        input,
        timeout_ms,
    );
    eprintln!(
        "[discover-invoke] calling {}@{} via RemoteClient nodeId={}",
        capability,
        major,
        target_node.to_text()
    );
    let call_result = remote.call(&request, now_unix_ms());
    let mut outcome = match &call_result {
        Ok(result) => {
            let exit_code = if result.is_success() {
                0
            } else {
                result
                    .error_code()
                    .and_then(kitx_standard::error::exit_code_for)
                    .map(i32::from)
                    .unwrap_or(70)
            };
            eprintln!(
                "[discover-invoke] call {} invocationId={} sessionId={} errorCode={}",
                if result.is_success() {
                    "succeeded"
                } else {
                    "failed"
                },
                result.invocation_id,
                result.session_id,
                result.error_code().unwrap_or("-")
            );
            if as_json {
                CliOutcome {
                    exit_code,
                    stdout: format!("{}\n", wire::to_line(&result.to_json())),
                    stderr: String::new(),
                }
            } else if result.is_success() {
                let output = result
                    .output()
                    .cloned()
                    .unwrap_or_else(|| JsonValue::Object(Vec::new()));
                let text =
                    if let Some(message) = output.lookup("message").and_then(JsonValue::as_str) {
                        message.to_string()
                    } else {
                        kitx_standard::json::to_json_string(&output)
                    };
                CliOutcome {
                    exit_code,
                    stdout: format!("{text}\n"),
                    stderr: String::new(),
                }
            } else {
                let error = result.error().cloned().unwrap_or(JsonValue::Null);
                let mut rendered = render_failure(Failure::from_error_json(error), false);
                rendered.exit_code = exit_code;
                rendered
            }
        }
        Err(error) => {
            eprintln!(
                "[discover-invoke] call failed before result: code={} message={}",
                error.code, error.message
            );
            render_failure(Failure::from_error_json(error.to_json()), as_json)
        }
    };
    if let Ok(result) = &call_result {
        if result.is_success() {
            if let Some(out_path) = resource_out.as_deref() {
                match save_downloaded_resource_from_result(
                    &remote,
                    result,
                    &resource_field,
                    out_path,
                    timeout_ms,
                    chunk_size,
                ) {
                    Ok(evidence) => {
                        if as_json {
                            let mut value = result.to_json();
                            if let JsonValue::Object(pairs) = &mut value {
                                pairs.push(("resourceDownload".to_string(), evidence));
                            }
                            outcome = CliOutcome {
                                exit_code: 0,
                                stdout: format!("{}\n", wire::to_line(&value)),
                                stderr: String::new(),
                            };
                        } else {
                            outcome = CliOutcome {
                                exit_code: 0,
                                stdout: format!("{}\n", wire::to_line(&evidence)),
                                stderr: String::new(),
                            };
                        }
                    }
                    Err(failure) => {
                        outcome = render_failure(failure, as_json);
                    }
                }
            }
        }
    }
    network_transport.close();
    runner.stop();
    if let Some(mut refresher) = rev_refresher.take() {
        refresher.stop();
    }
    outcome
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
    let mut trusted_keys: Option<kitx_packages::TrustedKeySet> = None;
    let mut revocation_list: Option<kitx_packages::RevocationList> = None;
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
            "--trusted-keys" => match next_value(args, &mut index, flag) {
                Ok(value) => match kitx_packages::TrustedKeySet::from_file(Path::new(&value)) {
                    Ok(keys) => trusted_keys = Some(keys),
                    Err(error) => return render_failure(Failure::package(error), as_json),
                },
                Err(failure) => return render_failure(failure, as_json),
            },
            "--revocation-list" => match next_value(args, &mut index, flag) {
                Ok(value) => match kitx_packages::RevocationList::from_file(Path::new(&value)) {
                    Ok(list) => revocation_list = Some(list),
                    Err(error) => return render_failure(Failure::package(error), as_json),
                },
                Err(failure) => return render_failure(failure, as_json),
            },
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
        let store = if let Some(keys) = trusted_keys {
            store.with_trusted_keys(keys)
        } else {
            store
        };
        let store = if let Some(list) = revocation_list {
            store.with_revocation_list(list)
        } else {
            store
        };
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

/// m2 SignatureReport → kitx_agent_runtime SignatureFacts 的映射（实现移到 kitx_node::agent，
/// 供 installed 回执与 Wave11 候选 verify_bytes 共用同一张映射表）。
pub fn signature_facts_from_report(
    report: &kitx_packages::SignatureReport,
) -> kitx_node::agent::SignatureFacts {
    kitx_node::agent::signature_facts_from_report(report)
}

/// m2 RevocationReport → kitx_agent_runtime RevocationFacts 的映射（与候选 facts 共用实现）。
pub fn revocation_facts_from_report(
    report: &kitx_packages::RevocationReport,
) -> kitx_node::agent::RevocationFacts {
    kitx_node::agent::revocation_facts_from_report(report)
}

fn merge_package_signature_fact(
    map: &mut BTreeMap<String, kitx_node::agent::SignatureFacts>,
    package_digest: String,
    fact: kitx_node::agent::SignatureFacts,
) {
    use kitx_node::agent::SignatureFacts;
    match map.get(&package_digest).cloned() {
        None => {
            map.insert(package_digest, fact);
        }
        Some(existing) if existing == fact => {}
        Some(_) => {
            map.insert(
                package_digest,
                SignatureFacts::Unknown {
                    reason: "同一 packageDigest 的多个重验签名结论不一致".to_string(),
                },
            );
        }
    }
}

fn merge_package_revocation_fact(
    map: &mut BTreeMap<String, kitx_node::agent::RevocationFacts>,
    package_digest: String,
    fact: kitx_node::agent::RevocationFacts,
) {
    use kitx_node::agent::RevocationFacts;
    match map.get(&package_digest).cloned() {
        None => {
            map.insert(package_digest, fact);
        }
        Some(existing) if existing == fact => {}
        Some(_) => {
            map.insert(
                package_digest,
                RevocationFacts::Unknown {
                    reason: "同一 packageDigest 的多个重验吊销结论不一致".to_string(),
                },
            );
        }
    }
}

/// Wave10：仅在显式 --trusted-keys 非空（signature）或显式 --revocation-list（revocation）时
/// 才构造 facts。没给 key 时绝不消费 receipt 里的 verified；
/// Wave13：来源是 store.reverify_installed 的安装目录重验结果，不是 list() 回执。
/// 重验 Err / receipt_consistent=false → 该 digest 的 signature 与 revocation 都 Unknown。
fn package_baseline_facts_for_agent(
    common: &CommonOptions,
) -> Result<
    (
        Vec<kitx_node::agent::PackageSignatureFact>,
        Vec<kitx_node::agent::PackageRevocationFact>,
    ),
    Failure,
> {
    use kitx_node::agent::{PackageRevocationFact, PackageSignatureFact};
    use kitx_node::agent::{RevocationFacts, SignatureFacts};

    let signature_enabled = common
        .trusted_keys
        .as_ref()
        .map(|keys| !keys.is_empty())
        .unwrap_or(false);
    let revocation_enabled = common.revocation_list.is_some();
    if !signature_enabled && !revocation_enabled {
        return Ok((Vec::new(), Vec::new()));
    }
    let Some(store_root) = headless_options(common).resolved_store_root() else {
        return Ok((Vec::new(), Vec::new()));
    };
    let Some(standard_root) = assembly::locate_standard_root() else {
        return Err(Failure::internal(
            "standard directory not found (set KITX_STANDARD or run from the repository root)"
                .to_string(),
        ));
    };
    let mut store =
        kitx_packages::PackageStore::open(store_root, standard_root).map_err(Failure::package)?;
    if let Some(keys) = common.trusted_keys.as_ref() {
        store = store.with_trusted_keys(keys.clone());
    }
    if let Some(list) = common.revocation_list.as_ref() {
        store = store.with_revocation_list(list.clone());
    }
    let packages = store.list().map_err(Failure::package)?;

    let mut signatures: BTreeMap<String, SignatureFacts> = BTreeMap::new();
    let mut revocations: BTreeMap<String, RevocationFacts> = BTreeMap::new();
    for package in packages {
        // Wave13：不再用 list() 读回执的 package.signature / package.revocation 当事实源；
        // 用 m2 的已安装目录重验 API，以当前 trusted keys + revocation list 重算。
        // Ok(rv) 用 rv.package_digest 为 key；Err 时退回 list 的 digest 记 Unknown（不读 receipt）。
        let (digest, signature, revocation) = match store.reverify_installed(&package) {
            Ok(reverified) if reverified.receipt_consistent => (
                reverified.package_digest.clone(),
                signature_facts_from_report(&reverified.signature),
                revocation_facts_from_report(&reverified.revocation),
            ),
            Ok(reverified) => {
                let issues = if reverified.receipt_issues.is_empty() {
                    "安装回执与重验报告不一致".to_string()
                } else {
                    format!(
                        "安装回执与重验报告不一致：{}",
                        reverified.receipt_issues.join("；")
                    )
                };
                (
                    reverified.package_digest.clone(),
                    SignatureFacts::Unknown {
                        reason: format!("重验安装目录发现不一致回执：{issues}"),
                    },
                    RevocationFacts::Unknown {
                        reason: format!("重验安装目录发现不一致回执：{issues}"),
                    },
                )
            }
            Err(error) => {
                let reason = format!("已安装包重验失败（{}）：{}", error.code, error.message);
                (
                    package.package_digest.clone(),
                    SignatureFacts::Unknown {
                        reason: reason.clone(),
                    },
                    RevocationFacts::Unknown { reason },
                )
            }
        };
        if signature_enabled {
            merge_package_signature_fact(&mut signatures, digest.clone(), signature);
        }
        merge_package_revocation_fact(&mut revocations, digest, revocation);
    }
    Ok((
        signatures
            .into_iter()
            .map(|(package_digest, signature)| PackageSignatureFact {
                package_digest,
                signature,
            })
            .collect(),
        revocations
            .into_iter()
            .map(|(package_digest, revocation)| PackageRevocationFact {
                package_digest,
                revocation,
            })
            .collect(),
    ))
}

/// Wave11：显式 --candidate-package 的验证/安装 store（trust keys + revocation list）。
/// 默认 SignaturePolicy=AllowUnsigned 以保留 candidate 的真实 Invalid 报告给 baseline 判 Fail；
/// NodeHostBridge 在真正安装时克隆它并强制 RequireSignature。
fn candidate_package_store_for_agent(
    common: &CommonOptions,
) -> Result<Option<kitx_packages::PackageStore>, Failure> {
    if common.candidate_packages.is_empty() {
        return Ok(None);
    }
    let Some(store_root) = headless_options(common).resolved_store_root() else {
        return Err(Failure::invalid_argument(
            "--candidate-package 需要 --store 或 --state-dir（安装目标 store 必须明确）"
                .to_string(),
        ));
    };
    let Some(standard_root) = assembly::locate_standard_root() else {
        return Err(Failure::internal(
            "standard directory not found (set KITX_STANDARD or run from the repository root)"
                .to_string(),
        ));
    };
    let mut store =
        kitx_packages::PackageStore::open(store_root, standard_root).map_err(Failure::package)?;
    if let Some(keys) = common.trusted_keys.as_ref() {
        store = store.with_trusted_keys(keys.clone());
    }
    if let Some(list) = common.revocation_list.as_ref() {
        store = store.with_revocation_list(list.clone());
    }
    Ok(Some(store))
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

/// 解析 discovery 的 socket 地址参数；失败返回带 flag 名的 invalid_argument（exit 2）。
fn parse_discovery_socket_addr(flag: &str, text: &str) -> Result<std::net::SocketAddr, CliOutcome> {
    text.parse::<std::net::SocketAddr>().map_err(|_| {
        CliOutcome::error(
            2,
            format!("error [invalid_argument]: {flag} 不是合法 socket 地址：{text}\n"),
        )
    })
}

/// 与 kitx node 共用：--revocations-url / --revocations-token / --tls-ca / --tls-webpki-roots
/// → HttpRevocationSource。None 表示没有配置吊销源（调用方必须对 identity-file fail-closed，不得悄悄 local-fresh）。
fn revocation_source_from_flags(
    url: Option<&str>,
    token: Option<&str>,
    tls_ca: Option<&Path>,
    webpki_roots: bool,
) -> Result<Option<std::sync::Arc<dyn crate::revocation::RevocationSource>>, CliOutcome> {
    let Some(url) = url else {
        return Ok(None);
    };
    let mut source =
        crate::revocation::HttpRevocationSource::new(url.to_string(), token.map(str::to_string));
    if let Some(ca_path) = tls_ca {
        match kitx_account::TlsClientConfig::from_ca_pem_file(ca_path) {
            Ok(tls) => source = source.with_tls(tls),
            Err(error) => {
                return Err(CliOutcome::error(
                    2,
                    format!("error [invalid_argument]: --tls-ca: {}\n", error.message),
                ))
            }
        }
    }
    if webpki_roots {
        match kitx_account::TlsClientConfig::with_webpki_roots() {
            Ok(tls) => source = source.with_tls(tls),
            Err(error) => {
                return Err(CliOutcome::error(
                    2,
                    format!(
                        "error [invalid_argument]: --tls-webpki-roots: {}\n",
                        error.message
                    ),
                ))
            }
        }
    }
    Ok(Some(
        std::sync::Arc::new(source) as std::sync::Arc<dyn crate::revocation::RevocationSource>
    ))
}

fn run_node(args: &[String]) -> CliOutcome {
    let mut common = CommonOptions::default();
    let mut listen: Option<String> = None;
    let mut account_state: Option<PathBuf> = None;
    let mut identity_file: Option<PathBuf> = None;
    let mut peer_policy: Option<String> = None;
    let mut revocations_url: Option<String> = None;
    let mut revocations_token: Option<String> = None;
    let mut revocations_interval_ms: Option<u64> = None;
    let mut revocations_tls_ca: Option<PathBuf> = None;
    let mut revocations_webpki_roots = false;
    let mut operator_grant_files: Vec<PathBuf> = Vec::new();
    let mut listen_e2e_grant_peers: Vec<(String, String)> = Vec::new();
    let mut listen_e2e_resource: Option<String> = None;
    let mut discover = false;
    let mut discover_bind: Option<String> = None;
    let mut discover_peer_texts: Vec<String> = Vec::new();
    let mut discover_group_text: Option<String> = None;
    let mut discover_interval_ms: u64 =
        kitx_network::discovery::runner::DEFAULT_ANNOUNCE_INTERVAL_MS;
    let mut discover_ttl_ms: i64 = kitx_network::discovery::runner::DEFAULT_TABLE_TTL_MS;
    let mut index = 0usize;
    while index < args.len() {
        let flag = args[index].as_str();
        match flag {
            "--stdio" => index += 1,
            "--listen" => match next_value(args, &mut index, flag) {
                Ok(value) => listen = Some(value),
                Err(failure) => return render_failure(failure, false),
            },
            // 可选：显式 --account-state 才加载 AccountReplica → devices.list 数据源（缺省不读任何状态）。
            "--account-state" => match next_value(args, &mut index, flag) {
                Ok(value) => account_state = Some(PathBuf::from(value)),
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
            "--operator-grant-file" => match next_value(args, &mut index, flag) {
                Ok(value) => operator_grant_files.push(PathBuf::from(value)),
                Err(failure) => return render_failure(failure, false),
            },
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
            "--discover" => {
                discover = true;
                index += 1;
            }
            "--discover-bind" => match next_value(args, &mut index, flag) {
                Ok(value) => discover_bind = Some(value),
                Err(failure) => return render_failure(failure, false),
            },
            "--discover-peer" => match next_value(args, &mut index, flag) {
                Ok(value) => discover_peer_texts.push(value),
                Err(failure) => return render_failure(failure, false),
            },
            "--discover-group" => match next_value(args, &mut index, flag) {
                Ok(value) => discover_group_text = Some(value),
                Err(failure) => return render_failure(failure, false),
            },
            "--discover-interval-ms" => match next_value(args, &mut index, flag) {
                Ok(value) => match value.parse::<u64>() {
                    Ok(parsed) if parsed > 0 => discover_interval_ms = parsed,
                    _ => {
                        return CliOutcome::error(
                            2,
                            "error [invalid_argument]: --discover-interval-ms 必须是正整数\n",
                        )
                    }
                },
                Err(failure) => return render_failure(failure, false),
            },
            "--discover-ttl-ms" => match next_value(args, &mut index, flag) {
                Ok(value) => match value.parse::<i64>() {
                    Ok(parsed) if parsed > 0 => discover_ttl_ms = parsed,
                    _ => {
                        return CliOutcome::error(
                            2,
                            "error [invalid_argument]: --discover-ttl-ms 必须是正整数\n",
                        )
                    }
                },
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
    // M3 live：UDP 自发现选项校验（只有显式 --discover 才启动发现线程；不改既有 --listen/--stdio 语义）。
    if common.with_simulated_camera && listen.is_none() {
        return CliOutcome::error(
            2,
            "error [invalid_argument]: --with-simulated-camera 需要同时给出 --listen <addr>\n",
        );
    }
    if discover && listen.is_none() {
        return CliOutcome::error(
            2,
            "error [invalid_argument]: --discover 需要同时给出 --listen <addr>（Announce 里通告的是监听端点）\n",
        );
    }
    let discover_bind_addr: Option<std::net::SocketAddr> = match discover_bind.as_deref() {
        Some(text) => match parse_discovery_socket_addr("--discover-bind", text) {
            Ok(addr) => Some(addr),
            Err(outcome) => return outcome,
        },
        None => None,
    };
    let mut discover_peer_addrs: Vec<std::net::SocketAddr> =
        Vec::with_capacity(discover_peer_texts.len());
    for text in &discover_peer_texts {
        match parse_discovery_socket_addr("--discover-peer", text) {
            Ok(addr) => discover_peer_addrs.push(addr),
            Err(outcome) => return outcome,
        }
    }
    let discover_group_addr: Option<std::net::SocketAddr> = match discover_group_text.as_deref() {
        Some(text) => {
            let addr = match parse_discovery_socket_addr("--discover-group", text) {
                Ok(addr) => addr,
                Err(outcome) => return outcome,
            };
            if !addr.is_ipv4() {
                return CliOutcome::error(
                    2,
                    format!(
                        "error [invalid_argument]: --discover-group 需要 IPv4 的 ip:port：{text}\n"
                    ),
                );
            }
            Some(addr)
        }
        None => None,
    };
    let mut options = headless_options(&common);
    options.operator_grant_files = operator_grant_files;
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
    if let Some(path) = &account_state {
        let replica = match kitx_node::ReplicaAccountResolver::load_replica(path) {
            Ok(replica) => replica,
            Err(error) => {
                return CliOutcome::error(
                    2,
                    format!(
                        "error [invalid_argument]: --account-state: {}\n",
                        error.message
                    ),
                );
            }
        };
        node.set_account_resolver(Arc::new(kitx_node::ReplicaAccountResolver::new(replica)));
    }
    if let Err(error) = node.start() {
        return CliOutcome::error(70, format!("[kitx-cli] node unavailable: {error}\n"));
    }

    // M3：可选 TCP 监听入口（KSH-1 握手 → NetworkTransport → 同一个 RemoteService）。
    let mut listener: Option<kitx_node::NodeListener> = None;
    let mut rev_refresher: Option<crate::revocation::RevocationRefresher> = None;
    let mut discovery_runner: Option<kitx_network::discovery::runner::DiscoveryRunner> = None;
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
        let revocations_source = match revocation_source_from_flags(
            revocations_url.as_deref(),
            revocations_token.as_deref(),
            revocations_tls_ca.as_deref(),
            revocations_webpki_roots,
        ) {
            Ok(source) => source,
            Err(outcome) => return outcome,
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
        let listener_resources = std::sync::Arc::clone(&assembled.remote_resources);
        // 仅显式 --with-simulated-camera：test-only SimulatedCamera（kitx.camera.capture@1）。
        // 必须与 RemoteService 共享同一 ResourceBytes，capture 发布的 ResourceRef 才能被下载。
        if options.with_simulated_camera {
            match kitx_remote::install_simulated_camera_for_node(
                &assembled.kernel,
                std::sync::Arc::clone(&listener_resources),
                &node_id,
                now_unix_ms(),
            ) {
                Ok(install) => eprintln!("[kitx-cli] {}", install.to_line()),
                Err(error) => {
                    return CliOutcome::error(
                        70,
                        format!(
                            "[kitx-cli] sim camera: {} ({})\n",
                            error.message,
                            error.code.as_str()
                        ),
                    )
                }
            }
        }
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
        let network_crypto: std::sync::Arc<dyn kitx_network::CryptoSuite> =
            std::sync::Arc::new(kitx_network::crypto::software::SoftwareCrypto::new());
        let network_clock: std::sync::Arc<dyn kitx_network::Clock> =
            std::sync::Arc::new(kitx_network::SystemClock);
        match kitx_node::NodeListener::start(
            config,
            service,
            provider.clone(),
            network_crypto.clone(),
            network_clock.clone(),
        ) {
            Ok(started) => {
                eprintln!("[kitx-cli] listener bound on {}", started.local_addr());
                let listener_local_addr = started.local_addr();
                listener = Some(started);
                // M3 live：可选 UDP 自发现线程（真实 UdpDiscoverySocket + DiscoveryService；
                // 通告的 endpoint 就是上面这个监听地址）。事件打到 stderr，stdout 协议不变。
                if discover {
                    let mut discovery_config =
                        kitx_network::discovery::runner::DiscoveryRunnerConfig::default();
                    // R10P2-03：不再无条件绑 0.0.0.0。未显式 --discover-bind 时跟随 listener 的 IP：
                    // loopback listener → 127.0.0.1:0；非 loopback → 0.0.0.0:0 并在下面打 warning。
                    let bind_addr = match discover_bind_addr {
                        Some(addr) => addr,
                        None => {
                            let ip = if listener_local_addr.ip().is_loopback() {
                                std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)
                            } else {
                                std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED)
                            };
                            std::net::SocketAddr::new(ip, 0)
                        }
                    };
                    if !bind_addr.ip().is_loopback() {
                        eprintln!(
                            "[discovery] warning: UDP discovery bind {} is not loopback; announcements (nodeId + listener endpoint only, no account info) are visible to reachable networks; use --discover-bind 127.0.0.1:<port> for local-only",
                            bind_addr
                        );
                    }
                    discovery_config.bind_addr = bind_addr;
                    discovery_config.advertised_endpoints = vec![listener_local_addr];
                    discovery_config.bootstrap_peers = discover_peer_addrs.clone();
                    discovery_config.multicast_group = discover_group_addr;
                    discovery_config.announce_interval_ms = discover_interval_ms;
                    discovery_config.table_ttl_ms = discover_ttl_ms;
                    match kitx_network::discovery::runner::spawn_discovery_runner(
                        discovery_config,
                        network_crypto.clone(),
                        provider.clone(),
                        network_clock.clone(),
                        Box::new(|notice| eprintln!("{}", notice.to_line())),
                    ) {
                        Ok(runner) => {
                            // 只读视图注入同一个 Node：`discovery.list` 读 DiscoveryRunner::snapshot()；
                            // runner 仍由本函数持有，serve_stdio 返回后按原顺序 stop。
                            node.set_discovery_source(std::sync::Arc::new(runner.view()));
                            discovery_runner = Some(runner);
                        }
                        Err(error) => {
                            return CliOutcome::error(
                                70,
                                format!("[kitx-cli] discovery failed: {error}\n"),
                            )
                        }
                    }
                }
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
    if let Some(mut runner) = discovery_runner.take() {
        runner.stop();
    }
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
            "error [invalid_argument]: 用法 kitx account show|devices|changes|pending|submit|rename|sync|init [选项]\n",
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
    let mut state_dir: Option<PathBuf> = None;
    let mut identity_file: Option<PathBuf> = None;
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
            "--state-dir" => match next_value(args, &mut index, flag) {
                Ok(value) => state_dir = Some(PathBuf::from(value)),
                Err(failure) => return render_failure(failure, as_json),
            },
            "--identity-file" => match next_value(args, &mut index, flag) {
                Ok(value) => identity_file = Some(PathBuf::from(value)),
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
    // WP5：状态文件位置。优先级：--state > KITX_ACCOUNT_STATE > --state-dir / KITX_ACCOUNT_STATE_DIR 下的 account/state.json。
    let state = state.or_else(|| {
        state_dir
            .or_else(|| {
                std::env::var("KITX_ACCOUNT_STATE_DIR")
                    .ok()
                    .filter(|value| !value.is_empty())
                    .map(PathBuf::from)
            })
            .map(|directory| directory.join("account").join("state.json"))
    });

    let result = (|| -> Result<JsonValue, Failure> {
        if sub == "init" {
            let Some(state_path) = state else {
                return Err(Failure::invalid_argument(
                    "kitx account init 需要 --state <file> / --state-dir <dir>（或 KITX_ACCOUNT_STATE / KITX_ACCOUNT_STATE_DIR）",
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
            if let Some(parent) = state_path
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
            {
                std::fs::create_dir_all(parent).map_err(|error| {
                    Failure::invalid_argument(format!(
                        "cannot create account state directory {}: {error}",
                        parent.display()
                    ))
                })?;
            }
            kitx_node::ReplicaAccountResolver::save_replica(&state_path, &replica)
                .map_err(|error| Failure::from_wire(&error))?;
            return Ok(wire::object(vec![
                ("state", wire::string(&state_path.to_string_lossy())),
                ("created", wire::boolean(true)),
            ]));
        }

        let Some(state_path) = state else {
            return Err(Failure::invalid_argument(
                "kitx account 需要 --state <file>（或 KITX_ACCOUNT_STATE）或 --state-dir <dir>（或 KITX_ACCOUNT_STATE_DIR）",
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
            "pending" => kitx_node::ReplicaAccountResolver::new(replica)
                .pending_operations_json()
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
            "rename" => {
                let Some(display_name) = positionals.first() else {
                    return Err(Failure::invalid_argument(
                        "用法：kitx account rename <displayName> --state <file> --identity-file <identity.json>",
                    ));
                };
                let Some(identity_path) = identity_file else {
                    return Err(Failure::invalid_argument(
                        "kitx account rename 需要 --identity-file <identity.json>（同 node --identity-file 格式；含 keyMaterial）",
                    ));
                };
                let signer = crate::identity::load_account_operation_signer(&identity_path)
                    .map_err(Failure::invalid_argument)?;
                if signer.issuer_id != replica.scope().issuer_id
                    || signer.account_id != replica.scope().account_id
                {
                    return Err(Failure::invalid_argument(format!(
                        "identity file scope {}/{} does not match account state scope {}/{}",
                        signer.issuer_id,
                        signer.account_id,
                        replica.scope().issuer_id,
                        replica.scope().account_id
                    )));
                }
                if signer.node_id != replica.node_id() {
                    return Err(Failure::invalid_argument(format!(
                        "identity file nodeId {} does not match account state nodeId {}",
                        signer.node_id,
                        replica.node_id()
                    )));
                }
                let target = signer.node_id.clone();
                let payload = wire::object(vec![("name", wire::string(display_name))]);
                kitx_node::ReplicaAccountResolver::new(replica)
                    .with_persist_path(state_path.to_string_lossy().to_string())
                    .submit_local_operation("Device.Rename", &target, payload, move |envelope| {
                        signer.sign_operation(envelope).unwrap_or_else(|error| {
                            panic!("kitx account rename: cannot sign Device.Rename: {error}")
                        })
                    })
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

// ---------------------------------------------------------------------------
// kitx agent run：AgentRuntime -> Node 最小真实接线
// ---------------------------------------------------------------------------

fn run_agent_command(args: &[String]) -> CliOutcome {
    let Some(subcommand) = args.first() else {
        return CliOutcome::error(2, "error [invalid_argument]: 缺少 agent 子命令（run）\n");
    };
    match subcommand.as_str() {
        "run" => run_agent_run(&args[1..]),
        "--help" | "-h" => CliOutcome::help(),
        other => CliOutcome::error(
            2,
            format!("error [invalid_argument]: 未知 agent 子命令：{other}（run）\n"),
        ),
    }
}

fn run_agent_run(args: &[String]) -> CliOutcome {
    let mut common = CommonOptions::default();
    let mut goal: Option<String> = None;
    let mut goal_id: Option<String> = None;
    let mut trace_id: Option<String> = None;
    let mut agent_session: Option<String> = None;
    let mut script_path: Option<String> = None;
    let mut approve_actions: Vec<String> = Vec::new();
    // 第四波逐卡审批：--approve-action 仅声明允许被询问的 ActionClass（opt-in gate）；
    // 真正批准必须另给 exact approvalId（--approve-approval）或交互逐卡同意。
    let mut approve_approvals: Vec<String> = Vec::new();
    let mut approval_interactive = false;
    let mut trace_out: Option<String> = None;
    // AI-G2：仅 kitx agent run 的显式 gateway model opt-in；全部缺省 None 时仍 scripted。
    let mut gateway_base_url: Option<String> = None;
    let mut gateway_model_id: Option<String> = None;
    let mut gateway_provider_id: Option<String> = None;
    let mut gateway_api_key_env: Option<String> = None;
    let mut gateway_timeout_ms: Option<u64> = None;
    let mut policy = kitx_node::agent::AutonomyPolicy::default();
    let mut index = 0usize;
    let mut as_json = args.iter().any(|flag| flag == "--json");
    while index < args.len() {
        let flag = args[index].as_str();
        match flag {
            "--help" | "-h" => return CliOutcome::help(),
            "--goal" => match next_value(args, &mut index, flag) {
                Ok(value) => goal = Some(value),
                Err(failure) => return render_failure(failure, as_json),
            },
            "--goal-id" => match next_value(args, &mut index, flag) {
                Ok(value) => goal_id = Some(value),
                Err(failure) => return render_failure(failure, as_json),
            },
            "--trace-id" => match next_value(args, &mut index, flag) {
                Ok(value) => trace_id = Some(value),
                Err(failure) => return render_failure(failure, as_json),
            },
            "--agent-session" => match next_value(args, &mut index, flag) {
                Ok(value) => agent_session = Some(value),
                Err(failure) => return render_failure(failure, as_json),
            },
            "--gateway-base-url" => match next_value(args, &mut index, flag) {
                Ok(value) => gateway_base_url = Some(value),
                Err(failure) => return render_failure(failure, as_json),
            },
            "--gateway-model" => match next_value(args, &mut index, flag) {
                Ok(value) => gateway_model_id = Some(value),
                Err(failure) => return render_failure(failure, as_json),
            },
            "--gateway-provider-id" => match next_value(args, &mut index, flag) {
                Ok(value) => gateway_provider_id = Some(value),
                Err(failure) => return render_failure(failure, as_json),
            },
            "--gateway-api-key-env" => match next_value(args, &mut index, flag) {
                Ok(value) => gateway_api_key_env = Some(value),
                Err(failure) => return render_failure(failure, as_json),
            },
            "--gateway-timeout-ms" => match next_value(args, &mut index, flag) {
                Ok(value) => match value.parse::<u64>() {
                    Ok(parsed) if parsed > 0 => gateway_timeout_ms = Some(parsed),
                    _ => {
                        return render_failure(
                            Failure::invalid_argument(
                                "--gateway-timeout-ms 必须是正整数（单位毫秒）",
                            ),
                            as_json,
                        )
                    }
                },
                Err(failure) => return render_failure(failure, as_json),
            },
            "--script" => match next_value(args, &mut index, flag) {
                Ok(value) => script_path = Some(value),
                Err(failure) => return render_failure(failure, as_json),
            },
            "--approve-action" => match next_value(args, &mut index, flag) {
                Ok(value) => match kitx_node::agent::ActionClass::parse(&value) {
                    Some(class) => approve_actions.push(class.as_str().to_string()),
                    None => {
                        return render_failure(
                            Failure::invalid_argument(format!(
                                "未知的 --approve-action：{value}（read_only_tool / side_effect_tool / provider_install / grant_request / workflow_save）"
                            )),
                            as_json,
                        )
                    }
                },
                Err(failure) => return render_failure(failure, as_json),
            },
            "--approve-approval" => match next_value(args, &mut index, flag) {
                Ok(value) => approve_approvals.push(value),
                Err(failure) => return render_failure(failure, as_json),
            },
            "--approval-interactive" => {
                approval_interactive = true;
                index += 1;
            }
            "--trace-out" => match next_value(args, &mut index, flag) {
                Ok(value) => trace_out = Some(value),
                Err(failure) => return render_failure(failure, as_json),
            },
            "--autonomy" => match next_value(args, &mut index, flag) {
                Ok(value) => {
                    let Some((class_text, level_text)) = value.split_once('=') else {
                        return render_failure(
                            Failure::invalid_argument(
                                "--autonomy 形状必须是 <class>=<forbidden|ask|model_decides>",
                            ),
                            as_json,
                        );
                    };
                    let Some(class) = kitx_node::agent::ActionClass::parse(class_text) else {
                        return render_failure(
                            Failure::invalid_argument(format!(
                                "未知的 --autonomy action class：{class_text}"
                            )),
                            as_json,
                        );
                    };
                    let Some(level) = kitx_node::agent::AutonomyLevel::parse(level_text) else {
                        return render_failure(
                            Failure::invalid_argument(format!(
                                "未知的 --autonomy level：{level_text}"
                            )),
                            as_json,
                        );
                    };
                    policy.set_level(class, level);
                }
                Err(failure) => return render_failure(failure, as_json),
            },
            _ => match consume_common_flag(&mut common, args, &mut index) {
                Ok(true) => as_json = common.json,
                Ok(false) => {
                    return render_failure(
                        Failure::invalid_argument(format!("未知选项：{flag}")),
                        as_json,
                    )
                }
                Err(failure) => return render_failure(failure, as_json),
            },
        }
    }

    let result = (|| -> Result<kitx_node::agent::AgentRunReport, Failure> {
        if common.ipc.is_some() {
            return Err(Failure::invalid_argument(
                "agent run 仅支持进程内 Node（不支持 --ipc）",
            ));
        }
        let Some(goal) = goal else {
            return Err(Failure::invalid_argument(
                "缺少 --goal；用法为 kitx agent run --goal <text> --identity <label> [--approve-action <class> --approve-approval <id>] [--json]",
            ));
        };
        let Some(identity) = common.identity.clone() else {
            return Err(Failure::invalid_argument(
                "agent run 需要 --identity <label>（宿主测试身份 Grant）；不预置身份不会授权任何能力",
            ));
        };
        let session_id = agent_session.unwrap_or_else(|| format!("as-kitx-test-{identity}"));
        let script = match &script_path {
            Some(path) => {
                let text = std::fs::read_to_string(path).map_err(|error| {
                    Failure::invalid_argument(format!("无法读取 agent 脚本 {path:?}：{error}"))
                })?;
                let value = kitx_standard::json::parse_json(&text).map_err(|error| {
                    Failure::invalid_argument(format!("agent 脚本不是合法 JSON：{error}"))
                })?;
                match value {
                    JsonValue::Array(items) => items,
                    _ => {
                        return Err(Failure::invalid_argument(
                            "agent 脚本必须是 ModelDecision 对象的 JSON 数组",
                        ))
                    }
                }
            }
            None => Vec::new(),
        };
        let trace_id = trace_id.unwrap_or_else(|| "agent-trace-1".to_string());
        let goal_id = goal_id.unwrap_or_else(|| "agent-goal-1".to_string());
        // AI-G2：只有 --gateway-base-url 与 --gateway-model 同时显式给出才启用真实 OpenAI-compatible
        // 决策模型；二者都不给时 gateway_model=None（默认 ScriptedGatewayModel，不读网络）。
        // api key 永远不从 CLI 读：--gateway-api-key-env 只是 env 名（默认 KITX_OPENAI_API_KEY；空串关闭）。
        let gateway_model = match (gateway_base_url, gateway_model_id) {
            (None, None) => {
                if gateway_provider_id.is_some()
                    || gateway_api_key_env.is_some()
                    || gateway_timeout_ms.is_some()
                {
                    return Err(Failure::invalid_argument(
                        "--gateway-provider-id/--gateway-api-key-env/--gateway-timeout-ms 需要同时给出 --gateway-base-url 与 --gateway-model",
                    ));
                }
                None
            }
            (Some(base_url), Some(model_id)) => {
                let mut config = kitx_node::agent::GatewayDecisionModelConfig::new(base_url, model_id);
                if let Some(provider_id) = gateway_provider_id {
                    config = config.with_provider_id(provider_id);
                }
                if let Some(api_key_env) = gateway_api_key_env {
                    config = config.with_api_key_env(api_key_env);
                }
                if let Some(timeout_ms) = gateway_timeout_ms {
                    config = config.with_timeout_ms(timeout_ms);
                }
                config.validate().map_err(Failure::invalid_argument)?;
                Some(config)
            }
            _ => {
                return Err(Failure::invalid_argument(
                    "--gateway-base-url 与 --gateway-model 必须同时显式给出（真实模型 opt-in）或都不给（默认 scripted）",
                ))
            }
        };
        let gateway_model_for_run = gateway_model.clone();
        if gateway_model_for_run.is_some() && !script.is_empty() {
            return Err(Failure::from_wire(&WireError::from_code(
                "agent.script_invalid",
                "真实 gateway 模型模式不接受 script；必须显式 opt-in 并留空",
            )));
        }
        common.gateway_model = gateway_model;
        // 只有这一条 CLI 命令会设置它：assembly 为 agent_session 预置与 --identity 同范围的
        // 宿主测试 Grant（subject = agent_session + on_behalf_of 用户；issuer 是测试身份）。
        common.agent_session = Some(session_id.clone());
        // 第四波：context.runId 用 agent trace id；同时安装上下文匹配的 GovernanceApproval handler。
        common.approval_run_id = Some(trace_id.clone());
        let approval_recorder = Arc::new(kitx_node::approval::RuntimeApprovalRecorder::new());
        common.approval_recorder = Some(Arc::clone(&approval_recorder));
        let (session, provider_runtime, governance) = Session::open_with_provider_runtime(&common)?;
        let (kernel, principal_json) = match &session {
            Session::Embedded(node) => (node.kernel().clone(), node.principal_json().clone()),
            Session::Ipc(_) => {
                return Err(Failure::invalid_argument(
                    "agent run 仅支持进程内 Node（不支持 --ipc）",
                ))
            }
        };
        // BaselineGuard 的真实事实来源：本次会话已注册 Provider 的 manifest（platform/来源/packageDigest）。
        let provider_manifests: Vec<JsonValue> = provider_runtime
            .as_ref()
            .map(|runtime| {
                runtime
                    .providers()
                    .iter()
                    .map(|provider| provider.manifest().document().clone())
                    .collect()
            })
            .unwrap_or_default();
        if provider_manifests.is_empty() {
            eprintln!(
                "[kitx-agent] 警告：本次未取得任何已注册 Provider manifest；BaselineGuard 没有真实 facts，工具动作将按 Unknown 阻断"
            );
        }
        // Wave10：只有显式 --trusted-keys 非空才从 PackageStore 的安装回执构造签名事实。
        let (package_signatures, package_revocations) = package_baseline_facts_for_agent(&common)?;
        // Wave11：用户显式给出的本地候选路径（可多次）与候选验证 store。
        let candidate_store = candidate_package_store_for_agent(&common)?;
        let candidate_packages = common.candidate_packages.clone();
        let user_principal =
            kitx_kernel::Principal::from_json(&principal_json).map_err(|error| {
                Failure::internal(format!(
                    "Node default principal 不是合法 kernel principal：{}",
                    error.message()
                ))
            })?;
        // Wave12：与 Kernel 的 GovernanceAuthorizer 共享同一个 GrantStore；issuer 是用户/宿主
        // 的默认 principal（从 node default principal 的 kernel 形态转换，不是 AgentSession）。
        let grant_store = governance
            .as_ref()
            .map(|authorizer| Arc::clone(authorizer.store()));
        let grant_issuer = Some(kitx_governance::kernel_adapter::principal_from_kernel(
            &user_principal,
        ));
        let agent_principal =
            kitx_kernel::Principal::agent_session(session_id).with_on_behalf_of(user_principal);
        let allowed_actions = approve_actions.clone();
        let allowed_approval_ids = approve_approvals.clone();
        let interactive = approval_interactive;
        let mut decide = move |card: &JsonValue| -> kitx_node::agent::AgentApprovalChoice {
            // 审批卡始终展示到 stderr；不复制 input 原文（只给 inputDigest + 结构摘要）。
            let card_text = format_agent_approval_card(card);
            {
                let mut err = io::stderr();
                let _ = err.write_all(card_text.as_bytes());
                let _ = err.flush();
            }
            let approval_id = card
                .lookup("approvalId")
                .and_then(JsonValue::as_str)
                .unwrap_or("");
            let class = card
                .lookup("action")
                .and_then(|action| action.lookup("class"))
                .and_then(JsonValue::as_str)
                .unwrap_or("");
            // --approve-action 是 opt-in gate：未声明的 ActionClass 不询问、直接拒绝。
            if !allowed_actions.iter().any(|allowed| allowed == class) {
                return kitx_node::agent::AgentApprovalChoice::Deny;
            }
            // 真正的逐卡批准必须匹配 exact approvalId（不是 class/capability 级批准）。
            if allowed_approval_ids
                .iter()
                .any(|allowed| allowed == approval_id)
            {
                return kitx_node::agent::AgentApprovalChoice::ApproveOnce;
            }
            if interactive {
                let mut err = io::stderr();
                let _ = write!(err, "approve approvalId={approval_id}? [y/N]: ");
                let _ = err.flush();
                let mut line = String::new();
                return match io::stdin().read_line(&mut line) {
                    Ok(0) | Err(_) => kitx_node::agent::AgentApprovalChoice::Deny,
                    Ok(_) => {
                        let answer = line.trim().to_ascii_lowercase();
                        if answer == "y" || answer == "yes" {
                            kitx_node::agent::AgentApprovalChoice::ApproveOnce
                        } else {
                            kitx_node::agent::AgentApprovalChoice::Deny
                        }
                    }
                };
            }
            kitx_node::agent::AgentApprovalChoice::Deny
        };
        let options = kitx_node::agent::AgentRunOptions {
            goal,
            goal_id,
            trace_id,
            principal: agent_principal,
            script,
            include_test_only: common.with_scenario_providers,
            policy,
            limits: kitx_node::agent::RunLimits::default(),
            approval_recorder: Some(Arc::clone(&approval_recorder)),
            trace_out: trace_out.map(PathBuf::from),
            provider_manifests,
            package_signatures,
            package_revocations,
            candidate_packages,
            candidate_store,
            grant_store,
            grant_issuer,
        };
        // AI-G2：kitx agent run 直接调 runtime，不经过 AgentRunHost；真实 gateway 模式必须显式调
        // run_agent_with_gateway_model（否则 gateway flags 会被静默忽略仍跑 scripted）。
        let report = match gateway_model_for_run {
            Some(config) => kitx_node::agent::run_agent_with_gateway_model(
                &kernel,
                options,
                &mut decide,
                config,
            ),
            None => kitx_node::agent::run_agent(&kernel, options, &mut decide),
        }
        .map_err(|error| {
            if error.code == "invalid_argument" {
                Failure::invalid_argument(error.message)
            } else {
                Failure::internal(error.message)
            }
        })?;
        session.close();
        Ok(report)
    })();

    match result {
        Ok(report) => {
            if as_json {
                CliOutcome {
                    exit_code: report.exit_code,
                    stdout: format!("{}\n", wire::to_line(&report.payload)),
                    stderr: String::new(),
                }
            } else {
                CliOutcome {
                    exit_code: report.exit_code,
                    stdout: render_agent_run(&report.payload),
                    stderr: String::new(),
                }
            }
        }
        Err(failure) => render_failure(failure, as_json),
    }
}

/// 把 agent 审批卡 JSON 渲染为人读文本（stderr）：只显示 inputDigest 与结构摘要，不复制原文。
fn format_agent_approval_card(card: &JsonValue) -> String {
    let text = |field: &str| -> String {
        card.lookup(field)
            .and_then(JsonValue::as_str)
            .unwrap_or("-")
            .to_string()
    };
    let action = card.lookup("action").cloned().unwrap_or(JsonValue::Null);
    let mut output = format!(
        "[kitx-agent] approval required: approvalId={} class={} summary={}\n",
        text("approvalId"),
        action
            .lookup("class")
            .and_then(JsonValue::as_str)
            .unwrap_or("-"),
        action
            .lookup("summary")
            .and_then(JsonValue::as_str)
            .unwrap_or("-")
    );
    output.push_str(&format!("  reason: {}\n", text("reason")));
    if let Some(capability) = action.lookup("capability") {
        let id = capability
            .lookup("id")
            .and_then(JsonValue::as_str)
            .unwrap_or("-");
        let major = capability
            .lookup("major")
            .and_then(JsonValue::as_integer)
            .unwrap_or(0);
        output.push_str(&format!("  capability: {id}@{major}\n"));
    }
    for field in ["node", "provider"] {
        if let Some(value) = action.lookup(field).and_then(JsonValue::as_str) {
            output.push_str(&format!("  {field}: {value}\n"));
        }
    }
    let list = |value: Option<&JsonValue>| -> String {
        value
            .and_then(JsonValue::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(JsonValue::as_str)
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default()
    };
    if let Some(install) = action.lookup("install") {
        let field = |name: &str| {
            install
                .lookup(name)
                .and_then(JsonValue::as_str)
                .unwrap_or("-")
        };
        output.push_str(&format!(
            "  install: providerId={} version={} packageDigest={} reason={}\n",
            field("providerId"),
            field("version"),
            field("packageDigest"),
            field("reason")
        ));
    }
    if let Some(grant) = action.lookup("grant") {
        output.push_str(&format!(
            "  grant: capabilities=[{}] resources=[{}] reason={}\n",
            list(grant.lookup("capabilities")),
            list(grant.lookup("resources")),
            grant
                .lookup("reason")
                .and_then(JsonValue::as_str)
                .unwrap_or("-")
        ));
        output.push_str(&format!(
            "  grantPolicy: one-time only; expires {} minutes after user approval (expiresAtMs set by host; no session/always reuse)\n",
            kitx_node::agent::AGENT_GRANT_TTL_MS / 60_000
        ));
        let wildcard_values = |field: &str| -> Vec<String> {
            grant
                .lookup(field)
                .and_then(JsonValue::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(JsonValue::as_str)
                        .filter(|value| value.contains('*'))
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default()
        };
        let wildcard_caps = wildcard_values("capabilities");
        let wildcard_resources = wildcard_values("resources");
        if !wildcard_caps.is_empty() || !wildcard_resources.is_empty() {
            output.push_str(&format!(
                "  !!! WARNING: wildcard grant scope requested; capabilities=[{}] resources=[{}]; review before approving (hint only; approval decision unchanged)\n",
                wildcard_caps.join(", "),
                wildcard_resources.join(", ")
            ));
        }
    }
    output.push_str(&format!(
        "  permissions: [{}]\n",
        list(action.lookup("permissions"))
    ));
    output.push_str(&format!(
        "  effects: {}\n",
        action
            .lookup("effects")
            .and_then(JsonValue::as_str)
            .unwrap_or("-")
    ));
    output.push_str(&format!(
        "  resources: {}\n",
        card.lookup("resources")
            .map(wire::to_line)
            .unwrap_or_else(|| "[]".to_string())
    ));
    output.push_str(&format!(
        "  inputDigest: {}\n",
        action
            .lookup("inputDigest")
            .and_then(JsonValue::as_str)
            .unwrap_or("-")
    ));
    output.push_str(&format!(
        "  inputSummary: {}\n",
        summarize_agent_input(action.lookup("input"))
    ));
    output.push_str(&format!(
        "  input: <omitted; use inputDigest above>; requestedAtMs={}\n",
        card.lookup("requestedAtMs")
            .and_then(JsonValue::as_integer)
            .unwrap_or(0)
    ));
    if let Some(baseline) = action.lookup("baseline") {
        let check = |name: &str| {
            baseline
                .lookup(name)
                .and_then(JsonValue::as_str)
                .unwrap_or("-")
        };
        output.push_str(&format!(
            "  baseline: signature={} sourceRevocation={} platform={} permissions={} clear={}\n",
            check("signature"),
            check("sourceRevocation"),
            check("platform"),
            check("permissions"),
            baseline
                .lookup("clear")
                .and_then(JsonValue::as_bool)
                .unwrap_or(false)
        ));
        if let Some(notes) = baseline.lookup("notes").and_then(JsonValue::as_array) {
            for note in notes.iter().filter_map(JsonValue::as_str) {
                output.push_str(&format!("    baselineNote: {note}\n"));
            }
        }
    }
    output
}

/// input 的结构摘要（不复制任何原文值）。
fn summarize_agent_input(value: Option<&JsonValue>) -> String {
    match value {
        None | Some(JsonValue::Null) => "null".to_string(),
        Some(JsonValue::Bool(_)) => "boolean".to_string(),
        Some(JsonValue::Number(_)) => "number".to_string(),
        Some(JsonValue::String(text)) => format!("string(len={})", text.chars().count()),
        Some(JsonValue::Array(items)) => format!("array(len={})", items.len()),
        Some(JsonValue::Object(entries)) => format!(
            "object(keys={})",
            entries
                .iter()
                .map(|(key, _)| key.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

fn render_agent_run(payload: &JsonValue) -> String {
    let status = payload
        .lookup("status")
        .and_then(JsonValue::as_str)
        .unwrap_or("unknown");
    let summary = payload
        .lookup("summary")
        .and_then(JsonValue::as_str)
        .unwrap_or("");
    let mut output = format!("agent run {status}: {summary}\n");
    if let Some(state) = payload.lookup("state") {
        let steps = state
            .lookup("steps")
            .and_then(JsonValue::as_integer)
            .unwrap_or(0);
        let tool_calls = state
            .lookup("toolCalls")
            .and_then(JsonValue::as_integer)
            .unwrap_or(0);
        let model_calls = state
            .lookup("modelCalls")
            .and_then(JsonValue::as_integer)
            .unwrap_or(0);
        output.push_str(&format!(
            "steps={steps} toolCalls={tool_calls} modelCalls={model_calls}\n"
        ));
    }
    if let Some(error) = payload.lookup("error") {
        output.push_str(&format!("error: {}\n", wire::to_line(error)));
    }
    if let Some(blocked) = payload.lookup("blocked") {
        output.push_str(&format!("blocked: {}\n", wire::to_line(blocked)));
    }
    if let Some(result) = payload.lookup("result") {
        output.push_str(&format!("result: {}\n", wire::to_line(result)));
    }
    output
        .push_str("model: simulated scripted decisions via kitx-model-gateway (not a real LLM)\n");
    output
}

// ---------------------------------------------------------------------------
// kitx draft：session MemoryStore 草稿 + 一次性 ConfirmationCredential 确认入口
// ---------------------------------------------------------------------------

fn run_draft_command(args: &[String]) -> CliOutcome {
    let Some(subcommand) = args.first() else {
        return CliOutcome::error(
            2,
            "error [invalid_argument]: 缺少 draft 子命令（list | show | create | extract | challenge | confirm）\n",
        );
    };
    match subcommand.as_str() {
        "list" => draft_cli_list(&args[1..]),
        "show" => draft_cli_show(&args[1..]),
        "create" | "import" => draft_cli_create(&args[1..]),
        "extract" => draft_cli_extract(&args[1..]),
        "challenge" => draft_cli_challenge(&args[1..]),
        "confirm" => draft_cli_confirm(&args[1..]),
        "--help" | "-h" => CliOutcome::help(),
        other => CliOutcome::error(
            2,
            format!("error [invalid_argument]: 未知 draft 子命令：{other}（list | show | create | extract | challenge | confirm）\n"),
        ),
    }
}

fn draft_memory_root(common: &CommonOptions, memory_dir: Option<&str>) -> Result<PathBuf, Failure> {
    if let Some(dir) = memory_dir {
        if !dir.trim().is_empty() {
            return Ok(PathBuf::from(dir));
        }
    }
    if let Ok(dir) = std::env::var("KITX_MEMORY_DIR") {
        if !dir.trim().is_empty() {
            return Ok(PathBuf::from(dir));
        }
    }
    if let Some(state_dir) = &common.state_dir {
        return Ok(state_dir.join("memory"));
    }
    Err(Failure::invalid_argument(
        "draft 命令需要 --memory-dir <dir>（或 --state-dir <node-data>，memory/ 在其下；或 KITX_MEMORY_DIR）",
    ))
}

fn draft_session_failure(error: kitx_agent_session::SessionError) -> Failure {
    let code = error.code();
    let reason = error.confirmation_reason().map(str::to_string);
    let mut wire_error = WireError::new(code, "session", false, error.to_string());
    if let Some(reason) = reason {
        wire_error.details = Some(wire::object(vec![("reason", wire::string(&reason))]));
    }
    let exit_code = match code {
        "session.confirmation_rejected" => 8,
        "session.invalid_argument"
        | "session.invalid_id"
        | "session.already_exists"
        | "session.not_found"
        | "memory.invalid_transition" => 2,
        _ => kitx_standard::error::exit_code_for(code)
            .map(i32::from)
            .unwrap_or(70),
    };
    Failure {
        exit_code,
        error: wire_error.to_json(),
    }
}

fn draft_not_found_failure(draft_id: &str) -> Failure {
    Failure {
        exit_code: 2,
        error: WireError::new(
            "session.not_found",
            "session",
            false,
            format!("workflow_draft {draft_id:?} does not exist"),
        )
        .to_json(),
    }
}

fn parse_draft_status(text: &str) -> Result<kitx_agent_session::DraftStatus, String> {
    match text {
        "pending" => Ok(kitx_agent_session::DraftStatus::Pending),
        "confirmed" => Ok(kitx_agent_session::DraftStatus::Confirmed),
        "rejected" => Ok(kitx_agent_session::DraftStatus::Rejected),
        other => Err(format!(
            "未知 draft status：{other}（pending | confirmed | rejected）"
        )),
    }
}

fn draft_display_digest(workflow: &JsonValue) -> String {
    let text = kitx_standard::json::to_json_string(workflow);
    format!(
        "sha256:{}",
        kitx_standard::sha256::sha256_hex(text.as_bytes())
    )
}

fn draft_render_list(payload: &JsonValue) -> String {
    let mut output = String::new();
    if let Some(drafts) = payload.lookup("drafts").and_then(JsonValue::as_array) {
        for draft in drafts {
            output.push_str(&format!(
                "{}  [{}]  {}\n",
                draft
                    .lookup("draftId")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("?"),
                draft
                    .lookup("confirmation")
                    .and_then(|confirmation| confirmation.lookup("state"))
                    .and_then(JsonValue::as_str)
                    .unwrap_or("?"),
                draft
                    .lookup("title")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("")
            ));
        }
    }
    if output.is_empty() {
        output.push_str("(no drafts)\n");
    }
    output
}

fn draft_cli_list(args: &[String]) -> CliOutcome {
    let mut common = CommonOptions::default();
    let mut memory_dir: Option<String> = None;
    let mut status_text: Option<String> = None;
    let mut index = 0usize;
    let mut as_json = args.iter().any(|flag| flag == "--json");
    while index < args.len() {
        let flag = args[index].as_str();
        match flag {
            "--help" | "-h" => return CliOutcome::help(),
            "--memory-dir" => match next_value(args, &mut index, flag) {
                Ok(value) => memory_dir = Some(value),
                Err(failure) => return render_failure(failure, as_json),
            },
            "--status" => match next_value(args, &mut index, flag) {
                Ok(value) => status_text = Some(value),
                Err(failure) => return render_failure(failure, as_json),
            },
            _ if !flag.starts_with('-') || flag == "-" => {
                return render_failure(
                    Failure::invalid_argument("draft list 不接受位置参数"),
                    as_json,
                )
            }
            _ => match consume_common_flag(&mut common, args, &mut index) {
                Ok(true) => as_json = common.json,
                Ok(false) => {
                    return render_failure(
                        Failure::invalid_argument(format!("未知选项：{flag}")),
                        as_json,
                    )
                }
                Err(failure) => return render_failure(failure, as_json),
            },
        }
    }
    let result = (|| -> Result<JsonValue, Failure> {
        let root = draft_memory_root(&common, memory_dir.as_deref())?;
        let store = kitx_agent_session::MemoryStore::open(root).map_err(draft_session_failure)?;
        let status = match status_text.as_deref() {
            None | Some("all") => None,
            Some(text) => Some(parse_draft_status(text).map_err(Failure::invalid_argument)?),
        };
        let drafts = store.list_drafts(status).map_err(draft_session_failure)?;
        let count = drafts.len();
        Ok(wire::object(vec![
            (
                "drafts",
                JsonValue::Array(drafts.iter().map(|draft| draft.to_json()).collect()),
            ),
            ("count", wire::number(count as i64)),
        ]))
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
                    stdout: draft_render_list(&payload),
                    stderr: String::new(),
                }
            }
        }
        Err(failure) => render_failure(failure, as_json),
    }
}

fn draft_cli_show(args: &[String]) -> CliOutcome {
    let mut common = CommonOptions::default();
    let mut memory_dir: Option<String> = None;
    let mut positionals: Vec<String> = Vec::new();
    let mut index = 0usize;
    let mut as_json = args.iter().any(|flag| flag == "--json");
    while index < args.len() {
        let flag = args[index].as_str();
        match flag {
            "--help" | "-h" => return CliOutcome::help(),
            "--memory-dir" => match next_value(args, &mut index, flag) {
                Ok(value) => memory_dir = Some(value),
                Err(failure) => return render_failure(failure, as_json),
            },
            _ if !flag.starts_with('-') || flag == "-" => {
                positionals.push(flag.to_string());
                index += 1;
            }
            _ => match consume_common_flag(&mut common, args, &mut index) {
                Ok(true) => as_json = common.json,
                Ok(false) => {
                    return render_failure(
                        Failure::invalid_argument(format!("未知选项：{flag}")),
                        as_json,
                    )
                }
                Err(failure) => return render_failure(failure, as_json),
            },
        }
    }
    let result = (|| -> Result<JsonValue, Failure> {
        let draft_id = positionals.first().cloned().ok_or_else(|| {
            Failure::invalid_argument("缺少 draftId；用法为 kitx draft show <draftId>")
        })?;
        let root = draft_memory_root(&common, memory_dir.as_deref())?;
        let store = kitx_agent_session::MemoryStore::open(root).map_err(draft_session_failure)?;
        let draft = store
            .get_draft(&draft_id)
            .map_err(draft_session_failure)?
            .ok_or_else(|| draft_not_found_failure(&draft_id))?;
        Ok(draft.to_json())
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

fn draft_cli_create(args: &[String]) -> CliOutcome {
    let mut common = CommonOptions::default();
    let mut memory_dir: Option<String> = None;
    let mut draft_id: Option<String> = None;
    let mut title: Option<String> = None;
    let mut positionals: Vec<String> = Vec::new();
    let mut index = 0usize;
    let mut as_json = args.iter().any(|flag| flag == "--json");
    while index < args.len() {
        let flag = args[index].as_str();
        match flag {
            "--help" | "-h" => return CliOutcome::help(),
            "--memory-dir" => match next_value(args, &mut index, flag) {
                Ok(value) => memory_dir = Some(value),
                Err(failure) => return render_failure(failure, as_json),
            },
            "--draft-id" => match next_value(args, &mut index, flag) {
                Ok(value) => draft_id = Some(value),
                Err(failure) => return render_failure(failure, as_json),
            },
            "--title" => match next_value(args, &mut index, flag) {
                Ok(value) => title = Some(value),
                Err(failure) => return render_failure(failure, as_json),
            },
            _ if !flag.starts_with('-') || flag == "-" => {
                positionals.push(flag.to_string());
                index += 1;
            }
            _ => match consume_common_flag(&mut common, args, &mut index) {
                Ok(true) => as_json = common.json,
                Ok(false) => {
                    return render_failure(
                        Failure::invalid_argument(format!("未知选项：{flag}")),
                        as_json,
                    )
                }
                Err(failure) => return render_failure(failure, as_json),
            },
        }
    }
    let result = (|| -> Result<JsonValue, Failure> {
        let workflow_path = positionals.first().cloned().ok_or_else(|| {
            Failure::invalid_argument(
                "缺少 workflow 文件；用法为 kitx draft create <workflow.json>",
            )
        })?;
        let text = std::fs::read_to_string(&workflow_path).map_err(|error| {
            Failure::invalid_argument(format!("无法读取 workflow 文件 {workflow_path:?}：{error}"))
        })?;
        // 只接受能解析成 kitx.workflow/1 IR 的输入；草稿本身不在这里执行或授权。
        kitx_workflow::Workflow::from_json_text(&text)
            .map_err(|error| Failure::invalid_argument(format!("workflow JSON 无效：{error}")))?;
        let value = kitx_standard::json::parse_json(&text)
            .map_err(|error| Failure::invalid_argument(format!("workflow JSON 无效：{error}")))?;
        let title = title.unwrap_or_else(|| {
            value
                .lookup("title")
                .and_then(JsonValue::as_str)
                .unwrap_or("Workflow 草稿")
                .to_string()
        });
        let root = draft_memory_root(&common, memory_dir.as_deref())?;
        let store = kitx_agent_session::MemoryStore::open(root).map_err(draft_session_failure)?;
        let source = kitx_agent_session::MemorySource::new("cli.draft")
            .with_detail("kitx draft create from workflow file");
        let new_draft = kitx_agent_session::NewDraft {
            draft_id,
            title,
            workflow: value,
            source,
        };
        let write = store
            .create_draft(new_draft)
            .map_err(draft_session_failure)?;
        Ok(wire::object(vec![
            ("created", JsonValue::Bool(true)),
            ("draft", write.draft.to_json()),
        ]))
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

fn draft_cli_challenge(args: &[String]) -> CliOutcome {
    let mut common = CommonOptions::default();
    let mut memory_dir: Option<String> = None;
    let mut principal: Option<String> = None;
    let mut acknowledge_review = false;
    let mut positionals: Vec<String> = Vec::new();
    let mut index = 0usize;
    let mut as_json = args.iter().any(|flag| flag == "--json");
    while index < args.len() {
        let flag = args[index].as_str();
        match flag {
            "--help" | "-h" => return CliOutcome::help(),
            "--memory-dir" => match next_value(args, &mut index, flag) {
                Ok(value) => memory_dir = Some(value),
                Err(failure) => return render_failure(failure, as_json),
            },
            "--principal" => match next_value(args, &mut index, flag) {
                Ok(value) => principal = Some(value),
                Err(failure) => return render_failure(failure, as_json),
            },
            "--acknowledge-review" => {
                acknowledge_review = true;
                index += 1;
            }
            _ if !flag.starts_with('-') || flag == "-" => {
                positionals.push(flag.to_string());
                index += 1;
            }
            _ => match consume_common_flag(&mut common, args, &mut index) {
                Ok(true) => as_json = common.json,
                Ok(false) => {
                    return render_failure(
                        Failure::invalid_argument(format!("未知选项：{flag}")),
                        as_json,
                    )
                }
                Err(failure) => return render_failure(failure, as_json),
            },
        }
    }
    let result = (|| -> Result<JsonValue, Failure> {
        let draft_id = positionals.first().cloned().ok_or_else(|| {
            Failure::invalid_argument(
                "缺少 draftId；用法为 kitx draft challenge <draftId> --principal <id>",
            )
        })?;
        let principal = principal
            .ok_or_else(|| Failure::invalid_argument("draft challenge 需要 --principal <id>"))?;
        let root = draft_memory_root(&common, memory_dir.as_deref())?;
        let store = kitx_agent_session::MemoryStore::open(root).map_err(draft_session_failure)?;
        let draft = store
            .get_draft(&draft_id)
            .map_err(draft_session_failure)?
            .ok_or_else(|| draft_not_found_failure(&draft_id))?;
        let digest = draft_display_digest(&draft.workflow);
        let new_confirmation = kitx_agent_session::NewConfirmation::new(&draft_id, &principal)
            .with_acknowledge_review(acknowledge_review)
            .with_display_digest(digest.clone());
        let challenge = store
            .begin_confirmation(new_confirmation)
            .map_err(draft_session_failure)?;
        Ok(wire::object(vec![
            ("confirmationId", wire::string(&challenge.confirmation_id)),
            ("token", wire::string(&challenge.token)),
            ("draftId", wire::string(&challenge.draft_id)),
            ("principal", wire::string(&challenge.principal)),
            ("scope", wire::string(&challenge.scope)),
            ("issuedAtMs", wire::number(challenge.issued_at_unix_ms)),
            ("expiresAtMs", wire::number(challenge.expires_at_unix_ms)),
            (
                "acknowledgeReview",
                wire::boolean(challenge.acknowledge_review),
            ),
            ("displayDigest", wire::string(&digest)),
            ("draft", draft.to_json()),
        ]))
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

fn lookup_json_str<'a>(value: &'a JsonValue, names: &[&str]) -> Option<&'a str> {
    for name in names {
        if let Some(text) = value.lookup(name).and_then(JsonValue::as_str) {
            return Some(text);
        }
    }
    None
}

fn confirmation_credential_from_json(
    value: &JsonValue,
) -> Result<kitx_agent_session::ConfirmationCredential, String> {
    let confirmation_id = lookup_json_str(value, &["confirmationId", "confirmation_id"])
        .ok_or_else(|| "credential JSON 缺少 confirmationId".to_string())?;
    let token = lookup_json_str(value, &["token"])
        .ok_or_else(|| "credential JSON 缺少 token".to_string())?;
    let principal = lookup_json_str(value, &["principal"]).unwrap_or("");
    let draft_id = lookup_json_str(value, &["draftId", "draft_id"])
        .ok_or_else(|| "credential JSON 缺少 draftId".to_string())?;
    let scope = lookup_json_str(value, &["scope"]).unwrap_or("");
    Ok(kitx_agent_session::ConfirmationCredential::new(
        confirmation_id,
        token,
        principal,
        draft_id,
        scope,
    ))
}

fn format_draft_confirmation_card(
    draft: &kitx_agent_session::WorkflowDraft,
    challenge: &kitx_agent_session::ConfirmationChallenge,
    digest: &str,
) -> String {
    let nodes = draft
        .workflow
        .lookup("nodes")
        .and_then(JsonValue::as_array)
        .map(|nodes| nodes.len())
        .unwrap_or(0);
    format!(
        "[kitx-draft] pending draft confirmation\n  draftId: {}\n  title: {}\n  status: {}\n  nodes: {}\n  confirmationId: {}\n  principal: {}\n  scope: {}\n  expiresAtMs: {}\n  displayDigest: {}\n  workflow: {}\n  interactively confirm? only y/yes accepts; nothing is approved silently\n",
        draft.draft_id,
        draft.title,
        draft.status().as_str(),
        nodes,
        challenge.confirmation_id,
        challenge.principal,
        challenge.scope,
        challenge.expires_at_unix_ms,
        digest,
        wire::to_line(&draft.workflow)
    )
}

fn draft_write_confirmed_workflow(
    draft: &kitx_agent_session::WorkflowDraft,
    out_path: &str,
) -> Result<(), Failure> {
    let text = kitx_standard::json::to_json_string(&draft.workflow);
    std::fs::write(out_path, format!("{text}\n"))
        .map_err(|error| Failure::invalid_argument(format!("无法写入 --out {out_path:?}：{error}")))
}

fn draft_confirm_payload(
    write: &kitx_agent_session::DraftWrite,
    confirmation_id: &str,
    principal: &str,
    scope: &str,
    note: Option<&str>,
    wrote_out: bool,
) -> JsonValue {
    let mut pairs = vec![
        ("status", wire::string("confirmed")),
        ("draftId", wire::string(&write.draft.draft_id)),
        ("confirmationId", wire::string(confirmation_id)),
        ("principal", wire::string(principal)),
        ("scope", wire::string(scope)),
        ("changed", JsonValue::Bool(write.changed)),
        ("workflowWritten", JsonValue::Bool(wrote_out)),
        ("draft", write.draft.to_json()),
    ];
    if let Some(note) = note {
        pairs.push(("note", wire::string(note)));
    }
    wire::object(pairs)
}

fn draft_cli_confirm(args: &[String]) -> CliOutcome {
    let mut common = CommonOptions::default();
    let mut memory_dir: Option<String> = None;
    let mut principal: Option<String> = None;
    let mut acknowledge_review = false;
    let mut note: Option<String> = None;
    let mut credential_file: Option<String> = None;
    let mut out_path: Option<String> = None;
    let mut positionals: Vec<String> = Vec::new();
    let mut index = 0usize;
    let mut as_json = args.iter().any(|flag| flag == "--json");
    while index < args.len() {
        let flag = args[index].as_str();
        match flag {
            "--help" | "-h" => return CliOutcome::help(),
            "--memory-dir" => match next_value(args, &mut index, flag) {
                Ok(value) => memory_dir = Some(value),
                Err(failure) => return render_failure(failure, as_json),
            },
            "--principal" => match next_value(args, &mut index, flag) {
                Ok(value) => principal = Some(value),
                Err(failure) => return render_failure(failure, as_json),
            },
            "--acknowledge-review" => {
                acknowledge_review = true;
                index += 1;
            }
            "--note" => match next_value(args, &mut index, flag) {
                Ok(value) => note = Some(value),
                Err(failure) => return render_failure(failure, as_json),
            },
            "--credential-file" => match next_value(args, &mut index, flag) {
                Ok(value) => credential_file = Some(value),
                Err(failure) => return render_failure(failure, as_json),
            },
            "--out" => match next_value(args, &mut index, flag) {
                Ok(value) => out_path = Some(value),
                Err(failure) => return render_failure(failure, as_json),
            },
            _ if !flag.starts_with('-') || flag == "-" => {
                positionals.push(flag.to_string());
                index += 1;
            }
            _ => match consume_common_flag(&mut common, args, &mut index) {
                Ok(true) => as_json = common.json,
                Ok(false) => {
                    return render_failure(
                        Failure::invalid_argument(format!("未知选项：{flag}")),
                        as_json,
                    )
                }
                Err(failure) => return render_failure(failure, as_json),
            },
        }
    }
    let result = (|| -> Result<JsonValue, Failure> {
        let draft_id = positionals.first().cloned().ok_or_else(|| {
            Failure::invalid_argument(
                "缺少 draftId；用法为 kitx draft confirm <draftId> --principal <id>",
            )
        })?;
        let root = draft_memory_root(&common, memory_dir.as_deref())?;
        let store = kitx_agent_session::MemoryStore::open(root).map_err(draft_session_failure)?;
        if let Some(path) = credential_file.as_deref() {
            let text = std::fs::read_to_string(path).map_err(|error| {
                Failure::invalid_argument(format!("无法读取 credential JSON {path:?}：{error}"))
            })?;
            let value = kitx_standard::json::parse_json(&text).map_err(|error| {
                Failure::invalid_argument(format!("credential 不是合法 JSON：{error}"))
            })?;
            let credential =
                confirmation_credential_from_json(&value).map_err(Failure::invalid_argument)?;
            // verify 是只读门禁；只有 verify 通过后才 consume（confirm_draft 内部原子消费）。
            let _record = store
                .verify_confirmation(&draft_id, &credential)
                .map_err(draft_session_failure)?;
            let write = store
                .confirm_draft(&credential, note.as_deref())
                .map_err(draft_session_failure)?;
            let wrote_out = if let Some(path) = out_path.as_deref() {
                draft_write_confirmed_workflow(&write.draft, path)?;
                true
            } else {
                false
            };
            return Ok(draft_confirm_payload(
                &write,
                &credential.confirmation_id,
                &credential.principal,
                &credential.scope,
                note.as_deref(),
                wrote_out,
            ));
        }
        let principal = principal.ok_or_else(|| {
            Failure::invalid_argument(
                "draft confirm 需要 --principal <id>（或 --credential-file <json>）",
            )
        })?;
        let draft = store
            .get_draft(&draft_id)
            .map_err(draft_session_failure)?
            .ok_or_else(|| draft_not_found_failure(&draft_id))?;
        let digest = draft_display_digest(&draft.workflow);
        let new_confirmation = kitx_agent_session::NewConfirmation::new(&draft_id, &principal)
            .with_acknowledge_review(acknowledge_review)
            .with_display_digest(digest.clone());
        let challenge = store
            .begin_confirmation(new_confirmation)
            .map_err(draft_session_failure)?;
        // begin -> 用户确认 -> verify -> consume。先展示 pending draft 与挑战（不输出 token），再读 stdin。
        {
            let mut err = io::stderr();
            let _ = err
                .write_all(format_draft_confirmation_card(&draft, &challenge, &digest).as_bytes());
            let _ = write!(
                err,
                "type y/yes to confirm this draft (anything else declines): "
            );
            let _ = err.flush();
        }
        let mut line = String::new();
        let accepted = match io::stdin().read_line(&mut line) {
            Ok(0) | Err(_) => false,
            Ok(_) => {
                let answer = line.trim().to_ascii_lowercase();
                answer == "y" || answer == "yes"
            }
        };
        if !accepted {
            // 明确拒绝：回收 challenge，不进入 verify/consume。
            let _ = store.revoke_confirmation(&challenge.confirmation_id);
            return Err(Failure::invalid_argument(format!(
                "用户未确认草稿 {}；确认凭证 {} 已吊销",
                draft_id, challenge.confirmation_id
            )));
        }
        let credential = challenge.credential();
        let _record = store
            .verify_confirmation(&draft_id, &credential)
            .map_err(draft_session_failure)?;
        let write = store
            .confirm_draft(&credential, note.as_deref())
            .map_err(draft_session_failure)?;
        let wrote_out = if let Some(path) = out_path.as_deref() {
            draft_write_confirmed_workflow(&write.draft, path)?;
            true
        } else {
            false
        };
        Ok(draft_confirm_payload(
            &write,
            &credential.confirmation_id,
            &credential.principal,
            &credential.scope,
            note.as_deref(),
            wrote_out,
        ))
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
// kitx draft extract：真实 workflow run 输出/--trace-out → harness Draft → session 草稿
// ---------------------------------------------------------------------------

/// 解析 “kitx workflow run --json” 输出：顶层有 record；也接受单行/多行 TraceEnvelope
/// （--trace-out JSONL / trace document）里的 workflow.run payload。
fn draft_extract_import_run(
    text: &str,
    workflow: Option<&kitx_workflow::Workflow>,
    options: &kitx_harness::import::ImportOptions,
) -> Result<kitx_harness::import::ImportedRun, Failure> {
    if let Ok(value) = kitx_standard::json::parse_json(text) {
        if let Some(envelopes) = value.lookup("envelopes").and_then(JsonValue::as_array) {
            let mut document_lines = String::new();
            for envelope in envelopes {
                document_lines.push_str(&kitx_standard::json::to_json_string(envelope));
                document_lines.push('\n');
            }
            if !document_lines.is_empty() {
                return kitx_harness::import::import_trace_jsonl(
                    &document_lines,
                    workflow,
                    options,
                )
                .map_err(|error| {
                    Failure::invalid_argument(format!("无法解析 trace 文档：{}", error.message()))
                });
            }
        }
        if value.lookup("record").is_some() {
            return kitx_harness::import::import_run_json(text, workflow, options).map_err(
                |error| {
                    Failure::invalid_argument(format!("无法解析 run.json：{}", error.message()))
                },
            );
        }
    }
    match kitx_harness::import::import_run_json(text, workflow, options) {
        Ok(imported) => Ok(imported),
        Err(run_error) => match kitx_harness::import::import_trace_jsonl(text, workflow, options) {
            Ok(imported) => Ok(imported),
            Err(trace_error) => Err(Failure::invalid_argument(format!(
                "无法解析 run.json / --trace-out JSONL（缺少可用的 workflow.run trace）：{}（run.json: {}）",
                trace_error.message(),
                run_error.message()
            ))),
        },
    }
}

fn workflow_definition_from_value(value: &JsonValue) -> Option<JsonValue> {
    if let Some(definition) = value.lookup("workflowDefinition") {
        return Some(definition.clone());
    }
    if let Some(payload) = value.lookup("payload") {
        if let Some(definition) = payload.lookup("workflowDefinition") {
            return Some(definition.clone());
        }
    }
    if let Some(envelopes) = value.lookup("envelopes").and_then(JsonValue::as_array) {
        for envelope in envelopes {
            if let Some(payload) = envelope.lookup("payload") {
                if let Some(definition) = payload.lookup("workflowDefinition") {
                    return Some(definition.clone());
                }
            }
        }
    }
    None
}

fn workflow_from_definition_json(definition: &JsonValue) -> Option<kitx_workflow::Workflow> {
    let text = kitx_standard::json::to_json_string(definition);
    kitx_workflow::Workflow::from_json_text(&text).ok()
}

/// 优先用本次 run 输出里嵌入的脱敏 workflowDefinition（新输出）；老输出可另给 --workflow。
fn embedded_workflow_for_extract(text: &str) -> Option<kitx_workflow::Workflow> {
    if let Ok(value) = kitx_standard::json::parse_json(text) {
        if let Some(definition) = workflow_definition_from_value(&value) {
            if let Some(workflow) = workflow_from_definition_json(&definition) {
                return Some(workflow);
            }
        }
    }
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(value) = kitx_standard::json::parse_json(line) else {
            continue;
        };
        if let Some(definition) = workflow_definition_from_value(&value) {
            if let Some(workflow) = workflow_from_definition_json(&definition) {
                return Some(workflow);
            }
        }
    }
    None
}

fn safe_extracted_draft_id(default_id: &str, trace_id: &str) -> String {
    let valid = !default_id.is_empty()
        && default_id.len() <= 128
        && default_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_');
    if valid {
        return default_id.to_string();
    }
    let digest = kitx_standard::sha256::sha256_hex(trace_id.as_bytes());
    format!("draft-{}", &digest[..16])
}

fn draft_cli_extract(args: &[String]) -> CliOutcome {
    let mut common = CommonOptions::default();
    let mut memory_dir: Option<String> = None;
    let mut draft_id: Option<String> = None;
    let mut title: Option<String> = None;
    let mut workflow_file: Option<String> = None;
    let mut positionals: Vec<String> = Vec::new();
    let mut index = 0usize;
    let mut as_json = args.iter().any(|flag| flag == "--json");
    while index < args.len() {
        let flag = args[index].as_str();
        match flag {
            "--help" | "-h" => return CliOutcome::help(),
            "--memory-dir" => match next_value(args, &mut index, flag) {
                Ok(value) => memory_dir = Some(value),
                Err(failure) => return render_failure(failure, as_json),
            },
            "--draft-id" => match next_value(args, &mut index, flag) {
                Ok(value) => draft_id = Some(value),
                Err(failure) => return render_failure(failure, as_json),
            },
            "--title" => match next_value(args, &mut index, flag) {
                Ok(value) => title = Some(value),
                Err(failure) => return render_failure(failure, as_json),
            },
            "--workflow" => match next_value(args, &mut index, flag) {
                Ok(value) => workflow_file = Some(value),
                Err(failure) => return render_failure(failure, as_json),
            },
            _ if !flag.starts_with('-') || flag == "-" => {
                positionals.push(flag.to_string());
                index += 1;
            }
            _ => match consume_common_flag(&mut common, args, &mut index) {
                Ok(true) => as_json = common.json,
                Ok(false) => {
                    return render_failure(
                        Failure::invalid_argument(format!("未知选项：{flag}")),
                        as_json,
                    )
                }
                Err(failure) => return render_failure(failure, as_json),
            },
        }
    }
    let result = (|| -> Result<JsonValue, Failure> {
        if common.ipc.is_some() {
            return Err(Failure::invalid_argument(
                "draft extract 仅支持进程内 Node（不支持 --ipc）",
            ));
        }
        if positionals.len() != 1 {
            return Err(Failure::invalid_argument(
                "用法：kitx draft extract <run.json|trace-out> [--workflow <file>] [--draft-id <id>] [--title <text>] [--json]",
            ));
        }
        let input_path = &positionals[0];
        let text = std::fs::read_to_string(input_path).map_err(|error| {
            Failure::invalid_argument(format!("无法读取运行记录 {input_path:?}：{error}"))
        })?;
        if text.trim().is_empty() {
            return Err(Failure::invalid_argument(
                "输入为空：找不到 workflow.run 运行记录 trace",
            ));
        }
        let explicit_workflow = match workflow_file.as_deref() {
            Some(path) => Some(load_workflow_file(Path::new(path))?),
            None => embedded_workflow_for_extract(&text),
        };
        let mut import_options = kitx_harness::import::ImportOptions::default();
        // intent 只放固定说明，不从输入/原话取值；标题用 harness 生成的 capability 标题（安全词表）。
        import_options.intent = Some("从 workflow 执行记录提取的草稿".to_string());
        let imported =
            draft_extract_import_run(&text, explicit_workflow.as_ref(), &import_options)?;

        let session = Session::open(&common)?;
        let prepared = (|| -> Result<JsonValue, Failure> {
            let (kernel, _principal_json) = match &session {
                Session::Embedded(node) => (node.kernel().clone(), node.principal_json().clone()),
                Session::Ipc(_) => {
                    return Err(Failure::invalid_argument(
                        "draft extract 仅支持进程内 Node（不支持 --ipc）",
                    ))
                }
            };
            let capability_index =
                kitx_node::workflow::capability_index(kernel.as_ref()).map_err(|message| {
                    Failure::internal(format!("capability-index 构建失败：{message}"))
                })?;
            let catalog = kitx_node::workflow::IndexCatalog::new(&capability_index);
            let harness_index = if let Some(workflow) = explicit_workflow.as_ref() {
                kitx_harness::import::index_for_workflow(workflow, &catalog)
            } else {
                kitx_harness::import::index_for_trace(&imported.trace, &catalog)
            };
            let mut draft = kitx_harness::draft::WorkflowDraft::extract(
                &imported.trace,
                &harness_index,
                &kitx_harness::draft::ExtractionOptions::default(),
            );
            let mut blocking = draft.blocking_messages();
            for diagnostic in draft.select_guard_diagnostics() {
                if diagnostic.blocking && !blocking.contains(&diagnostic.message) {
                    blocking.push(diagnostic.message);
                }
            }
            if !blocking.is_empty() {
                let mut codes: Vec<&str> = draft
                    .diagnostics
                    .iter()
                    .filter(|diagnostic| diagnostic.blocking)
                    .map(|diagnostic| diagnostic.code.as_str())
                    .collect();
                codes.sort_unstable();
                codes.dedup();
                let code_text = if codes.is_empty() {
                    String::new()
                } else {
                    format!("［{}］", codes.join(", "))
                };
                return Err(Failure::invalid_argument(format!(
                    "提取的草稿含 blocking 诊断{code_text}，未写入 MemoryStore：{}",
                    blocking.join("；")
                )));
            }
            if draft.nodes.is_empty() {
                return Err(Failure::invalid_argument(
                    "提取的草稿为空：运行记录里没有可提取的 capability 节点",
                ));
            }
            let harness_draft_id = draft.draft_id.clone();
            let final_draft_id = match draft_id.clone() {
                Some(value) => value,
                None => safe_extracted_draft_id(&harness_draft_id, &draft.source_trace_id),
            };
            draft.draft_id = final_draft_id.clone();
            if let Some(overridden_title) = title.clone() {
                draft.title = overridden_title;
            }
            let final_title = draft.title.clone();
            let engine_workflow = draft.to_engine_workflow_unconfirmed().map_err(|error| {
                Failure::invalid_argument(format!(
                    "无法把提取的草稿导出为 workflow IR：{}",
                    error.message()
                ))
            })?;
            let workflow_value = engine_workflow.to_json();

            // 只输出安全摘要；不在 stdout 重复 dump 节点 params 原文（它们已在 session 草稿里）。
            let diagnostics = JsonValue::Array(
                draft
                    .diagnostics
                    .iter()
                    .map(|diagnostic| {
                        let mut pairs: Vec<(String, JsonValue)> = vec![
                            ("code".to_string(), wire::string(diagnostic.code.as_str())),
                            ("blocking".to_string(), JsonValue::Bool(diagnostic.blocking)),
                            ("message".to_string(), wire::string(&diagnostic.message)),
                        ];
                        if let Some(node_id) = &diagnostic.node_id {
                            pairs.push(("nodeId".to_string(), wire::string(node_id)));
                        }
                        JsonValue::Object(pairs)
                    })
                    .collect(),
            );
            let review = JsonValue::Array(
                draft
                    .review
                    .iter()
                    .map(|item| {
                        let severity = match item.severity {
                            kitx_harness::draft::ReviewSeverity::Info => "info",
                            kitx_harness::draft::ReviewSeverity::Warning => "warning",
                        };
                        let mut pairs: Vec<(String, JsonValue)> = vec![
                            ("severity".to_string(), wire::string(severity)),
                            ("kind".to_string(), wire::string(item.kind.as_str())),
                            ("message".to_string(), wire::string(&item.message)),
                        ];
                        if let Some(node_id) = &item.node_id {
                            pairs.push(("nodeId".to_string(), wire::string(node_id)));
                        }
                        JsonValue::Object(pairs)
                    })
                    .collect(),
            );
            let stats = wire::object(vec![
                ("totalSpans", wire::number(draft.stats.total_spans as i64)),
                (
                    "capabilitySpans",
                    wire::number(draft.stats.capability_spans as i64),
                ),
                ("keptNodes", wire::number(draft.stats.kept_nodes as i64)),
                ("redactions", wire::number(draft.stats.redactions as i64)),
            ]);
            let import_report = wire::object(vec![
                ("runId", wire::string(&imported.report.run_id)),
                ("traceId", wire::string(&imported.report.trace_id)),
                ("workflowId", wire::string(&imported.report.workflow_id)),
                ("nodes", wire::number(imported.report.nodes as i64)),
                ("spans", wire::number(imported.report.spans as i64)),
                (
                    "capabilitySpans",
                    wire::number(imported.report.capability_spans as i64),
                ),
                (
                    "controlSpans",
                    wire::number(imported.report.control_spans as i64),
                ),
                (
                    "skippedNodes",
                    wire::number(imported.report.skipped_nodes as i64),
                ),
                ("approvals", wire::number(imported.report.approvals as i64)),
                (
                    "redactedValues",
                    wire::number(imported.report.redacted_values as i64),
                ),
                (
                    "warnings",
                    JsonValue::Array(
                        imported
                            .report
                            .warnings
                            .iter()
                            .map(|warning| wire::string(warning))
                            .collect(),
                    ),
                ),
            ]);

            let memory_root = draft_memory_root(&common, memory_dir.as_deref())?;
            let store = kitx_agent_session::MemoryStore::open(memory_root)
                .map_err(draft_session_failure)?;
            let source = kitx_agent_session::MemorySource::new("cli.draft.extract")
                .with_trace(draft.source_trace_id.clone())
                .with_detail(
                    "kitx draft extract: harness WorkflowDraft::extract from workflow run trace",
                );
            let new_draft = kitx_agent_session::NewDraft {
                draft_id: Some(final_draft_id.clone()),
                title: final_title.clone(),
                workflow: workflow_value,
                source,
            };
            let write = store
                .create_draft(new_draft)
                .map_err(draft_session_failure)?;
            let persisted = write.draft;

            Ok(wire::object(vec![
                ("extracted", JsonValue::Bool(true)),
                ("draftId", wire::string(&persisted.draft_id)),
                ("title", wire::string(&persisted.title)),
                ("sourceTraceId", wire::string(&draft.source_trace_id)),
                ("sessionId", wire::string(&draft.session_id)),
                ("intent", wire::string(&draft.intent)),
                ("policy", wire::string(draft.policy.as_str())),
                ("blocking", JsonValue::Bool(false)),
                ("diagnostics", diagnostics),
                ("review", review),
                ("stats", stats),
                ("import", import_report),
                ("nodeCount", wire::number(draft.nodes.len() as i64)),
                ("status", wire::string("pending")),
            ]))
        })();
        session.close();
        prepared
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

#[cfg(test)]
mod wave15_baseline_fact_tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct Wave15TempDir(PathBuf);

    impl Wave15TempDir {
        fn new(label: &str) -> Self {
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("clock after epoch")
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "kitx-cli-wave15-{label}-{}-{stamp}",
                std::process::id()
            ));
            fs::create_dir_all(&path).expect("create wave15 test dir");
            Self(path)
        }
    }

    impl Drop for Wave15TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn wave15_repo_root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
    }

    fn wave15_standard_root() -> PathBuf {
        wave15_repo_root().join("standard")
    }

    fn wave15_sample_archive() -> PathBuf {
        wave15_repo_root().join("runtime/packages/examples/hello-kitx-0.2.0-m2.kxp")
    }

    /// 安装未签名 sample 到独立 store，并构造带非空 trusted key 的 CommonOptions。
    /// baseline facts 走 signature_enabled=true 路径；revocation_list 保持 None。
    fn install_unsigned_sample_for_baseline(temp: &Wave15TempDir) -> (PathBuf, CommonOptions) {
        let store_path = temp.0.join("store");
        let store = kitx_packages::PackageStore::open(store_path.clone(), wave15_standard_root())
            .expect("open wave15 baseline store");
        let installed = store
            .install_path(&wave15_sample_archive())
            .expect("install unsigned sample for wave15 baseline test");
        assert_eq!(installed.signature.status, "absent");
        let install_dir = installed.install_dir.clone();
        let keys = kitx_identity::DeviceSecretKeys::generate().expect("generate wave15 test key");
        let trusted = kitx_packages::TrustedKeySet::new()
            .with_key("kitx.test.wave15".to_string(), keys.public_keys().signing)
            .expect("wave15 trusted key");
        let common = CommonOptions {
            store_dir: Some(store_path),
            trusted_keys: Some(trusted),
            ..CommonOptions::default()
        };
        (install_dir, common)
    }

    #[test]
    fn package_baseline_facts_map_ok_but_inconsistent_receipt_to_unknown() {
        let temp = Wave15TempDir::new("baseline-inconsistent");
        let (install_dir, common) = install_unsigned_sample_for_baseline(&temp);
        let receipt_path = install_dir.join(".kitx").join("install-receipt.json");
        let receipt_text = fs::read_to_string(&receipt_path).expect("read wave15 install receipt");
        let mut receipt =
            kitx_standard::json::parse_json(&receipt_text).expect("parse wave15 install receipt");
        let forged = kitx_standard::json::parse_json(
            r#"{"status":"verified","verified":true,"artifacts":[],"keyId":"kitx.test.wave15","evidence":[],"reason":null}"#,
        )
        .expect("parse wave15 forged signature report");
        let mut replaced = false;
        if let JsonValue::Object(pairs) = &mut receipt {
            for (key, value) in pairs.iter_mut() {
                if key == "signature" {
                    *value = forged.clone();
                    replaced = true;
                }
            }
        }
        assert!(replaced, "receipt.signature was not replaced");
        fs::write(&receipt_path, kitx_standard::json::to_json_string(&receipt))
            .expect("write tampered wave15 receipt");

        // 直接调用 package_baseline_facts_for_agent：reverify Ok（安装目录本身未改）但
        // receipt_consistent=false（伪造的 verified 与重验 absent 不一致）→ 签名+吊销都 Unknown。
        let (signature_facts, revocation_facts) =
            package_baseline_facts_for_agent(&common).expect("wave15 baseline facts");
        assert_eq!(signature_facts.len(), 1);
        assert_eq!(revocation_facts.len(), 1);
        assert_eq!(
            signature_facts[0].package_digest,
            revocation_facts[0].package_digest
        );
        let signature_reason = match &signature_facts[0].signature {
            kitx_node::agent::SignatureFacts::Unknown { reason } => reason,
            other => panic!("inconsistent receipt signature should be Unknown, got {other:?}"),
        };
        assert!(
            signature_reason.contains("重验安装目录"),
            "unexpected Unknown reason: {signature_reason}"
        );
        let revocation_reason = match &revocation_facts[0].revocation {
            kitx_node::agent::RevocationFacts::Unknown { reason } => reason,
            other => panic!("inconsistent receipt revocation should be Unknown, got {other:?}"),
        };
        assert!(
            revocation_reason.contains("重验安装目录"),
            "unexpected Unknown revocation reason: {revocation_reason}"
        );
    }

    #[test]
    fn package_baseline_facts_map_reverify_error_to_unknown() {
        let temp = Wave15TempDir::new("baseline-reverify-err");
        let (install_dir, common) = install_unsigned_sample_for_baseline(&temp);
        let provider_manifest = install_dir
            .join("providers")
            .join("kitx.example.hello-kitx")
            .join("0.2.0-m2")
            .join("provider-manifest.json");
        assert!(provider_manifest.is_file());
        fs::remove_file(&provider_manifest).expect("remove installed provider manifest");

        // 安装目录缺文件 → store.reverify_installed Err → 两维 Unknown（不用 receipt 猜）。
        let (signature_facts, revocation_facts) =
            package_baseline_facts_for_agent(&common).expect("wave15 baseline facts after Err");
        assert_eq!(signature_facts.len(), 1);
        assert_eq!(revocation_facts.len(), 1);
        let signature_reason = match &signature_facts[0].signature {
            kitx_node::agent::SignatureFacts::Unknown { reason } => reason,
            other => panic!("reverify Err signature should be Unknown, got {other:?}"),
        };
        assert!(
            signature_reason.contains("已安装包重验失败"),
            "unexpected Err Unknown reason: {signature_reason}"
        );
        let revocation_reason = match &revocation_facts[0].revocation {
            kitx_node::agent::RevocationFacts::Unknown { reason } => reason,
            other => panic!("reverify Err revocation should be Unknown, got {other:?}"),
        };
        assert!(
            revocation_reason.contains("已安装包重验失败"),
            "unexpected Err Unknown revocation reason: {revocation_reason}"
        );
    }
}
