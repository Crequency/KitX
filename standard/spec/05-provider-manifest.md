# 05 · Provider Manifest

Manifest 是 Provider 的机器可读自述：**我是谁、我实现哪些契约、我需要什么、我在什么平台上跑、我的隔离与限制**。契约描述"行为应该是什么"，manifest 描述"这台机器上由谁、以什么条件实现它"。

## 1. 骨架

```json
{
  "schema": "kitx.provider-manifest/1",
  "provider": {
    "id": "kitx.example.hello-kitx",
    "version": "0.1.0-m1",
    "publisher": { "kind": "repository", "id": "crequency/kitx" },
    "distribution": { "kind": "in_repo", "path": "examples/hello-kitx/provider" }
  },
  "provides": [
    { "capability": "kitx.example.greet", "major": 1, "contractDigest": "sha256:…" }
  ],
  "requires": {
    "capabilities": [],
    "permissions": [ { "scope": "fs.read", "resource": "path:~/Documents/**" } ]
  },
  "runtime": { "kind": "rust-native", "entry": "libhello_kitx_provider", "adapterVersion": "1" },
  "platform": { "os": ["windows", "linux", "macos"], "arch": ["x86_64", "aarch64"] },
  "trust": { "level": "isolated", "justification": "…" },
  "limits": { "maxConcurrency": 4, "memoryMiB": 512 },
  "lifecycle": { "startMode": "in_process", "readyTimeoutMs": 5000 },
  "flags": { "testOnly": false, "deprecated": false }
}
```

Manifest 是 `open` 对象：读取方必须忽略未知字段。

## 2. provider 身份

| 字段 | 必填 | 规则 |
| --- | --- | --- |
| `id` | 是 | `spec/01 §3`；全局唯一，发布后不得复用 |
| `version` | 是 | SemVer 2.0.0；同一 `id`+版本只能对应一份内容 |
| `publisher.kind` | 是 | `repository` / `account` / `organization` / `builtin` |
| `publisher.id` | 是 | 发布者稳定标识；签名与信任链在 M2/M6 落地 |
| `distribution.kind` | 是 | `in_repo` / `kxp` / `builtin` |
| `distribution.path` | 否 | `in_repo` 时的仓库相对路径 |
| `distribution.packageDigest` | 否 | `kxp` 时必须给出包摘要（`spec/03 §4`） |

- 同一 `provider.id` 的**不同主版本可以共存**（迁移期），但同一 `capability@major` 在同一 Node 上只允许一个**激活**实现（其余为备用候选）。
- **`kitx.host.unbound` 是宿主保留身份，任何真实 Provider 都不得使用**（它只出现在 pre-binding 的结果 `binding` 里，见 `spec/06 §4.2`）；manifest 校验遇到该 id 必须拒绝。
- `builtin` 的 Provider 由 Node 自带，不受安装/卸载流程管理，但仍需走同一 manifest 校验路径。

## 3. provides

```json
{ "capability": "kitx.image.resize", "major": 1, "contractDigest": "sha256:…", "minor": 0 }
```

- **必须**为每个实现的能力给出 `contractDigest`，且必须与发布契约文档计算出的摘要逐字一致。
- 摘要不匹配 = 校验失败，Provider 不得注册；不得"按名字相近"接受。
- `minor` 可选，表示实现支持的契约次版本；缺省按 manifest 所在包解析。
- 同一 manifest 内不得重复声明同一个 `capability@major`。

## 4. requires

| 字段 | 含义 |
| --- | --- |
| `capabilities` | 该 Provider 会**主动调用**的其他能力（子调用）；用于安装期完整性检查与调用期衰减授权 |
| `permissions` | 该 Provider 需要的权限作用域（语法同 `spec/04 §6`） |

- `requires.capabilities` 是"声明依赖"，不是"自动授权"；子调用仍然受父调用授权范围限制（`spec/09 §5`）。
- `requires.permissions` 与各契约 `permissions` 的并集必须一致：manifest 少写 → 运行时缺权限（按 `permission.denied` 处理）；多写 → 安装界面会显示多余权限，属于体验缺陷但不是安全缺陷。

