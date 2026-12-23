//! hello-kitx M0 验收用例。
//!
//! 覆盖：姓名替换、缺参、未知能力、错误主版本（@2）、执行失败、取消（可控长时样例）、
//! 移除 Provider 后能力不可用、退出后重启，以及「CLI 不拼问候语」的源码级约束。
//!
//! 所有用例只用标准库与示例 crate：不需要网络、显卡、UI、云端账号或真实进程之外的环境。

use std::sync::Arc;
use std::thread;
use std::time::Duration;

use hello_kitx_client::cli;
use hello_kitx_client::Client;
use hello_kitx_contract::{
    ErrorCode, Host, Invocation, InvocationError, InvocationResult, Params, Value, WorkControl,
    GREET_CAPABILITY, GREET_FAIL_CAPABILITY, GREET_MAJOR, GREET_SLOW_CAPABILITY,
};
use hello_kitx_provider::{GreetProvider, PROVIDER_ID};

// 源码级约束用的编译期内嵌（不做运行期文件读取，路径变化会直接编译失败）。
const CLI_SOURCE: &str = include_str!("../../client/src/cli.rs");
const CLIENT_SOURCE: &str = include_str!("../../client/src/lib.rs");
const BIN_SOURCE: &str = include_str!("../../client/src/bin/kitx-hello.rs");
const PROVIDER_SOURCE: &str = include_str!("../../provider/src/lib.rs");
const CONTRACT_MANIFEST: &str =
    include_str!("../../contract/manifests/kitx.example.greet.contract.json");
const ERROR_CODE_MANIFEST: &str = include_str!("../../contract/manifests/error-codes.json");

fn params_with_name(name: &str) -> Params {
    Params::new().with_str("name", name)
}

fn host_with_provider() -> Host {
    let mut host = Host::new();
    host.register(Arc::new(GreetProvider::new()));
    host
}

fn invoke_host(
    host: &Host,
    capability: &str,
    major: u32,
    params: Params,
) -> hello_kitx_contract::InvocationResult {
    let control = WorkControl::new();
    host.invoke(
        &Invocation::new("call-test", capability, major, params),
        &control,
    )
}

// ── 正常路径 ────────────────────────────────────────────────────────────────

#[test]
fn greet_replaces_name_and_message_follows_input() {
    let host = host_with_provider();

    let first = invoke_host(
        &host,
        GREET_CAPABILITY,
        GREET_MAJOR,
        params_with_name("Dynesshely"),
    );
    assert!(first.is_ok(), "首次调用应成功");
    assert_eq!(
        first
            .body()
            .and_then(|body| body.require_string("message").ok()),
        Some("Hello, Dynesshely!")
    );

    let second = invoke_host(
        &host,
        GREET_CAPABILITY,
        GREET_MAJOR,
        params_with_name("Nanami"),
    );
    assert_eq!(
        second
            .body()
            .and_then(|body| body.require_string("message").ok()),
        Some("Hello, Nanami!")
    );

    assert_ne!(
        first
            .body()
            .and_then(|body| body.require_string("message").ok()),
        second
            .body()
            .and_then(|body| body.require_string("message").ok()),
        "输出必须随姓名变化，不能是固定文案"
    );
}

#[test]
fn greet_trims_surrounding_whitespace() {
    let host = host_with_provider();
    let result = invoke_host(
        &host,
        GREET_CAPABILITY,
        GREET_MAJOR,
        params_with_name("  Dynesshely  "),
    );
    assert_eq!(
        result
            .body()
            .and_then(|body| body.require_string("message").ok()),
        Some("Hello, Dynesshely!")
    );
}

// ── 参数错误 ────────────────────────────────────────────────────────────────

#[test]
fn greet_missing_name_is_invalid_argument() {
    let host = host_with_provider();
    let result = invoke_host(&host, GREET_CAPABILITY, GREET_MAJOR, Params::new());

    let error = result.error().expect("缺参必须返回结构化错误");
    assert_eq!(error.code(), ErrorCode::InvalidArgument);
    assert_eq!(error.code().as_str(), "invalid_argument");
    assert!(error.message().contains("name"), "错误信息应指明缺失的参数");
    assert_eq!(result.exit_code(), 2);
}

