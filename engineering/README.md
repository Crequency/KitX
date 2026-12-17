# KitX 工程配置（engineering）

本目录是 KitX Relaunch M0 的 **CI / 工程编排配置** 入口，责任人 `m0-ci-engineering`，覆盖 `m0-foundation.md` 的 §6 与 `kickoff.md` 的 D 工作包。

写范围：`.github/workflows/**`、`engineering/**`，以及 Lead 后续授权的 `.cheese/**`（用于落盘 `KitX/.cheese/workspace.json`）；Cheese、runtime、hello-kitx 与其他模块的文件只读。工程计划与进度记录在仓库外工作区的 `.meta/crequency/kitx/relaunch/`（相对工作区根）。

## 当前内容

| 路径 | 用途 |
|---|---|
| [.github/workflows/m0-ci.yml](../.github/workflows/m0-ci.yml) | 最小 CI：`dev=main` 的 clean checkout → Cheese `bootstrap/restore/check/build/test` → 证据上传 |
| [engineering/ci/README.md](ci/README.md) | CI 约定、退出码、缓存、证据、跨模块待接点与验收步骤 |
| [engineering/ci/Invoke-CheesePipeline.ps1](ci/Invoke-CheesePipeline.ps1) | 顺序执行 Cheese 命令，固定日志与 result.json，原样传递失败退出码 |
| [engineering/ci/Write-CiContext.ps1](ci/Write-CiContext.ps1) | 记录源提交、系统、工具链版本等上下文（运行前 / 运行后各一次） |
| [engineering/ci/Install-PinnedCheese.ps1](ci/Install-PinnedCheese.ps1) | 按固定 commit 浅取 Cheese 源码，调用 Cheese 自带安装脚本并放入 PATH |
| [engineering/ci/cheese.lock.json](ci/cheese.lock.json) | Cheese 固定获取清单（已回填：`commit e8c56b78…` / `version 0.1.0` / `status: ready`） |
| [.cheese/workspace.json](../.cheese/workspace.json) | 正式的 Cheese workspace 配置（Lead 授权后落盘）：tools / restore / check（含 fmt）/ build / test / lockfiles / artifacts / clean |

## 状态（2026-12-17）

- **骨架已写入；GitHub Actions 未实跑，本模块未执行编译/构建/测试。** m0-cheese 22:21–22:28 获 Lead 授权完成 Cheese 首次 build（0 警告 0 错误）、单测 25/25、安装冒烟 v2，并用最终 workspace 配置通过 `cheese bootstrap` 与 `check --dry-run`（详见 `records/m0-ci-engineering.md` §9；非 dry-run cargo 未跑）。
- **Cheese 固定获取已就绪：** Lead 授权下 Cheese M0 已提交并推送至 `Crequency/Cheese` 的 `dev=launch-pad`（commit `e8c56b78042b8cb628b5d23b1568120f82e189a6`，短 `e8c56b7`，GPG 有效）；`engineering/ci/cheese.lock.json` 已回填 `status: ready`、`version: 0.1.0`。**目前无硬阻塞，但 CI workflow 尚未实跑**；下一步是首次 CI 的 Acquire → bootstrap → restore → check → build → test 全链。
- Cheese workspace 配置已按 Lead 授权落盘：[.cheese/workspace.json](../.cheese/workspace.json)（tools：rustup / rustc 1.99.0 / cargo 1.99.0；restore / check / build / test；check 含 `cargo fmt` 与 `cargo check`；lockfiles / artifacts / clean）。
- 工具链已由 m0-runtime 落盘：`rust-toolchain.toml` 固定 Rust `1.99.0`，根 `Cargo.toml` / `Cargo.lock` / `.cargo/config.toml` 已存在，workspace members 已含 `examples/hello-kitx/*`。m0-runtime 已获授权完成首次 Rust 验证：build exit 0、test exit 0（28 passed / 0 failed）、fmt exit 0（见记录 §11）；CI workflow 尚未实跑。
- `cargo fmt --all -- --check` 在 m0-hello-kitx 格式化后已通过（复测 exit 0）；check 已包含该步骤。
- 入口、命令、退出码与缓存约定详见 [engineering/ci/README.md](ci/README.md)；逐项假设与待决策见该文件与 `records/m0-ci-engineering.md`。

## 边界

- 初始仅覆盖 `windows-latest` 一个宿主；三个桌面系统、Android 与 iOS 在各自环境验证后由后续变更扩展。
- 不引用旧 `Reference/`、旧部署流程或旧 NuGet 版 Cheese；CI 不做部署、发布、commit 或 push。
- 不缓存构建产物；缓存只做可重建下载内容的加速，缓存完全失效也必须能复现。
