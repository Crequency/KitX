# KitX 工程配置（engineering）

本目录是 KitX Relaunch M0 的 **CI / 工程编排配置** 入口，责任人 `m0-ci-engineering`，覆盖 `m0-foundation.md` 的 §6 与 `kickoff.md` 的 D 工作包。

写范围：`.github/workflows/**`、`engineering/**`，以及 Lead 后续授权的 `.cheese/**`（用于落盘 `KitX/.cheese/workspace.json`）；Cheese、runtime、hello-kitx 与其他模块的文件只读。工程计划与进度记录在仓库外工作区的 relaunch 记录中（不随仓库分发）。

## 当前内容

| 路径 | 用途 |
|---|---|
| [.github/workflows/m0-ci.yml](../.github/workflows/m0-ci.yml) | M0 最小 CI：`dev=main` 的 clean checkout → Cheese `bootstrap/restore/check/build/test` → 证据上传（已跑通） |
| [.github/workflows/m1-standard.yml](../.github/workflows/m1-standard.yml) | M1 Standard CI：Rust / C# / Dart 三语言 conformance 构建、运行与比对（windows-latest；见 [ci/README.md](ci/README.md)） |
| [.github/workflows/m2-kernel.yml](../.github/workflows/m2-kernel.yml) | M2 Kernel CI：workspace cargo check/test/build + M2 acceptance smoke（临时 store；windows-latest；见 [ci/README.md](ci/README.md)） |
| [.github/workflows/m3-network.yml](../.github/workflows/m3-network.yml) | M3 Network CI：workspace gate + FFI test-support + fmt + loopback e2e（windows-latest；见 [ci/README.md](ci/README.md)） |
| [.github/workflows/m4-intelligence.yml](../.github/workflows/m4-intelligence.yml) | M4 Intelligence CI：workspace gate（--all-targets）+ FFI test-support + kitx-workflow test-support + fmt（windows-latest；见 [ci/README.md](ci/README.md)） |
| [engineering/ci/README.md](ci/README.md) | CI 约定、退出码、缓存、证据、跨模块待接点与验收步骤 |
| [engineering/ci/Invoke-CheesePipeline.ps1](ci/Invoke-CheesePipeline.ps1) | 顺序执行 Cheese 命令，固定日志与 result.json，原样传递失败退出码 |
| [engineering/ci/Write-CiContext.ps1](ci/Write-CiContext.ps1) | 记录源提交、系统、工具链版本等上下文（运行前 / 运行后各一次） |
| [engineering/ci/Install-PinnedCheese.ps1](ci/Install-PinnedCheese.ps1) | 按固定 commit 浅取 Cheese 源码，调用 Cheese 自带安装脚本并放入 PATH |
| [engineering/ci/cheese.lock.json](ci/cheese.lock.json) | Cheese 固定获取清单（已回填：`commit e8c56b78…` / `version 0.1.0` / `status: ready`） |
| [.cheese/workspace.json](../.cheese/workspace.json) | 正式的 Cheese workspace 配置（Lead 授权后落盘）：tools / restore / check（含 fmt）/ build / test / lockfiles / artifacts / clean |
| [engineering/ci/wsl-local-build.sh](ci/wsl-local-build.sh) | WSL 本地构建辅助：tar 拷贝仓库到 WSL 原生盘后构建 `kitx-cli`，支持 `--musl`；target 默认也在 WSL 本地（不参与 CI） |

## WSL 本地构建（原生盘副本，Linux / musl）

**WSL 中不要从 `/mnt/d` 直接 `cargo build`；先 tar 拷到 WSL 原生盘，target 也在 WSL 本地。** 跨 Windows 文件系统的构建 IO 很慢，`engineering/ci/wsl-local-build.sh` 把已验证流程固化为可复用脚本：默认从脚本所在仓库根取源码，用 `tar` 复制到 `$HOME/kitx-wsl-src`（排除 `.git` / `target` / `.cheese`），再在副本里运行 `cargo build --locked -p kitx-cli --bin kitx -j4`（`nice -n 10`）；默认 `CARGO_TARGET_DIR=$HOME/.cache/kitx-linux-target`。

在 WSL 的仓库根目录执行：

```bash
# 默认 host 目标
bash engineering/ci/wsl-local-build.sh

# Linux musl（先在 WSL 安装：rustup target add x86_64-unknown-linux-musl）
bash engineering/ci/wsl-local-build.sh --musl

# 等价于 --target x86_64-unknown-linux-musl；也可传其他 Rust target triple
bash engineering/ci/wsl-local-build.sh --target x86_64-unknown-linux-musl
```

