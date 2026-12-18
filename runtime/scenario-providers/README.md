# runtime/scenario-providers · M4 验收场景的 testOnly 确定性模拟 Provider

> 责任人：`m4-scenario-contracts`｜状态：**已落码，未编译/未运行 cargo**（轻量写码轮）。
> crate `kitx-scenario-providers` / lib `kitx_scenario_providers`；依赖 `kitx-provider-runtime` + `kitx-standard`（不依赖 Kernel）。

## 1. 它是什么 / 不是什么

实现三份正式样例契约对应的 **sandbox/test-only 确定性模拟** Provider（manifest `flags.testOnly=true`）：

| 正式 capability id | 模拟行为 |
| --- | --- |
| `kitx.gallery.latest-image@1` | 固定返回一张模拟图片的 ResourceRef + 固定 `capturedAt`；不读真实相册 |
| `kitx.image.style-transfer@1` | 用输入 digest + style + strength 位型做 SHA-256 摘要映射，返回新模拟图片引用；**不运行任何 AI 模型** |
| `kitx.desktop.set-wallpaper@1` | 只返回 `{ "applied": true }`；**不触碰真实桌面** |

**不是**真实模型/真实相册/真实桌面 Provider，不能用于 M4「真实 Provider/模型位置」验收。

## 2. 文件与接口

| 路径 | 内容 |
| --- | --- |
| `Cargo.toml` | crate 清单（待 Lead 加入根 `Cargo.toml` workspace） |
| `src/lib.rs` | 常量、`ScenarioSimulatedProvider`、`simulated_provider()`、`register_simulated()`、`scenario_runtime()` |
| `tests/scenario_providers.rs` | 4 条定向集成测试（未运行） |
| `../../standard/samples/providers/kitx.scenario.simulated.provider.json` | **manifest 单一事实源**（`include_str!` 引用，不在本目录复制） |
| `../../standard/samples/contracts/kitx.{gallery.latest-image,image.style-transfer,desktop.set-wallpaper}@1.contract.json` | 三份正式契约 |
| `../../standard/samples/scenarios/README.md` | 旧 harness/workflow 名 → 正式 ID 映射、形状取舍、验证证据 |

公开常量：`GALLERY_LATEST_IMAGE` / `IMAGE_STYLE_TRANSFER` / `DESKTOP_SET_WALLPAPER` / `SCENARIO_MAJOR=1` /
`PROVIDER_ID="kitx.scenario.simulated"` / `PROVIDER_VERSION="0.1.0-m4"` / `RUNTIME_ENTRY` / `MANIFEST_JSON` / `SIMULATED_CAPTURED_AT`。

```rust
let standard = kitx_standard::contract::Standard::new(PathBuf::from("standard"));
let runtime = kitx_scenario_providers::scenario_runtime(&standard)?; // 载入 6 份 standard 契约 + 注册 1 个 Provider（3 条目录）
let outcome = runtime.execute(
    kitx_scenario_providers::GALLERY_LATEST_IMAGE,
    1,
    &kitx_standard::json::parse_json("{}")?,
    &kitx_provider_runtime::CallControl::new(),
);
```

组合根也可对已有的 `ProviderRuntime` 调 `kitx_scenario_providers::register_simulated(&runtime)?`。
ProviderRuntime 负责 manifest/contractDigest 校验、KTM 入参/出参校验、取消预检与 panic 隔离（本 crate 只实现 handler）。

## 3. Manifest 要点

- `provider.id=kitx.scenario.simulated`、`provider.version=0.1.0-m4`、`distribution.kind=in_repo`、`runtime.kind=rust-native`、`runtime.entry=kitx_scenario_providers::simulated_provider`、`adapterVersion=1`。
- `provides` 3 条：三条 capability@1 + `contractDigest`，与 `standard/samples/contracts` 中对应文档逐字一致。
- `requires.capabilities=[]`；`requires.permissions` 列出四类 scope（`media.read`、`resource.read`、`model.invoke.local`、`desktop.wallpaper.write`），供宿主展示/审批。
- `platform` 覆盖 five os / four arch；`limits.maxConcurrency=4`、`memoryMiB=32`；`lifecycle.startMode=in_process`；`trust.level=trusted`（内联编译进测试宿主，非 OS 隔离）。
- `flags = { testOnly: true, deprecated: false, experimental: true }`：**生产目录应过滤 testOnly**。

## 4. 待办（需 Lead / 集成 owner）

1. 在根 `Cargo.toml` 加入：`members += "runtime/scenario-providers"`；建议 `[workspace.dependencies]` 加 `kitx-scenario-providers = { path = "runtime/scenario-providers" }`。
2. 加入后限流运行（BelowNormal，串行，不与其他重任务并行）：

   ```powershell
   cargo test -p kitx-scenario-providers -j 4 -- --test-threads=4
   ```

   预期：4 个测试通过；若 `ProviderRuntime::new` 失败会把契约/摘要问题直接暴露。
3. 由 Node/CLI 接线 owner 决定何时对测试宿主调用 `scenario_runtime`；本轮 `runtime/node` 与 `clients/cli` 未引用本 crate。
4. 替换 harness/workflow 旧名（`media.latestPhoto`、`image.styleTransfer`、`desktop.setWallpaper`、`kitx.gallery.latestImage` 等）由 Lead 后续排期；映射见 `standard/samples/scenarios/README.md`。

## 5. 已做的验证（无编译）

- `rustfmt --edition 2021 --check runtime/scenario-providers/src/lib.rs runtime/scenario-providers/tests/scenario_providers.rs` → exit 0（仅解析/格式，不是类型检查）。
- 三语言**预编译** conformance adapter 全量 51/51 pass、0 fail、0 skip、exit 0（新增 3 contract + 1 manifest 用例后）；报告见仓库外 relaunch 记录（不随仓库分发）。
- 本轮未运行 cargo/dotnet/flutter 编译或测试、未下载依赖、未 commit。
