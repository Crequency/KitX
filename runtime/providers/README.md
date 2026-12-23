# runtime/providers · 内建与示例 Provider 实现（M2）

> 责任人：`m2-provider-runtime`。状态：**已落码，未编译/未测试**（本轮按约束不运行 cargo）。
> package `kitx-builtin-providers` / lib `kitx_builtin_providers`；依赖 `kitx-provider-runtime` + `kitx-standard`（不依赖 Kernel）。

## 1. 文件与职责

| 文件 | 内容 |
| --- | --- |
| `Cargo.toml` | crate 清单（members 由 m2-kernel-core 加入根 Cargo.toml） |
| `src/lib.rs` | 导出；`register_builtins(&ProviderRuntime)`（只注册内建 `kitx.system.info@1`）；`builtin_runtime(&Standard)`；`PLANNED_SYSTEM_CAPABILITIES` 占位清单 |
| `src/system_info.rs` | 内建 `kitx.system.info@1` 的 `SystemInfoProvider` / `system_info_provider()` |
| `src/hello_kitx.rs` | M1 契约版 hello-kitx 示例 handler `HelloKitxProvider`；`hello_kitx_provider(manifest)`；`bind_installed_provider(manifest)` |
| `manifests/kitx.builtin.system.provider.json` | 内建 Provider 的 M1 manifest（provider `kitx.builtin.system` / `0.1.0-m2`） |

## 2. 内建 `kitx.system.info@1`

- **契约**：`standard/samples/contracts/kitx.system.info@1.contract.json`（唯一事实源；status `stable`，minor 0）。
  digest = `sha256:1702028c709dace452aeaa853c20a514f384916717c016d064721ae7a5a3eff1`（Node 独立按 JCS 复算一致）。
- **Provider**：`kitx.builtin.system` @ `0.1.0-m2`；manifest `runtime.kind=rust-native`，`runtime.entry=kitx_builtin_providers::system_info_provider`；platform os = windows/linux/macos/android/ios，arch = x86_64/aarch64/x86/armv7；`trust.level=trusted`（内建 in-process，无 OS 沙箱）；`limits.maxConcurrency=4`，memoryMiB=32；flags 全 false。
- **request**（closed record；KTM 空 record 不被现有校验器接受，故有可选字段）：`{ includeProcess?: Bool }`，缺省 false。未声明字段/null 由 KTM 拒绝为 `invalid_argument`。
- **response**（closed record）：

| 字段 | 类型 | 取值 / 说明 |
| --- | --- | --- |
| `os` | enum | windows / linux / macos / android / ios |
| `arch` | enum | x86_64 / aarch64 / x86 / armv7（Rust 的 `arm` 归为 armv7 类） |
| `cpuCount` | UInt32 | `std::thread::available_parallelism()`；探测失败保守回退 1 |
| `pointerWidthBits` | UInt32 | `usize::BITS`（16..=128） |
| `byteOrder` | enum | little / big（`cfg!(target_endian)`） |
| `processId` | optional UInt32 | 仅 `includeProcess=true` 时返回 `std::process::id()` |

- **semantics**：effects `pure`，idempotency `none`（保守，不承诺同参同果），cancellation `cooperative`，concurrency `any`，approval `never`，cost `free`，deterministic `false`，defaultDeadlineMs 5000，maxDeadlineMs 30000。
- **errors**：`invalid_argument`、`execution_failed`（当前平台/架构不在支持表时返回 execution_failed）。permissions=[]，resources=[]。
- 不读取文件/环境变量/用户名/主机名，不访问网络；只调用 std 常量级信息。示例里的数值只是文档示意。
- 测试身份下 `effects=pure`、无权限要求；Kernel 的默认 authorizer 允许无 permissions 契约。

## 3. 示例 Provider `kitx.example.hello-kitx`（M1 契约格式）

