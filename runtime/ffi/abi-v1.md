# KitX Node · C ABI v1 草案（未实现）

> 状态：设计草案，未实现、未编译、不可链接；`runtime/ffi` 不是 Cargo 成员。
> 目标宿主：Android（arm64/armv7/x86_64）与 iOS（device/sim）进程内嵌入。
> 对应头文件：`include/kitx_node.h`。M0 不产出可链接产物。

## 1. 返回码与回调编码

每个导出函数用 `int32_t` 返回**调用受理/生命周期**结果；业务结果只走完成回调。

| 位置 | 取值 | 含义 |
| --- | --- | --- |
| `kitx_complete_cb.ok` | `1` | 成功；`payload` 是能力响应对象 |
| `kitx_complete_cb.ok` | `0` | 契约错误；`payload` 是 `{code,message}` |
| 函数返回 | `0` | 成功/已受理 |
| 函数返回 | `1` | cancel：未找到在途请求；shutdown：等待超时 |
| 函数返回 | `3` | suspend/resume：M0 未实现 |
| 函数返回 | 其它非 0 | 未受理/生命周期错误；`error_out` 给出 code |
| 函数返回 | `-1` | cancel 的无效句柄/内部错误（无 error_out） |

完成回调：

- 成功 payload **只有能力响应字段**，例如 `{"message":"Hello, Dynesshely!"}`；
- 错误 payload 固定为 `{"code":"<7 个 wire code 之一>","message":"..."}`；
- 回调不重复携带 `id`/`status`；调用方用 `request_id` 关联；
- 每个被 `submit` 受理的请求**最多回调一次**；被 shutdown/destroy 抑制的请求不再回调；
- payload 只在本次回调期间有效；Dart 必须先复制再返回；Rust 不要求 Dart free。

`ok` 不使用 2/3 等扩展值；`cancelled` 也是 `ok=0` + `code="cancelled"`。

两类 payload 违约的归属必须分清：

- 合法 JSON 对象但缺少能力必需字段（例如 greet 的 `message`）：属于**契约层**违约，
  宿主按 `internal` 处理（与 CLI 的退出码 70 一致），不得用本地文案补 `message`；
- 非法 UTF-8 / 非法 JSON / 非对象：属于 **ABI 实现违约**，宿主按本地 `protocolViolation`
  处理，不产生 7 个契约码；这不是 Provider 的业务错误。

## 2. 请求 JSON（唯一形状）

FFI 使用 hello-kitx `invocation-envelope.json` 的 invocation 形状，但 `id` 由 C ABI 的
`request_id` 单独传递，JSON 内不再重复：

```json
{"capability":"kitx.example.greet","major":1,"params":{"name":"Dynesshely"}}
```

- `capability` 不带 `@major`；主版本用独立的 `major` 字段；
- `params` 必须是对象；M0 的 hello-kitx 契约只支持扁平标量；
- 不接受桌面 NDJSON 的 `{capability:"...@1", input:{...}}` 作为 FFI 输入；
  桌面协议是另一条传输，见 §8。

## 3. `error_out` schema 与错误分工

`error_out`（`kitx_slice`，只在本次调用期间有效）的 JSON：

```json
{"code":"lifecycle.not_ready","message":"...","details":{"state":"created"}}
```

`details` 可选，必须为对象。`error_out.code` 只使用**非契约**命名空间：

| code | 触发 |
| --- | --- |
| `lifecycle.invalid_config` | create 的 config JSON 非法 |
| `lifecycle.invalid_state` | start/shutdown 状态不允许 |
| `lifecycle.not_ready` | 未 ready 时 submit |
| `lifecycle.suspended` | M2 真实挂起时 submit（M0 不产生） |
| `lifecycle.shutdown_timeout` | shutdown 超时 |
| `lifecycle.unsupported_operation` | suspend/resume（也可只用返回码 3） |
| `protocol.invalid_request` | request_json 非法/缺字段/类型不符/在 `capability` 里写 `@major` |
| `protocol.duplicate_request_id` | 同一 request_id 已在途 |
| `protocol.unsupported_abi` | ABI 不兼容（宿主先比对，不调用） |
| `ffi.internal` | 导出函数内 panic/内部错误 |

**7 个契约 wire code 绝不放进 `error_out`**；传输/生命周期 code 也绝不放进入 `ok=0` 的 payload。
成功 payload 的字段缺失按 `internal`（契约层）处理；非法 UTF-8/JSON/非对象按宿主本地
`protocolViolation` 处理，二者不混用。
桥接失败（`.so` 未打包、函数符号缺失）由 Dart/原生宿主一侧建模，既不进 7 码，也不进
`error_out`；它发生在调用 ABI 之前。

## 4. request_id / cancel / duplicate / shutdown 竞态

1. `request_id` 由宿主生成，必须非 0；在**在途**请求中唯一。已完成/已取消的 id 可以复用。
2. 同一 id 在途时再次 submit：返回非 0 + `protocol.duplicate_request_id`，**不产生回调**。
3. cancel 未知 id 或已完成 id：返回 `1`，无回调；幂等。
4. cancel 已找到在途 id：返回 `0`，发出取消；Provider 可能已完成/忽略取消，结果仍按完成回调
   语义到达（成功或 `cancelled`）。不承诺回滚。
5. 取消与完成的竞态有确定结果：先完成的结果生效；cancel 晚于完成返回 `1`；
   `cancelled` 只由宿主/Provider 实际观察到取消时产生。
6. `shutdown(handle, 0)`：立即停止接受，取消在途，**立即返回**；调用方不得期待任何回调；
   可能返回 `1`（仍有在途）但语义是“已抑制”，不是“已完成”。
