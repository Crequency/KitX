# hello-kitx（M0 实验示例）

M0 的最小可运行样例：**CLI → 宿主路由 → Provider → 结构化结果**。
它验证的不是「打印一句问候」，而是四件事：

1. 契约能被当作数据：参数、响应、错误码都有机器可读清单；
2. 问候语只由 Provider 生成，CLI 与 UI 不得自己拼；
3. 成功、缺参、未知能力、错误主版本、执行失败、取消、重启都有可复验的结构化结果；
4. 换成真正的 Rust Node 时，只需要替换一个很窄的接口（见「与 runtime 的接口」）。

> **状态：** 代码与用例已就位，**尚未编译验证**（并行阶段禁止跑构建）。
> 待验证命令见「验证命令」一节，由 Lead 统一排期。

## 目录

| 路径 | 内容 |
| --- | --- |
| `contract/src/lib.rs` | 类型、`Params`、`ErrorCode`、`Invocation` / `InvocationResult` |
| `contract/src/host.rs` | `Provider` trait 与临时静态分发（M2 由 Kernel 替换） |
| `contract/src/control.rs` | 取消与可控长时样例的控制句柄 |
| `contract/src/wire.rs` | 扁平 JSON 编解码（零第三方依赖） |
| `contract/manifests/` | 契约、Provider、调用信封、错误码的机器可读清单 |
| `provider/` | 样例 Provider：`kitx.example.greet@1` |
| `client/` | 示例调用端 + 参考 CLI（二进制 `kitx-hello`） |
| `tests/` | 验收用例（25 个库级用例）。含跨端一致性断言：错误码字符串、退出码、manifest 与常量不得漂移 |

## 契约

| 项 | 值 |
| --- | --- |
| 能力 | `kitx.example.greet` |
| 契约主版本 | `1`（`@1` 只表示契约主版本，与构建版本无关） |
| 请求 | `{ name: String }`，必填；去首尾空白后非空、不超过 64 字符、不含控制字符 |
| 响应 | `{ message: String }` |
| 示例 | `--name Dynesshely` → `Hello, Dynesshely!` |

另外两个能力**只用于测试**，不属于 greet 契约：

| 能力 | 用途 |
| --- | --- |
| `kitx.example.greet.slow@1` | 可控长时样例：Provider 阻塞在控制句柄上，由调用方释放或取消唤醒；**不使用固定延时**。`--outcome fail` 可在释放后走失败分支 |
| `kitx.example.greet.fail@1` | 强制 `execution_failed`，验证执行阶段的错误路径 |

机器可读清单在 `contract/manifests/`：`kitx.example.greet.contract.json`、`provider-manifest.json`、
`invocation-envelope.json`、`error-codes.json`。

## 错误码与退出码（对外约定）

| 错误码 | 退出码 | 含义 |
| --- | --- | --- |
| （成功） | 0 | 返回响应里的 `message` |
| `invalid_argument` | 2 | 参数缺失、类型不符或取值非法 |
| `capability_unavailable` | 3 | 宿主没有该能力（含样例 Provider 已被移除） |
| `version_not_supported` | 4 | 能力存在但不支持请求的契约主版本（如 `@2`） |
| `execution_failed` | 5 | 能力执行阶段失败 |
| `cancelled` | 6 | 调用被取消 |
| `timed_out` | 7 | 超过调用方给定的截止时间。**M0 保留码**：示例里没有产生方；M2 由 Kernel 的调用超时产生，客户端自身等待超时也可复用该字符串但须标注来源 |
| `internal` | 70 | 宿主内部错误（载荷异常、线程 panic 等） |

调用记录固定输出到 **stderr**，用于验收「请求确实经过宿主」而不只看 stdout 文本：

```text
[kitx-record] id=call-0001 capability=kitx.example.greet@1 status=ok
```

## 运行

正式命令由 `clients/cli` 提供：`kitx invoke kitx.example.greet@1 --name Dynesshely`。
在 Node 就绪之前，用示例客户端跑同一条链路（工作目录无关，路径都相对仓库根）：

```sh
cargo run --manifest-path examples/hello-kitx/client/Cargo.toml --bin kitx-hello -- invoke kitx.example.greet@1 --name Dynesshely
# 期望 stdout: Hello, Dynesshely!    退出码 0
```

其余场景只需换参数：

| 场景 | 参数后缀 | 退出码 | 错误码 |
| --- | --- | --- | --- |
| 缺参 | 不给 `--name` | 2 | `invalid_argument` |
| 未知能力 | `kitx.example.absent@1 --name A` | 3 | `capability_unavailable` |
| 错误主版本 | `kitx.example.greet@2 --name A` | 4 | `version_not_supported` |
| 执行失败 | `kitx.example.greet.fail@1 --name A` | 5 | `execution_failed` |
| 取消 | `kitx.example.greet.slow@1 --name A --simulate-cancel` | 6 | `cancelled` |
| 移除 Provider | `kitx.example.greet@1 --name A --without-provider` | 3 | `capability_unavailable` |

`--json` 输出结构化信封（`{"id":"call-0001","status":"ok","message":"…"}`），供 CI 直接解析。

## 验证命令（待 Lead 排期；属于重任务）

> 并行阶段不跑构建。以下是定向命令，**不是全量套件**；执行时请限流并降优先级：
> `-j 4 -- --test-threads=4`，进程优先级 `BelowNormal`。无第三方依赖，离线可跑。

