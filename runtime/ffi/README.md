# Runtime FFI · KitX Node C ABI v1（M3 落盘）

> **状态：M3 轻量阶段已写码，尚未编译/测试；WP2 网络 listener/harness 已落码但未 LAN/VM 实跑；
> 未产出 Android/iOS 产物，未在真机运行。**
> 本目录不再是 M0 草案：crate `kitx-node-ffi` 实现了 `abi-v1.md` 的 C ABI（含 M3 additive
> `kitx_node_release_completion`），供移动端/进程内嵌入使用。详细契约、竞态语义与验收用例见
> `abi-v1.md`，头文件 `include/kitx_node.h`。

## 文件

| 文件 | 内容 |
| --- | --- |
| `Cargo.toml` | 普通 workspace crate（**不带独立 `[workspace]`**；等 M3 集成 owner 加入根 members）。`crate-type = cdylib/staticlib/rlib`。不加 `[lints] workspace = true`（FFI 需 unsafe）。 |
| `src/lib.rs` | crate 根，导出 `abi::*`、`FfiConfig` 与网络配置类型。 |
| `src/abi.rs` | C ABI 导出实现：create/start/submit/cancel/suspend/resume/shutdown/destroy + release_completion + network_start/stop/status；线程/锁/回调/关闭抑制。 |
| `src/config.rs` | create config JSON 解析（`FfiConfig` / `ProviderSelection`）。 |
| `src/network.rs` | M3 WP2：内嵌 Node 的 KSH-1/RemoteService listener、identity bundle 加载、Governance Grant、网络状态/日志。 |
| `src/revocation.rs` | R13：CAP `/v1/revocations` HTTP/TLS 源、验签/seq/stale oracle、后台刷新；identityFile 使用。 |
| `src/embedded.rs` | 内嵌 Kernel + 契约（`include_str!` 读 standard，不改 standard）+ 轻量 Provider：greet / system.info / test-only slow / test-only 模拟相机。 |
| `src/payload.rs` | M2 Node 结果帧 → ABI 完成载荷（`ok=1` 仅 output；`ok=0` `{code,message}`）。 |
| `tests/abi_v1.rs` | Rust ABI v1 用例（**已写、本轮未运行**）：见 `abi-v1.md` 第 9 节。 |
| `tests/network_listener.rs` | WP2/WP3 真实 TCP/KSH-1 远程 system.info + camera capture→ResourceRef→download→digest→maxCalls 用例（`test-support`；test-only ephemeral 身份）。 |
| `tests/cap_revocation_e2e.rs` | R14：mock CAP（真实 Ed25519 签名页 + loopback HTTP）+ production identityFile/revocationsUrl；未撤销成功、device 撤销拒绝、stale/坏签名/seq 回退 fail-closed。 |
| `examples/lan_probe.rs` | PC/WSL 侧 identity bundle + 真实 KSH-1 探测 system.info；客户端 Learning provider（验签后学习 server certId→nodeId/account），CAP 撤销 server device 时握手拒绝。 |
| `harness/` | Linux x86_64 真实 `dlopen` C harness + runbook（不实现客户端）。 |
| `include/kitx_node.h` | C 头文件（契约；M3 追加 `kitx_node_release_completion`、network_* 声明）。 |

## 已定结论（M3）

- **完成回调**：`ok=1` + payload 为能力响应对象（如 `{"message":"Hello, X!"}`）；
  `ok=0` + payload 为 `{"code":"...","message":"..."}`；code 取 Node 的 M1/M2 `error.code` 原样
  （M1 契约层 11 码；M0 七码为子集），不重写。回调不重复携带 `id`/`status`。
- **请求 JSON**：canonical `{"capability":"kitx.example.greet","major":1,"params":{"name":"X"}}`；
  `capability` 不带 `@major`；`params` 必须是对象；额外可选 M2 invoke 字段（timeoutMs/deadline/budget/
  binding/idempotencyKey/expectedContractDigest/traceId/parentInvocationId/principal）。
