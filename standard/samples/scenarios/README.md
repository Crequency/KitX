# M4 验收场景样例契约与模拟 Provider

> 2026-12-18｜模块 `m4-scenario-contracts`｜标准版本仍为 `1.0.0-draft.1`。
> 目的：把原来只存在于 `runtime/harness` fakes 里的三段场景能力，落成 **standard 可校验的正式样例契约**，并提供可被 ProviderRuntime 载入/执行的 **testOnly 确定性模拟 Provider**。

## 1. 正式契约（三份新样例）

| 正式 capability id | digest | 请求 → 响应（KTM） | semantics 要点 |
| --- | --- | --- | --- |
| `kitx.gallery.latest-image@1` | `sha256:b52f0a9203f37963db47c7e2f1c1fbc67d9ab3c13c02c7acd2a256cf7d824dbf` | `{ mode?: "latest" }` → `{ image: ResourceRef<image/*>, capturedAt: DateTime }` | `effects=reads`、`idempotency=none`、`deterministic=false`、`approval=optional`；permission `media.read`；`produces` image（immutable，ttl 600000ms） |
| `kitx.image.style-transfer@1` | `sha256:19f368782aebdae856e855ed98ee8c5fd8c46583775abc2592d269a6ee974605` | `{ image: ResourceRef<image/*>, style: enum, strength?: Float64 0..=1 }` → `{ image: ResourceRef<image/*> }` | `effects=reads`、`idempotency=none`、`deterministic=false`、`approval=optional`；permissions `resource.read` + `model.invoke.local`；`consumes`+`produces` image |
| `kitx.desktop.set-wallpaper@1` | `sha256:e4bc903c4554dd489b9a4c54d5a25330f777ca2b391c34bf5aedb8f7f0944913` | `{ image: ResourceRef<image/*> }` → `{ applied: Bool }` | `effects=writes`、`idempotency=natural`、`deterministic=true`、`approval=required`、`restore=none`、`concurrency=single_per_subject`；permissions `resource.read` + `desktop.wallpaper.write`；`consumes` image |

- 三份契约均 `status: "draft"`、`minor: 0`、`major: 1`，`errors: ["invalid_argument", "execution_failed"]`，各带成功样例（KTM 校验通过）与失败样例（未知 mode / 强度越界 / 缺失 image 等）。
- `style` 的 enum：`watercolor`、`ink_wash`、`oil_painting`、`pixel_art`；`strength` 缺省时由实现决定默认值（模拟实现用 `0.6`）。
- 三份契约都没有使用 `types` 命名类型表：existing spec 允许 capability 段带连字符，而 `types[].name` 正则不允许连字符，也没有 `<capability>.<PascalCase>` 的合法写法；因此本样例用内联 KTM 类型，避免引入不合规的命名类型。

## 2. 旧名 → 正式 ID 映射（本轮不修改旧文件）

`standard/spec/01 §3` 的 capability 正则只接受 `kitx.` 前缀的**全小写**段（段内可带连字符），且 `types[].name` 也拒绝连字符；因此 harness fakes 的 camelCase 名称与 workflow fixture 的旧名都不是合法 standard capability id。经 Lead 2026-12-18 确认，正式 ID 统一为 §1 的 kebab-case 名称：

| 出现位置（**本轮不改**） | 旧标识 | 正式 capability id |
| --- | --- | --- |
| `runtime/harness/src/fakes.rs`（media.latestPhoto_card） | `media.latestPhoto@1`（输入 pin `mode: Text`；输出 pin `photo`） | `kitx.gallery.latest-image@1`（输入 `mode`；输出字段 `image` + `capturedAt`） |
| `runtime/harness/src/fakes.rs`（style_transfer_card） | `image.styleTransfer@1` | `kitx.image.style-transfer@1` |
| `runtime/harness/src/fakes.rs`（wallpaper_card） | `desktop.setWallpaper@1`（输出 pin `result`） | `kitx.desktop.set-wallpaper@1`（输出字段 `applied`） |
| `runtime/workflow/tests/fixtures/photo-to-wallpaper.json`（及 `tests/common/mod.rs` catalog） | `kitx.gallery.latestImage@1`（输出 `image` + `capturedAt`） | `kitx.gallery.latest-image@1` |
| 同上 | `kitx.image.styleTransfer@1` | `kitx.image.style-transfer@1` |
| 同上 | `kitx.desktop.setWallpaper@1`（输出 `applied`） | `kitx.desktop.set-wallpaper@1` |
| `KitX-Docs/pandecta/capability-and-workflow.md` §4 例 | `gallery.latestImage@1` / `image.styleTransfer@1` / `desktop.setWallpaper@1` | 对应上述正式 id |

