# KitX Console（新桌面 Console，启动阶段）

> 2026-12-21 · 基于 relaunch 后 Node 地基的桌面 Console 起步。
> 旧 Dashboard 仍在 `clients/desktop/` 原样保留；新代码不再引用它的 Core/Workflow/Standard 旧工程。

## 当前内容（M0 启动 slice）

| 目录 | 作用 |
|---|---|
| `KitX.Console.Node/` | 纯 BCL（net10.0）的本地 Node IPC 适配层：`NodeIpcClient`、协议 1 DTO、`NodeIpcOptions`、`NodeIpcException` |
| `KitX.Console.Smoke/` | 无头（headless）vertical slice：连接 Node → ready/ping → capabilities → invoke `kitx.system.info@1` → 错误 / permission 拒绝 |

Avalonia 应用工程（`KitX.Console.App`）尚未建立；设计评估与后续页面依赖见
`.meta/crequency/kitx/relaunch/records/2026-12-21-console-startup-design.md`。

## 本地 IPC：协议 1（stdio NDJSON）

权威定义：`runtime/node/PROTOCOL.md`、`standard/spec/06-invocation.md`、`standard/spec/07-error-model.md`。

- 启动：`kitx-node --stdio ...`（或 `kitx node --stdio ...`）作为 Console 的子进程；stdout 只放协议帧，stderr 日志 / `[kitx-record]`；UTF-8 无 BOM；帧上限 4 MiB。
- 每个请求都必须带 `"protocol":1`：`{"protocol":1,"id":"console-1","method":"invoke","params":{...}}`。
- ready 第一帧：`{"protocol":1,"event":"ready","standardVersion":"...","nodeVersion":"...","instanceId":"node-...","capabilities":6,"principal":{...},"grants":1,"isolatedTestIdentity":true}`。
- `invoke` 成功/失败都是**扁平**结果信封：`{protocol,id,invocationId,status:"succeeded"|"failed"|"cancelled"|"timed_out"|"unknown",output?,error?,binding,traceId,replayed,timing?}`；
  `capabilities` / `ping` / `status` 用 `{protocol,id,result}` 控制回包；`cancel` 是扁平 `{protocol,id,invocationId?,cancelled,reason}`。
- 错误对象：`{code,layer,retryable,message,details?}`（`invalid_argument`、`permission.denied`、`capability_unavailable`…）。

## 身份 / Grant（M2 现状，重要）

- 不带 `--identity`：默认主体 `local_user u-local`，`grants:0` → 任何调用都被 `permission.denied` 拒绝（即使契约 `permissions: []`，因为授权器默认拒绝一切）。
- `--identity console-ui`（仅 dev/test）：隔离测试身份 `u-kitx-test-console-ui` + 1 个 wildcard 测试 Grant，`isolatedTestIdentity:true`；**不是生产身份**。
- 真实用户身份 / Grant 列表 / 撤销 / 审批的 Node API 尚缺（见设计记录 §4）。

## 构建与运行（轻量；由 Lead 调度）

```powershell
# 从仓库根执行；只需 .NET SDK（net10.0），无 NuGet 包引用。
(Get-Process -Id $PID).PriorityClass = 'BelowNormal'
dotnet build 'clients/console/KitX.Console.Smoke/KitX.Console.Smoke.csproj' -m:4 -nodeReuse:false

# 需要先有 target/debug/kitx-node.exe（Rust workspace 已构建）
dotnet run --project 'clients/console/KitX.Console.Smoke/KitX.Console.Smoke.csproj' --no-build -- --node 'target/debug/kitx-node.exe'
```

冒烟会跑三段（当前 14 例全过，退出码 0）：

1. 带 `--identity console-ui` 的成功链路（ready/ping/capabilities/system.info/status/invalid_argument/unknown capability/cancel-unknown）；
2. 默认无 Grant 的 `permission.denied` 拒绝链路；
3. 脚本化 fake-node 的 pending 回归：重复 in-flight id 被拒且完成后同名 RequestId 可复用、响应乱序仍按 id 关联、shutdown ack 先于在途结果仍能交付、入站 >4 MiB 帧被拒（`KitX.Console.Smoke --fake-node duplicate|out-of-order|shutdown-race|oversized`，只用于测试，不是 Node 实现）。

pending 表在收到响应帧（DispatchLine）时立即移除；SendRequestAsync 的 finally 再做一次按引用比对的移除，成功/失败/取消都不会留下条目。
入站 stdout 由适配器按字节读行并限制 4 MiB（不含换行；CRLF 容忍）：超限记 `protocol.frame_too_large`、中止连接并 Fail pending，永不无界缓存。

## 不在本轮范围

- 不修改旧 `clients/desktop/` 工程与旧引用；旧 M0 的 `KitX.Dashboard.Node` / `KitX.Dashboard.Node.Smoke` 面向 M0 协议，已被本目录的 protocol 1 适配层取代（保留历史，不删除）。
- 不碰 M3 核心代码。