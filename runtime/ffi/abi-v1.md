# KitX Node · C ABI v1（M3：实现落盘，尚未编译/设备验证）

> 状态（2026-12-20，M3 + WP2）：`runtime/ffi` 已从 M0 草案变为可编译骨架——Rust crate `kitx-node-ffi`
> （`src/abi.rs`、`src/embedded.rs`、`src/config.rs`、`src/payload.rs`、`tests/abi_v1.rs`）实现本文件
> 的 C ABI；Dart 侧（`clients/mobile/kitx_mobile/lib/runtime/ffi/*`、`node_ffi.dart`）实现
> `NativeNodeBridge`。**本轮禁止编译/测试，也未在 Android/iOS 上构建或运行**；见 §10。
> 对应头文件：`include/kitx_node.h`。
>
> **M3 additive 修订（Lead 已确认，仍为 v1，不升 major）**：
> 1. 新增导出 `kitx_node_release_completion(handle, request_id)`，并修订完成回调 payload 的生命周期：
>    回调返回后 payload 仍然有效，直到宿主 release（理由：Dart `NativeCallable.listener` 是异步入队，
>    Dart 代码运行在原生回调返回之后，不能在“原生回调期间”同步复制）。
> 2. `ok=0` 的 code 透传 M1/M2 的 `InvocationResult.error.code`（M1 契约层 11 码；M0 七码为其子集），
>    不再限于 M0 七码；这不改变任何既有字段/回调签名。
> 3. request JSON 额外接受 M2 invoke 的可选字段（`timeoutMs`、`deadline`、`budget`、`binding`、
>    `idempotencyKey`、`expectedContractDigest`、`traceId`、`parentInvocationId`、`principal`）；
>    全部可选，旧发送方仍只用 canonical 三字段。
> 4. **M3 WP2**：追加网络导出 `kitx_node_network_start/stop/status`（见 §13）；FFI Node 可经
>    `NodeListener` + KSH-1 被另一进程/主机调用。仍为 v1，无既有签名变化。
>
> **Cargo feature（非默认，test-only）**：`test-support` 是唯一能启用 `config.testSupport`、test-only
> slow/模拟相机 provider 与 `AllowAllAuthorizer` 的构建开关；默认构建不编译这些代码。该 feature
> 不得用于 release/发布；`src/lib.rs` 在 `--release --features test-support` 下直接 `compile_error!`。

## 1. 返回码与回调编码

每个导出函数用 `int32_t` 返回**调用受理/生命周期**结果；业务结果只走完成回调。

| 位置 | 取值 | 含义 |
| --- | --- | --- |
| `kitx_complete_cb.ok` | `1` | 成功；`payload` 是能力响应对象 |
| `kitx_complete_cb.ok` | `0` | 契约错误；`payload` 是 `{code,message}` |
| 函数返回 | `0` | 成功/已受理 |
| 函数返回 | `1` | cancel：未找到或在途已终态；shutdown：首次超时/仍有在途（之后重复 shutdown 幂等返回 0） |
| 函数返回 | `2` | 其它未受理 / 生命周期拒绝；`error_out` 给出 code |
| 函数返回 | `3` | suspend/resume：未实现（`lifecycle.unsupported_operation`） |
| 函数返回 | `-1` | 无效句柄 / 内部错误 / panic 隔离后的兜底 |

完成回调：

- 成功 payload **只有能力响应字段**，例如 `{"message":"Hello, Dynesshely!"}`；
- 错误 payload 固定为 `{"code":"<code>","message":"..."}`；
- 回调不重复携带 `id`/`status`；调用方用 `request_id` 关联；
- 每个被 `submit` 受理的请求**最多回调一次**；被 shutdown/destroy 抑制的请求不再回调；
- `ok` 只使用 1/0；`cancelled`/`timed_out` 等也是 `ok=0` + 对应 `code`；
- **M3 起的 code 集合**：取 Node 结果信封 `error.code` 原样（不重写、不归并）。M1 契约层 11 码：
  `invalid_argument`、`capability_unavailable`、`version_not_supported`、`contract_mismatch`、
  `execution_failed`、`budget_exceeded`、`cancelled`、`timed_out`、`idempotency_conflict`、
  `outcome_unknown`、`internal`。M2 Kernel 也可能把 `permission.denied`、`permission.revoked`、
  `resource.*` 等分层码放进结果 `error.code`；同样原样透传。M0 七码是上述契约层码的子集。
  宿主/Dart 必须接受任意非空字符串 code，不得因不在 M0 七码内就判为协议违规。