**待 Lead 后续集成**：`runtime/harness/**` 与 `runtime/workflow/**` 的旧名替换或别名归一、fixture 的 `device` 输入 pin、以及 `kitx-node` 读取 standard 后对三个正式 id 的真实接线，均不在本模块写范围；本轮没有改它们，因此现有 572 测试与 M2/M3 的行为不受影响。

## 3. 形状的规范化（相对 harness fakes 的取舍）

| 维度 | harness fake 自述 | 正式契约（标准值） |
| --- | --- | --- |
| gallery effect | `read:personal-media`（自由串） | `semantics.effects: "reads"` + permission `media.read`（resource `media:image/*`） |
| style effect | `model:image`（自由串） | `semantics.effects: "reads"`（只读源图并产出新资源，不改既有状态）+ permission `model.invoke.local`，另加 `resource.read` |
| wallpaper effect | `write:desktop-wallpaper`（自由串） | `semantics.effects: "writes"` + permission `desktop.wallpaper.write`（另加 `resource.read`） |
| gallery 输出 | `photo: ResourceRef<image>` | `image: ResourceRef<image>` + `capturedAt: DateTime`（与 workflow fixture / generated 签名一致） |
| style 输出 | `image: ResourceRef<image>` | 同左 |
| wallpaper 输出 | `result: Record { applied, target, image }` | `applied: Bool`（与 workflow `set_wallpaper_signature` 一致） |
| traits | `deterministic=true`（gallery/wallpaper）、`false`（style）；`idempotent` 等 | semantics 显式：gallery `deterministic=false,idempotency=none`；style `deterministic=false,idempotency=none`；wallpaper `deterministic=true,idempotency=natural` |

理由：标准 `semantics.effects` 只有 `pure|reads|writes|external|destructive` 五个值，不能写入 `read:personal-media` 这类自由串；隐私/模型/桌面权限分别由 `permissions` 表达。`deterministic=false` 表示模型/相册类能力**不承诺**同输入同输出（本仓库的模拟 Provider 是另一个更确定的 testOnly 实现，只是便于接线）。

## 4. `kitx-scenario-providers`（testOnly 确定性模拟实现）

- 位置：`runtime/scenario-providers/`（crate `kitx-scenario-providers`，lib `kitx_scenario_providers`）。
- Manifest 单一事实源：`standard/samples/providers/kitx.scenario.simulated.provider.json`（provider `kitx.scenario.simulated` @ `0.1.0-m4`，`runtime.kind=rust-native`，`runtime.entry=kitx_scenario_providers::simulated_provider`，`provides` 三条，`flags.testOnly=true`、`experimental=true`）。crate 用 `include_str!` 直接引用这份 standard 样例，不复制 manifest。
- 三条 `provides` 的 `contractDigest` 与 §1 的 digest 逐字一致（三语言 adapter 已验证）。
- 公开 API：`simulated_provider() -> Arc<dyn Provider>`、`register_simulated(&ProviderRuntime)`、`scenario_runtime(&Standard) -> Result<ProviderRuntime, ProviderError>`；常量 `GALLERY_LATEST_IMAGE` / `IMAGE_STYLE_TRANSFER` / `DESKTOP_SET_WALLPAPER` / `SCENARIO_MAJOR` / `SIMULATED_CAPTURED_AT`。
- 行为（**全为确定性模拟，不访问真实硬件**）：
  - gallery：返回 `acct-scenario` 的固定模拟 image ref（fileId `6f0c6f8e-2b6e-4b61-9e0a-2f4a4f5c0001`，digest = SHA-256(`kitx.scenario.simulated/gallery/latest-image/v1`)）与固定 `capturedAt=2026-12-18T04:03:07Z`。
  - style：输出 digest = SHA-256(`kitx.scenario.simulated/image/style-transfer/v1|style={style}|strengthBits={f64 bits hex}|image={输入 digest}`)，fileId `…0002`；默认 strength `0.6`；**不运行模型**，仅做摘要映射；坏枚举/越界强度由 ProviderRuntime 的 KTM 校验先拒绝（`invalid_argument`）。
  - wallpaper：**不触碰真实桌面**，只返回 `{ "applied": true }`；取消预检由 ProviderRuntime + `ProviderCall::check_cancelled` 覆盖（测试断言 `ProviderOutcome::Cancelled`）。