#[test]
fn greet_blank_name_is_invalid_argument() {
    let host = host_with_provider();
    for name in ["", "   "] {
        let result = invoke_host(&host, GREET_CAPABILITY, GREET_MAJOR, params_with_name(name));
        assert_eq!(
            result.error().map(|error| error.code()),
            Some(ErrorCode::InvalidArgument),
            "空姓名必须被拒绝"
        );
    }
}

#[test]
fn greet_rejects_non_string_name() {
    let host = host_with_provider();
    let result = invoke_host(
        &host,
        GREET_CAPABILITY,
        GREET_MAJOR,
        Params::new().with_int("name", 1),
    );
    let error = result.error().expect("类型不符必须返回结构化错误");
    assert_eq!(error.code(), ErrorCode::InvalidArgument);
    assert!(error.message().contains("string"), "错误信息应说明期望类型");
}

// ── 能力与版本 ──────────────────────────────────────────────────────────────

#[test]
fn unknown_capability_is_unavailable() {
    let host = host_with_provider();
    let result = invoke_host(
        &host,
        "kitx.example.absent",
        GREET_MAJOR,
        params_with_name("Dynesshely"),
    );

    let error = result.error().expect("未知能力必须返回结构化错误");
    assert_eq!(error.code(), ErrorCode::CapabilityUnavailable);
    assert_eq!(error.code().as_str(), "capability_unavailable");
    assert!(error.message().contains("kitx.example.absent"));
    assert_eq!(result.exit_code(), 3);
}

#[test]
fn wrong_major_version_is_rejected() {
    let host = host_with_provider();
    assert!(!host.catalogue().is_empty(), "能力目录不应为空");
    assert!(
        host.catalogue()
            .iter()
            .any(|capability| capability.id == GREET_CAPABILITY && capability.major == 1),
        "目录里应登记 greet@1"
    );

    let result = invoke_host(&host, GREET_CAPABILITY, 2, params_with_name("Dynesshely"));
    let error = result.error().expect("@2 必须返回结构化错误");
    assert_eq!(error.code(), ErrorCode::VersionNotSupported);
    assert_eq!(error.code().as_str(), "version_not_supported");
    assert!(error.message().contains("2"), "错误信息应包含请求的主版本");
    assert_eq!(result.exit_code(), 4);
}

// ── 执行失败 ────────────────────────────────────────────────────────────────

#[test]
fn execution_failure_is_structured() {
    let host = host_with_provider();
    let result = invoke_host(
        &host,
        GREET_FAIL_CAPABILITY,
        GREET_MAJOR,
        params_with_name("Dynesshely"),
    );

    let error = result.error().expect("执行失败必须返回结构化错误");
    assert_eq!(error.code(), ErrorCode::ExecutionFailed);
    assert_eq!(error.code().as_str(), "execution_failed");
    assert_eq!(result.exit_code(), 5);
    assert!(result.body().is_none(), "失败时不应带成功载荷");
}

// ── 移除样例 Provider ───────────────────────────────────────────────────────

#[test]
fn removing_provider_makes_capability_unavailable() {
    let mut client = Client::with_example_provider();
    assert!(client.provider_ids().contains(&PROVIDER_ID.to_string()));
    assert!(client
        .invoke(
            GREET_CAPABILITY,
            GREET_MAJOR,
            params_with_name("Dynesshely")
        )
        .is_ok());

    assert!(client.remove(PROVIDER_ID), "应能移除样例 Provider");
    assert!(client.provider_ids().is_empty());
    assert!(client.catalogue().is_empty(), "移除后能力目录应为空");

    let missing = client.invoke(
        GREET_CAPABILITY,
        GREET_MAJOR,
        params_with_name("Dynesshely"),
    );
    assert_eq!(
        missing.error().map(|error| error.code()),
        Some(ErrorCode::CapabilityUnavailable),
        "移除 Provider 后必须得到能力不可用"
    );

    client.register(GreetProvider::shared());
    assert!(
        client
            .invoke(
                GREET_CAPABILITY,
                GREET_MAJOR,
                params_with_name("Dynesshely")
            )
            .is_ok(),
        "重新注册后应恢复可用"
    );
}