两类 payload 违约的归属必须分清：

- 合法 JSON 对象但缺少能力必需字段（例如 greet 的 `message`）：属于**契约层**违约，
  宿主按 `internal` 处理（与 CLI 的退出码 70 一致），不得用本地文案补 `message`。
  在本实现里 Node 的 Kernel 已按契约 `response` 校验输出；不合规输出不会成为 `ok=1`。
- 非法 UTF-8 / 非法 JSON / 非对象：属于 **ABI 实现违约**，宿主按本地 `protocolViolation`
  处理，不产生 M1 码；这不是 Provider 的业务错误。

### 1.1 M3 additive：payload 生命周期与 `kitx_node_release_completion`

原 M0 文字“payload 只在本次回调期间有效、Dart 必须先复制再返回”与 `NativeCallable.listener` 的
异步入队语义不兼容。M3 修订（仍为 v1，新增导出函数）：

```c
void kitx_node_release_completion(kitx_node_handle *handle, uint64_t request_id);
```

- 实现把每次已交付完成回调的 payload 保留为一个 **retained 载荷**；回调返回后指针仍有效，
  直到宿主调用 `kitx_node_release_completion(handle, request_id)`。
- **同步 C 宿主**：可以在回调里（或任何时刻）读取 payload；复制后立即 release。release 之后
  不得再访问该 payload。
- **Dart `NativeCallable.listener`**：listener 在 Dart isolate 的事件循环里异步执行；在它的
  回调体中先复制字节（`Uint8List.fromList(ptr.asTypedList(len))`）再 release。
- **幂等/未知 id 安全**：重复 release、未知/已完成但未保留的 request_id 都是无操作；不会报错。
- **隐式释放**：同一 `request_id` 再次被 `submit` 受理、或 `destroy`，都会释放旧 retained 载荷。
- **泄漏边界**：宿主从不 release 时，载荷保留到下一次同 id `submit` 或 `destroy`；内存上限 =
  未释放的不同 request_id 数 × 载荷大小。没有自动驱逐（自动驱逐会让旧指针失效导致 UB）。
- release 必须在此句柄 `destroy` 之前调用；destroy 后句柄不可再用（不保证安全）。
- 同步 C 宿主如果不需要这个窗口，仍可按 M0 风格在回调内复制，随后立即 release；行为兼容。
- 该导出**只追加**：既有函数签名/既有字段语义未改；删除/重命名/改签名才需要升 major。

## 2. 请求 JSON（canonical 形状 + 可选 M2 字段）

FFI 使用 hello-kitx `invocation-envelope.json` 的 invocation 形状，但 `id` 由 C ABI 的
`request_id` 单独传递，JSON 内不再重复：

```json
{"capability":"kitx.example.greet","major":1,"params":{"name":"Dynesshely"}}
```

- `capability` 不带 `@major`（带 `@` → `protocol.invalid_request`）；主版本用独立 `major` ≥ 1；
- `params` 必须是对象（不接受的别名是桌面 NDJSON 的 `capability@1` + `input`；FFI 不接受）；
- **可选** M2 invoke 字段（原样交给 Node/Kernel；类型不符/预算形状错 → `protocol.invalid_request`）：
  `timeoutMs`（无符号整数）、`deadline`（UTC RFC3339 字符串）、`budget`（对象）、`binding`（对象）、
  `idempotencyKey`、`expectedContractDigest`、`traceId`、`parentInvocationId`、`principal`（对象）。
- 未知顶层字段按开放信封忽略（前向兼容）。
- 不传 `timeoutMs`/`deadline` 时 Node 按契约 `defaultDeadlineMs` 夹取（M2 行为）。

## 3. `error_out` schema 与错误分工

`error_out`（`kitx_slice`，只在本次调用期间有效）的 JSON：

```json
{"code":"lifecycle.not_ready","message":"...","details":{"state":"created"}}
```

`details` 可选，必须为对象。成功时本实现把 `error_out` 清成 `{ptr: null, len: 0}`（调用方传 NULL 表示不接收）。
`error_out.code` 只使用**非契约**命名空间：