可用环境变量覆盖：`KITX_SRC`（默认仓库根）、`KITX_WSL_SRC`（默认 `$HOME/kitx-wsl-src`）、`KITX_WSL_TARGET_DIR`（未设时若已有 `CARGO_TARGET_DIR` 则沿用）；带 target 的默认目标目录为 `$HOME/.cache/kitx-linux-target-<triple>`。脚本复制是覆盖式的，不会清理副本中已删除的旧文件；需要干净副本时可先删除 `KITX_WSL_SRC` 再运行。该脚本是本地 WSL 构建辅助，不参与 Windows CI，也不改 Rust 源码或 CI workflow。


## 状态（2026-12-18）

- **M0 CI 已写入并跑通；本模块未在本地执行编译/构建/测试。** m0-cheese 22:21–22:28 获 Lead 授权完成 Cheese 首次 build（0 警告 0 错误）、单测 25/25、安装冒烟 v2，并用最终 workspace 配置通过 `cheese bootstrap` 与 `check --dry-run`（详见仓库外 relaunch 记录 §9）。
- **Cheese 固定获取已就绪：** Lead 授权下 Cheese M0 已提交并推送至 `Crequency/Cheese` 的 `dev=launch-pad`（commit `e8c56b78042b8cb628b5d23b1568120f82e189a6`，短 `e8c56b7`，GPG 有效）；`engineering/ci/cheese.lock.json` 已回填 `status: ready`、`version: 0.1.0`。**无硬阻塞；M0 CI 已实跑通过。** 统一提交 `b4fdc929` 触发的 run 50091925670 首跑失败（预检查误用 `dotnet --version` 取到 11.0.101），修复 commit `4531db4e` 的 run 50092983738 success（五步 exit 0，28 tests passed，冷缓存）；手动 `clean_rebuild=true` 的 run 50093793865 success（8 步，暖缓存命中）。详见仓库外 relaunch 记录 §13–§15。 M1 统一提交后的 M0 run 50116666751 亦 success（head 2d9b5891）。
- Cheese workspace 配置已按 Lead 授权落盘：[.cheese/workspace.json](../.cheese/workspace.json)（tools：rustup / rustc 1.99.0 / cargo 1.99.0；restore / check / build / test；check 含 `cargo fmt` 与 `cargo check`；lockfiles / artifacts / clean）。
- 工具链已由 m0-runtime 落盘：`rust-toolchain.toml` 固定 Rust `1.99.0`，根 `Cargo.toml` / `Cargo.lock` / `.cargo/config.toml` 已存在，workspace members 已含 `examples/hello-kitx/*`。m0-runtime 已获授权完成首次 Rust 验证：build exit 0、test exit 0（28 passed / 0 failed）、fmt exit 0（见记录 §11）；M0 CI 已跑通。
- `cargo fmt --all -- --check` 在 m0-hello-kitx 格式化后已通过（复测 exit 0）；check 已包含该步骤。
- 入口、命令、退出码与缓存约定详见 [engineering/ci/README.md](ci/README.md)；逐项假设与待决策见该文件与仓库外 relaunch 记录。
- **M1 Standard CI 已跑通（2026-12-18）**：[.github/workflows/m1-standard.yml](../.github/workflows/m1-standard.yml) + `engineering/ci/Invoke-M1Conformance.ps1` + `engineering/ci/Compare-ConformanceReports.ps1` + `engineering/ci/m1-dotnet/global.json`。三语言各跑一次 kitx-conformance，逐 `{id,result,observed.code}` 与 summary 比对，不一致 exit 1。首次 M1 run 50116093261 因 `.gitignore` 漏跟踪 `sdk/rust/src/bin/kitx-adapter.rs` 失败；修复 commit `2d9b5891` 后 **run 50116666868 success**（当时三语言 40/40、comparison pass、19 steps；artifact `m1-standard-evidence-50116666868-1`）。M0 run 50116666751 success；详见仓库外 relaunch 记录 §6。 **当前 standard conformance 共 51 例（valid 25 / invalid 22 / incompatible 4）**：M4 第二波新增 4 条 valid；Compare-ConformanceReports.ps1 按报告实际 case 动态比较，不硬编码 40，M1 三语言将覆盖 51 例。

## 边界

- 初始仅覆盖 `windows-latest` 一个宿主；三个桌面系统、Android 与 iOS 在各自环境验证后由后续变更扩展。
- 不引用旧 `Reference/`、旧部署流程或旧 NuGet 版 Cheese；CI 不做部署、发布、commit 或 push。
- 不缓存构建产物；缓存只做可重建下载内容的加速，缓存完全失效也必须能复现。

