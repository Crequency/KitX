# Runtime · KitX Node（M0）

Rust 工作区中的运行时分层：`kernel` → `node` → `clients/cli`。
详细的接口/退出码/NDJSON 协议/FFI 草案见工作区 `.meta` 下的
`crequency/kitx/relaunch/records/m0-runtime.md`（不随仓库分发）。

```text
runtime/
  kernel/   kitx-kernel：Invocation、Provider、路由、7 码错误、CallControl
  node/     kitx-node：生命周期、并发调用、取消、关闭、stdio NDJSON
  ffi/      移动 C ABI 设计草案（未实现，不是 Cargo 成员）
clients/cli/
  kitx       CLI：参数解析、展示、退出码
  kitx-node  桌面宿主用的 stdio NDJSON 进程
```

## 构建 / 测试（重任务，必须限流）

```powershell
# BelowNormal；同一时刻只跑一个
cargo build --workspace --locked -j 4
cargo test --workspace --locked -j 4 -- --test-threads=4
```

## 最小调用

```powershell
target\debug\kitx.exe invoke kitx.example.greet@1 --name Dynesshely
target\debug\kitx.exe invoke kitx.example.greet@1 --name Dynesshely --json
```

期望 stdout `Hello, Dynesshely!`，退出码 0；`[kitx-record]` 在 stderr。

## 证伪边界

- `clients/cli` 是 M0 组合根，适配 `examples/hello-kitx`；runtime 不认识示例。
- 桌面协议：`kitx-node` 每行一个 JSON，stdout 只有帧，stdin EOF 即退出。
- 移动 FFI：只有草案，未实现、未链接；M2 再完成并实测。
- 2026-12-17 实测：Windows 开发宿主上 `cargo build` / `cargo test`（28 用例）/ CLI 10 项冒烟 / NDJSON 冒烟通过；Linux/macOS 与干净 CI 复现仍未验证。
