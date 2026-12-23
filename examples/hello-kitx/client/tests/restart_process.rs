//! 真实进程级重启与退出码用例。
//!
//! 库级用例用「丢弃调用端再重建」模拟重启；这里额外连跑两次真实二进制，
//! 确认「退出后重启」不是靠进程内状态残留才通过的。

use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_kitx-hello");

fn run(args: &[&str]) -> Output {
    Command::new(BIN)
        .args(args)
        .output()
        .expect("应能启动 kitx-hello")
}

#[test]
fn repeated_process_runs_keep_the_same_semantics() {
    for attempt in 0..2 {
        let output = run(&["invoke", "kitx.example.greet@1", "--name", "Dynesshely"]);
        let stderr = String::from_utf8_lossy(&output.stderr).to_string();
        let stdout = String::from_utf8_lossy(&output.stdout).to_string();

        assert_eq!(
            output.status.code(),
            Some(0),
            "第 {attempt} 次运行失败：{stderr}"
        );
        assert_eq!(stdout.trim_end(), "Hello, Dynesshely!");
        assert!(
            stderr.contains("[kitx-record] id=call-0001"),
            "每个新进程的调用 ID 应从 call-0001 重新开始：{stderr}"
        );
    }
}

#[test]
fn process_exit_codes_are_stable() {
    let cases: [(&[&str], i32); 5] = [
        (&["invoke", "kitx.example.greet@1"], 2),
        (&["invoke", "kitx.example.absent@1", "--name", "A"], 3),
        (&["invoke", "kitx.example.greet@2", "--name", "A"], 4),
        (&["invoke", "kitx.example.greet.fail@1", "--name", "A"], 5),
        (
            &[
                "invoke",
                "kitx.example.greet.slow@1",
                "--name",
                "A",
                "--simulate-cancel",
            ],
            6,
        ),
    ];

    for (args, expected) in cases {
        let output = run(args);
        let stderr = String::from_utf8_lossy(&output.stderr).to_string();
        assert_eq!(
            output.status.code(),
            Some(expected),
            "命令 {args:?} 的退出码不符：{stderr}"
        );
    }
}

#[test]
fn process_without_provider_reports_unavailable() {
    let output = run(&[
        "invoke",
        "kitx.example.greet@1",
        "--name",
        "Dynesshely",
        "--without-provider",
    ]);
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    assert_eq!(output.status.code(), Some(3), "{stderr}");
    assert!(stderr.contains("capability_unavailable"), "{stderr}");
}