- **`error_out`**：只用于受理前/生命周期错误（`lifecycle.*|protocol.*|ffi.internal`），只在本次调用
  期间有效（thread-local），成功后清空为 null/0；M1 契约码绝不出现在 `error_out`，反之亦然。
- **确定性**：在途重复 id 拒绝（`protocol.duplicate_request_id`、无回调）；cancel 未知/已终态（含 outcome_unknown）返回 1；
  cancel 仍在 FFI inflight 返回 0（含 cancellation:none 未实际发取消）；shutdown/destroy 返回后保证无回调；shutdown 超时返回 1（`lifecycle.shutdown_timeout`）。
- **suspend/resume**：仍固定返回 3（`lifecycle.unsupported_operation`）；Dart 只改本地状态。
- **M3 additive `kitx_node_release_completion`**：完成回调返回后 payload 仍有效直到宿主 release；
  同步 C 宿主可回调内复制后立即 release；Dart `NativeCallable.listener` 在异步回调体里复制后 release；
  release 幂等/未知 id 安全；同一 id 再次 submit 或 destroy 隐式释放；从不 release 的泄漏边界 =
  未释放的不同 request_id × 载荷大小。详见 `abi-v1.md` 第 1.1 节。
- **ABI v1**：`KITX_NODE_ABI_VERSION = 1`；同 major 仅追加（release_completion 就是追加导出）；
  不兼容宿主拒绝加载（Dart `unsupportedAbi`）。
- **payload 违约**：合法 JSON 缺能力必需字段 → 契约层 `internal`（Kernel 按契约校验 response 后回
  `ok=0 internal`，绝不补本地文案）；非法 UTF-8/JSON/非对象 → Dart 本地 `protocolViolation`。
- **产物**：Android `jniLibs/<abi>/libkitx_node.so`；iOS `libkitx_node.a`/xcframework；桌面
  `libkitx_node.so` / `kitx_node.dll` / `libkitx_node.dylib`；落 `target/<triple>/<profile>/`，不入库。

## Cargo features（test-only 隔离）

- `default = []`；**`test-support` 是唯一的非默认 feature，且只用于本地/CI debug 测试**。
- 只有启用 `test-support` 时才会编译 test-only slow/模拟相机 provider 与 `AllowAllAuthorizer`；
  `config.testSupport`/`providers.testSlow`/`providers.testCamera`/`testSlowIgnoreCancel` 在未启用
  该 feature 的默认构建中会让 `create` 返回 `lifecycle.invalid_config`（不是静默忽略）。
- **不得在 release/发布/移动产物中启用**：`src/lib.rs` 对 `--release --features test-support` 使用
  `compile_error!` 拒绝构建；本 crate 仍是 `publish = false`。
- 测试命令（集成后，限流）：
  `cargo test -p kitx-node-ffi --features test-support --test abi_v1 -j 4 -- --test-threads=4`；
  不带 feature 时 5 个 test-only 用例被 `#[cfg]` 跳过。
  CAP revocation e2e（production identityFile，不需要 test-support）：
  `cargo test -p kitx-node-ffi --test cap_revocation_e2e -j 4 -- --test-threads=4`。

## 内嵌 Node 与 config（void config 默认行为）

`create` 的 config 是 JSON 对象（空串/NULL = `{}`；未知字段忽略；已知字段类型不对 →
`lifecycle.invalid_config`）：

```json
{
  "instanceId": "node-...", "nodeVersion": "0.1.0-m0",
  "principal": { "kind": "local_user", "id": "u-local" },
  "isolatedTestIdentity": false,
  "testSupport": false, "testSlowMs": 3000, "testSlowIgnoreCancel": false,
  "providers": { "greet": true, "systemInfo": true, "testSlow": false, "testCamera": false }
}
```