// ── 取消（可控长时样例，不靠固定延时）─────────────────────────────────────

#[test]
fn cancellation_uses_controlled_long_sample() {
    let host = host_with_provider();
    let control = WorkControl::new();
    let worker_control = control.clone();
    let invocation = Invocation::new(
        "call-cancel",
        GREET_SLOW_CAPABILITY,
        GREET_MAJOR,
        params_with_name("Dynesshely"),
    );

    let worker = thread::spawn(move || host.invoke(&invocation, &worker_control));

    assert!(
        control.wait_entered(Duration::from_secs(10)),
        "长时样例没有进入等待点：检查样例是否真的阻塞在控制句柄上"
    );
    assert_eq!(control.phase(), None, "进入等待点后调用不应已经结束");
    assert!(!control.is_cancelled());

    control.cancel();
    let result = worker.join().expect("工作线程不应 panic");

    assert_eq!(
        result.error().map(|error| error.code()),
        Some(ErrorCode::Cancelled)
    );
    assert_eq!(
        result.error().map(|error| error.code().as_str()),
        Some("cancelled")
    );
    assert_eq!(result.exit_code(), 6);
}

#[test]
fn released_long_sample_completes() {
    let host = host_with_provider();
    let control = WorkControl::new();
    let worker_control = control.clone();
    let invocation = Invocation::new(
        "call-release",
        GREET_SLOW_CAPABILITY,
        GREET_MAJOR,
        params_with_name("Nanami"),
    );

    let worker = thread::spawn(move || host.invoke(&invocation, &worker_control));
    assert!(
        control.wait_entered(Duration::from_secs(10)),
        "长时样例没有进入等待点"
    );
    assert_eq!(control.phase(), None);

    control.release();
    let result = worker.join().expect("工作线程不应 panic");
    assert_eq!(
        result
            .body()
            .and_then(|body| body.require_string("message").ok()),
        Some("Hello, Nanami!"),
        "释放后应走正常成功路径"
    );
}

// ── 退出后重启 ──────────────────────────────────────────────────────────────

#[test]
fn restart_after_exit_recreates_state() {
    let before_drop = {
        let mut client = Client::with_example_provider();
        client.invoke(
            GREET_CAPABILITY,
            GREET_MAJOR,
            params_with_name("Dynesshely"),
        )
    };
    assert!(before_drop.is_ok());
    assert_eq!(before_drop.id(), "call-0001");

    // 模拟「进程退出后重新启动」：丢弃全部状态，重新建立调用端。
    let after_restart = {
        let mut client = Client::with_example_provider();
        assert!(!client.catalogue().is_empty(), "重启后能力目录应重新建立");
        client.invoke(
            GREET_CAPABILITY,
            GREET_MAJOR,
            params_with_name("Dynesshely"),
        )
    };
    assert!(after_restart.is_ok(), "重启后应能再次调用");
    assert_eq!(
        after_restart
            .body()
            .and_then(|body| body.require_string("message").ok()),
        Some("Hello, Dynesshely!")
    );
    assert_eq!(
        after_restart.id(),
        "call-0001",
        "M0 的调用 ID 在进程内递增，进程重启后从 call-0001 重新开始"
    );
}

// ── CLI 约束：不拼问候语 ──────────────────────────────────────────────────