- **M2 Kernel CI 已跑通（2026-12-18，commit `86ef0658`）**：[.github/workflows/m2-kernel.yml](../.github/workflows/m2-kernel.yml) + `engineering/ci/Invoke-M2Acceptance.ps1`。同 push 三 runs：M2 **50138391687 success**（13 steps，smoke 36/36，108 passed / 0 failed / 1 ignored）；M1 **50138391279 success**；M0 **50138391346 success**。详见仓库外 relaunch 记录第 7 节。

- **M3 Network CI（2026-12-21，重启 round56）**：`.github/workflows/m3-network.yml` + `engineering/ci/Test-M3GateResults.ps1`；最终门禁 **906 passed / 0 failed / 2 ignored**（117 批）、FFI 40、node+cli **215**（node lib **101**）、console_approvals_stdio_e2e 9、console_approvals_wire3、console_agent_approval_e2e7、console_api4、revocation_audit3、governance kernel-adapter40、agent-runtime lib96、agent_cli10、draft7、packages29、workflow116×2、build all/FFI release/fmt/check0、gate **51/51**（35 steps / 28 logs）。m3-review round56：**真实 pending workflow cancel Console probe 成立、无假成功、gate 安全；无新 P0/P1**；cargo 906/51 unchanged；App/Smoke build0w0e、Smoke29、probe-workflow-cancel 0.5s PASS、probe-workflow-approval regression 0.7s PASS、gate negatives exit2；pending cancel only headless；trace no node.cancelled（approval_denied/node.failed+run.finished semantics）；no production grant/persistence；不是 M3 roadmap 完成。

