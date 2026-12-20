# Mobile Node bridge（M0 接口契约 + M3 FFI 适配）

本目录是 Flutter UI 与本地 KitX Node 之间的运输中立边界。M0 只有契约与
`UnavailableNodeBridge` 桩；**M3 已落盘 dart:ffi 适配（未编译/未在 Android/iOS 运行）**。

## 文件

| 文件 | 内容 |
| --- | --- |
| `node_bridge.dart` | M0 的 `NodeBridge` 契约、请求/结果类型与两个分离的错误族（M3 未改签名）。 |
| `unavailable_node_bridge.dart` | 未链接 native runtime 的构建的默认桩：只抛 `nodeUnavailable`，不伪造结果/契约码。 |
| `ffi/kitx_node_abi.dart` | 低层 dart:ffi 绑定：`KitxSlice`/`KitxNodeHandle`/回调 typedef/函数指针；`KitxFfiAllocator`（malloc/free，不依赖 `package:ffi`）、`copySliceBytes`/`copyPayloadBytes`。 |
| `ffi/native_node_bridge.dart` | `NativeNodeBridge implements NodeBridge`：生命周期、listener 完成回调复制→release→投递、超时、cancel、本地 suspend/resume、close 抑制。 |
| `node_ffi.dart` | `openKitxNodeLibrary()`（Android `libkitx_node.so` / iOS `DynamicLibrary.process()`）与 `createNativeNodeBridge(config:…)`；加载失败 → `NodeBridgeException(nodeUnavailable)`。 |

M3 **没有**把 FFI bridge 接入任何页面（写范围只有 `lib/runtime/**`）。默认构建继续用
`UnavailableNodeBridge`；只有打包了 native 库的构建才应调用 `createNativeNodeBridge`。
本轮 Android/iOS native 产物没有构建，`NativeNodeBridge` 也尚未 flutter analyze/test。

## Error families

- **Contract wire errors**：`NodeContractError.code` 是 Node 结果信封 `error.code` 的原样字符串。
  M0 的七个字符串（`invalid_argument`、`capability_unavailable`、`version_not_supported`、
  `execution_failed`、`cancelled`、`timed_out`、`internal`）保留在
  `NodeContractError.knownWireCodes`（M0 测试不动）。
  **M3 起** FFI 透传 M1/M2 真实码：M1 契约层 11 码（另有 `contract_mismatch`、`budget_exceeded`、
  `idempotency_conflict`、`outcome_unknown`），Node 也可能给出 `permission.denied`、`resource.*` 等
  分层码。它们仍是 `NodeContractError.code` 的原样字符串，`origin` 为 `node`；
  `isKnownWireCode` 只表示“在 M0 七码内”，不是合法性检查。**不要因不在七码内而重写或当协议违规**。
  错误的 `message` 来自 Node，不本地合成成功文本。
- **Bridge/lifecycle failures**：`NodeBridgeException` / `NodeBridgeFailure`（not started、native
  library unavailable、closed、duplicate、protocolViolation 等）。它们不是契约码，必须分开显示/记录。
- `timed_out` 在 M0 没有生产者。调用方 `invoke(timeout:)` 的等待到期由 Dart `Timer` 产生
  `callerTimedOut`，`contractError` 是 `NodeContractError.callerWaitTimeout`（`origin = callerWaitTimeout`），**不**描述成 Node 超时。M3 Node 的 deadline 也可以产生真正的
  `timed_out`（`ok=0`、`origin=node`），两者由 `origin` 区分。

## FFI 适配映射（已代码化，未编译/未实测）

请求 JSON 仍是 canonical 形状：`{"capability":"kitx.example.greet","major":1,"params":{...}}`
（`id` 不重复；不发送桌面 `@major` + `input` 别名）。Dart 侧的 `request_id` 是自增 `int`（非 0），
不是 `invocationId` 的字符串；`invocationId` 仅作调用方关联标签（未给时桥生成 `ffi-N`）。
接收 `timeout` 时只做调用方等待窗口（`Timer`）；不自动 cancel、不换 Node deadline。