#[test]
fn cli_source_does_not_compose_the_message() {
    for (label, source) in [
        ("client/src/cli.rs", CLI_SOURCE),
        ("client/src/lib.rs", CLIENT_SOURCE),
        ("client/src/bin/kitx-hello.rs", BIN_SOURCE),
    ] {
        assert!(
            !source.contains("Hello, "),
            "{label} 不得包含问候语文案：成功输出只能来自 Provider 响应的 message 字段"
        );
    }

    assert!(
        PROVIDER_SOURCE.contains("Hello, {name}!"),
        "问候语必须由样例 Provider 生成"
    );
}

// ── CLI 行为 ────────────────────────────────────────────────────────────────

#[test]
fn cli_success_prints_provider_message() {
    let outcome = cli::run(["invoke", "kitx.example.greet@1", "--name", "Dynesshely"]);

    assert_eq!(outcome.exit_code, 0, "stderr: {}", outcome.stderr);
    assert_eq!(outcome.stdout.trim_end(), "Hello, Dynesshely!");
    assert!(
        outcome.stderr.contains("[kitx-record]"),
        "stderr 应有调用记录"
    );
    assert!(outcome.stderr.contains("capability=kitx.example.greet@1"));
    assert!(outcome.stderr.contains("status=ok"));
    assert_eq!(
        outcome
            .result
            .as_ref()
            .map(|result| result.id().to_string()),
        Some("call-0001".to_string())
    );
}

#[test]
fn cli_success_follows_the_name_argument() {
    let outcome = cli::run(["invoke", "kitx.example.greet@1", "--name", "Nanami"]);
    assert_eq!(outcome.exit_code, 0, "stderr: {}", outcome.stderr);
    assert_eq!(outcome.stdout.trim_end(), "Hello, Nanami!");
}

#[test]
fn cli_reports_structured_errors() {
    let missing = cli::run(["invoke", "kitx.example.greet@1"]);
    assert_eq!(missing.exit_code, 2);
    assert!(missing.stderr.contains("invalid_argument"));
    assert!(missing.stdout.is_empty());

    let unknown = cli::run(["invoke", "kitx.example.absent@1", "--name", "Dynesshely"]);
    assert_eq!(unknown.exit_code, 3);
    assert!(unknown.stderr.contains("capability_unavailable"));

    let wrong_major = cli::run(["invoke", "kitx.example.greet@2", "--name", "Dynesshely"]);
    assert_eq!(wrong_major.exit_code, 4);
    assert!(wrong_major.stderr.contains("version_not_supported"));

    let failed = cli::run([
        "invoke",
        "kitx.example.greet.fail@1",
        "--name",
        "Dynesshely",
    ]);
    assert_eq!(failed.exit_code, 5);
    assert!(failed.stderr.contains("execution_failed"));

    let bad_flag = cli::run(["invoke", "kitx.example.greet@1", "--oops"]);
    assert_eq!(bad_flag.exit_code, 2);
}

#[test]
fn cli_without_provider_reports_unavailable() {
    let outcome = cli::run([
        "invoke",
        "kitx.example.greet@1",
        "--name",
        "Dynesshely",
        "--without-provider",
    ]);
    assert_eq!(outcome.exit_code, 3);
    assert!(outcome.stderr.contains("capability_unavailable"));
    assert!(outcome.stdout.is_empty());
}

#[test]
fn cli_simulate_cancel_returns_cancelled() {
    let outcome = cli::run([
        "invoke",
        "kitx.example.greet.slow@1",
        "--name",
        "Dynesshely",
        "--simulate-cancel",
    ]);
    assert_eq!(outcome.exit_code, 6, "stderr: {}", outcome.stderr);
    assert!(outcome.stderr.contains("cancelled"));
    assert!(outcome.stdout.is_empty());
}

#[test]
fn cli_json_emits_wire_envelope() {
    let outcome = cli::run([
        "invoke",
        "kitx.example.greet@1",
        "--name",
        "Dynesshely",
        "--json",
    ]);
    assert_eq!(outcome.exit_code, 0, "stderr: {}", outcome.stderr);
    assert!(
        outcome.stdout.contains("\"status\":\"ok\""),
        "stdout 应包含结构化信封：{}",
        outcome.stdout
    );
    assert!(outcome.stdout.contains("\"id\":\"call-0001\""));
    assert!(outcome
        .stdout
        .contains("\"message\":\"Hello, Dynesshely!\""));
}