- 默认注册 `kitx.example.greet@1`（provider `kitx.ffi.greet`）和 `kitx.system.info@1`
  （provider `kitx.ffi.system`）；契约用 `include_str!` 读仓库 `standard/samples/contracts/` 原文
  （不改 standard），**不**依赖 filesystem 标准目录（移动端无需 Standard 目录）。写码未编译；
  `include_str!` 路径以 crate 源文件相对解析。
- 默认 authorizer 是 `DenyUnlessNoPermissions`（只放行无 permissions 的契约；ABI v1 的 greet /
  system.info 用例可用）；任何带 permissions 的契约默认拒绝。
- `testSupport=true`（**仅在 `--features test-support` 构建中可用**）是**明确的 test-only 模式**：额外注册 `kitx.test.ffi.slow@1`（`testSlowMs`
  等待，协作取消；`testSlowIgnoreCancel=true` 时忽略取消供 shutdown(timeout) 用例）与 `kitx.camera.capture@1`（模拟相机 provider
  `kitx.sim.camera` `0.1.0-m3`，test_only=true；契约与 `runtime/remote/src/scenario.rs` 对齐、
  同一 KCJ digest），并安装 `AllowAllAuthorizer`。**不得在生产打开 testSupport**。
- 模拟相机返回合成占位字节（PNG 魔数+序列；不是可解码图片）的 ResourceRef；digest 对字节做
  SHA-256；不做真实存储/传输（那是 remote/resources 层）。
- `providers.testSlow`/`testCamera` 在 testSupport=true 时缺省开启；testSupport=false 时显式 true（含 `testSlowIgnoreCancel`）→
  `lifecycle.invalid_config`。

## 网络 listener（M3 WP2）

FFI Node 可被另一进程/主机调用：`kitx_node_network_start(config_json)` 在已 Ready 的 Node 上启动
`kitx_node::NodeListener`（KSH-1 → `kitx_remote::RemoteService`），身份来自
`kitx_network::IdentityAdapter`，授权由 `kitx_governance::GovernanceAuthorizer` 执行。

```json
{
  "bind": "0.0.0.0:56895",
  "identityFile": "/path/to/cap-identity.json",
  "revocationsUrl": "https://cap.example",
  "tlsCa": "/path/to/cap-ca.pem",
  "revocationsIntervalMs": 60000,
  "peerPolicy": "sameAccountOnly",
  "log": true,
  "grants": [{
    "grantId": "grant-wp2-lan-1",
    "subject": {"kind":"device","id":"<peerNodeId>",
                "accountId":"<issuer>/<account>","deviceId":"<peerNodeId>"},
    "capabilities": ["kitx.system.info@1"],
    "resources": [],
    "constraints": { "maxCalls": 10 }
  }]
}

```

- `network.grants[]` 的 `constraints.maxCalls` **必填且 >=1**（operator-grant parity）；缺失/0 拒绝。
  capabilities 必须是具体 `name@major`，`*`/`?`/段通配/`@*`/缺省 major 全拒；resources 字符串或解析后的 pattern
  含 `*`/`?` 全拒（只收紧 FFI config，不改通用 Governance wildcard 语义）。
- `identityFile` 与 CLI `--identity-file` 同 schema；**必须配 `revocationsUrl`**（CAP `/v1/revocations`，
  可选 `tlsCa`/`tlsWebpkiRoots`（二者互斥）/`revocationsToken`/`revocationsIntervalMs`）。
  `revocationsUrl` 生产应使用 `https://`；非 loopback 的明文 `http://` 会被 StdHttpTransport 拒绝（fail-closed）。
  启动时立即拉取一次，
  失败即 `lifecycle.invalid_config`；后台按 interval 刷新，刷新失败/过期由 IdentityAdapter fail-closed。
  test-only `ephemeralLabel` 未配 URL 才是 local-fresh 测试模式（status 标 `revocations: local-fresh-test`）；
  `allowAnyVerifiedPeer` 也仅 test-support。默认/release 构建拒绝这些 test-only 字段。
- `kitx_node_network_status` 返回 `running/bind/localAddr/nodeId/identity/revocations/...lastSession/
  lastInvocationId`；stderr 打 `[kitx-ffi-net] listener/session/invocation` 日志。