7. `shutdown(timeout)`：最多等待 `timeout` 毫秒；超时返回 `1` + `lifecycle.shutdown_timeout`；
   **无论 0/1，函数返回后不再有回调**。重复 shutdown 幂等。关闭方可以把被抑制的 pending 结算为
   本地 `closed` 状态，只记录 `lifecycle.shutdown_timeout` 这个 runtimeCode；**不得合成 7 码**。
8. `destroy`：等价于 `shutdown(0)` + 抑制 + 释放。返回后句柄不可用、无回调；
   不得在回调内同步 destroy。
9. 实现要求：抑制标志必须在返回前原子置位并与回调派发使用同一个同步点，不能仅靠“线程通常已结束”。

## 5. suspend / resume（M0 不实现）

- M0 固定返回 `3`（`lifecycle.unsupported_operation`）；
- 适配层只改本地 Bridge 状态（拒绝/排队新调用），不得向 UI 宣称 Node 已挂起；
- M2 再定义：suspend 停止接受新调用；在途调用完成/取消的策略；resume 是否复用同一句柄。

## 6. ABI 兼容与产物

- `KITX_NODE_ABI_VERSION = 1`；宿主先 `kitx_node_abi_version()` 比对，不兼容拒绝加载。
- 同一 major 内只允许**追加**：新增导出函数、可选 JSON 字段、可选错误 details；
  不改变已有函数签名/既有字段语义；宿主必须忽略未知字段。
- 删除/重命名函数、改变回调编码/状态码语义、改变 request JSON 形状 → 必须提升 major。
- 产物（M2 才产出，不提交）：
  - 源码目录：`runtime/ffi`（当前只有头文件与文档；未来 crate 建议 `kitx-node-ffi`，
    `crate-type = ["cdylib","staticlib"]`）；
  - Android：`jniLibs/<abi>/libkitx_node.so`（`arm64-v8a` / `armeabi-v7a` / `x86_64`）；
  - iOS：`libkitx_node.a` 或 xcframework，注意导出符号与 `-force_load`；
  - 桌面/开发宿主：`libkitx_node.so` / `kitx_node.dll` / `libkitx_node.dylib`；
  - 构建产落在 `target/<triple>/<profile>/`，不入库。

## 7. 线程与内存

- M0 Node 每调用一线程；移动端只发单调用观察峰值；M2 必须固定池 ≤4，禁止忙轮询。
- 回调可能来自任意 Rust 工作线程；Dart 侧用 `NativeCallable.listener`（异步）并复制后投递；
  不得跨线程用 `NativeCallable.isolateLocal`。
- 回调不得在持有 Node 内部锁时触发；回调内只允许线程安全且非阻塞的调用（如 cancel）；
  不得同步 destroy、不得阻塞等待同一句柄。
- 入参在调用返回前同步复制；回调 payload 只在回调期间有效；Dart 不 free Rust 内存。

## 8. 与 hello-kitx / 桌面传输的映射

| 层 | hello-kitx（Rust） | FFI v1 | 桌面 NDJSON |
| --- | --- | --- | --- |
| 请求 id | `Invocation.id` | `request_id`（uint64） | `{"id":"..."}` |
| 目标 | `capability` + `major` | JSON `capability` + `major` | `params.capability` 可含 `@major` |
| 参数 | `Invocation.params` | JSON `params` | `params.input`（兼容 `params.params`） |
| 成功 | `InvocationResult` 的响应 `Params` | `ok=1` + 响应对象 | `ok=true` + `result` |
| 失败 | `InvocationError{code,message}` | `ok=0` + `{code,message}` | `ok=false` + `error{code,message,retryable}` |
| 记录 | `[kitx-record]` stderr | 不出现在 ABI | `[kitx-record]` stderr |

FFI 的 canonical JSON 只有 §2 一种；桌面协议保留 `@major` + `input` 作为传输别名，
Kernel 内统一解析为同一个 `InvocationRequest`，不产生第二套契约类型。

## 9. 可复验用例（M2 实现时必须全部通过，禁止固定 sleep）

1. `abi_version() == 1`；模拟不兼容版本时宿主拒绝加载。
2. create(空 config) + start → 0；重复 start → 0。
3. submit 合法 greet → 回调 `ok=1`，payload 精确为 `{"message":"Hello, Dynesshely!"}`；request_id 原样带回。
4. 不传 name → `ok=0`，payload `code="invalid_argument"`。
5. 未知能力 → `ok=0`，`capability_unavailable`。
6. `major=2` → `ok=0`，`version_not_supported`。
7. 在途重复 request_id → submit 非 0 + `protocol.duplicate_request_id`，无第二次回调。
8. cancel 未知/已完成 id → `1`；无新回调。
9. 可控长时能力：进入等待点后 cancel → `ok=0`，`cancelled`。
10. cancel 与完成竞态：结果只有一个，且与返回值/回调一致。
11. shutdown(0) 时有在途调用 → 返回后**不再有回调**；返回值可为 1。
12. shutdown(timeout) 超时 → 返回 1 + `lifecycle.shutdown_timeout`；返回后无回调。
13. destroy 不先 shutdown → 返回后无回调、句柄不可再用。
14. suspend/resume → 3；适配层本地状态仍可用。
15. 回调内调用 cancel 不阻塞/不死锁（回调不持内部锁）。
16. 非法 UTF-8/非法 JSON/缺字段 → `protocol.invalid_request`，无回调、不崩溃。

## 10. 仍未实现 / 未验证

- 本文件与头文件都不是可链接产物；`runtime/ffi` 没有 Cargo.toml，不参与 `cargo build`。
- suspend/resume、线程池上限、16KB page size、iOS 符号、Dart 回调线程均未实测。
- 在可链接产物出现之前，移动端继续保留 `UnavailableNodeBridge` 桩，不得提前写 adapter。