| code | 触发 |
| --- | --- |
| `lifecycle.invalid_config` | create 的 config JSON 非法 / 已知字段类型不对 |
| `lifecycle.invalid_state` | start/shutdown 状态不允许 |
| `lifecycle.not_ready` | 未 ready 时 submit（含 failed/stopped/stopping 等任何非 ready 状态） |
| `lifecycle.suspended` | M3 真实挂起时 submit（当前不产生） |
| `lifecycle.shutdown_timeout` | shutdown 返回 1（有在途未完成/被抑制） |
| `lifecycle.unsupported_operation` | suspend/resume（也可只用返回码 3） |
| `protocol.invalid_request` | request_json 非法/缺字段/类型不符/在 `capability` 里写 `@major`/request_id==0/on_complete 为空 |
| `protocol.duplicate_request_id` | 同一 request_id 已在途 |
| `protocol.unsupported_abi` | ABI 不兼容（宿主先比对，不调用） |
| `ffi.internal` | 导出函数内 panic/内部错误 |

**M1 码绝不放进 `error_out`**；传输/生命周期 code 也绝不放进入 `ok=0` 的 payload。
`create` 的 config 错误只走 `error_out`（返回 2），不产生回调。
`submit` 受理前被拒绝（协议/生命周期）不产生回调。
桥接失败（`.so` 未打包、函数符号缺失）由 Dart/原生宿主一侧建模，既不进 M1 码，也不进
`error_out`；它发生在调用 ABI 之前。

`error_out` 缓冲是 thread-local 复用的：只在本次调用期间有效，下一次同线程 FFI 调用或函数返回后
可能被覆盖；调用方必须在返回前复制（Dart 适配器即如此）。

## 4. request_id / cancel / duplicate / shutdown 竞态

1. `request_id` 由宿主生成，必须非 0；在**在途**请求中唯一。已完成/已取消的 id 可以复用。
2. 同一 id 在途时再次 submit：返回 2 + `protocol.duplicate_request_id`，**不产生回调**。
3. cancel 未知 id 或已完成 id：返回 `1`，无回调；幂等。
4. cancel：FFI 的 inflight 口径是「提交受理 → 完成回调返回」。该 request_id 仍在 inflight 中时返回 `0`；
   若契约 `cancellation: none`，Kernel 可能未实际发出取消（Provider 可能已完成/忽略取消），仍返回 0；
   结果按完成回调语义到达（成功或 `cancelled`）。不承诺回滚。
5. 取消与完成的竞态：先完成的结果生效。未知 id、已终态（`already_completed`、`outcome_unknown`）、
   或完成回调已返回且 inflight 已移除后，cancel 返回 `1`。`cancelled` 只由宿主/Provider 实际观察到取消时产生。
   注意 Kernel 会缓存首次已受理取消的回复：完成回调返回之前再次 cancel 可能沿用该幂等回复（仍为 0）。
6. `shutdown(handle, 0)`：立即停止接受，取消在途，**立即返回**；调用方不得期待任何回调；
   可能返回 `1`（仍有在途）但语义是“已抑制”，不是“已完成”。实现会先对回调门闩置 suppressed，
   并等待已经进入的完成回调返回后才调用 Node shutdown（此后新回调不再开始）。
7. `shutdown(timeout)`（timeout>0）：最多等待 `timeout` 毫秒；超时返回 `1` + `lifecycle.shutdown_timeout`；
   **无论 0/1，函数返回后不再有回调**。timeout 窗口内，在途的取消结果回调可以照常交付；
   返回 0 的实现会再等已开始回调的 waiter 结束。重复 shutdown 幂等。关闭方可以把被抑制的 pending
   结算为本地 `closed` 状态，只记录 `lifecycle.shutdown_timeout` 这个 runtimeCode；**不得合成 M1 码**。
8. `destroy`：等价于 `shutdown(0)` + 抑制 + 释放。返回后句柄不可用、无回调；
   不得在回调内同步 destroy（也不得在回调内同步 shutdown，它们会等待）。
9. 实现要求：抑制标志必须在返回前原子置位并与回调派发使用同一个同步点（本实现用同一把
   `Mutex<SyncState>` 的 `suppressed`/`active_callbacks` 与 Condvar），不能仅靠“线程通常已结束”。
10. 完成回调不得在持有本模块内部锁时调用；回调内可安全调用 `cancel` / `release_completion`（不阻塞、
    无死锁）。在回调内再次 submit 同一 id 会因该 id 仍在交付中而得到 duplicate；回调返回后可复用。