- `shutdown`/`destroy` 先停 listener；`network_stop` 幂等，未运行时返回 `running:false`。
- **限制**：identityFile 已接 CAP revocation（立即拉取 + 后台刷新 + stale fail-closed）；test-only
  ephemeral 仍可显式 local-fresh。`HandleInner` 与内嵌 test-only CameraProvider 共享 `ResourceBytes`：
  camera capture 返回 ResourceRef，可经同一 KSH-1 会话 download 并校验 digest/size（test-support loopback
  自动测试；真实 LAN/手机/真实相机另验）。未构建 Android/iOS。
- Linux 验收：`harness/README.md` 的 dlopen C harness + `examples/lan_probe.rs`；自动化用例
  `tests/network_listener.rs` 是真实 TCP loopback，不是 LAN 证据。

## Dart 侧（在 `clients/mobile/kitx_mobile/lib/runtime/`）

- `ffi/kitx_node_abi.dart`：dart:ffi 低层绑定（`KitxSlice`/`KitxNodeHandle`/回调 typedef/函数指针）+
  `KitxFfiAllocator`（malloc/free 小 wrapper，不依赖 `package:ffi`）+ payload 复制 helper。
- `ffi/native_node_bridge.dart`：`NativeNodeBridge implements NodeBridge`（M0 的接口）。生命周期、
  `NativeCallable.listener` 完成回调（复制→release→投递）、超时（callerTimedOut）、cancel、suspend/resume
  本地状态、close 抑制结算。
- `node_ffi.dart`：`openKitxNodeLibrary`（Android `libkitx_node.so` / iOS `DynamicLibrary.process()`）
  与 `createNativeNodeBridge(config:…)`（加载失败 → `NodeBridgeException(nodeUnavailable)`）。
- 未改 M0 的 `node_bridge.dart`/`unavailable_node_bridge.dart` 行为；旧 `UnavailableNodeBridge` 保留。
  本轮没有把 FFI bridge 接到任何页面（写范围仅 `lib/runtime/**`）。

## 本轮未验证 / 需排期

- 未运行 `cargo check/test`；Dart 未 `flutter analyze/test`；未构建 Android/iOS 产物或测 16KB page size/
  iOS 符号/`NativeCallable.listener` AOT 真机行为；
- 未做固定线程池 ≤4（M3 仍复用 M2 Node 每调用线程 + FFI waiter 线程；无忙轮询）；
- 网络 listener 的 identityFile 已接 CAP 吊销刷新；ephemeral 仍是显式 local-fresh test-only；ResourceBytes 仅接 test-support 模拟相机存储（未实现真实相机/真实照片存储）；
- 未构建 Android/iOS；Linux C harness/`lan_probe` 需要 Lead/CI 在 VM 上实跑，本轮未运行；
- 未做 Dart 逐契约 schema 输出校验（依赖 Kernel 契约校验；Dart 缺 `message` 校验不在本地做）；
- `on_event` 保留/忽略（Node 不产生事件）、未做 progress/stream。

排期命令见 relaunch 记录 `m3-mobile-node.md`（Lead 统一执行，遵守 BelowNormal/-j4）。

## 实现前必须实测的点（延续 M0）

1. `catch_unwind` 包住每个导出函数，panic 不得跨 FFI（已写；未测）；
2. 回调不得在持有 Node 内部锁时触发（已按同步门闩实现；未测）；Dart 回调只做复制+投递；
3. `shutdown`/`destroy` 返回后不再回调（suppressed/active_callbacks 同步点）；竞态有确定结果；
4. Android 16 KB page size、arm64/armv7/x86_64 与 iOS device/sim 的实际链接；
5. Rust 工作线程上限 ≤4（**未做**；M2 Node 每调用线程）；
6. 入参在调用返回前同步复制；回调缓冲区只在回调期间有效（M3 改为 release 前有效），Dart 不 free Rust 内存。
