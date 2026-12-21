# M0 CI / Engineering · 约定与待接点

2026-12-17 · 责任人 `m0-ci-engineering`（M0 D + M0 `6）· 入口：[engineering/README.md](../README.md)

**M3 Network CI（重启 round52，2026-12-21）：886 passed / 0 failed / 2 ignored（117 批）、FFI test-support 40、node+cli 195（node lib 86）、console_api 4、console_approvals_wire 3、console_agent_approval_e2e 7、console_approvals_stdio_e2e 4、revocation_audit 3、governance kernel-adapter 40、agent-runtime lib 96、kitx-remote 24、kitx-network 104、lap_persistence 3、lap_auth 5、lap_cli 2、account_offline_wp5_e2e 1（env-gated）、lap_wp4_real_cap_e2e 1（env-gated）、lap_wp4_auth_e2e 1（env-gated）、cap_revocation_e2e 6、discover 4、operator 4、agent_cli 10、draft 7、packages 29、workflow 116×2、FFI release exit 0、gate 51/51 pass（35 steps / 28 logs / 51 checks）。** round52：lifecycle 锁序修复、side_effect_tool/resource 派生与无 wildcard e2e 成立；无新 P0/P1；cargo 886/51；global lifecycle mutex、Barrier single-shot 非 stress、set-wallpaper test-only、scope-only excluded from resources、observer terminal-only、no Console现场 tap；不是 M3 roadmap 完成。

## 文件

| 文件 | 说明 |
|---|---|
| `.github/workflows/m0-ci.yml` | 最小 clean-room CI（初始仅 `windows-latest`） |
| `engineering/ci/Invoke-CheesePipeline.ps1` | 顺序执行 `cheese bootstrap → restore → check → build → test`；记录命令、退出码、耗时、日志；失败即停并原样退出 |
| `engineering/ci/Write-CiContext.ps1` | 运行前 / 后收集源提交、ref、runner、OS、pwsh、dotnet/rustc/cargo/rustup/dart 版本、工作树是否干净 |
| `engineering/ci/Install-PinnedCheese.ps1` | 按 `cheese.lock.json` 浅取固定 commit 的 Cheese 源码并调用其 `scripts/install-cheese.ps1`，把工具目录放进 `GITHUB_PATH` |
| `engineering/ci/cheese.lock.json` | Cheese 固定获取清单；已回填 `status: ready`、`commit: e8c56b78042b8cb628b5d23b1568120f82e189a6`（短 e8c56b7）、`version: 0.1.0` |
| `.cheese/workspace.json`（仓库根） | 正式的 Cheese workspace 配置（Lead 授权后落盘）：tools / restore / check（含 fmt）/ build / test / lockfiles / artifacts / clean |
| `.github/workflows/m1-standard.yml` | M1 Standard CI：Rust / C# / Dart 三语言 conformance 构建与比对（windows-latest） |
| `engineering/ci/Invoke-M1Conformance.ps1` | 用 kitx-conformance 依次运行 Rust / C# / Dart 适配器，写 reports / logs / runs.json |
| `engineering/ci/Compare-ConformanceReports.ps1` | 比对三份 `{id,result,observed.code}` 与 summary；不一致或任意 fail → exit 1 |
| `engineering/ci/m1-dotnet/global.json` | 作为 cwd 的 .NET SDK 选择：10.0.100 + latestFeature → 已装 10.0.x |
| `.github/workflows/m2-kernel.yml` | M2 Kernel CI：workspace cargo check/test/build + acceptance smoke（windows-latest） |
| `engineering/ci/Invoke-M2Acceptance.ps1` | M2 smoke：7 条 CLI 的 JSON/exit-code 断言 + logs/summary；临时 store |
| `.github/workflows/m3-network.yml` | M3 Network CI：workspace gate（--all-targets）+ FFI test-support + fmt + loopback e2e + kitx-network + 三条 single-host live + discover_invoke_cli + operator_peer_grant + FFI release build + cap_revocation_e2e + kitx-remote + lap_persistence + lap_auth + lap_cli + env-gated WP5 account e2e + WP4 legacy/auth real CAP e2e + console_api + governance revocation_audit + governance kernel-adapter + console_approvals_wire + console_agent_approval_e2e + console_approvals_stdio_e2e + agent-runtime lib（windows-latest，35 steps）；round43 未改 workflow，非 roadmap 验收 |
| `engineering/ci/Test-M3GateResults.ps1` | 读 28 个 M3 gate 日志并断言 886+/0、FFI 40+（lib 18+、abi_v1 14+、cap 6+、network_listener 2+）、node+cli 195+（node lib 86+）、console_api 4+（4/4 names）、console_approvals_wire 3+（3/3 names）、console_agent_approval_e2e 7+（7/7 names）、console_approvals_stdio_e2e 4+（4/4 names）、agent-runtime lib 96+、revocation_audit 3+（3/3 names）、governance kernel-adapter 40+、kitx-remote 24+、lap_persistence 3+、lap_auth 5+、lap_cli 2+、account_offline_wp5_e2e 1+（env-gated）、lap_wp4_real_cap_e2e 1+（env-gated）、lap_wp4_auth_e2e 1+（env-gated）、kitx-network 104+、discover 4+、operator 4+、cap 6+、三条 live 各 1+、loopback/snapshot 证据、Finished 与 FFI release Finished；写 gate-summary（51 checks / 28 suites） |
| `.github/workflows/m4-intelligence.yml` | M4 Intelligence CI：workspace gate（--all-targets）+ FFI test-support + kitx-workflow test-support + kernel-adapter + governance kernel-adapter + CLI targets + harness import + agent-runtime lib + node lib + kitx-packages + trusted_keys_cli + observability + fmt（windows-latest） |
| `engineering/ci/Test-M4GateResults.ps1` | 读 M4 gate 日志并断言 784+/0、FFI 24+、workflow test-support/kernel-adapter 各 116+、governance kernel-adapter 29+、kitx-cli targets 35+（agent_cli 10+ / draft_cli 7+ / trace_privacy_cli 1+ / workflow_cli 7+ / workflow_scenario_cli 10+）、harness import 8+、agent-runtime lib 95+、node lib 42+、kitx-packages 29+（kxp_install 24+）、trusted_keys_cli 13+、kitx-cli lib 16+、workflow/harness observability 各 5+、AllowAllBroker gate test 名、Finished；写 gate-summary |

日志默认写 `artifacts/ci/`；仓库 `.gitignore` 已忽略 `artifacts/`，不会污染工作树。

## M1 Standard CI（`.github/workflows/m1-standard.yml`）

- **触发**：push / PR base `dev=main`、`workflow_dispatch`；`windows-latest`、`timeout-minutes: 60`、`permissions: contents: read`、`concurrency: m1-standard-<ref>` 不取消。`m0-ci.yml` 未改。
- **工具链**：Rust `1.99.0`（`rustup toolchain install 1.99.0 --profile minimal --component rustfmt --component clippy`；根 `rust-toolchain.toml` 固定）；.NET SDK 10（`actions/setup-dotnet@v4`，`dotnet-version: '10.0.x'`）；Dart `3.13.5`（`dart-lang/setup-dart@v1`，`sdk: '3.13.5'`）。2026-12-17 查 `releases-index.json` 显示 .NET latest SDK `10.0.405`；Dart archive 的 3.13.5 VERSION 存在（date 2026-09-29）。
- **`engineering/ci/m1-dotnet/global.json` 的作用**：KitX 根没有 global.json；多 SDK 并存时 `dotnet --version` 会选 runner 最新（11.x，M0 首跑已见）。该文件 `{ "version": "10.0.100", "rollForward": "latestFeature", "allowPrerelease": false }` 让 .NET muxer 选中已装的 10.0.x；因此 “Record toolchain versions” 与 `dotnet build` 两步的 `working-directory` 均为 `engineering/ci/m1-dotnet`（build 传入 `$env:GITHUB_WORKSPACE/sdk/dotnet/...csproj` 绝对路径）。若版本断言不是 `^10\.` 则提前 exit 1。
- **构建命令**（除注明外 cwd 为 repo root）：
  - `cargo build --manifest-path sdk/rust/Cargo.toml --lib --bins -j 4 --release`
  - `cargo build --manifest-path tools/kitx-conformance/Cargo.toml -j 4 --release`
  - `cargo test --manifest-path sdk/rust/Cargo.toml -j 4 -- --test-threads=4`
  - `dotnet build $env:GITHUB_WORKSPACE/sdk/dotnet/KitX.Conformance.Adapter/KitX.Conformance.Adapter.csproj -c Release -m:4`（cwd = `engineering/ci/m1-dotnet`）
  - cwd = `sdk/dart`：`dart pub get` → `New-Item -ItemType Directory -Force build` → `dart compile exe tool/kitx_conformance_adapter.dart -o build/kitx_conformance_adapter.exe`（`dart compile exe` 不会自建 build 目录，本地曾报 Error 254）
- **产物路径（Windows）**：`sdk/rust/target/release/kitx-adapter.exe`、`tools/kitx-conformance/target/release/kitx-conformance.exe`、`sdk/dotnet/KitX.Conformance.Adapter/bin/Release/net10.0/KitX.Conformance.Adapter.exe`、`sdk/dart/build/kitx_conformance_adapter.exe`。
- **三次运行**：`pwsh -NoProfile -File engineering/ci/Invoke-M1Conformance.ps1 -OutputDirectory $env:M1_OUT_DIR` → 对 Rust / dotnet / dart 各调一次 `kitx-conformance run --standard <abs>/standard --adapter <abs adapter path> --out <report>`，不传 `--index`。产出 `artifacts/m1-standard/reports/{rust,dotnet,dart}.json`、`logs/*.log`、`runs.json`。runner 会给 adapter 子进程设 `KITX_STANDARD` / `KITX_STANDARD_DIR`（job env 也设了同样的绝对值作为兜底）；Windows 路径在 `--adapter` 串中统一转成 `/`。默认每用例超时 2000 ms（本地三份 AOT/exe 报告为 40/40，0.2–0.3 s）。
- **比对**：`pwsh -NoProfile -File engineering/ci/Compare-ConformanceReports.ps1 -ReportDirectory "$env:M1_OUT_DIR/reports" -OutputDirectory $env:M1_OUT_DIR` → 校验 schema `kitx.conformance-report/1`、每份 summary 与 cases 一致、任一 failed>0 即 fail；逐 id 比较三份 `{id,result,observed.code}`（accepted=true 时缺失 code 归一为 null）与 `summary{total,passed,failed,skipped}`、`standardVersion` 必须一致；缺/多 id 也 fail。写 `artifacts/m1-standard/comparison.json`、`comparison.md`（并 append `$GITHUB_STEP_SUMMARY`）；失败 exit 1。
- **Artifact**：`m1-standard-evidence-<run_id>-<run_attempt>`（`artifacts/m1-standard`，`if: always()`，14 天）；含 reports、logs、runs.json、comparison 与 `toolchain-versions.txt`。
- **本地轻量验证（未重建）**：两个 PS 脚本 Parser 0 errors；PyYAML 解析 m0 / m1 workflow 通过（m1 15 steps）；Compare 对三份真实报告的临时副本 → exit 0，三语言 40/40 一致；改 dart 一例 `observed.code` → exit 1 且 differences=1；改 dotnet `summary.passed=39` → exit 1 且 problems=3；用已有 M1 构建产物跑 Invoke+Compare → 三 lane exit 0、40/40、comparison pass。**本地未运行重构建；M1 workflow 已在 GitHub Actions 跑通：run 50116666868 success（三语言 40/40、comparison pass，19 steps）；首跑 50116093261 因 .gitignore 漏跟踪 sdk/rust/src/bin/kitx-adapter.rs 失败，修复 commit 2d9b5891 后通过。**


## M2 Kernel CI（`.github/workflows/m2-kernel.yml`）

- **触发**：push / PR base `dev=main`、`workflow_dispatch`；`windows-latest`、`timeout-minutes: 60`、`permissions: contents: read`、`concurrency: m2-kernel-<ref>` 不取消。`m0-ci.yml` / `m1-standard.yml` 未改。
- **Rust + 上下文**：`rustup toolchain install 1.99.0 --profile minimal --component rustfmt --component clippy`（根 `rust-toolchain.toml` 固定）；断言 `rustc --version` 为 `^rustc 1\.99\.0 `；写 `artifacts/m2-kernel/context.txt`（commit/event/ref/runner_os/rustc/cargo）。
- **构建 / 测试（cwd = repo root；stdout+stderr 各写 `artifacts/m2-kernel/logs/0{1,2,3}-{check,test,build}.log`）**：
  - `cargo check --workspace --all-targets --locked -j 4`
  - `cargo test --workspace --locked -j 4 -- --test-threads=4`（Lead 的 M2 集成编译轮结果：98 passed / 0 failed / 1 ignored；workflow 只看 exit 0，不硬编码测试数）
  - `cargo build --workspace --locked -j 4` → `target/debug/kitx.exe`
  - 每条命令用 `$ErrorActionPreference='Continue'` + `Tee-Object` 记录日志，再显式取 `$LASTEXITCODE` 并 `exit $code`；失败阻断。
- **M2 acceptance smoke**：`pwsh -NoProfile -File engineering/ci/Invoke-M2Acceptance.ps1 -OutputDirectory $env:M2_OUT_DIR -WorkRoot $env:RUNNER_TEMP`。
  - 每次运行创建独立 `<RUNNER_TEMP>/kitx-m2-acceptance-<guid>/store`，脚本拒绝 repo 内的 store；所有 capabilities / invoke 的 `--store` 都传这个临时目录（`packages install` 也传）。不读默认 store、不写 repo。`KITX_STANDARD`/`KITX_STANDARD_DIR` 在 job env 与脚本内都指向 repo `standard`。
  - 7 条 CLI、36 个断言（断言失败仍尽量跑完其余场景，最后 exit 1）：
    1. `capabilities --identity tester --store <tmp> --json` → 0：`kitx.system.info@1` 存在且 available=true、providerId=`kitx.builtin.system`；安装前 greet 不可用。
    2. `invoke kitx.system.info@1 --identity tester --store <tmp> --json` → 0：status=succeeded；output `os=windows`、`arch=x86_64`、`pointerWidthBits=64`、`byteOrder=little`、`cpuCount>0`；binding capability/major/providerId 正确。
    3. `packages install runtime/packages/examples/hello-kitx-0.2.0-m2.kxp --store <tmp> --json` → 0：packageId `kitx.example.hello-kitx`、version `0.2.0-m2`、alreadyInstalled=false、providers 含该 provider、installDir 在 temp store 下、signature.status=absent。
    4. `capabilities --identity tester --store <tmp> --json`（安装后）→ 0：`kitx.example.greet@1` available=true、providerId=`kitx.example.hello-kitx`。
    5. `invoke kitx.example.greet@1 --name Dynesshely --identity tester --store <tmp> --json` → 0：status=succeeded、`output.message == "Hello, Dynesshely!"`、binding=`kitx.example.hello-kitx`。
    6. `invoke kitx.system.info@1 --identity tester --grant none --store <tmp> --json` → **8**：status=failed；error.code `permission.denied`、layer `permission`、details.missing 含 `kitx.system.info@1`。
    7. `invoke kitx.example.greet@1 --input {} --identity tester --store <tmp> --json` → **2**：status=failed；error.code `invalid_argument`、layer `contract`、details.reason `missing`、message 含 `missing required field: name`。
  - 证据：`artifacts/m2-kernel/logs/<nn-case>.stdout.log` / `.stderr.log`、`acceptance-summary.json`（status/checks/commands/storeDirectory/failures）与 `acceptance-summary.md`；脚本同时 append `$GITHUB_STEP_SUMMARY`；任一检查 fail → exit 1。
- **最终工作树断言**：成功后 `git status --porcelain` 必须为空（target/artifacts 已忽略；store 在 runner temp），否则 fail。
- **Artifact**：`m2-kernel-evidence-<run_id>-<run_attempt>`（`artifacts/m2-kernel`，`if: always()`，14 天）：context.txt、01-check.log、02-test.log、03-build.log、smoke stdout/stderr logs、acceptance-summary.{json,md}。
- **本地验证（未重构建）**：PyYAML `m2-kernel.yml` OK（10 steps）；`Invoke-M2Acceptance.ps1` Parser 0 errors；复用已有 `target/debug/kitx.exe` + TEMP store 轻量实跑脚本 → **36/36 checks PASS、7 commands**（exit 0/0/0/0/0/8/2），acceptance-summary status=pass。**M2 workflow 已跑通：run 50138391687 success（13 steps，36/36 checks，108 passed / 0 failed / 1 ignored；同 push 的 M0 50138391346 / M1 50138391279 success；commit 86ef0658）。**


## M3 Network CI（`.github/workflows/m3-network.yml`）

- **状态（2026-12-21，M3 重启第 29 轮 / m3-review round52）：lifecycle 锁序修复、side_effect_tool/resource 派生与无 wildcard e2e 成立；无新 P0/P1；可增量提交，仍不是 M3 roadmap 完成。** 最终门禁（BelowNormal、-j4、串行）：workspace **886 passed / 0 failed / 2 ignored**（117 批）、FFI test-support **40**、kitx-node+kitx-cli **195**（node lib **86**）、**console_api 4**、**console_approvals_wire 3**、**console_agent_approval_e2e 7**、**console_approvals_stdio_e2e 4**、**revocation_audit 3**、**governance kernel-adapter 40**、**agent-runtime lib 96**、kitx-remote 24、lap_persistence 3、lap_auth 5、lap_cli 2、account_offline_wp5_e2e 1（env-gated）、lap_wp4_real_cap_e2e 1（env-gated）、lap_wp4_auth_e2e 1（env-gated）、kitx-network 104、cap_revocation_e2e 6、discover 4、operator 4、三条 live 各1；另本地 agent_cli **10**、draft_cli **7**、packages **29**、workflow test-support **116**、workflow kernel-adapter **116**；FFI release exit0、check/build/fmt exit0；gate **51/51 PASS**（28 suites）。
- **Round42 安全加固**：`read_frame_bounded` 用 `BufRead::fill_buf/consume` 分块扫描，`RAW_LIMIT=MAX_FRAME_BYTES+1`（4MiB payload + 至多一个 CR）；超限立即 `TooLarge` 不缓存巨行、不再读剩余，回 `ErrorFrame protocol.frame_too_large` **id omitted** 后关闭；exact MAX+CRLF 接受；正常/空行/EOF 语义保留。`ApprovalView` 用显式白名单（`sanitize_agent_action` / `sanitize_workflow_card`）：input 与未知字段不复制，`to_json`/`digest_material` 重新净化，手写 Debug 不打印 action/workflow/summary；`ActionRequest` Debug 仅 digest、`AgentRunStartRequest` Debug 仅长度。**workflow prompt/description/source 仍是自由文本审批摘要（不是工具 input）；若未来放 raw input 需再收紧**。e2e 仍用 memory pipes（非 OS pipe）；**Console UI real pending/visual 仍未验**。
- **Console approvals Phase1+2（round38/39）**：`ApprovalRegistry` 内存 pending/terminal，TTL 默认 **300s**（assembly；register 接受 caller expiry，无全局上限）、pending 64 / per-run 16、terminal ring 256、card≤256KiB、list limit≤200；register/list/resolve/resolve_legacy/cancel/expire；pending/approved/denied/expired/cancelled；同 decision 幂等、不同 conflict、stale digest 拒绝；resolve 锁内 remove pending（one-shot）；`AgentRunHost` fail-closed、worker 线程、server 主循环不阻塞、RecorderRegistry+RecorderGovernanceApproval dispatcher per-run/trace 路由；**approvals.list/resolve、run.start/status/cancel 仅 stdio 控制面**；run.cancel 只取消该 run pending approvals。
- **真实 assembly success e2e（round39）**：`build_assembled` → run.start → pending → 测试直接 insert narrow per-run agent_session Grant（require_approval=true，**test-only；Console 无 grants.create**）→ approve+expectedDigest → governance Allow → Provider executes → run.status completed/exit0/error null/pending0/cancelRequested false；audit exactly1 Allow grantId matches、usage.calls_used>=1；deny/cancel 不执行。console_agent_approval_e2e 直调 Node 方法（round41 stdio e2e 另测真实 NDJSON）。
- **Console approvals stdio e2e（round41/42）**：server.rs 抽出 `serve_stdio_io<R,W>` 流参数，`serve_stdio` wrapper 仍 stdin/stdout、无 auth、无 test hook；e2e 用 in-memory full-duplex ChannelReader/Writer + 独立 server 线程，发真实 `{protocol:1,id,method,params}` NDJSON 行并逐帧断言 protocol/id/ControlResult/ErrorFrame。Success：ready/ping→run.start→pending→pending 时 ping 仍 pong→insert narrow per-run Grant(test-only)→approve+expectedDigest→run.status completed/exit0/pending0→Allow audit exactly1；deny/cancel 不执行；unknown approval 真实 ErrorFrame approval.not_found；无 raw input；shutdown join；round42 增加 oversized id-omitted+close 与 exact MAX+CRLF 测试（e2e 4）。**e2e 是内存 pipe 非 OS pipe；per-run Grant test-only。**
- **Console Node API + revoke audit（round33–37）**：grants.list/revoke、audit.list、invocations.list；GrantStore revoke_with_outcome 唯一 NewlyRevoked 写一条 AuditDecision=Revoked；2-thread/8-thread tests。同 OS 用户 stdio trust boundary、无 caller auth（actor local_user/local-stdio 仅标签）；其他 revoke 路径未审计；invocations 内存200非持久；no events.poll。
- **Console UI（round34–52）**：Grants/Audit/Invocations + approvals/run UI wired（round40）与 DTO mapping；approve/deny 选卡→确认→Confirm+expectedCardDigest，Cancel 不发；默认 u-local 安全；finish-only completed 非授权成功；FakeNode24 真实子进程；Smoke26；UI click/visual 未验；round43 approvals 分页 limit50 + offset/filter/hasMore + 2s auto-refresh；KITX_CONSOLE_SMOKE=1 gate auto flags；--probe-expect；round44 always-poll 2s even pending0、explicit rearm、OnClosing Stop；fake populated 120 test-only；round45 tick finally guard、close-during-tick fake slow、--auto-agent fake handler 真实验证（env gate）；round46 real Node pending/deny via --probe-approval/--auto-approval；round47 approve blocker + auto-approval hard assertions；round48 run.authorize narrow Grant Node e2e success；round49 real Console authorize_approve success（default u-local，two-step，no wildcard，audit2，usage1，revokedAt）；round50 agent invocation terminal trace observer 写同一 cap200 ring（no input/output，no live/dedup，synthetic requestId；round51 agentRunId exact AND filter + DTO optional + UI badge/filter（需完整 runId）+ FakeNode fixture3 + Smoke26；round52 lifecycle mutex/Barrier race + test-only set-wallpaper side_effect_tool/resource e2e；no persistence。
- **Console timer shutdown guard & fake agentrun（round45）**：OnAutoRefreshTimerTick 入口 busy→return，`_closed||_closing`→Stop+return；每次 await 后检查 `_closed||_closing`；finally 若 closed/closing→Stop+log skip Render，否则 Render；OnSessionChanged Post 前 `!_closed&&!_closing`；OnClosing Stop+`_closing`，OnClosed/CloseAfterCleanup Stop。Close-during-tick fake approvals-slow：首次 list instant、后续3s；timer ON/approvals total120；OnClosing wasEnabled=true、tickObserved=false、log skip Render、exit0 6.3s、no leftover。`--auto-agent` 在 auto env gate 内（无 env exit2 不创建窗口/Node）；Connect→auto-pages→RunAutoAgentRunSmokeAsync→ShowPage agentrun→默认 goal/script→直接调用真实 OnAgentStartClick handler；fake agentrun-polls 前两次 running、第三次 completed exit0 endedAt；timer ON started running ticks0→auto-refresh running→OFF→completed→final ticks2 timerOFF。**P2：fake host test-only；round46 已通过 probe-approval/auto-approval 验证真实 Node default u-local pending/deny（no approve+Grant、no click/pixel）；Smoke26 新增 run.authorize fake 用例；无 persistence。** 该轮历史 CI 870/51 checks 不变；build 0w/0e、Smoke26、probe PASS。
- **Console real pending approval（round46）**：真实 Node `--stdio` default u-local grants0；`--probe-approval`（KITX_CONSOLE_SMOKE=1，headless）run.start search_capabilities→call_tool kitx.system.info@1→finish → run running pendingApprovals1 → approvals.list real card apr-0001（read_only_tool、pending、system.info@1、reason Ask、effects pure、permissions0、requiresApproval false、digest、no input field）；500ms still pending/running；无 grant/无 auto approve；只 Console deny+digest → denied/local-stdio/once/already false；run terminal completed exit0 pending0 error null，但 audit0/inv0 证明 tool 未执行（exit0 仅来自 finish，不是工具成功）。`--probe-approval` 不能与 --probe 同用、无 env exit2、有显式 fail exit1 断言。`--auto-approval`（env gate，无 env exit2）真实窗口 handler：auto-pages→RunAutoApprovalSmokeAsync→ShowPage agentrun→ApprovalProbeScript→real OnAgentStartClick→pending1→approvals page select real ApprovalRow→BeginApprovalConfirmation(deny) digestMatches→real OnConfirmApprovalClick→resolve denied→terminal→audit0/inv0→PASS→timer off。**Round47：auto-approval smoke 已改硬断言，terminal/audit/inv 等不匹配 set Program.SmokeExitCode=1→exit1（fake duplicate run.start exit1 12.6s）；real default auto-approval PASS exit0 13.1s。Round49 已新增 `--probe-approval-authorize` / `--auto-approval-authorize` 真实成功路径（two-step，no wildcard，audit2，usage1，revokedAt）；无 mouse click/pixel；Smoke26；no persistence；不是 Console 完成。
- **Console approve attempt → blocker（round47）**：dev-test identity `console-ui` → local_user/u-kitx-test-console-ui grants1 wildcard grant-test-console-ui（subject local_user usage0）；run.start same script → pending1/running；500ms still pending；approve+digest → approved/decision approve/once/local-stdio/already false；run terminal completed **exitCode=8** pending0 error null；**audit.total=1 decision=deny errorCode=permission.denied missing=kitx.system.info@1 grantId=null principal=agent_session/run-… onBehalfOf local_user；invocations.total=0；wildcard grant usage callsUsed 0→0**。**approve 只解除 Agent Ask；governance 仍要求匹配的 agent_session principal Grant；local_user wildcard 不是 agent_session onBehalfOf、不继承，fail-closed 是预期 blocker；不能为通过而自动扩大 local_user grant**。`--probe-approval-approve` 需 KITX_CONSOLE_SMOKE=1 + `--dev-test-identity`，不能与 --probe/--probe-approval 同用；无 env/无 dev/同 --probe 均 exit2；**exit0 表示 outcome=success(Allow+invocations≥1) 或 governance_denied(known blocker)，exit0 不是 approve 成功；命令名有 CI 误读风险（P2）**。Round48：Node e2e 新增 run.authorize 显式窄 agent_session Grant 成功路径（Allow exactly1/usage1/revokedAt）。Round49：Console probe/auto-approval-authorize 已接 run.authorize + approve 真实成功（two-step，before-confirm grants0，no wildcard，audit2=Allow1+waiting1，usage1，revokedAt）；旧 `--probe-approval-approve` 仍只 blocker；no mouse click/pixel；no persistence；Smoke26；不是 Console 完成。
- **run.authorize narrow agent-session Grant（round48）**：`authorize_pending` 在 ApprovalRegistry 锁内复核 pending/digest/expiry → issue（GrantStore insert）并记录 authorized_grant_id；同卡第二次 reused=true 原 grantId，terminal/expired 不复用；AgentRunHost 仅对 running、card.run_id/digest 匹配的 agent read_only/side_effect_tool 卡授权；subject=agent_session(runId).on_behalf_of(default)，issuer=grant_issuer，exact capability id@major + kernel contract resources，maxCalls=1、requireApproval=true、expiresAt=card expiry、delegable=false，no wildcard；AuthorizationScopeHint 仅 UI 提示不参与 digest；run.authorize 不信 hint、重新派生精确 scope。生命周期：worker 结束 run_finished、cancel run_cancelled、fail run_failed、expiry sweep 调 revoke_run_grants/revoke_with_outcome；grant.issued/grant.revoked 独立 ring256（not wired Console UI）。e2e：approve→completed exit0→Allow exactly1→usage.callsUsed1→revokedAt nonnull；cancel/deny/without-authorize/stale 负例；**console_agent_approval_e2e→6、node lib→81、workspace→880**。approvalId 修复：wire approvalId = raw_approval_id-run_id、request_id 同，解决 per-run apr-0001 全局冲突；同 run 兼容原 request_id。Round52 fix：lifecycle global mutex 串行 authorize/finish/cancel/mark_failed，Barrier race 无 active grant/binding；剩余 P2：global mutex throughput limited、Barrier single-shot；grant audit ring not wired UI；run.authorize still stdio trust no caller auth；Round49 Console probe-approval-authorize/auto-approval-authorize wired with success; no click/pixel。
- **Console run.authorize + approve success（round49）**：`--probe-approval-authorize` default u-local grants0；pending authorizationScope eligible=true subject=agent_session/run-… onBehalfOf local_user/u-local capabilities=[kitx.system.info@1] resources=[] maxCalls1；wrong digest→approval.stale（grants.total0、card pending）；correct digest run.authorize（strict 3 fields）→grant reused=false issuer=local_user/u-local subject=agent_session onBehalfOf local_user capability only kitx.system.info@1 resources[] maxCalls1 expiry same requireApproval=true delegable=false；repeat→reused=true same grantId；grants.total1；resolve approve→approved/once→completed exit0 pending0；**audit.total2=Allow exactly1 grantId match + waiting_for_approval；usage.callsUsed1 revokedAt非空**。`--auto-approval-authorize` real handler：OnAgentStartClick→pending1→real ApprovalRow→BeginApprovalConfirmation(authorize_approve)→confirm（before confirm grants0）→run.authorize→approvals.resolve approve same digest；main button only eligible，advanced approve-only 保留；gate negatives exit2。Round50 已补 agent tool call→invocations（见下）；Round52 用 test-only set-wallpaper e2e 覆盖 side_effect_tool + resource.read media:image/*（scope-only excluded），无 wildcard；advanced approve-only 未 auto-tested；grant audit ring 未接 UI；stdio trust 无 caller auth；no mouse/pixel；no grants.create/persistence；Smoke26。
- **Agent invocation observability（round50）**：AgentRunHost terminal trace observer 解析 `report.payload.trace.envelopes[]` kind=tool_call_finished（fallback events），字段 invocationId/capability/status/failure.code/durationMs；只写摘要、无 input/output；policy/cancel 无 tool_call_finished 不造条目；observer 由 Node::set_agent_run_host 安装。NodeInvocationObserver 持 Weak<NodeCore>，push_front 同一 recent_invocations ring cap200 pop_back；普通 invoke 无 agentRunId，agent entry 带 optional agentRunId JSON。e2e：success 后 invocations.list 1 条（agentRunId=runId、kitx.system.info@1 major1、succeeded、traceId、startedAt>0、durationMs、principal agent_session onBehalfOf、error absent、no input/includeProcess）；approve-only without authorize → failed+errorCode；deny/cancel 无 entry；stdio 真 NDJSON 同样；ring 205→200 newest first。**P2：只 terminal trace 一次性写（无 live in-flight）；同 invocationId 无 dedup；requestId 合成 agent-{invocationId}；Round51 adds agentRunId exact filter and DTO/UI badge/filter; only tool_call_finished（policy/cancel 不造假）；no persistence。** round50 node lib→83/workspace→882；round51 →84/883；agent e2e6 unchanged assertions strengthened。
- **invocations agentRunId filter + UI（round51）**：`InvocationsListWire.agent_run_id` Option；protocol `read_optional_text` 拒空字符串；Node filter 与 status/capability/major/traceId 为 AND、agentRunId exact-only；普通 invoke agent_run_id=None 不匹配；total/offset/hasMore 过滤后计算；protocol tests + node multiple-run filter/paging tests。DTO `NodeInvocationSummary.AgentRunId` optional；client 仅 trim 后非空白时发送 agentRunId；`InvocationRow.AgentRunId/HasAgentRunId` badge/details + UI filter box（需手输完整 runId）。FakeNode fixture3 mixed exact AND/unknown/trace；Smoke26 断言 agentRunId parsed、ordinary nil、failed nil、filter/AND/unknown/trace。真实 `--probe-approval-authorize` terminal invocations.total1=invocation agentRunId=runId、succeeded、system.info；audit Allow1+waiting1、usage1/revokedAt 不变。**P2：exact-only（无 prefix/fuzzy）、UI 需完整 runId 手工输入；observer terminal-only（无 live）；no dedup；no persistence；smoke26。** node lib +1→84、workspace +1→883。
- **lifecycle lock + side_effect_tool/resource e2e（round52）**：HostInner.lifecycle global Mutex 串行化 authorize（running check→scope→registry.authorize_pending insert→binding）与 finish（terminal+revoke）/cancel/mark_failed；锁序 lifecycle→run table/registry/authorizations→GrantStore，无反向；authorize 失败/binding poison revoke。Race test authorize_and_terminal_finish_race_never_leaves_active_grant 用 Barrier authorize vs mark_failed 断言无 active grant/binding。side_effect/resource e2e：test-only provider kitx.desktop.set-wallpaper@1；effects writes→side_effect_tool；permissions resource.read media:image/* + scope-only desktop.wallpaper.write；hint capabilities [set-wallpaper@1]，resources media:image/*，maxCalls1，expiry；run.authorize same；GrantStore cap only set-wallpaper@1、resources only media:image/*（scope-only NOT resource）、maxCalls1、requireApproval true、delegable false；approve→completed exit0、Allow exactly1 grantId/matched_requested/matched_resources media:image/*、no Deny、usage1、revokedAt、invocation set-wallpaper succeeded no IO；no wildcard。**e2e7（added console_agent_run_side_effect_tool_authorization_uses_contract_resource_scope）、node lib86、workspace886、node-cli195。** P2：global lifecycle Mutex throughput limited；Barrier single-shot not stress；set-wallpaper provider test-only；observer terminal-only；no Console现场 tap。
- **认证 LAP（round29）**：真 CAP 3 state-dir e2e **1 passed / 5.52s 非 skip**（脚本 env）；R18P1-02 仅按 authenticated coordinator 关闭/降级，不是 consensus/BFT/security-fixed；member book 本地输入无权威签名、fencing 本地 high-water、3 state dirs 同机、legacy coordination 仍在。
- **Console scaffold（round31/32）**：KitX.Console.Node protocol-1 stdio adapter、KitX.Console.Smoke headless（FakeNode 14/14 + total Smoke **24/24**）、KitX.Console.App 最小 Avalonia 启动页（11.3.22 from global NuGet cache，nuget.config 未改；App+Smoke build 0w/0e；dev probe hard assertions PASS）。**App/Console 未纳入 m3-network.yml；后续 dotnet CI**。
- **范围/边界（不可扩大）**：门禁是 loopback/本地状态和单元测试增量，非 roadmap M3 验收；认证 LAP 是 authenticated coordinator 不是 BFT；FFI LAN 仅 Linux x86_64 C harness + VM + testOnly simulated camera，LAN revoked 未测；C harness 仅 Linux、Android/iOS/Dart/Flutter 未跑；ResourceBytes 无 cap、SimulatedCamera testOnly 无编译期门；workflow text 仍自由文本、approvals/run 无全局并发上限/TTL上限/nested input 等 P2。**不是 M3 roadmap 完成**。
- **触发/公共配置**：push / PR base `dev=main`、`workflow_dispatch`；`windows-latest`、`timeout-minutes: 60`、`permissions: contents: read`、`concurrency: m3-network-<ref>` 不取消；`M3_OUT_DIR=artifacts/m3-network`、`KITX_STANDARD`/`KITX_STANDARD_DIR` 指向 repo `standard`；Rust 1.99.0；`context.txt` 记录 commit/event/ref/runner_os/rustc/cargo。
- **门禁步骤（共 35 steps；cwd=repo root；各步 `$ErrorActionPreference='Continue'` + `2>&1 | Tee-Object` + 显式 `$LASTEXITCODE` → `exit $code`）**：
  1. `cargo check --workspace --all-targets --locked -j 4` → `01-check.log`
  2. `cargo test --workspace --locked -j 4 -- --test-threads=4` → `02-test.log`（**886 passed / 0 failed / 2 ignored，117 批**）
  3. `cargo build --workspace --all-targets --locked -j 4` → `03-build-all.log`
  4. `cargo test -p kitx-node-ffi --features test-support --locked -j 4 -- --test-threads=4` → `04-ffi-test.log`（40）
  5. `cargo fmt --all -- --check` → `05-fmt.log`
   6. `cargo test -p kitx-node -p kitx-cli --locked -j 4 -- --test-threads=4` → `06-node-cli.log`（**195 passed**，31 块；node lib **86**；含 console api4、approvals wire3、agent approval e2e **7**、stdio e2e4、agent_cli10、draft7）
  7. `cargo test -p kitx-network --locked -j 4 -- --test-threads=4` → `07-network.log`（104）
  8–10. 三条 single-host live 各1
  11. `discover_invoke_cli` → 4
  12. `operator_peer_grant` → 4
  13. `cargo build -p kitx-node-ffi --release --locked -j 4` → `13-ffi-release.log`（无 test-support）
  14. `cap_revocation_e2e` → 6
  15. `kitx-remote` → 24
  16. `lap_persistence` → 3
  17. `lap_cli` → 2
  18. `account_offline_wp5_e2e` → 1（env-gated skip）
  19. `lap_wp4_real_cap_e2e` → 1（legacy coordination，env-gated skip）
  20. `lap_auth` → 5
  21. `lap_wp4_auth_e2e` → 1（env-gated skip；真实 5.52s 由脚本）
  22. `cargo test -j 4 --locked -p kitx-node --test console_api -- --nocapture --test-threads=1` → `22-console-api.log`（4）
  23. `cargo test -j 4 --locked -p kitx-governance --test revocation_audit -- --nocapture --test-threads=1` → `23-governance-revocation-audit.log`（3）
  24. `cargo test -p kitx-governance --features kernel-adapter --locked -j 4 -- --test-threads=4` → `24-governance-kernel-adapter.log`（40）
  25. `cargo test -j 4 --locked -p kitx-node --test console_approvals_wire -- --nocapture --test-threads=1` → `25-console-approvals-wire.log`（3）
  26. `cargo test -j 4 --locked -p kitx-cli --test console_agent_approval_e2e -- --nocapture --test-threads=1` → `26-console-agent-approval-e2e.log`（**6**）
  27. `cargo test -j 4 --locked -p kitx-cli --test console_approvals_stdio_e2e -- --nocapture --test-threads=1` → `27-console-approvals-stdio-e2e.log`（**4 passed**：success/deny+cancel/oversized id-omitted+close/exact boundary）
  28. `cargo test -p kitx-agent-runtime --lib --locked -j 4 -- --test-threads=4` → `28-agent-runtime-lib.log`（**96 passed**）
- **live 运行注意**：三条 live 仍单机 loopback，串行 `--test-threads=1` + `--nocapture`；UDP 回环偶发 flaky，读日志区分 flake/回归。
- **日志断言（`engineering/ci/Test-M3GateResults.ps1`）**：读 **28 logs**；workspace ≥886/0（ignored2、117 块）、FFI≥40/0（lib≥18、abi_v1≥14、cap≥6、network_listener≥2/2）、node+cli≥195/0（node lib≥86）、**console_api≥4/4 names**、**console_approvals_wire≥3/3 names**、**console_agent_approval_e2e≥7/7 names**、**console_approvals_stdio_e2e≥4/4 names**、**revocation_audit≥3/3 names**、**governance kernel-adapter≥40/0**、**agent-runtime lib≥96/0**、kitx-remote≥24、lap_persistence≥3、lap_auth≥5、lap_cli≥2、env-gated WP5/WP4/legacy/auth、cap≥6、discover≥4/4、operator≥4/4、三条 live≥1、01/03 Finished、05 fmt exists、13-ffi-release Finished；写 gate-summary（**51 checks / 28 suites**）。caveats 含 bounded fill_buf/consume、frame_too_large id omitted/close、exact MAX+CRLF、ApprovalView whitelist/Debug、workflow free-text 边界、e2e memory pipes、per-run Grant test-only、Console UI real pending 已验（deny）；click/visual 未验、其他 revoke 路径未审计、同 OS trust/no caller auth。Round52 caveats: lifecycle global mutex lock order (lifecycle→run table/registry/authorizations→GrantStore), Barrier authorize vs mark_failed race no active grant/binding, side_effect_tool/resource e2e via test-only kitx.desktop.set-wallpaper@1, scope-only desktop.wallpaper.write excluded from resources, no wildcard, Allow1/usage1/revokedAt/invocation no IO; e2e7/node lib86/workspace886; global serialization/one-shot Barrier/test-only provider/terminal-only/no Console现场 tap；not roadmap completion。
- **最终工作树断言**：成功后 `git status --porcelain` 必须为空（target/artifacts 已忽略）。
- **Artifact**：`m3-network-evidence-<run_id>-<run_attempt>`（`artifacts/m3-network`，`if: always()`，14 天）：context.txt、01-check.log … 28-agent-runtime-lib.log、gate-summary.{json,md}（28 logs）。
- **本地门禁（2026-12-21 13:00:44–13:01:45，BelowNormal、-j4、串行）**：check exit0（287ms）；workspace **886/0/2**（117 块，14.38s）；FFI40（4.99s）；node+cli **195**（31 块，17.58s；node lib86）；**console_approvals_stdio_e2e4**（0.61s）；console_approvals_wire3（0.20s）；**console_agent_approval_e2e7**（0.61s）；console_api4（0.24s）；revocation_audit3（0.15s）；governance kernel-adapter40（0.34s）；agent-runtime lib96（0.17s）；agent_cli10（0.43s）；draft_cli7（0.75s）；cap6（3.89s）；kitx-remote24（0.47s）；kitx-network104（0.61s）；discover4（5.85s）；operator4（0.77s）；lap_persistence3（0.21s）；lap_auth5（0.45s）；lap_cli2（0.68s）；三条 live 各1（0.74/0.35/0.40s）；account/WP4/auth e2e 各1（skip）；FFI release exit0（225ms）；build all-targets 308ms；fmt1.52s；额外 packages29（1.04s）、workflow test-support116（0.46s）、workflow kernel-adapter116（0.44s）。日志/gate 摘要见 .meta relaunch records。本轮 R52 有 Rust 改动，门禁全量重跑。
- **本地 gate 自测**：用 `m3-ci-r52-*` 日志 → **51/51 PASS**（workspace886/0/2、ffi40、lib18、abi14、network_listener2、cap6、node+cli195、node lib86、console_api4、console_approvals_wire3、console_agent_approval_e2e7、console_approvals_stdio_e2e4、revocation_audit3、governance kernel-adapter40、agent-runtime lib96、remote24、lap_persistence3、lap_auth5、lap_cli2、WP4/Auth e2e skip、WP5 skip、kitx-network104、三条 live1、discover4、operator4、FFI release Finished）。
- **未在 CI gate 跑 / 仍开放**：lifecycle 全局 Mutex 串行化所有 run 的 authorize/finish（正确性优先，throughput limited）；Barrier race test 单次不是压力循环；side_effect provider set-wallpaper test-only，未接真实 provider；observer terminal-only（无 live）、no dedup；no Console 现场 tap；agentRunId exact-only（无 prefix/fuzzy；UI 需完整 runId 手输）；no persistence；stdio trust；grant audit ring 未接 UI；advanced approve-only 未 auto-tested；no mouse/pixel/visual；no grants.create/persistence；--probe-approval-authorize/--probe-approval-approve/--probe-approval/--auto-approval-authorize/--auto-approval 与 --auto-* 需 KITX_CONSOLE_SMOKE=1 strict；fake host test-only；Smoke26；workflow prompt/description free-text；e2e memory pipes 非 OS pipe；per-run Grant test-only；no raw input whitelist 覆盖嵌套未知字段；TTL register 无上限；无全局 run 并发上限；run.cancel pending only；其他 revoke 路径未审计；audit UI 只取200；no events.poll；grants.list 无分页；invocations 内存200非持久；grants.revoke 无 caller auth 仅同 OS stdio trust boundary 接受；App 未进 CI/Avalonia global cache；R18P1-02 authenticated coordinator；FFI LAN revoked 未测；C harness 仅 Linux；不是 M3 roadmap 完成。
## M4 Intelligence CI（`.github/workflows/m4-intelligence.yml`）

- **状态（2026-12-20）：已接入，M4 非 AI 工程收尾评审侧可签。** 最终门禁（BelowNormal、-j4、串行；R19 复核后重跑）：workspace **784 passed / 0 failed / 2 ignored**（102 批）、`kitx-workflow --features test-support` **116 passed**、`--features kernel-adapter` **116 passed**、`kitx-governance --features kernel-adapter` **29 passed**、kitx-cli targets **35 passed**、**kitx-harness import 8 passed**、**kitx-agent-runtime lib 95 passed**、**kitx-node lib 42 passed**、**kitx-packages 29 passed**（5 lib + **24 kxp_install**）、**trusted_keys_cli 13 passed**、**kitx-cli lib 16 passed**、workflow observability **5**、harness observability **5**、FFI test-support **24**、check/build all-targets/fmt exit 0；`Test-M4GateResults.ps1` 自测 **20/20 PASS**（17 logs、20 checks、14 suites）。m4-review round19 P0=0/P1=0（**R18-P2-3 两条 CLI 映射单测真覆盖、R19-P2-1 快照已修正**；文档准确不夸大；**roadmap M4 验收仍未通过**：真实模型、Console、存量 P2 等仍缺）。
- **行为提示（R18-P2-1/P2-2，CLI help 同步）**：启动重放要求**已安装带签 Provider 的每条命令**都显式带同一 `--trusted-keys`；不带时重验得 present-unverified → `receipt_consistent=false` → 包被跳过并 stderr 告警。新增/轮换 trusted key 后，旧的未验证安装的回执可能仍不一致；这类安装需重新安装才能重放。详见 `clients/cli/src/cli.rs` USAGE 的 `--trusted-keys` 行。
- **触发**：push / PR base `dev=main`、`workflow_dispatch`；`windows-latest`、`timeout-minutes: 60`、`permissions: contents: read`、`concurrency: m4-intelligence-<ref>` 不取消。`M4_OUT_DIR=artifacts/m4-intelligence`、`KITX_STANDARD`/`KITX_STANDARD_DIR` 指向 repo `standard`。M0/M1/M2/M3 workflow 未改逻辑。
- **Rust**：`rustup toolchain install 1.99.0 --profile minimal --component rustfmt --component clippy`；断言 rustc 版本 `^rustc 1\.99\.0 `；`context.txt` 记录 commit/event/ref/runner_os/rustc/cargo。
- **门禁步骤（cwd=repo root；共 24 steps；每步 `$ErrorActionPreference='Continue'` + `2>&1 | Tee-Object` + 显式 `$LASTEXITCODE` → exit）**：
  1. `cargo check --workspace --all-targets --locked -j 4` → `01-check.log`
  2. `cargo test --workspace --locked -j 4 -- --test-threads=4` → `02-test.log`（本地 **784 passed / 0 failed / 2 ignored，102 批**）
  3. `cargo build --workspace --all-targets --locked -j 4` → `03-build-all.log`
  4. `cargo test -p kitx-node-ffi --features test-support --locked -j 4 -- --test-threads=4` → `04-ffi-test.log`（24 passed）
  5. `cargo fmt --all -- --check` → `05-fmt.log`（先建文件，成功空日志）
  6. `cargo test -p kitx-workflow --features test-support --locked -j 4 -- --test-threads=4` → `06-workflow-test-support.log`（**116 passed**：45 单元 + 71 集成；含 AllowAllBroker gate test）
  7. `cargo test -p kitx-cli --locked -j 4 --test agent_cli --test draft_cli --test trace_privacy_cli --test workflow_cli --test workflow_scenario_cli -- --test-threads=4` → `07-cli.log`（**35 passed**：agent_cli 10 + draft_cli 7 + trace_privacy_cli 1 + workflow_cli 7 + workflow_scenario_cli 10）
  8. `cargo test -p kitx-workflow --test observability --locked -j 4 -- --test-threads=4` → `09-workflow-observability.log`（**5 passed**）
  9. `cargo test -p kitx-harness --test observability --locked -j 4 -- --test-threads=4` → `10-harness-observability.log`（**5 passed**）
  10. `cargo test -p kitx-workflow --features kernel-adapter --locked -j 4 -- --test-threads=4` → `11-workflow-kernel-adapter.log`（**116 passed**）
  11. `cargo test -p kitx-governance --features kernel-adapter --locked -j 4 --test governance --test kernel_adapter -- --test-threads=4` → `12-governance-kernel-adapter.log`（**29 passed**）
  12. `cargo test -p kitx-harness --test import --locked -j 4 -- --test-threads=4` → `13-harness-import.log`（**8 passed**）
  13. `cargo test -p kitx-agent-runtime --lib --locked -j 4 -- --test-threads=4` → `14-agent-runtime-lib.log`（**95 passed**）
  14. `cargo test -p kitx-node --lib --locked -j 4 -- --test-threads=4` → `15-node-lib.log`（**42 passed**）
  15. `cargo test -p kitx-packages --locked -j 4 -- --test-threads=4` → `16-packages.log`（**29 passed**：5 lib + 24 kxp_install）
  16. `cargo test -p kitx-cli --test trusted_keys_cli --locked -j 4 -- --test-threads=4` → `17-trusted-keys-cli.log`（**13 passed**）
  17. `cargo test -p kitx-cli --lib --locked -j 4 -- --test-threads=4` → `18-cli-lib.log`（**16 passed**；含 Wave15 两条 baseline fallback 单测）
- **日志断言（`engineering/ci/Test-M4GateResults.ps1`）**：读 17 个 log（08 已停用；agent_cli 并入 07），断言 workspace ≥784/0（ignored 记录 2）、FFI ≥24/0、workflow test-support ≥116/0、workflow kernel-adapter ≥116/0、governance kernel-adapter ≥29/0、kitx-cli targets ≥35/0 且分目标 agent_cli ≥10 / draft_cli ≥7 / trace_privacy_cli ≥1 / workflow_cli ≥7 / workflow_scenario_cli ≥10、harness import ≥8/0、agent-runtime lib ≥95/0、node lib ≥42/0、kitx-packages ≥29/0 且 kxp_install ≥24/0、trusted_keys_cli ≥13/0、kitx-cli lib ≥16/0、workflow observability ≥5/0、harness observability ≥5/0、AllowAllBroker gate test 行出现、01/03 log 含 cargo `Finished`、05-fmt.log 存在；写 `gate-summary.json` / `gate-summary.md`、append `$GITHUB_STEP_SUMMARY`，任一失败 exit 1（**20 checks / 14 suites**）。
- **最终工作树断言**：成功后 `git status --porcelain` 必须为空（target/artifacts 已忽略）。
- **Artifact**：`m4-intelligence-evidence-<run_id>-<run_attempt>`（`artifacts/m4-intelligence`，`if: always()`，14 天）：context.txt、01-check.log、02-test.log、03-build-all.log、04-ffi-test.log、05-fmt.log、06-workflow-test-support.log、07-cli.log、09-workflow-observability.log、10-harness-observability.log、11-workflow-kernel-adapter.log、12-governance-kernel-adapter.log、13-harness-import.log、14-agent-runtime-lib.log、15-node-lib.log、16-packages.log、17-trusted-keys-cli.log、18-cli-lib.log、gate-summary.{json,md}。
- **最终本地门禁（2026-12-20 17:24:46–17:25:11，BelowNormal、-j4、串行；R19 复核后重跑）**：check exit0（251ms）；workspace **784/0/2**（102 块，9.43s）；workflow test-support **116/0/0**（0.35s）；FFI test-support **24/0/0**（3.06s）；CLI targets **35/0/0**（1.27s）；workflow obs **5/0/0**（0.13s）；harness obs **5/0/0**（0.12s）；workflow kernel-adapter **116/0/0**（0.40s）；governance kernel-adapter **29/0/0**（0.15s）；harness import **8/0/0**（0.69s）；agent-runtime lib **95/0/0**（0.14s）；node lib **42/0/0**（0.72s）；kitx-packages **29/0/0**（0.94s；kxp_install 24/0/0）；trusted_keys_cli **13/0/0**（2.59s）；kitx-cli lib **16/0/0**（0.30s）；build --all-targets exit0（2.87s）；fmt --check exit0（1.25s）。日志与 gate 摘要见仓库外 relaunch 记录（不随仓库分发）。
- **未在 CI gate 跑 / 仍开放**：真实模型、Console；R19-P2-1 快照已更新为 784 并重跑；R18-P2-1/P2-2 文档与 R18-P2-3 两条 CLI 映射单测已补并重跑。R19-P2-2（安装 autonomy 不对称、wildcard、吊销时效、revocation-hit CLI E2E 仍缺）与 R19-P2-3 存量未闭。m4-review round19 指出 roadmap M4 验收仍不通过。CI 绿 ≠ roadmap M4 签收。

### M4 安全闭环：现有非 AI 端到端 E2E 事实（2026-12-20；R19 复核后已重跑）

> 非 AI、scripted 部署（DeterministicMockBackend，非真实 LLM）。以下是仓库已有测试所记录的完整/部分闭环，不等于 roadmap M4 验收；Wave15 两条单测与文档已随 R19 复核后全量重跑（workspace 784 passed，kitx-cli lib 16）。

1. **signed candidate 安装（run1）**：`clients/cli/tests/trusted_keys_cli.rs` 的 `candidate_install_requires_approval_and_installs_real_package` 与 `two_runs_install_then_replay_calls_installed_hello_kitx_provider`：用真实 Ed25519 签名的 hello-kitx 候选包 + 显式 `--trusted-keys`，脚本 `request_install` → 宿主审批卡 → `--approve-action provider_install --approve-approval apr-0001` → exit 0、`host_action_result` succeeded、同 `--store` 写出安装回执。无批准的同包不安装（`candidate_install_without_approval_does_not_install`）。
2. **同 store 下一独立 run 重放并调用（run2）**：同一 `two_runs_install_...` 的第二进程**不传 `--candidate-package`**，仅同 `--store` + 同 `--trusted-keys` + 同 `--revocation-list`；启动重放经 `replay_installed_providers` → `reverify_installed` → `rv.providers`/`read_provider_manifest` 注册 `kitx.example.hello-kitx`。脚本 `call_tool kitx.example.greet@1 {name:"Wave13"}` → exit 0、completed、`state.toolCalls=1`、trace `tool_call_finished` succeeded、`output.message=="Hello, Wave13!"`、`binding.providerId=="kitx.example.hello-kitx"`。该测试是现有“安装 → 重放 → 调用”的一条两独立进程 E2E 证据（已记录 trusted_keys_cli 13 passed）。
3. **伪造/未签名阻断（既有）**：`forged_verified_receipt_for_unsigned_package_is_rejected_by_reverification`（Wave14 重写）：把未签名包的 receipt signature 伪造成 verified → 启动重放 `receipt_consistent=false` 跳过；agent 得到 `capability_gap`、state.toolCalls=0、exit 0，**无** tool_call_started/finished/approval_requested/host_action_*；stderr 有跳过告警。`startup_replay_ignores_forged_receipt_providers_after_reverify`：伪造 receipt.providers 的 manifestPath → reverify 报不一致，重放 0 注册。`candidate_install_with_invalid_signature_is_baseline_fail_and_not_installed`：无效签名候选在 baseline 被拦、不安装。
4. **吊销与剩余缺口**：`revocation_facts_follow_real_revocation_reports` 用真实 `PackageStore.verify_bytes` + 显式 `RevocationList` 验证 `revoked → RevocationFacts::Revoked`、not-revoked/not-checked 的区分（只到 facts 映射）。**当前没有**一个 CLI E2E 在同一 run 串起「signed 安装 → 重放 → greet → revocation list 命中 → baseline/revoke 阻断」并记录 exit code；不得把上条引用或本段写成该完整 revocation 演示已实测成功。非 AI 证据仍不等于真实模型/Console/roadmap M4 验收。
5. **Wave15 覆盖补充（R19 复核后已重跑通过）**：`clients/cli/src/cli.rs` 的 `wave15_baseline_fact_tests` 直接调用私有 `package_baseline_facts_for_agent`，补回 Wave14 启动重放短路后不再覆盖的 `Ok + receipt_consistent=false → Unknown` 分支，并覆盖 `reverify Err → Unknown`；不改变行为。本轮 R19 重跑：**kitx-cli lib 16 passed**（两测试均 ok），workspace 784/0/2。

## 工作流步骤（`.github/workflows/m0-ci.yml`）

1. `actions/checkout@v4`：`fetch-depth: 1`、`clean: true`、`persist-credentials: false`。push 只会在 `dev=main` 触发（分支名含 `=`，YAML 中已加引号）；PR 目标分支为 `dev=main`；也支持手动 `workflow_dispatch`（所选 ref 即被检出提交，验证请选 `dev=main`）。
2. `Assert clean checkout`：`git status --porcelain` 非空即失败。
3. `Record pre-run context`：`Write-CiContext.ps1 -Phase before`。
4. `actions/setup-dotnet@v4`，`dotnet-version: '8.0.414'`（与 `cheese.lock.json.dotnetSdk` 同步；m0-cheese 要求 8.0.414 / `rollForward=latestPatch`）。
5. 恢复两类缓存（见“缓存”）。
6. `Install-PinnedCheese.ps1`：清单未就绪时**明确失败**，不猜测、不回退旧 NuGet 版 Cheese。
7. `Invoke-CheesePipeline.ps1 -LogDirectory artifacts/ci`：默认五步 `bootstrap → restore → check → build → test`；手动触发且 `clean_rebuild=true` 时追加 `clean → build → test`（清理复建验证）。
8. `Record post-run context`（`if: always()`）。
9. `actions/upload-artifact@v4`（`if: always()`）：上传 `artifacts/ci`，artifact 名 `m0-ci-evidence-<run_id>-<run_attempt>`，保留 14 天。

权限只有 `contents: read`，不使用 secrets；`concurrency` 不自动取消（保留失败/成功证据）。超时 60 分钟。

## Cheese CLI 合同（以 m0-cheese 回复为准）

- 命令：`cheese init|bootstrap|restore|check|build|test|clean`，从 KitX 根（或任意子目录，向上找 `.cheese`）运行；7 个命令无必需参数。CI 传的只有子命令本身，不传 `--verbose` / `--dry-run` / `--fail-fast`；M0 无 `--target` / `--root` / `--json`。
- 退出码：`0` 成功；`2` 用法/配置错误；`3` 工具链缺失或无法启动；`4` 声明的步骤子进程非 0；`5` 锁文件缺失或 restore 漂移；`6` build 后声明的 artifact 缺失。
- 输出：进度/摘要到 stdout，错误到 stderr；每步开头打印 `[phase i/n] name` 与命令行。运行器把各步的 stdout/stderr 合并转发并落盘。
- 配置：`<root>/.cheese/workspace.json`（schemaVersion 1）；`init` 只在缺失时创建、不覆盖。**CI 不运行 `init`**。正式的 `KitX/.cheese/workspace.json` 已按 Lead 授权落盘（见下节）；check 已包含 `cargo fmt`。
- Cheese 不使用缓存目录环境变量（无 `CHEESE_HOME` / `CHEESE_CACHE_DIR`），本 CI 也不设置。

`m0-runtime` 已落盘（22:01 回复）：`rust-toolchain.toml` 固定 Rust `1.99.0`（含 rustfmt/clippy），根 `Cargo.toml` workspace members 含 `runtime/kernel`、`runtime/node`、`clients/cli`、`examples/hello-kitx/*`，`Cargo.lock`、`.cargo/config.toml`（jobs=4）存在。原生命令：restore `cargo fetch --locked`；check `cargo fmt --all -- --check` + `cargo check --workspace --all-targets --locked -j 4`；build `cargo build --workspace --locked -j 4`；test `cargo test --workspace --locked -j 4 -- --test-threads=4`；产物 `target/debug/kitx(.exe)`、`kitx-node(.exe)`、`kitx-hello(.exe)`；冒烟 `target/debug/kitx invoke kitx.example.greet@1 --name Dynesshely`（未接 CI）。**他同时告警 fmt 当前会失败（见下 B5）。**

`m0-hello-kitx` 回复：`cheese test` 已包含 hello-kitx 验收用例（`m0_acceptance.rs`、`restart_process.rs` 等，正常/异常/取消/重启退出码均已断言），**CI 不需要再显式 `kitx invoke`**。若后续需要冒烟，应直接跑二进制 `target/debug/kitx-hello invoke kitx.example.greet@1 --name Dynesshely`（不是 `cargo run`），目前未接入。

## 退出码传递与结果文件

`Invoke-CheesePipeline.ps1` 逐步执行并显式读取 `$LASTEXITCODE`（不依赖 PowerShell 错误流）：

- 任一步骤非 0：**立即停止**后续步骤；`result.json.failure` 记录 `stage=cheese-step`、`step`、`exitCode`、`log`；脚本以**该步骤的同一退出码**退出（例如 Cheese 的 4 不会变成 1）。
- 找不到 `cheese` 命令：`exit 127`，写 `logs/00-pipeline-error.log`，`failure.stage=resolve-command`。
- `-CleanRebuild`：主五步成功后依次追加 `clean`、`build`、`test`，日志编号连续（`06-clean.log`、`07-build.log`、`08-test.log`）；任一步失败同样即停并原样退出。
- workflow 的 pipeline 步骤以 `exit $LASTEXITCODE` 结束，使 GitHub 步骤失败；后续“记录 after context / 上传证据”用 `if: always()` 仍会执行。

`artifacts/ci/result.json` 关键字段：`status`、`exitCode`、`plannedSteps`、`steps[]`（`index` / `command` / `exitCode` / `startedAtUtc` / `finishedAtUtc` / `durationMs` / `log`）、`failure`、`source`（`sha` / `head` / `branch` / `ref` / `eventName` / `runId` / runner 信息）。

## 证据与失败日志

`artifacts/ci/` 目录（同时作为 artifact 上传，并写入 GitHub Step Summary）：

| 文件 | 内容 |
|---|---|
| `context-before.json` / `.md` | 源提交 `head`、branch、commit time、工作树是否脏；runner OS/arch/image；pwsh；git/dotnet/rustc/cargo/rustup/dart 版本（缺失记 `found:false`，不阻断） |
| `context-after.json` / `.md` | 运行后的同组信息（可看到 bootstrap 之后的工具链版本）；含两类缓存命中标记 |
| `cheese-install.json`、`cheese-install.log` | Cheese 获取结果（pending/失败/成功、commit、version、dotnet 版本、tool 目录、退出码）、Cheese 安装脚本输出 |
| `summary.md` | 人读汇总：状态、退出码、步骤表、失败步骤与日志相对路径；并 append 到 `$GITHUB_STEP_SUMMARY` |
| `result.json` | 机读结果（见上） |
| `logs/NN-<step>.log` | 每个 Cheese 步骤合并后的 stdout/stderr；失败即最后一项（或 `logs/00-pipeline-error.log`） |

失败时同时输出 GitHub 注解 `::error title=Cheese step failed (<step>)::…`；`failure.log` 即失败日志位置，artifact 整体上传不会因失败跳过。

## 缓存

原则：**只缓存可丢弃、可重建的下载内容；缓存命中从不作为正确性的必要条件。** 不缓存 `target/`、Cheese 的 `bin/` / `obj/`，也不缓存任何构建产物。

| 缓存 | 路径 | Key | restore-keys |
|---|---|---|---|
| Cheese 工具目录 | `${{ runner.temp }}/kitx-cheese-tool`（即 `CHEESE_TOOL_DIR`） | `m0-ci-cheese-<os>-<arch>-<hashFiles(cheese.lock.json, Install-PinnedCheese.ps1, .github/workflows/m0-ci.yml)>` | **无**（必须 lock/安装脚本/工作流完全一致才命中，避免旧 commit 同名 0.1.0 被误用） |
| 依赖下载缓存 | `~/.cargo/registry`、`~/.cargo/git`、`~/.nuget/packages` | `m0-ci-deps-<os>-<arch>-<hashFiles(rust-toolchain.toml, Cargo.toml, Cargo.lock, .github/workflows/m0-ci.yml)>` | `m0-ci-deps-<os>-<arch>-` |

- Cheese 工具目录命中后，`Install-PinnedCheese.ps1` 仍会取固定 commit 源码并调用 Cheese 自带的 `scripts/install-cheese.ps1`；按 m0-cheese 的说明，脚本发现 `cheese --version` 已含目标版本会直接 exit 0，省掉重装。安装脚本的退出码 2/3/4 原样传出；`git` 获取失败或检出 HEAD 不等于清单 commit 时退出 4。
- m0-cheese 22:28 修复安装脚本 bug：`GeneratePackageOnBuild=true` 下单独 `dotnet pack` 不会重跑 build，导致版本号已变而 `cheese --version` 仍旧。现在脚本先 `dotnet build -p:CheeseVersion=<v>` 再 `dotnet pack --no-build`，最后校验 `cheese --version`；参数/-ToolPath/-Version、退出码与 `installScript` 路径均未变。
- 依赖缓存使用 restore-keys 允许部分复用；Cargo/NuGet 以锁文件/包内容自我校验。缓存未命中或损坏时只是变慢，必须仍能通过。
- **缓存失效验证**（待调度）：在 Actions 的 Caches 页面删除缓存（或修改 lock / 临时改 workflow 使 key 变化）后重跑；`context-after.json.ci.cheeseToolCacheHit` / `dependencyCacheHit` 应为空/未命中，且全流程成功。
- 依赖清单已落盘（22:01）：`rust-toolchain.toml`（1.99.0）、`Cargo.toml`、`Cargo.lock`、`.cargo/config.toml`（jobs=4）。workflow 的依赖缓存 key 含 `rust-toolchain.toml`、`Cargo.toml`、`Cargo.lock`、workflow 自身。

## `.cheese/workspace.json`（已落盘）

Lead 授权扩大写范围到 `.cheese/**` 后，正式配置落盘于仓库根的 [.cheese/workspace.json](../../.cheese/workspace.json)（严格 JSON，无 `$comment`）；先前的 `engineering/ci/workspace.proposed.json` 提案已删除，避免两份配置漂移。

| 键 | 值 | 依据 |
|---|---|---|
| tools | `rustup --version`；`rustc 1.99.0`（缺失时 install：`rustup toolchain install 1.99.0 --profile minimal --component rustfmt --component clippy`）；`cargo 1.99.0` | m0-runtime `8 |
| restore | `cargo fetch --locked` | 同上 |
| check | `cargo fmt --all -- --check`；`cargo check --workspace --all-targets --locked -j 4` | m0-runtime `8；fmt 在 hello-kitx 格式化后通过 |
| build | `cargo build --workspace --locked -j 4` | 同上 |
| test | `cargo test --workspace --locked -j 4 -- --test-threads=4` | 同上 |
| lockfiles | `Cargo.lock`、`rust-toolchain.toml` | 两份根文件已存在 |
| artifacts | `target/debug/kitx*`（覆盖 kitx / kitx-node / kitx-hello 的 Windows `.exe` 与 Unix 无后缀） | m0-runtime 产物 |
| clean | `target` | 只删登记产物目录 |

已用 `ConvertFrom-Json` 校验 JSON、正则可编译（Cheese 用 `RegexOptions.Multiline` 匹配 expect），**m0-cheese 已只读核对无修改要求（22:13）**；并已用 v2 Cheese 在 KitX 根实测 `cheese bootstrap` exit 0（rustup 1.29.3 / rustc 1.99.0 / cargo 1.99.0 全部 [ok]）、`check --dry-run` exit 0（列出 3 工具 + 2 锁文件 + 2 个 check 步骤，未执行 cargo；m0-cheese `12）。**M0 CI 已实跑该配置：run 50092983738 success（cheese bootstrap/restore/check/build/test 五步 exit 0；check 含 cargo fmt + cargo check；28 tests passed）。**

## 依赖接点与假设

| # | 事项 | 当前口径 / 假设 | 责任方 | 状态 |
|---|---|---|---|---|
| A1 | Cheese 首次获取 | 按 `cheese.lock.json`：从 `https://github.com/Crequency/Cheese.git` 固定 commit `e8c56b78042b8cb628b5d23b1568120f82e189a6`（dev=launch-pad）浅取源码；调 `scripts/install-cheese.ps1 -Version 0.1.0 -ToolPath <dir>`（v2 脚本自行 build → pack --no-build → dotnet tool install/update，并校验 `cheese --version`）。无 Release 制品/校验和。 | m0-cheese / Lead（提交与推送） | **已就绪（22:31 后）**：Cheese M0 已提交并推送（GPG 有效），lock 已回填 `status: ready`；已实跑：run 50092983738（冷缓存）、50093793865（clean_rebuild）、50116666751 均 success。 |
| A2 | .NET SDK | workflow 用 `actions/setup-dotnet@v4` 固定 `8.0.414`；`Install-PinnedCheese.ps1` 用 `dotnet --list-sdks` 判断是否安装了满足清单（同 major.minor、patch ≥ `8.0.414`）的 SDK，实际使用的版本由 Cheese 根 `global.json` 决定（不能用 KitX 根的 `dotnet --version`，那里没有 global.json，会选中 runner 上最新的 11.x；首跑 run 50091925670 验证了这点并已修复）。 | m0-cheese / CI | 运行验证首跑发现并修复；改 `dotnetSdk` 需同步 workflow 与 lock |
| A3 | Cheese CLI / 退出码 / 输出 | 见上“Cheese CLI 合同”，来自 m0-cheese 2026-12-17 回复；接口可能随其实现微调。m0-cheese 22:21–22:28 获 Lead 授权实测：build 0 警告 0 错误、单测 25/25、install v2 通过（`cheese --version`=`Cheese 0.1.0`）、KitX 根 `cheese bootstrap` exit 0、`check --dry-run` exit 0。 | m0-cheese | 已按其回复写死；Cheese 构建/单测/安装已由其自测通过；**M0 CI 已实跑通过（run 50092983738，五步 exit 0，28 tests passed）** |
| B1 | Rust 工作区 | 已落盘（22:01）：根 `Cargo.toml`（members 含 `examples/hello-kitx/*`）、`Cargo.lock`、`rust-toolchain.toml`（1.99.0）、`.cargo/config.toml`。CI 只通过 `cheese build` / `cheese test`，不直接调 cargo。 | m0-runtime / m0-hello-kitx | **m0-runtime 已本地验证（22:38 消息）**：build exit 0、test exit 0（28 passed / 0 failed）、fmt exit 0；M0 CI 已实跑通过（build exit 0，test 28 passed） |
| B2 | 验收是否显式 invoke | `cheese test` 已覆盖 hello-kitx 的验收用例与退出码；**不接**额外的 `kitx invoke` 步骤。需要时直接用 `target/debug/kitx-hello` 二进制。 | m0-hello-kitx | 已确认；M0 CI 已运行（28 tests passed）。 |
| B3 | 工具链版本固定 | `rust-toolchain.toml` 固定 Rust 1.99.0（含 rustfmt/clippy）、`Cargo.lock` 在根；.NET 8.0.414 由 workflow 固定；Flutter/Dart、平台 SDK 固定留待各端。 | m0-runtime / 各端 | Rust 工具链已落盘；其余未完成；当前 CI 只覆盖 Windows 的 Rust 示例构建链。 |
| B4 | `.cheese/workspace.json` | Lead 授权写范围到 `.cheese/**`；正式配置已按 m0-runtime `8/`9 落盘于 `KitX/.cheese/workspace.json`（原 proposal 删除）。 | CI（落盘）/ m0-runtime | 已落盘；m0-cheese 只读核对无修改要求，且 `cheese bootstrap` / `check --dry-run` 实测通过（22:28）；M0 CI run 50092983738 实际执行五步 exit 0 |
| B5 | fmt 检查 | m0-hello-kitx 已格式化示例 .rs；我复测 `cargo fmt --all -- --check` exit 0（22:13/22:31），正式配置的 check 已包含该步骤和 `cargo check --workspace --all-targets --locked -j 4`。m0-runtime 22:38 消息确认 fmt 全仓库 exit 0。 | m0-hello-kitx / CI | fmt 已绿；M0 CI run 50092983738 的 check 含 cargo check（0.73s，exit 0） |
| B6 | Windows 链接环境风险 | m0-runtime 本机 VS18 14.52.37025 的 `lib\x64` 缺 `msvcrt.lib`，plain cargo 会 LNK1104；成功构建用了 `$env:LIB` 指向 14.44 的 x64 库 + Windows Kits 10.0.26100 ucrt/um。GitHub Windows runner 通常 VS 完整，CI 不加预置 workaround；若 CI 复现 LNK1104，再设等价 LIB 或修 VS。 | m0-runtime / CI | M0 CI Windows runner 上 build/test 成功（run 50092983738），未复现 LNK1104；本机 workaround 未进 CI |
| A4 | 跨平台 | 初始只有 `windows-latest`。ubuntu/macOS、Android、iOS 运行环境暂未验证（iOS 需 macOS + Xcode）。 | Lead / 后续阶段 | 未验证；m0-cheese 已提供 `install-cheese.sh`，接入 Linux/macOS 时另加 job。 |
| A5 | Cheese 完整命令集 | 默认只跑五步；`init` 与 `clean` 不在默认路径；`clean` 只通过 `workflow_dispatch` 的 `clean_rebuild=true` 追加验证。`cheese init` 的 CI 演练待有干净缺配置场景再定。 | m0-cheese / CI | 待验证。 |

没有需要 CI 额外传入的样例路径/环境变量（m0-hello-kitx 确认示例零第三方依赖、不依赖 cwd）。

## 验收步骤（runbook；已执行证据见“CI 首跑记录”与仓库外 relaunch 记录 `13–`15）

以下命令仅在依赖就绪且获统一调度后由单一执行者串行运行；本机执行时须限流、降优先级，不要与其它重任务并行。