#[test]
fn cli_help_is_available() {
    let outcome = cli::run(["--help"]);
    assert_eq!(outcome.exit_code, 0);
    assert!(outcome.stdout.contains("invoke"));
    assert!(outcome.stdout.contains("capability_unavailable"));
}

// ── 载荷编解码（M0 临时传输表示）─────────────────────────────────────────

#[test]
fn wire_codec_roundtrips_flat_objects() {
    let parsed = Params::from_wire(r#"{"name":"Zhang San","count":3,"flag":true,"none":null}"#)
        .expect("应能解析扁平对象");
    assert_eq!(parsed.require_string("name").unwrap(), "Zhang San");
    assert_eq!(parsed.get("count"), Some(&Value::Integer(3)));
    assert_eq!(parsed.get("flag"), Some(&Value::Bool(true)));
    assert_eq!(parsed.get("none"), Some(&Value::Null));

    let roundtrip = Params::from_wire(&parsed.to_wire()).expect("输出应可再次解析");
    assert_eq!(roundtrip, parsed);

    let escaped = Params::new().with_str("name", "带\"引号\"与\\反斜杠");
    let reparsed = Params::from_wire(&escaped.to_wire()).expect("转义应可往返");
    assert_eq!(reparsed, escaped);
}

#[test]
fn wire_codec_rejects_malformed_payloads() {
    for payload in [
        "{",
        "{}extra",
        r#"{"name":1.5}"#,
        r#"{"name":"a","name":"b"}"#,
        r#"{"name":}"#,
        "[]",
    ] {
        assert!(Params::from_wire(payload).is_err(), "应拒绝：{payload}");
    }
}

// ── 跨端一致性（桌面 / 移动 / CI 共用同一张表）─────────────────────────

#[test]
fn error_code_table_is_stable() {
    let expected: [(ErrorCode, &str, i32); 7] = [
        (ErrorCode::InvalidArgument, "invalid_argument", 2),
        (
            ErrorCode::CapabilityUnavailable,
            "capability_unavailable",
            3,
        ),
        (ErrorCode::VersionNotSupported, "version_not_supported", 4),
        (ErrorCode::ExecutionFailed, "execution_failed", 5),
        (ErrorCode::Cancelled, "cancelled", 6),
        (ErrorCode::TimedOut, "timed_out", 7),
        (ErrorCode::Internal, "internal", 70),
    ];

    for (code, wire, exit_code) in expected {
        assert_eq!(code.as_str(), wire, "wire 字符串漂移");
        assert_eq!(code.exit_code(), exit_code, "退出码漂移");
    }
}

#[test]
fn error_envelope_carries_the_wire_code() {
    let result =
        InvocationResult::failed("call-0042", InvocationError::timed_out("deadline exceeded"));
    let wire = result.to_wire();

    assert!(wire.contains("\"id\":\"call-0042\""), "wire: {wire}");
    assert!(wire.contains("\"status\":\"error\""), "wire: {wire}");
    assert!(wire.contains("\"code\":\"timed_out\""), "wire: {wire}");
    assert_eq!(result.exit_code(), 7);
    assert!(result.body().is_none());
}

#[test]
fn manifests_match_the_code_constants() {
    assert!(CONTRACT_MANIFEST.contains("\"capability\": \"kitx.example.greet\""));
    assert!(CONTRACT_MANIFEST.contains("\"majorVersion\": 1"));

    for code in [
        "invalid_argument",
        "capability_unavailable",
        "version_not_supported",
        "execution_failed",
        "cancelled",
        "timed_out",
        "internal",
    ] {
        assert!(
            ERROR_CODE_MANIFEST.contains(code),
            "error-codes.json 缺少 {code}"
        );
    }
}