## 5. runtime 与 platform

```json
{ "kind": "rust-native", "entry": "…", "adapterVersion": "1" }
```

| `runtime.kind` | 说明 | M1 状态 |
| --- | --- | --- |
| `rust-native` | 编译进 Node 的 Rust crate 或动态库 | 已实现（M0 进程内） |
| `dotnet` | .NET 适配器托管 | 未实现 |
| `python` | Python 适配器托管 | 未实现 |
| `wasm` | 受限 WASM/WASI 运行时 | 未实现 |

- `adapterVersion` 是**运行时适配契约**的版本，不是 Provider 版本；同一 `runtime.kind` 的不同适配器实现必须遵守同一调用语义。
- `platform.os` 取值：`windows` / `linux` / `macos` / `android` / `ios`；`arch`：`x86_64` / `aarch64` / `x86` / `armv7`。
- 未知 `runtime.kind` 必须拒绝加载（`lifecycle.unsupported_operation`），不得猜。

## 6. trust

| 等级 | 含义 | 允许的能力面 |
| --- | --- | --- |
| `restricted` | 沙箱（WASM/WASI），只能经允许的宿主接口访问资源 | 纯计算、受控 IO |
| `isolated` | 独立进程 + OS 沙箱 + 资源限制 | 原生库、Python、GPU |
| `trusted` | 可直接使用宿主能力（驱动、窗口管理） | 需明确展示额外信任范围 |

- **不得静默降级**：缺少所需隔离能力时必须拒绝加载，而不是降级到 `trusted`。
- `trust.justification` 在 `trusted` 时必填，且会展示给用户。

## 7. limits 与 lifecycle

| 字段 | 默认 | 含义 |
| --- | --- | --- |
| `limits.maxConcurrency` | 1 | 该 Provider 同时执行的调用上限；超出按排队或 `execution_failed(busy)` |
| `limits.memoryMiB` / `cpuMs` / `gpuMemoryMiB` | 缺省不限制 | 资源上限（`isolated` 时由宿主强制） |
| `lifecycle.startMode` | `in_process` | `in_process` / `child_process` |
| `lifecycle.readyTimeoutMs` | 5000 | 启动就绪超时 |
| `lifecycle.healthCheck` | 无 | `{ "capability": "kitx.core.ping@1", "intervalMs": 30000 }` 形式的探活 |
| `lifecycle.stopTimeoutMs` | 2000 | 关停宽限 |

## 8. flags

| 字段 | 含义 |
| --- | --- |
| `testOnly` | 只用于测试夹具的能力（M0 的 `greet.slow`/`greet.fail`）；生产能力目录默认不展示 |
| `deprecated` / `replacedBy` | 弃用标记与替代者（`capability@major` 或 `provider@version`） |
| `experimental` | 未冻结语义，调用方必须显式接受 |

## 9. 校验流程（宿主必须按序执行）

1. 解析 JSON；`schema` 必须是 `kitx.provider-manifest/1`。
2. 校验 `provider.id`/`version` 语法；同 id 同版本内容摘要已注册且不同 → 拒绝（防篡改）。
3. 校验每个 `provides[].contractDigest` 与本地契约库一致。
4. 校验 `runtime.kind` 与 `platform` 与当前 Node 兼容；不兼容 → `capability_unavailable`（但不报错崩溃）。
5. 校验 `trust` 等级可用；不可用 → 拒绝加载并给出原因。
6. 注册到能力目录；记录 manifest 摘要以便审计。

任一步失败都**不得**注册部分能力（原子性）：要么整份 manifest 生效，要么完全不生效。

## 10. 与 M0 临时 manifest 的差异

| M0 | M1 |
| --- | --- |
| `kitx.experimental.provider/0` | `kitx.provider-manifest/1` |
| 每个能力用 `parameters`/`produces` 字符串列表描述 | 由契约文档承载类型，manifest 只引用 `contractDigest` |
| 无 runtime / platform / trust | 三项必填 |
| `removal` 文本说明 | 由 `flags` + 目录 API 表达，不要写自然语言步骤 |
