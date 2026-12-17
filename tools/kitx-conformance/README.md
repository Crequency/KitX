# kitx-conformance · M1 一致性运行器

> 状态：**已按 Lead 授权编译并运行：release 构建 exit 0；conformance 40/40 pass（exit 0）**（见 `records/m1-rust-reference.md` §9）。零第三方依赖（只 path 复用 `../../sdk/rust` 的 JSON 解析）。

## 用法

```text
kitx-conformance run --standard <dir> --adapter <command> [--filter <glob>] [--out <file>] [--timeout-ms <n>] [--index]
```

- `--standard <dir>`：标准根（含 `VERSION.json`、`conformance/cases/`、`samples/`）。
- `--adapter <command>`：适配器命令行，按 shell 词法拆分（支持引号；Windows 反斜杠路径原样保留）。
- `--filter <glob>`：按 case id 过滤，`*`/`?`，`*` 可跨 `/`（如 `invalid/*`）。被过滤掉的用例不入报告、不计 total。
- `--out <file>`：把同一份报告 JSON 写入文件（stdout 仍打印报告）。
- `--timeout-ms <n>`：每用例超时，默认 2000；所有输入几乎同时派发，因此用统一截止时间。
- `--index`：额外写 `<standard>/conformance/index.json`（仅显式传参时；会向 standard 目录写新文件）。

退出码：`0` 无失败（含 skip）；`1` 存在 fail（含 timeout / adapter_exited）；`2` 运行器自身错误（目录/用例非法、adapter 无法启动、adapter stdout 协议破坏：非法 JSON / 缺 caseId / 未知或重复 caseId）。

## runner 做的事

1. 读 `<standard>/VERSION.json` 的 `standard.version`，按文件名排序读 `conformance/cases/*.json`。
2. 跳过 `retired: true`；`platforms` 不含当前 OS 的用例计入 `skip`（`reason: "platform"`）。
3. 把每个用例变成一条 stdin 请求（**不含 expect**）：
   - `input.value` → `{"kind":"value","value":<原值>}`
   - `input.text` → `{"kind":"text","text":"<原文>"}`
   - `input.ref` → 读 `<standard>/<ref>` 后 `{"kind":"text","text":"<文件原文>"}`
   - 有 `type` 就原样带上；用例若带顶层 `capability`/`major` 也原样带上（当前 40 条都没有）。
4. 启动 **一次** adapter 子进程：stdin/stdout 管道、stderr 继承；环境变量 `KITX_STANDARD` 与 `KITX_STANDARD_DIR` 设为 `--standard` 的绝对路径；Windows 下加 `CREATE_NO_WINDOW`。stdin 由写线程写入并关闭（EOF），stdout 由读线程逐行送入 channel，主线程用 `recv_timeout` 按截止时间收集，避免死锁。
5. 每个回复按 caseId 归属；收齐后 join 线程并等待子进程退出（1s 超时后 kill）。未回复的用例标 `timeout` 或 `adapter_exited`，继续完成其余案件的报告。
6. 逐 case 比对（spec/12 §4 与 runner-contract §3/§5）：
   - `accepted` 必须等于 `expect.accepted`；
   - `accepted=false` 时 `code` 必须逐字相等；`expect.reason` 存在则 `reason` 逐字相等；
   - `expect.canonical` / `expect.digest` 存在则逐字节/逐字相等；
   - 额外强制适配器义务：accepted 时 `encoding`/`digest` 必有 `canonical`，`digest` 必有 `digest`；accepted=false 必有 `code`。
7. 生成报告（schema `kitx.conformance-report/1`）：`standardVersion`、`adapter`、`platform`（`<os>-<arch>`）、`startedAt`（UTC）、`summary{total,passed,failed,skipped}`、`cases[]`。
   - pass / fail 都带 `observed`（去掉 caseId 的原回复字段）；fail 额外带 `expected`（expect 原对象）与 `detail`（人读原因）；
   - skip 带 `reason:"platform"`；报告不含任何输入原文。

## 报告形状（示意）

```json
{
  "schema": "kitx.conformance-report/1",
  "standardVersion": "1.0.0-draft.1",
  "adapter": "sdk/rust/target/release/kitx-adapter.exe",
  "platform": "windows-x86_64",
  "startedAt": "2026-12-18T00:00:00Z",
  "summary": { "total": 40, "passed": 40, "failed": 0, "skipped": 0 },
  "cases": [
    { "id": "valid/encoding/plain-object", "kind": "valid", "subject": "encoding", "result": "pass",
      "observed": { "accepted": true, "canonical": "{\"a\":1,\"b\":\"x\"}" } },
    { "id": "…", "kind": "invalid", "subject": "encoding", "result": "fail",
      "observed": { "accepted": true }, "expected": { "accepted": false, "code": "invalid_argument" }, "detail": "accepted mismatch: …" }
  ]
}
```

## `--index` 生成的 index.json（示意）

`{"schema":"kitx.conformance-index/1","standardVersion":"1.0.0-draft.1","generatedAt":"…","total":40,"cases":[{"id","kind","subject","file","platforms"?,"retired"?}]}`（pretty 输出，非事实源）。

## 构建与运行命令（已执行；本机首次链接需临时 LIB，见记录 §9.1）

```powershell
cargo build --manifest-path tools/kitx-conformance/Cargo.toml -j 4 --release
./tools/kitx-conformance/target/release/kitx-conformance.exe run --standard ./standard --adapter "./sdk/rust/target/release/kitx-adapter.exe" --out <report.json>
```