实现说明：`cancel` 的在途判定以 FFI 自己的 inflight 集合为准（提交受理到完成回调返回），
因此对 provider 不可取消的请求也返回 0（对齐 §4.4）；未知/已终态（含 outcome_unknown）返回 1。

## 5. suspend / resume（M3 仍不实现）

- 仍固定返回 `3`（`lifecycle.unsupported_operation`）；
- Dart 适配层只改本地 Bridge 状态（`suspended`：拒绝新调用，异常 `notReady` + runtimeCode
  `lifecycle.suspended`），不得向 UI 宣称 Node 已挂起；`resume` 恢复本地 `ready`；
- 真实挂起/恢复策略（在途调用怎么办、是否复用句柄）仍留待后续。

## 6. ABI 兼容与产物

- `KITX_NODE_ABI_VERSION = 1`（Rust 常量 `KITX_NODE_ABI_VERSION` 与 `kitx_node_abi_version()`）；
  宿主先比对，不兼容拒绝加载/调用（Dart：`NodeBridgeFailure.unsupportedAbi`）。
- 同一 major 内只允许**追加**：新增导出函数、可选 JSON 字段、可选错误 details；
  不改变已有函数签名/既有字段语义；宿主必须忽略未知字段。
- M3 的 `kitx_node_release_completion` 就是一次合法的**追加导出**；没有改任何既有函数。
- 产物（本轮不构建、不提交）：
  - 源码 crate：`runtime/ffi`，`kitx-node-ffi`，`crate-type = ["cdylib", "staticlib", "rlib"]`；
  - Android：`jniLibs/<abi>/libkitx_node.so`（`arm64-v8a` / `armeabi-v7a` / `x86_64`）；
  - iOS：`libkitx_node.a` 或 xcframework，注意导出符号与 `-force_load`；
  - 桌面/开发宿主：`libkitx_node.so` / `kitx_node.dll` / `libkitx_node.dylib`；
  - 构建产落在 `target/<triple>/<profile>/`，不入库。
- **集成**：`runtime/ffi/Cargo.toml` 是普通 crate（不带独立 `[workspace]`），等待 M3 集成 owner
  把 `runtime/ffi` 加入根 Cargo.toml `members`。本 crate 使用 unsafe FFI，不能加
  `[lints] workspace = true`（根 `unsafe_code = forbid` 不适用）。

## 7. 线程与内存

- **未实现固定线程池 ≤4（遗留）**：M3 实现直接复用 M2 `Node::begin_invoke`（每个调用一个
  worker 线程；有期限时 Node 还会起 deadline watchdog），再为等待结果起一个 FFI waiter 线程。
  移动端先只发单调用测峰值；固定池/降线程数是后续工作。没有忙轮询（slow provider 用 Condvar）。
- 完成回调来自 FFI waiter 线程（不是 Node worker 线程）。任何线程都可以调用 `cancel` /
  `release_completion`（线程安全）；`submit` 也必须线程安全（内部 mutex）。
- Dart 侧用 `NativeCallable.listener`（异步）并在回调体复制后 `release_completion`；
  不得跨线程用 `NativeCallable.isolateLocal`。
- 回调不得在持有 Node/本模块锁时触发：本实现先释放 `SyncState` 锁再调用宿主回调。
- 入参在调用返回前同步复制（JSON 解析/所有权进入 Node）；调用方可立即释放入参缓冲。
- **payload 生命周期（M3 修订）**：见 §1.1；Dart 不 free Rust 内存（只调用 release 导出）。
- `error_out` 是 thread-local 缓冲，只在本次调用期间有效。
- `destroy` 之后 waiter 线程可能还短暂持有 `Arc<HandleInner>` 收尾，但 gate 已 suppressed，
  不会再有回调、不会使用已释放的句柄。

## 8. 与 hello-kitx / 桌面传输的映射

| 层 | hello-kitx（Rust） | FFI v1 | 桌面 NDJSON |
| --- | --- | --- | --- |
| 请求 id | `Invocation.id` | `request_id`（uint64） | `{"id":"..."}` |
| 目标 | `capability` + `major` | JSON `capability` + `major` | `params.capability` 可含 `@major` |
| 参数 | `Invocation.params` | JSON `params` | `params.input`（兼容 `params.params`） |
| 成功 | `InvocationResult` 的响应 `Params` | `ok=1` + 响应对象 | `ok=true` + `result` |
| 失败 | `InvocationError{code,message}` | `ok=0` + `{code,message}` | `ok=false` + `error{code,message,retryable}` |
| 记录 | `[kitx-record]` stderr | 不出现在 ABI | `[kitx-record]` stderr |