```powershell
# 定向测试：编译示例 4 个 crate 并跑 22 个用例
cargo test --manifest-path examples/hello-kitx/tests/Cargo.toml -j 4 -- --test-threads=4

# 进程级重启 / 退出码用例（会真实启动 kitx-hello 多次）
cargo test --manifest-path examples/hello-kitx/client/Cargo.toml -j 4 -- --test-threads=4
```

字面检查属于轻量任务，可先跑：

```powershell
cargo fmt --manifest-path examples/hello-kitx/contract/Cargo.toml -- --check
```

`tests` 与 `client` 的用例都跨平台（只用标准库；无路径假设、无 Windows 专有 API）。
进程级用例会真实启动 `kitx-hello` 两次，确认「退出后重启」不是靠进程内状态残留通过的。
当根工作区存在后，示例 crate 应作为成员纳入，届时在仓库根直接 `cargo test -j 4` 即可。

## 给各端客户端（桌面 / 移动）的跨端约定

1. **只认 wire 字符串，不认 Rust 类型名。** 契约事实是：能力 `kitx.example.greet` + 主版本 `1`、请求 `name`、响应 `message`、
   七个错误码字符串。Rust 里的 `ErrorCode` / `Host` / `WorkControl` 都是 M0 临时形态；桌面用 C#、移动用 Dart 时只对齐字符串与结构。
2. **不得自行拼接或改写 `message`**，也不得把 `code` 改成 `TIMEOUT`、`timeout` 一类变体；`timed_out` 就是唯一写法。
3. **`timed_out` 是保留码，不是已实现能力。** 客户端自己的等待超时可以上报 `timed_out`，但要与宿主返回的错误区分来源，
   不能声称「Node 返回了超时」。
4. **区分「谁产生的错」**：`capability_unavailable` / `version_not_supported` / `internal` 由宿主产生；
   `invalid_argument` 由 Provider 或宿主产生；`execution_failed` 由 Provider 产生；`cancelled` 由调用方或宿主产生。
5. **平台侧展示**：退出码是 CLI 的映射，移动端不要照搬成进程退出码，但**必须**复用同一 `code` 字符串做分支与本地化。
6. 期望的结构化信封（`--json`，M0 临时）：成功 `{"id":"…","status":"ok","message":"Hello, X!"}`；
   失败 `{"id":"…","status":"error","code":"cancelled","message":"…"}`。

## 与 runtime 的接口（需要 m0-runtime 配合）

M0 只需要极窄的一个接口面：

1. **能力映射**：Kernel 需要能把「能力标识 + 契约主版本」映射到一个 Provider，并把调用 ID、
   参数与取消句柄一起传下去。示例里的 `Host::invoke(&Invocation, &WorkControl)` 就是这个映射的最小形态；
   `Host` 是**临时**的静态分发，M2 整体替换。
2. **取消**：Provider 需要一个可等待的取消句柄。示例用 `WorkControl`（条件变量 + 显式信号），
   Kernel 可以换成自己的句柄，只要 Provider 能在等待点上被唤醒。
3. **错误模型**：**七个权威错误码**（wire 字符串 `invalid_argument` / `capability_unavailable` / `version_not_supported` /
   `execution_failed` / `cancelled` / `timed_out` / `internal`）与它们对应的 CLI 退出码见上表；
   其中 `timed_out` 是**保留码**——M0 的示例里没有产生方，M2 才由 Kernel 的调用截止时间产生，
   客户端自身等待超时也可复用该字符串但必须标注来源、不得声称是 Node 返回的超时。
   若 runtime 的正式错误模型不同，请在 M1 之前提出；M0 期间以本表为准，避免 CI、桌面与移动端返工。
4. **调用记录**：`[kitx-record]` 单行格式是验收依据；真实 CLI 应输出等价信息。

`clients/cli` 若直接复用 `hello_kitx_client::cli::run`，可同时拿到参数解析、退出码映射与记录格式；
也可以只复用 `contract` 与 `provider` 自己实现 CLI —— 但要守住「不得自行拼接问候语」这条。

## 明确的临时实现（M1 / M2 要替换）

| 位置 | 临时点 | 替换时机 |
| --- | --- | --- |
| `contract/src/lib.rs` | 手写 `Params` / `ErrorCode` / `Invocation` 与扁平信封 | M1 正式 IDL 与绑定生成 |
| `contract/src/wire.rs` | 手写扁平 JSON 编解码（只支持标量） | M1 |
| `contract/src/host.rs` | 静态注册 + 精确版本路由 | M2 Kernel 能力目录 |
| `contract/src/control.rs` | 进程内条件变量取消 | M2 Kernel 取消与资源回收 |
| `client/` | 进程内调用端 + `call-0001` 递增 ID | M2 真实 CLI + 全局唯一 ID |
| `provider/` 的 slow / fail | 仅测试用的样例能力 | M1 契约冻结后删除或移入测试夹具 |

## 已知未验证

- 尚未编译：类型、trait 约束与用例断言都只做过人工检查，需按上面的定向命令实测。
- 尚未在 Linux / macOS 实测（只用标准库，预期无差异；进程级用例依赖 `std::process::Command`，三平台均可用）。
- 尚未接入根 Cargo 工作区：需要 `m0-runtime` 在根 `Cargo.toml` 里加入成员（见仓库外 relaunch 记录中的请求）。