- **Console/Node 增量（2026-12-21，m3-review round31–56）**：round31–55 见历史（Avalonia/Node API/approval UI/stdio approval e2e/bounded frame/paging/auto-poll/gate/probe；真实 pending/authorize success；agent invocation terminal trace observer/same ring cap200；agentRunId exact AND filter/DTO/UI badge、Smoke29；lifecycle global mutex+Barrier race；side_effect/resource e2e）；**round53 Workflow WP-A：workflow_run.rs WorkflowRunHost/Broker/validate；workflow.validate/run.start/status/cancel/trace via protocol/server/assembly；ttl300/max_trace2000/max_retained32/include_test_only；approval bridge from_workflow_request 摘要、wait polling、failclosed、WorkflowRecordingBroker 按 traceId 注册 recorder（run_id=traceId、request_id=runId.gate），finish unregister；cancel while waiting→registry.cancel_run(request.run_id, run_cancelled, now) 移除 pending 并 cancelled（stdio cancel e2e exit6）；trace sanitized_workflow_trace_json、失败 trace_error 不落 raw、分页 seq/limit、max2000 storedTruncated、retained32 eviction、traceId≤128、deadline/approval ttl min、invalid definition/input 结构化；shared ApprovalRegistry agent/workflow approval_id 命名约定不同（workflow run_id/node_id 带 / vs agent apr-...-run_id），running traceId 重复拒绝、terminal trace 可复用但 recorder unregister、trace fallback traceId 路由；stdio e2e4→9，node lib86→101，workspace886→906**。**P2：approval registry 仅命名约定无 registry-level namespace；trace fallback 依赖 running traceId 唯一；retained32 后旧 trace 不可查；wallpaper scenario testOnly；observer terminal-only/no live；no dedup/persistence；global lifecycle mutex throughput limited；Barrier single-shot；no Console现场tap/visual；stdio trust；**round54 Workflow WP-B：WorkflowIssue/Requirements/Availability/ValidateResult、RunStartRequest JsonElement Workflow/Inputs?/RunId?/TraceId?/DeadlineMs?、RunStatus Kind/WorkflowId/WorkflowRevision/StepCount/Steps/ErrorDetail/Usage、run.trace DTO；client ValidateWorkflowAsync/StartWorkflowRunAsync(kind workflow，inputs object only，no override)/GetWorkflowTraceAsync(afterSeq,limit)；UI sidebar 工作流、definition JSON/inputs JSON/示例、validate/run/refresh/cancel、steps 表、trace afterSeq paging 5/10→10、redactionPolicy kitx.trace.redact.default-v1、fields/events detailDigest/detailLen、manual refresh no timer；NodeApprovalView optional workflow material Prompt/Gates/Inputs/Resources/MaterialDigest/Permissions/Effects；workflow ApprovalRow IsAuthorizationEligible=false、主 authorize 按钮禁用、advanced 仅批准可用（明确 workflow 不支持 run.authorize）、Deny 保留；FakeNode run.authorize on workflow→invalid_argument run.authorize_not_eligible；probe-workflow dev real system-info PASS（total10 afterSeq2 limit2 firstSeq3）、u-local permission.denied exit8 expected PASS、auto-workflow dev handler PASS（首5/10→loaded10），no-dev FAIL exit1；gate negatives exit2；Smoke29/0**。**round55 真实 scenario-wallpaper workflow approval（test-only）：--dev-test-scenarios 需 KITX_CONSOLE_SMOKE=1+identity，自动加 --with-scenario-providers+--grant-resource media:image/*；validate wf-cli-scenario-wallpaper rev1 valid/runnable availability3 testOnly=true；pending workflow card approvalId=<runId>/approve kind workflow_approval nodeId approve capability kitx.desktop.set-wallpaper@1 authorizationScope=null requiresApproval=true material promptLen29/gates[wallpaper]/permissions resource.read+desktop.wallpaper.write/effects writes/inputs1/resources1/materialDigest；approve-only no run.authorize（workflow 卡无 authorizationScope，IsAuthorizationEligible=false，主 authorize disabled）；approve→approved/once/local-stdio→terminal succeeded exit0 steps5 gallery/style/style_ok/approve/wallpaper succeeded→audit4 setWallpaper Allow exactly1 grantId=grant-test-console-ui→trace14 approval.decided+wallpaper node.succeeded+run.finished redaction present；deny→terminal failed exit5 workflow.approval_denied，approve failed/wallpaper not_executed，audit6 setWallpaper Allow仍1，trace12 无 wallpaper success；--probe-workflow-approval 0.7s PASS；--auto-workflow-approval 13.3s PASS（真实窗口 Workflow+Approvals handlers 选 workflow row→BeginConfirmation approve→lastRunAuthorization=null→resolve→succeeded steps5→audit4→trace pages 5/10/14）**。**round56：真实 pending workflow cancel Console probe（--probe-workflow-cancel headless；需 env+identity+scenarios、不能组合其它 probe）：validate scenario-wallpaper valid/runnable availability3 testOnly=true；run.start pendingApprovals=1 kind workflow；run.cancel only（无 approvals.resolve、无 run.authorize；LastApprovalResolution=null）→response kind=workflow cancelled=true cancelRequested=true pendingApprovalsCancelled=1 status=running（异步取消）→terminal kind=workflow status=cancelled exitCode=6 pending0 cancelRequested=true steps5 error=workflow.approval_denied nodeId approve；steps gallery/style/style_ok succeeded、approve failed workflow.approval_denied、wallpaper not_executed；audit.total2 setWallpaperAudits=0 setWallpaperAllows=0；approval after cancel status=cancelled resolutionReason=run_cancelled resolvedBy=system；trace12 kinds [run.started,node.started,node.succeeded,approval.requested,approval.decided,node.failed,run.finished]，node.failed approve detail workflow.approval_denied，redaction present，**无 node.cancelled、无 wallpaper success**；probe 0.5s PASS，approval regression 0.7s PASS；gate negatives exit2。** **P2：cancel response status 仍 running（terminal 才 cancelled exit6）；trace 无 node.cancelled（以 approval_denied/node.failed+run.finished 表示取消）；仅 headless，无 --auto-workflow-cancel 窗口 Cancel/badge test；grant 是 dev-test wildcard capability+media:image/* resource test-only 非生产窄 grant，scenario provider testOnly；无 production workflow grant/长跑/持久化；no visual；invalid UI paths 未测；retained32 旧 trace；不是 M3 roadmap 完成。**

- **M4 Intelligence CI 已接入（2026-12-20）**：`.github/workflows/m4-intelligence.yml` + `engineering/ci/Test-M4GateResults.ps1`；最终门禁 **784 passed / 0 failed / 2 ignored**（102 批）、`kitx-workflow --features test-support` **116 passed**、`--features kernel-adapter` 116、`kitx-governance --features kernel-adapter` **29**、**kitx-cli targets 35**、**harness import 8**、**agent-runtime lib 95**、**node lib 42**、**kitx-packages 29**（5 lib + kxp_install 24）、**trusted_keys_cli 13**、**kitx-cli lib 16**、workflow/harness observability 5+5、FFI 24、gate **20/20** pass。m4-review round19 **P0=0 / P1=0**（**M4 非 AI 工程收尾评审侧可签**；R18-P2-3 两条 CLI 映射单测真覆盖、文档准确不夸大；**roadmap M4 验收仍未通过**：真实模型、Console、存量 P2 等）。