- 测试：`runtime/scenario-providers/tests/scenario_providers.rs` 4 条（manifest 注册 + testOnly、gallery 确定性、style 确定性与越界拒绝、wallpaper 与取消）。**本轮按约束未运行 cargo**；`rustfmt --check` 已通过。
- **需 Lead 排期**：根 `Cargo.toml` 的 `[workspace] members` 未含 `runtime/scenario-providers`（根 Cargo 由集成 owner 维护）。加入后可运行：

  ```powershell
  cargo test --manifest-path runtime/scenario-providers/Cargo.toml -j 4 -- --test-threads=4
  ```

  加入根 workspace 后建议也在根 `[workspace.dependencies]` 增加 `kitx-scenario-providers = { path = "runtime/scenario-providers" }`，再由 `kitx-node` 显式 `scenario_runtime`/`register_simulated`。

## 5. 一致性用例与验证证据

- 新增 `standard/conformance/cases/valid-contract-gallery-latest-image-document.json`、`valid-contract-style-transfer-document.json`、`valid-contract-set-wallpaper-document.json`、`valid-manifest-scenario-simulated.json`（均为 `valid`，`input.ref` 指向 standard 内新样例）。既有 47 例**未修改**。
- 用例总数 **47 → 51**（`valid` 21→25、`invalid` 22、`incompatible` 4）。`standard/conformance/README.md`、`standard/spec/12-conformance.md` 与三份 SDK README 的计数已同步（历史 M1 实测数字保留，并标注当前 51 例）。
- 2026-12-18 用**预编译** adapter 全量复跑（未构建/未下载依赖，直接用已有二进制）：

  | adapter | 结果 | 报告（仓库外 relaunch 记录，不随仓库分发） |
  | --- | --- | --- |
  | Rust `sdk/rust/target/release/kitx-adapter.exe` | **51/51 pass、0 fail、0 skip、exit 0** | `m4-scenario-conformance-rust.json` |
  | .NET `sdk/dotnet/KitX.Conformance.Adapter/bin/Release/net10.0/KitX.Conformance.Adapter.exe` | **51/51 pass、0 fail、0 skip、exit 0** | `m4-scenario-conformance-dotnet.json` |
  | Dart `sdk/dart/build/kitx_conformance_adapter.exe` | **51/51 pass、0 fail、0 skip、exit 0** | `m4-scenario-conformance-dart.json` |

- 另用三语言 adapter 直接验证了新 provider manifest（`subject=manifest`，`accepted:true`）；这就是 `valid/manifest/scenario-simulated` 的来源。
- **发现的一个既有跨语言差异（非本模块写范围）**：Dart `kitxHostProducedContractCodes` 集合不含 `permission.denied`（虽然 spec/04 §4 把它列为宿主层码），导致把 `permission.denied` 作为失败样例时 Dart adapter 拒绝合法契约。本轮把壁纸契约的失败样例改为 `execution_failed` 避开；建议 Lead 给 `sdk/dart` 排一个小的 errata 修复。
- Digest 计算方法：`KCJ = RFC 8785 (JCS)`，`digest = sha256(UTF-8(KCJ(去掉顶层 digest 的文档)))`；本轮 Node 按同一算法复算既有 3 份与新增 3 份，均一致。

## 6. 未做 / 风险

- 未运行任何 cargo/dotnet/flutter 编译/测试（按轻量轮约束）；新 crate 未加入根 workspace、未编译验证；所有 TS/Node 侧仅做 JSON 与摘要验证。
- 未改 `runtime/harness/**`、`runtime/workflow/**`、`runtime/node/**`、`clients/cli/**`：旧名、旧 fixture 与真实 Node/CLI 接线需 Lead 后续统一。
- 模拟 Provider 不是真实 AI 模型/相册/桌面实现：manifest `testOnly=true`；不能据此宣称 M4 的模型位置/真实 Provider 验收完成。
- `style` 的强度约束与枚举在 Rust 侧由 KTM 校验；Dart/.NET 对新增契约的 `valid` 判定已通过三语言对比。
