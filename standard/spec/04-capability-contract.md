# 04 · Capability Contract

一份契约定义一个 capability 的**可观测行为**：输入输出类型、可能出现的错误、以及调用方可以依赖的语义保证（副作用、幂等、取消、并发、审批、期限）。它不含实现细节 —— 实现细节在 `spec/05` 的 manifest 里。

## 1. 文档骨架

```json
{
  "schema": "kitx.capability-contract/1",
  "capability": "kitx.example.greet",
  "major": 1,
  "minor": 0,
  "status": "draft",
  "summary": "把姓名替换进问候语",
  "description": "可选的长说明，Markdown 纯文本",
  "request":  { "kind": "record", "fields": [ ... ] },
  "response": { "kind": "record", "fields": [ ... ] },
  "types":    [ { "name": "kitx.example.greet.Request", "type": { ... } } ],
  "errors":   [ "invalid_argument", "execution_failed" ],
  "semantics": { ... },
  "permissions": [ ... ],
  "resources": [ ... ],
  "examples": [ ... ],
  "digest": "sha256:..."
}
```

| 字段 | 必填 | 说明 |
| --- | --- | --- |
| `schema` | 是 | 固定 `kitx.capability-contract/1` |
| `capability` / `major` | 是 | 与文件名一致；`major` ≥ 1 |
| `minor` | 是 | 非负整数；见 `spec/10` |
| `status` | 是 | `draft` / `stable` / `deprecated` / `removed` |
| `request` / `response` | 是 | KTM 类型，**根必须是 record** |
| `types` | 否 | 命名类型表（`spec/02 §6.7`） |
| `errors` | 是 | 该能力**专属**错误码（见 §4） |
| `semantics` | 是 | 见 §5；缺字段按默认值，但默认值必须是"最保守"的 |
| `permissions` | 否 | 声明的权限作用域（见 §6） |
| `resources` | 否 | 消费/产出的资源类别（见 §7） |
| `examples` | 是 | 至少 1 个成功 + 1 个失败（§8） |
| `digest` | 是 | 发布时计算（`spec/03 §4`） |

契约文档是 `open` 对象：读取方必须忽略未知字段（便于标准演进）。

## 2. 标识与命名

- `capability` 必须匹配 `spec/01 §3`；`@major` 是**调用维**，与标准版本、Provider 版本无关。
- 同一 `capability@major` 在同一 Node 上可以有多份实现（不同 Provider），但**只能有一份契约**；契约摘要不同的两份实现必须视为不同契约，不得混用绑定。
- 命名建议（SHOULD）：`kitx.<领域>.<动词>`，动词用祈使式（`resize`、`capture`、`read`），避免 `get_xxx` 与 `xxx_get` 混用。

## 3. types 表

```json
{ "name": "kitx.example.greet.Request", "type": { "kind": "record", "fields": [...] } }
```

- 名称必须是 `<capability>.<PascalCase>` 或内建 `kitx.core.*`。
- 校验顺序：先解析全部 `types`（不得有重复名、不得有悬空引用），再校验 `request`/`response`/`examples`。
- 循环引用规则见 `spec/02 §6.7`。

## 4. errors

契约的 `errors` 是**能力自身可能产生的失败集合**，不是"这个调用可能遇到的所有错误"。可声明集合是**封闭**的两项：

| 可声明 | 含义 |
| --- | --- |
| `invalid_argument` | 调用方给的输入不满足契约（缺参、类型不符、约束不满足、未知字段、null） |
| `execution_failed` | 输入合法但执行阶段失败（含业务性失败、并发超限的 `busy`） |

以下码**由宿主产生、任何调用都可能遇到，因此不得出现在 `errors` 里**（它们在 `spec/07` 里始终有效）：

```text
capability_unavailable   version_not_supported   contract_mismatch
cancelled                timed_out               outcome_unknown
idempotency_conflict     budget_exceeded         internal
protocol.*  lifecycle.*  permission.*  resource.*  transport.*
```

规则：

1. `errors` 允许是空数组或只含其中一项，但**应当**两项都声明（它们几乎总可能发生）；实现产生了未声明的码视为实现违约（一致性套件会查）。
2. 声明了但从不产生的码是允许的（保留位），便于实现分期落地。
3. 可声明集合**不可扩展**：需要新的"能力自身失败"语义时，用 `execution_failed` + `details.reason`（`spec/07 §6.1`）表达，或走标准 major 变更（`spec/10 §7`）。因此"在 minor 里新增错误码"对契约**不成立**。
4. 宿主层码的 `message`/`details` 由宿主填；能力实现不得伪造这些码。

## 5. semantics

```json
{
  "effects": "reads",
  "idempotency": "caller_key",
  "cancellation": "cooperative",
  "concurrency": "any",
  "approval": "never",
  "cost": "free",
  "defaultDeadlineMs": 10000,
  "maxDeadlineMs": 300000
}
```

