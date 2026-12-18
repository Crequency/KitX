//! M4 验收场景演示：`cargo run --bin kitx-harness-demo`。
//!
//! 输出人类可读的完整过程（检索 → 设备 → 缺失实现 → 审批 → Trace → 草稿 → 确认 → 换照片重跑），
//! 再输出一段 JSON 摘要；任一项验收检查失败时以非零退出码结束。

use kitx_harness::scenario::run_acceptance_demo;

fn main() {
    let report = run_acceptance_demo();
    for line in report.render_text() {
        println!("{line}");
    }

    println!();
    println!("--- JSON 摘要 ---");
    let json = report.to_json().render_pretty();
    for line in json.lines().take(240) {
        println!("{line}");
    }

    if !report.passed() {
        eprintln!();
        eprintln!("验收检查未全部通过：");
        for check in report.failed_checks() {
            eprintln!("  ✗ {} —— {}", check.name, check.detail);
        }
        std::process::exit(1);
    }

    println!();
    println!("全部验收检查通过。");
}