| ABI v1 | Dart `NodeBridge` |
| --- | --- |
| `ok=1` + payload | `NodeInvocationResult(status: succeeded, output: 复制的 JSON object)` |
| `ok=0` + `{code,message}` | `failed` + `NodeContractError(code: 原样, message: 原样, origin: node)` |
| `error_out.code` `lifecycle.*`/`protocol.*`/`ffi.internal` | `NodeBridgeException`（`runtimeCode` 保留原字符串；`code` 见下表） |
| `cancel` 返回 0/1 | 正常（0=在途，1=未知/已完成）；`-1` → `runtimeInternal` |
| `suspend`/`resume` 返回 3 | 只改本地状态（`suspended`）；不宣称 Node 自身挂起 |
| `shutdown`/`destroy` | 抑制回调并关闭；pending future 以 `NodeBridgeException(closed)` 结算，绝不合成契约错误 |
| `error_out` 为 `ffi.internal` | `runtimeInternal` |
| 缺 `.so`/符号 | 加载期 `nodeUnavailable`（bridge 本地，不进 `error_out`） |

`NodeBridgeFailure` 映射：

- `lifecycle.invalid_config` → `invalidRequest`；`lifecycle.invalid_state` / `lifecycle.not_ready` /
  `lifecycle.suspended` → `notReady`；`lifecycle.shutdown_timeout` → `closed`（close 路径吞掉，只作诊断）；
  `lifecycle.unsupported_operation` → `runtimeInternal`；
- `protocol.invalid_request` → `invalidRequest`；`protocol.duplicate_request_id` →
  `duplicateInvocationId`；`protocol.unsupported_abi` → `unsupportedAbi`；`ffi.internal` →
  `runtimeInternal`；未知 → `runtimeInternal`（`runtimeCode` 原样保留）。
- `invoke` 的本地前置检查：空 capability/含 `@`/`majorVersion<1`/JSON 不可编码/空 invocationId → `invalidRequest`；
  同 `invocationId` 在途重复 → `duplicateInvocationId`（不调 native）；`state != ready` → `notReady`。
  契约参数校验（缺 `name` 等）仍由 Node 返回 `invalid_argument`。

### 完成回调、payload 生命周期与超时

- ABI v1 的 M3 additive 修订：payload 在完成回调返回后仍有效，直到
  `kitx_node_release_completion(handle, request_id)`（或同 id 再次 submit / destroy）。
- Dart 用 `NativeCallable<KitxCompleteCallbackNative>.listener(...)`（可来自任意 Rust waiter 线程；
  **不可**跨线程用 `isolateLocal`）。listener 体里先 `copyPayloadBytes`（`Uint8List.fromList`）复制，
  再 `_abi.releaseCompletion(handle, requestId)`，最后按 `request_id` 找 pending、解码 payload、complete。
- 原生 `ok=1` 的 output 对象直接成为 `output`；`ok=0` 的 `{code,message}` 成为 contractError。
  非法 UTF-8/JSON/非对象/`code` 或 `message` 类型错 → `protocolViolation`（不是 M1 码）。
- 成功的 payload 缺必需字段：Node 的 Kernel 已经按契约 `response` 校验；不合规会由 Node 回
  `ok=0 internal`。Dart 层不做逐契约 schema（本地没有加载 schema），不填充本地文本。
- `invoke(timeout:)` 到期 → 以 `callerTimedOut` 完成，但保留 `requestId↔invocationId` 登记
  （仍可在途）；之后调用 `cancel(invocationId)` 照样可发取消；真正完成到达时 `releaseCompletion`
  并忽略（completer 已 completed）。完成/超时后同一 invocationId 仍不可在途复用。
- `close()`：先置 `_closing = true`，native `shutdown(timeout≥0)`（默认 500ms）→ `destroy` →
  `NativeCallable.close()`，所有未完成 pending 以 `NodeBridgeException(closed)` completeError；
  所有迟到 listener 回调在 `_closing` 时直接返回（不读可能已释放的 payload）。`close` 幂等。

### 状态与本地 suspend

- `state` 初值 `stopped`；`start()`：检查 `kitx_node_abi_version()==1`（否则
  `unsupportedAbi`，`runtimeCode=protocol.unsupported_abi`）→ `create` → `start` → `ready`。
  重复 `start()` 在 `ready` 时 no-op；`closed` 后抛 `closed`；非 `stopped` 状态抛 `notReady`。
- `suspend()`/`resume()`：ABI 仍返回 3；只改 Dart 本地 `state`（`ready↔suspended`）。`suspended` 时
  `invoke` 抛 `notReady`（`runtimeCode=lifecycle.suspended`）。Node 内核并未被挂起。
- `cancel(invocationId)`：未知 id → no-op；纯本地幂等；返回 0/1 都正常，`-1` → `runtimeInternal`。
  `cancel` 是请求，只有完成回调的 `cancelled` 才确认被执行方取消。