FFI 的 canonical JSON 只有 `2` 一种；桌面协议保留 `@major` + `input` 作为传输别名，
Kernel 内统一解析为同一个 `InvocationRequest`，不产生第二套契约类型。

FFI 的 `request_id`（uint64）在 Node 内部转成十进制字符串作为 M2 requestId（在单节点/单
句柄内唯一；Node 的 `by_request` 只在连接生命周期内保留）。Kernel 的 `invocationId`（`inv-<ULID>`）
不在 FFI 回调里携带。

## 9. 可复验用例（本轮只写测试、未运行）

`tests/abi_v1.rs`（未运行，本轮禁编译）覆盖以下情形。运行方式（集成后）：
`cargo test -p kitx-node-ffi --features test-support --test abi_v1`；未启用 feature 时，
使用 test provider 的 5 个用例由 `#[cfg(feature = "test-support")]` 跳过，其余用例在默认构建可用。

1. `abi_version() == 1`；模拟不兼容版本时宿主拒绝加载（Dart 映射 `unsupportedAbi`）。
2. create(空 config) + start → 0；重复 start → 0；空串 config 等价 `{}`。
3. submit 合法 greet → 回调 `ok=1`，payload 精确为 `{"message":"Hello, Dynesshely!"}`；request_id 原样带回。
4. 不传 name → `ok=0`，payload `code="invalid_argument"`。
5. 未知能力 → `ok=0`，`capability_unavailable`。
6. `major=2` → `ok=0`，`version_not_supported`。
7. 在途重复 request_id → submit 非 0 + `protocol.duplicate_request_id`，无第二次回调。
8. cancel 未知/已完成 id → `1`；无新回调。
9. 可控长时能力（**test-support feature** + testSupport 的 `kitx.test.ffi.slow@1`）：进入等待点后 cancel → `ok=0`，`cancelled`。
10. cancel 与完成竞态：结果只有一个，且与返回值/回调一致。
11. shutdown(0) 时有在途调用 → 返回后**不再有回调**；返回值可为 1（`lifecycle.shutdown_timeout`）。
12. shutdown(timeout) 超时 → 返回 1 + `lifecycle.shutdown_timeout`；返回后无回调。
13. destroy 不先 shutdown → 返回后无回调、句柄不可再用。
14. suspend/resume → 3；适配层本地状态仍可用（Node 继续可调用）。
15. 回调内调用 cancel 不阻塞/不死锁；回调不持内部锁。
16. 非法 UTF-8/非法 JSON/缺字段/`@major` → `protocol.invalid_request`，无回调、不崩溃。
17. （M3 additive）完成回调返回后、release 之前 payload 仍可读；release 后不再读；重复/未知 release 安全。
18. 同一 request_id 再次 submit 隐式释放旧 retained 载荷；destroy 释放全部。
19. create 非法 config → `lifecycle.invalid_config`（error_out 有 code/message）；不产生句柄。
20. 带 **test-support feature** + testSupport 的模拟相机 provider：`kitx.camera.capture@1` 返回的 ResourceRef digest 对合成字节正确。

## 10. 实现状态 / 仍未验证

**已落盘（未编译、未运行）**：