- **契约**（既有标准文件，未改）：`standard/samples/contracts/kitx.example.greet@1.contract.json`，digest `sha256:9ce5af44123010a52228c7ec0d94ec74e918ebaea501be4a930d8eec2cce8f81`。请求 `{ name: String(1..=64, 无控制字符) }`，响应 `{ message: String(≤256) }`；语义 `{name} → "Hello, {name}!"`，name 先去首尾空白，trim 后为空 → `invalid_argument`（reason `constraint_violation`，parameter name）。
- **实现**：`HelloKitxProvider`（src/hello_kitx.rs），`invoke` 只实现 `kitx.example.greet@1`；开头 `call.check_cancelled()?`；完整入参/出参 KTM 校验由 ProviderRuntime 完成；错误仍用结构化 `ProviderError`。不改 `examples/hello-kitx/**` 旧 M0 示例，老测试语义不变。
- **manifest 来自 KXP 安装包**：`runtime/packages/examples/hello-kitx-0.2.0-m2/.../provider-manifest.json`（provider `kitx.example.hello-kitx` `0.2.0-m2`, runtime.entry `hello_kitx_provider`, distribution.kind kxp + packageDigest）。本 crate 不复制/改写该 manifest；通过 `bind_installed_provider(manifest_json)` 绑定到已编译 handler。
- **绑定规则**（`bind_installed_provider`）：只接受 `runtime.kind=rust-native`、`runtime.entry=hello_kitx_provider`、`provider.id=kitx.example.hello-kitx`、`provides` 非空且全部为 `kitx.example.greet@1`；否则返回 `lifecycle.unsupported_operation`（或 `invalid_argument` 保留 id）。不做动态加载、不回退。
- **流程**：`kitx-pack install` → 回执 `installDir` + `providers[].manifestPath` → `parse_json(read_to_string(installDir.join(manifestPath)))` → `kitx_provider_kernel_adapter::register_installed_provider(&kernel, &runtime, manifest)`（= `bind_installed_provider` → `runtime.register` → kernel `register_provider`）。也可直接调用 `kitx_provider_runtime::ProviderRuntime::register(hello_kitx_provider(manifest))`。
- `register_builtins` **不预注册** hello-kitx 示例；因此初始目录只有 system.info，安装并绑定后才有 greet；若未安装就调用 greet → `capability_unavailable`。

## 4. 后续系统能力占位（`PLANNED_SYSTEM_CAPABILITIES`；均未实现、未注册、不可调用）

| 规划 capability@major | 权限（提议） | 说明 / 依赖 |
| --- | --- | --- |
| `kitx.screen.capture@1` | `screen.capture` | 需桌面会话；输出 `ResourceRef`（image），依赖 ResourceStore/桌面适配，未实现 |
| `kitx.clipboard.read@1` / `kitx.clipboard.write@1` | `clipboard.read` / `clipboard.write` | 文本/图片剪贴板；需桌面适配与资源层，未实现 |
| `kitx.fs.read@1` / `kitx.fs.write@1` | `fs.read` / `fs.write`（资源模式 `path:...`） | 文件读写；需路径规范化、Grant 约束、ResourceRef，未实现 |
| `kitx.image.resize@1` | `resource.read` / `resource.write` | 标准已有 draft 契约样例 `kitx.image.resize@1.contract.json`，但本 crate 未实现、未注册；依赖资源存储与图像库 |

插槽即 `Provider` trait + manifest：新增能力时在标准落正式契约、实现 handler、写 manifest、在 `register_builtins` 或组合根显式注册；不修改 ProviderRuntime 核心。

## 5. 已实现 / 待补 / 依赖与风险

- 已实现：上述两个 Provider、内建 manifest、register_builtins/builtin_runtime、bind_installed_provider、占位清单。
- 待补：编译与测试（未运行）；未来系统能力（未实现）；进程外/WASM runtime 适配；test-only 长时/失败能力（便于取消/错误路径验收）。
- 风险：接口按 m2-kernel-core 冻结的 kernel 类型名编写但尚未编译；与 m2-kxp-install/ipc-cli 的接口已在记录中协调（`bind_installed_provider` 与 `register_installed_provider` 精确名称以此为准）。