| 字段 | 取值 | 默认 | 含义 |
| --- | --- | --- | --- |
| `effects` | `pure` / `reads` / `writes` / `external` / `destructive` | `pure` | 是否改变状态；`external` 表示有系统外副作用（支付、发消息） |
| `idempotency` | `natural` / `caller_key` / `none` | `none` | `natural`=同参同果；`caller_key`=靠调用方幂等键去重；`none`=不保证 |
| `cancellation` | `immediate` / `cooperative` / `none` | `cooperative` | `immediate`=未开始可撤销、已开始也能在检查点中止且不留副作用；`cooperative`=尽力；`none`=不可取消 |
| `concurrency` | `any` / `single_per_subject` / `single_per_resource` | `any` | 并发限制；超出时宿主返回 `execution_failed`（`details.reason="busy"`）或排队（由 Node 策略定，不得静默串行化外部副作用） |
| `approval` | `never` / `optional` / `required` | `never` | `required` 时调用会进入 `WaitingForApproval`（`spec/06`） |
| `cost` | `free` / `metered` | `free` | 是否消耗预算 |
| `defaultDeadlineMs` / `maxDeadlineMs` | 正整数 | 10000 / 300000 | 期限默认与上限；调用方给的期限会被夹到该范围 |
| `restore` | `none` / `snapshot` / `trash` / `compensate` | `none` | 有副作用时声明的恢复机制（`08 §7`）；`none` 必须显式 |
| `deterministic` | bool | `true` | 同输入是否总是同输出（模型推理类应为 `false`） |

**默认值取最保守的一面**：没写 `effects` 就是 `pure`（不承诺可安全重试）；没写 `idempotency` 就是 `none`（禁止自动重试）。

## 6. permissions

```json
[ { "scope": "fs.read", "resource": "path:~/Documents/**", "reason": "读取用户选择的文档" } ]
```

- `scope` 是稳定字符串（`screen.capture`、`fs.read`、`fs.write`、`net.http`、`clipboard.read`、`process.spawn` 等；完整表由 `definitions` 维护，M1 只冻结语法）。
- `resource` 是**资源模式**，语法见 `spec/09 §4`；缺省表示整类。
- 契约声明"需要什么"，**不声明"谁被允许"** —— 授权在 Grant 里，且有效范围是交集。
- 声明了权限但调用方没有对应 Grant 时，宿主必须返回 `permission.denied` 并附 `details.missing`（不得静默降级执行）。

## 7. resources

```json
[ { "role": "produces", "kind": "image", "mediaType": "image/png", "immutable": true, "ttlMs": 600000 } ]
```

- `role` ∈ `consumes` / `produces`；`mediaType` 支持 `image/*`。
- 资源在契约里只声明**类别与生命周期承诺**；具体字节由 `ResourceRef`（`spec/08`）承载。
- `ttlMs` 是产出资源的最短可用时长承诺（owner 可以给更长）。

## 8. examples

```json
[
  { "name": "greet-alice", "request": { "name": "Alice" }, "response": { "message": "Hello, Alice!" } },
  { "name": "missing-name", "request": {}, "error": { "code": "invalid_argument" } }
]
```

- **成功样例**必须给出完整 `response`，且必须按 schema 校验通过。
- **失败样例**至少一个，`error.code` 必须在本契约 `errors` 或宿主层集合里。
- 样例是"可执行的文档"：一致性套件会把它们当输入跑一遍（`spec/12`）。
- 样例不得包含真实用户数据；AI 生成的内容必须显式标注。

## 9. 发布与摘要

1. 生成 `digest`（移除自身 `digest` 字段后按 `spec/03 §4` 计算）。
2. Provider manifest 必须引用**同一个** `contractDigest`（`spec/05 §3`）。
3. 调用信封可以携带期望摘要（`expectedContractDigest`）；不匹配时宿主必须返回 `contract_mismatch`（`spec/07`），不得"按名称相近"挑一个实现。
4. 任何语义变更（含 `semantics` 默认值的变化）都必须重算摘要并升 `minor` 或 `major`。

## 10. 契约审核清单（M1 冻结前逐条过）

- [ ] `request`/`response` 根是 record，字段名合规，无重复名。
- [ ] 所有可选字段都用 `optional`，没有"字段缺失 = 有空值"的歧义。
- [ ] 每个可选/必填字段有 `description`（会进 AI Tool Schema 与文档）。
- [ ] `semantics` 显式写出 `effects`、`idempotency`、`cancellation`；默认值是否可接受已确认。
- [ ] `errors` 只含 `invalid_argument` / `execution_failed`（其余码由宿主产生）；错误 message 语义有说明（不得泄露内部路径/凭据）。
- [ ] `permissions` 覆盖实现真正需要的能力；没有"顺手多申请"。
- [ ] 至少 1 成功 + 1 失败样例，且都能通过 schema 校验。
- [ ] `digest` 可重算、与 manifest 一致。
- [ ] 未使用保留类型（`Stream`/`Handle`/`Result`）。
- [ ] 大对象走 `ResourceRef`，没有把二进制塞进 `Bytes`。