- C ABI v1 全部既有导出：create/start/submit/cancel/suspend/resume/shutdown/destroy；
- M3 additive `kitx_node_release_completion` 与 retained payload 语义；
- catch_unwind panic 隔离、`error_out` thread-local 缓冲、状态码；
- start idempotent；duplicate/in-flight/cancel 幂等；shutdown/destroy 的 suppressed gate 与竞态；
- 内嵌 Kernel + 契约（greet / system.info 与 test-only slow / camera）；内嵌 Provider；
- config JSON 解析：instanceId/nodeVersion/principal/isolatedTestIdentity/testSupport/testSlowMs/testSlowIgnoreCancel/providers；`testSupport`/test provider 仅在 `test-support` feature 构建中可用；
- Dart 低层绑定（`lib/runtime/ffi/kitx_node_abi.dart`）、`NativeNodeBridge`、按平台加载入口 `node_ffi.dart`；
- 测试（Rust `tests/abi_v1.rs`）已写但未执行；Dart 无新增 test（写范围不含 clients/mobile 的 test/**，
  交 Lead/CI 补或后续排期）。

**未验证 / 未实现（诚实声明）**：

- 未运行 `cargo check/test`；未做 Android/iOS 构建/链接/16 KB page size/iOS 符号验证；
- 未在 Android/iOS 设备或模拟器运行；未验证 Dart `NativeCallable.listener` 在 AOT/真机行为；
- 固定线程池 ≤4 未做（§7）；
- 真实相机的 provider/权限由后续 provider 提供；本轮的 `kitx.camera.capture` 是 test-only 模拟 provider，
  返回合成字节的 ResourceRef，不做真实字节存储/资源传输；
- 生产授权整合未做：默认 `DenyUnlessNoPermissions`（只放行无 permissions 的 greet/system.info）；
  `testSupport=true` 的 `AllowAllAuthorizer` 仅用于测试模拟（不得用于生产）；与 governance/session
  的真实 Grant 整合留待集成；
- generic 宿主侧“成功 payload 缺必需字段 → internal”：依赖 Kernel 按契约校验输出（真实 Node 会回
  `ok=0 internal`）；Dart 层没有再做逐契约 schema 校验（无本地契约 schema 加载）；
- `on_event` 回调保留/忽略（Node 不产生事件）；未做 streaming/进度事件；
- Dart 侧 load/ABI 版本首次比对只在 `start()`；iOS 链接配置不交付。

## 11. config JSON（`kitx_node_create`）

config 是 UTF-8 JSON object；空串/NULL 等价 `{}`。未知字段忽略；已知字段类型不对 →
`lifecycle.invalid_config`。定义：

```json
{
  "instanceId": "node-<ULID>",
  "nodeVersion": "0.1.0-m0",
  "principal": { "kind": "local_user", "id": "u-local" },
  "isolatedTestIdentity": false,
  "testSupport": false,
  "testSlowMs": 3000,
  "testSlowIgnoreCancel": false,
  "providers": { "greet": true, "systemInfo": true, "testSlow": false, "testCamera": false }
}
```

- 全部字段可选；默认注册 `kitx.example.greet@1`（provider `kitx.ffi.greet`）与 `kitx.system.info@1`
  （provider `kitx.ffi.system`）；契约来自仓库 `standard/samples/contracts/` 的 `include_str!` 原文（不改
  standard），无需 filesystem 标准目录。
- `testSupport=true`：额外注册 test-only 契约/provider `kitx.test.ffi.slow@1`
  （等待 `testSlowMs`，协作取消；`testSlowIgnoreCancel=true` 时忽略取消，用于 shutdown(timeout) 超时用例）
  与 `kitx.camera.capture@1`（模拟相机，provider
  `kitx.sim.camera` `0.1.0-m3`，test_only=true，与 `runtime/remote/src/scenario.rs` 契约等价并同一
  KCJ digest）；并安装 `AllowAllAuthorizer`（**仅 test-only**）。
- `providers.testSlow`/`providers.testCamera` 缺省在 testSupport=true 时开启；在 testSupport=false
  时显式 true（或 `testSlowIgnoreCancel=true`）会被判 `lifecycle.invalid_config`。
- **构建前提**：`testSupport`、`providers.testSlow`、`providers.testCamera`、`testSlowIgnoreCancel` 只在 crate
  以 Cargo feature `test-support` 编译时可用；默认/release 构建中显式开启会被判 `lifecycle.invalid_config`，
  相关 test-only 代码不会被编译。
- 默认（testSupport=false）authorizer = `DenyUnlessNoPermissions`：只放行无 permissions 的契约；
  这是为了让 ABI v1 的 greet/system.info 用例在最小节点中可调用；任何带 permissions 的契约默认拒。
- 与 M2 一致：`isolatedTestIdentity` 只是观测标志（不是认证）；`principal` 只是缺省主体输入。

## 12. M3 验收中移动端如何被调用（可模拟 provider 验证）

本轮的最小移动 Node 由三部分组成：内嵌 Kernel + 内嵌 Provider（greet/system.info/test） + C ABI；
Dart `NativeNodeBridge` 是它的进程内客户端。对「电脑调用手机拍照并保存」：

1. 当前轮可先在桌面/测试进程用同一个 `kitx-node-ffi` crate（以 `--features test-support` 构建，且 `testSupport=true`）作为“手机”代理：
   `kitx.camera.capture@1` 返回 `{photo: ResourceRef}`（owner 固定 `acct-photo` / `dev-phone-sim`，
   fileId/revision/digest/size/mediaType/immutable/uploadedAt/expiresAt 按 spec/08），digest 对合成
   占位字节做 SHA-256；这足以验证「跨设备调用 → 手机侧 provider 执行 → ResourceRef 摘要校验」的
   协议形状。
2. 真机验收时：Android 把 `libkitx_node.so` 放进 `jniLibs/<abi>/`，Dart `NativeNodeBridge` 在
   `start()` 内 create/start；iOS 静态链入 `libkitx_node.a`，走 `DynamicLibrary.process()`。
   `invoke(kitx.camera.capture)` 的完成回调即手机侧结果。**本轮未构建/未运行，不得当已验证**。
3. 注意：FFI 内嵌相机 provider 只是模拟实现（合成字节；WP3 起 `publish_bytes` 到共享 `ResourceBytes`）。
   经 FFI network listener 的同一个 KSH-1 会话，客户端可拿到 ResourceRef 后 download 并校验 digest/size
   （`tests/network_listener.rs` 的 loopback 自动测试，test-support）；真实相机/真实照片存储/真机/LAN 仍未验证。
4. 跨设备权限（Grant）不属于本地 ABI 调用；网络路径（§13）现在由 `network.grants[]` 接入
   `GovernanceAuthorizer`，显式 Grant 才放行；test-only `allowAnyVerifiedPeer` 仅用于模拟/LAN 测试。

## 13. 网络 listener（M3 WP2）

FFI 内嵌 Node 不再只是本地 ABI 节点：`kitx_node_network_start` 在同一个 Kernel 上启动
`kitx_node::NodeListener`（KSH-1 握手 → `kitx_remote::RemoteService`），身份来自
`kitx_network::IdentityAdapter`，授权由 `kitx_governance::GovernanceAuthorizer` 执行。

### 13.1 导出

```c
int32_t kitx_node_network_start(kitx_node_handle *handle,
    const uint8_t *config_json, size_t config_len,
    kitx_slice *out_status, kitx_slice *error_out);
int32_t kitx_node_network_stop(kitx_node_handle *handle, uint32_t timeout_ms,
    kitx_slice *out_status, kitx_slice *error_out);
int32_t kitx_node_network_status(kitx_node_handle *handle,
    kitx_slice *out_status, kitx_slice *error_out);
```

- 必须在 `kitx_node_start` 成功（Ready）后调用；否则 `2 / lifecycle.not_ready`。
- 同一句柄重复 `network_start` → `2 / lifecycle.invalid_state`；`network_stop` 幂等。
- `out_status` 是 thread-local JSON，只在本次调用期间有效；调用方返回前复制，可传 NULL。
- `shutdown(0)`/`destroy` 会先停 listener，再抑制本地 ABI 回调；返回后端口关闭。

### 13.2 config

```json
{
  "bind": "0.0.0.0:56895",
  "identityFile": "/path/to/identity.json",
  "revocationsUrl": "https://cap.example",
  "tlsCa": "/path/to/cap-ca.pem",
  "revocationsIntervalMs": 60000,
  "revocationsTimeoutMs": 10000,
  "peerPolicy": "sameAccountOnly",
  "maxHandshakes": 16,
  "handshakeTimeoutMs": 10000,
  "sessionTtlMs": 600000,
  "clockSkewMs": 5000,
  "maxRevocationAgeMs": 300000,
  "log": true,
  "grants": [
    {
      "grantId": "grant-wp2-lan-1",
      "subject": {
        "kind": "device",
        "id": "<peerNodeId>",
        "accountId": "<issuerId>/<accountId>",
        "deviceId": "<peerNodeId>"
      },
      "capabilities": ["kitx.system.info@1"],
      "resources": [],
      "constraints": { "maxCalls": 10, "expiresAt": 1790000000000 }
    }
  ]
}
```

`identityFile` 与 CLI `--identity-file` 同一 bundle schema（issuerId/issuerRootPublicKey/keyMaterial/
certificate/clockSkewMs/maxRevocationAgeMs）。**`identityFile` 必须配 `revocationsUrl`**（CAP
`/v1/revocations`；可选 `revocationsToken`/`tlsCa`/`tlsWebpkiRoots`（二者互斥）/`revocationsIntervalMs`/
`revocationsTimeoutMs`）：生产应使用 `https://`（非 loopback 明文 `http://` 会被 StdHttpTransport 拒绝），
启动时立即拉取一次，失败即拒绝启动；后台按 interval 刷新，刷新失败或超过
`maxRevocationAgeMs` 时 `IdentityAdapter` fail-closed。`peerPolicy` 取 `sameAccountOnly`（默认）或
`anyVerified`。`grants[]` 是显式 governance Grant；`subject` 为会话 peer 的
`device(nodeId).with_account_id(issuer/account).with_device_id(nodeId)`。每条显式 Grant 的
`constraints.maxCalls` 必填且 >=1（operator-grant parity）；缺失/0 会被 `lifecycle.invalid_config` 拒绝。
capabilities 必须具体 `name@major`：`*`/`?`/段通配/`@*`/缺省 major 全拒；resources 字符串或解析后的
pattern 含 `*`/`?` 全拒。只收紧 FFI config，不改变通用 Governance wildcard 语义。

test-only（需 create config `testSupport=true` **且** `--features test-support` 构建）：
`"ephemeralLabel":"..."` 用确定性 issuer seed 生成临时设备身份；未配 `revocationsUrl` 时是显式
local-fresh 测试模式（status `revocations: local-fresh-test`）。`"allowAnyVerifiedPeer":true`
则对每个通过握手的 device peer 动态生成 `testPeerCapabilities`（默认 `kitx.system.info@1`）的 Grant。
两者在默认/release 构建中会被 `lifecycle.invalid_config` 拒绝；**不得用于生产**。

### 13.3 status

`out_status` 示例：

```json
{
  "running": true,
  "bind": "0.0.0.0:56895",
  "localAddr": "0.0.0.0:56895",
  "nodeId": "<43-char nodeId>",
  "identity": "bundle",
  "revocations": "cap",
  "acceptedSessions": 1,
  "handshakeFailures": 0,
  "rejectedOverLimit": 0,
  "heldSessions": 1,
  "activeHandshakes": 0,
  "authorizedCalls": 1,
  "deniedCalls": 0,
  "lastSession": "<sessionId>",
  "lastPeerNode": "<peer nodeId>",
  "lastInvocationId": "<invocationId>",
  "lastCapability": "kitx.system.info@1"
}
```

stderr 日志（`log=true`）：listener 的 `addr/nodeId/identity/revocations`、每条新 session 的
`session/peer/account`、每次授权调用的 `invocation/capability/principal/session`、以及 denied 码。
`lastSession`/`lastInvocationId` 是诊断用的最近值，不用于审计；并发下可能被后续调用覆盖。

### 13.4 授权与安全边界

- 本地 ABI 调用仍走每个句柄的本地 authorizer（默认 `DenyUnlessNoPermissions`；testSupport 下
  `AllowAll`），网络路径走 `FfiNetworkAuthorizer`：remote principal 必须命中 `grants[]`
  （或 test-only `allowAnyVerifiedPeer`），本地 principal 才回退本地 authorizer。
- **吊销**：`identityFile` 必须配 `revocationsUrl`；启动时立即拉取并验签，后台刷新。CAP 请求失败、
  列表 stale、seq 回退或签名失败 → oracle Unknown → 握手/会话 fail-closed。test-only
  `ephemeralLabel` 未配 URL 时是显式 local-fresh 测试模式，不能用于生产。
- `ResourceBytes` 已接（WP3）：FFI `HandleInner` 与内嵌 test-only CameraProvider 共享同一个 Arc；
  camera 的 ResourceRef 可经同一 KSH-1 会话 download 并校验 digest/size；system.info 亦可用。
  真实相机/真实照片存储/LAN/真机仍未验证。
- 尚未构建 Android/iOS；Linux x86_64 C harness 只验证 FFI→KSH-1 平台路径，不能替代真机。

### 13.5 可运行 harness / 测试

- `harness/kitx_ffi_lan_node.c`：Linux `dlopen` 真实加载 `libkitx_node.so`，打印网络状态；
  用法见 `harness/README.md`。
- `examples/lan_probe.rs`：PC/WSL 侧用 identity bundle 发起真实 TCP + KSH-1 调 system.info。
- `tests/network_listener.rs`（`--features test-support`）：真实 TCP socket + KSH-1 握手 +
  签名远程调用（system.info；camera capture→ResourceRef→download→digest→maxCalls）自动化用例
  （test-only ephemeral 身份；不冒充 LAN）。

```bash
cargo test -p kitx-node-ffi --features test-support --test network_listener -j 4 -- --test-threads=4
cargo build -p kitx-node-ffi --release -j 4
```
