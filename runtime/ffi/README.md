# Runtime FFI · M0 接口草案（未实现）

> **状态：草案，未实现、未编译、未进 Cargo workspace。** 本目录不产出 `.so` / `.a`，
> 不参与 `cargo build`。用途是让移动端在 M0 就能评审 ABI 形状与所有权约定；
> 实现在 M2 的「本地 IPC / FFI 原型」中完成并实测。

## 文件

- `include/kitx_node.h`：C ABI 形状与每个函数的约束；**不可直接链接**。
- `abi-v1.md`：请求/响应 JSON、回调编码、`error_out`、竞态语义、兼容策略与 16 条可复验用例。

## 已定结论（M0 草案）

- **完成回调**：`ok=1` + `payload` 为能力响应对象（如 `{"message":"Hello, X!"}`）；
  `ok=0` + `payload` 为 `{"code":"<7 个 wire code>","message":"..."}`。
  回调不重复携带 `id`/`status`；payload 只在回调期间有效。
- **请求 JSON 只有一种形状**（hello-kitx invocation）：
  `{"capability":"kitx.example.greet","major":1,"params":{"name":"Dynesshely"}}`；
  `id` 由 `request_id` 单独传，JSON 内不重复；`capability` 不带 `@major`。
- **`error_out` 只用于受理前/生命周期错误**：`{"code":"lifecycle.*|protocol.*|ffi.internal","message":"...","details":?}`；
  7 个契约 code 绝不进入 `error_out`，`error_out` 的 code 也绝不出现在 `ok=0` payload。
- **确定性**：在途重复 id 拒绝；cancel 未知/已完成返回 1；cancel 找到在途返回 0；
  shutdown/destroy 返回后**保证无回调**，停止接受新调用；shutdown 超时返回 1 但仍已抑制。
- **suspend/resume**：M0 固定返回 3（`lifecycle.unsupported_operation`），只由适配层改本地 Bridge 状态。
- **ABI v1**：`KITX_NODE_ABI_VERSION=1`；不兼容拒绝加载；同 major 只允许追加，
  删除/重命名/改语义必须升 major。
- **payload 违约归属**：成功但缺必需字段（如 `message`）→ 契约层 `internal`；
  非法 UTF-8/JSON/非对象 → 宿主本地 `protocolViolation`（不产生 7 码）。
- **shutdown 超时**：只记录 `lifecycle.shutdown_timeout`，被抑制的 pending 结算为本地 `closed`，
  不合成契约码。
- **产物**：M2 才产出；Android `jniLibs/<abi>/libkitx_node.so`，iOS `libkitx_node.a`/xcframework，
  桌面 `libkitx_node.so`/`kitx_node.dll`/`libkitx_node.dylib`；落在 `target/<triple>/<profile>/`，不入库。

## 建议

- **目标形态：A（进程内 Rust + Dart FFI）**。Node 本来就是 Rust；Android/iOS 都必须把
  Rust 编进应用进程，A 只多一层薄 C ABI，不复制生命周期；
- **M0 客户端可先走 B（原生宿主 + MethodChannel）**，但它只能作为临时桥，
  不应把「原生层拥有 Node」写进长期契约；
- 无论 A/B，业务语义只用 `kitx.example.greet@1` 的 7 个 wire code；
  桥接失败（`.so` 未打包、回调线程不可用）属于独立的传输错误，不塞进这 7 个码。

## 实现前必须实测的点

1. `catch_unwind` 包住每个导出函数，panic 不得跨 FFI；
2. 回调不得在持有 Node 内部锁时触发；Dart 回调只做复制 + 投递；
3. `shutdown`/`destroy` 返回后不再回调；与在途回调的竞态有确定结果；
4. Android 16 KB page size、arm64/armv7/x86_64 与 iOS device/sim 的实际链接；
5. Rust 工作线程上限 ≤4（M2 固定池），禁止忙轮询；
6. 入参在调用返回前同步复制；回调缓冲区仅在回调期间有效，Dart 不 free Rust 内存。

在可链接产物出现之前，`UnavailableNodeBridge` 桩应继续保留，不提前写 adapter。