## 使用（需 native 库已打包）

```dart
final NodeBridge bridge = createNativeNodeBridge(
  config: const <String, Object?>{}, // 空 = 默认 greet + system.info；
  // testSupport 需要 native 库以 Cargo feature `test-support` 构建；release/发布构建不要传。
);
await bridge.start();
final result = await bridge.invoke(
  const NodeInvocationRequest(capability: 'kitx.example.greet', majorVersion: 1, params: {'name': 'X'}),
  timeout: const Duration(seconds: 5),
);
```


### 网络 listener（M3 WP2）

`NativeNodeBridge` 另有 `startNetwork(Map config)` / `stopNetwork()` / `networkStatus()`（不是 M0
`NodeBridge` 接口的一部分）。native 库必须带 `kitx_node_network_start` 等导出（ABI v1 additive）：

```dart
final bridge = createNativeNodeBridge(config: const <String, Object?>{}) as NativeNodeBridge;
await bridge.start();
final status = await bridge.startNetwork(<String, Object?>{
  'bind': '0.0.0.0:56895',
  'identityFile': '/path/to/cap-identity.json',
  'revocationsUrl': 'https://cap.example',
  'tlsCa': '/path/to/cap-ca.pem',
  'peerPolicy': 'sameAccountOnly',
  'grants': [
    <String, Object?>{
      'grantId': 'grant-wp2-lan-1',
      'subject': <String, Object?>{
        'kind': 'device', 'id': '<peerNodeId>',
        'accountId': '<issuer>/<account>', 'deviceId': '<peerNodeId>',
      },
      'capabilities': <String>['kitx.system.info@1'],
      'resources': <String>[],
      'constraints': <String, Object?>{'maxCalls': 10},
    },
  ],
});
// status['localAddr'] / status['nodeId'] 用于对端拨号。
await bridge.stopNetwork();
```

显式 `grants[]` 的 capabilities 必须是具体 `name@major`，resources 不得含 `*`/`?`；
`constraints.maxCalls` 必填 >=1。Dart 侧的 `startNetwork` 只在 `ready` 时可用；`close()` 会先
`network_stop` 再 shutdown/destroy。
`identityFile` 必须配 `revocationsUrl`（CAP `/v1/revocations`）；启动时立即拉取，失败即
`lifecycle.invalid_config`，后台刷新失败/过期会 fail-closed。test-only `ephemeralLabel` 未配 URL
才是显式 local-fresh 测试模式。
test-only `ephemeralLabel`/`allowAnyVerifiedPeer` 需要 `test-support` native 构建且 create config
`testSupport=true`；生产/release 不要用。
Android 打包约定：`jniLibs/<abi>/libkitx_node.so`（`arm64-v8a`/`armeabi-v7a`/`x86_64`）；iOS：
`libkitx_node.a`/xcframework 链入后 `DynamicLibrary.process()`。**本轮没有构建这些产物**；
没有 native 库的构建仍用 `UnavailableNodeBridge`。

## 已知缺口 / 待排期

- 未 `flutter analyze`/`flutter test`（本轮禁编译/测试）；未构建 Android/iOS，未验证 16KB page size、iOS
  符号、`NativeCallable.listener` 的 AOT/真机行为。
- 无 Dart 侧新增 test（写范围不含 `test/**`）；后续补：纯 Dart payload 映射测试、listener 生命周期
  测试、真实 .so 的 ABI v1 套件。
- 固定池 ≤4 未做（Node 每调用线程 + FFI waiter 线程）；不忙轮询。
- 生产授权/吊销：本地 ABI 默认 `DenyUnlessNoPermissions`；网络路径已接 `GovernanceAuthorizer`
  与 `network.grants[]`；identityFile 已接 CAP `/v1/revocations`（启动立即拉取 + 后台刷新 + stale fail-closed）。
  test-only `ephemeralLabel` 未配 URL 才是显式 local-fresh。
  `testSupport=true` 只有在 native 库以 Cargo feature `test-support` 构建（debug/test-only；release 构建会被 `compile_error!` 拒绝）时才可用；否则 `create`/`start` 会以 `lifecycle.invalid_config` 失败。`AllowAllAuthorizer` 是 test-only 模拟，不得生产开启。
- `on_event` 忽略（Node 不产生事件）；无 progress/stream。
- 没有 page/app 集成；不声称已在 Android/iOS 运行。
