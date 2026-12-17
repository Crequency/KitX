# 06 · Invocation

一次调用 = 一个 Invocation 实体 + 一条状态机 + 两个信封。用户按钮、CLI、触发器、Workflow、Agent、其他设备、Provider 子调用都进入同一模型；不新增用户可见概念。

## 1. 为什么信封与载荷分开

| 层 | 例子 | 扩展策略 |
| --- | --- | --- |
| 信封 | `protocol`、`id`、`method`、`status`、`invocationId` | `open`：可以加字段，旧实现必须忽略未知字段 |
| 载荷 | 能力 `input`/`output` 里的对象 | `closed`：出现未声明字段必须拒绝 |

信封会随协议演进（加预算、加路由提示），载荷严格受契约约束。混在一起会导致"协议升级 = 能力契约失效"。

## 2. 状态机

```text
created → resolving → authorizing ⇄ waiting_for_approval
                          ↓
                      scheduled → running → succeeded
                                     ↓ ↓ ↓
                                   failed / cancelled / timed_out / unknown
```

| 状态 | 含义 | 谁来推进 |
| --- | --- | --- |
| `created` | 已受理，未做任何决定 | host |
| `resolving` | 解析能力、候选、绑定 | host（能力目录/路由） |
| `authorizing` | 按 Grant 判定 | host（授权层） |
| `waiting_for_approval` | 需要用户/策略确认（`approval: required`） | 用户/策略 → host |
| `scheduled` | 已绑定实现、排队或即将执行 | host（调度） |
| `running` | Provider 正在执行 | provider |
| `succeeded` | 终态：有权威输出 | provider |
| `failed` | 终态：有权威失败原因 | provider / host |
| `cancelled` | 终态：确认已取消 | provider / host |
| `timed_out` | 终态：超期 **且确认无副作用** | host |
| `unknown` | 终态（可对账）：可能已执行，无权威结果 | host |

**转换规则**（必须逐条实现，不允许"跳态"）：

1. 只允许箭头方向的转换；任何状态都可转 `failed`（宿主发现不可恢复错误）。
2. `succeeded`/`failed`/`cancelled` 是**权威终态**，一旦确定不得改写。
3. `timed_out` 与 `unknown` 是**非权威终态**：允许被后续对账（§10）改写为权威结果。
4. `cancelled` 只在"执行方确认停止且未产生权威结果"时成立（§6）。
5. 终态之后不得再产生事件帧（`progress` 等），接收方必须丢弃迟到事件。

## 3. 请求信封

```json
{
  "protocol": 1,
  "id": "r-1",
  "method": "invoke",
  "params": {
    "capability": "kitx.example.greet",
    "major": 1,
    "input": { "name": "Dynesshely" },
    "principal": { "kind": "local_user", "id": "u-…" },
    "timeoutMs": 5000,
    "budget": { "maxCalls": 4, "maxDepth": 3, "maxBytes": 0, "costUnits": 0 },
    "binding": { "policy": "compatible" },
    "idempotencyKey": "greet-20261218-001",
    "expectedContractDigest": "sha256:…",
    "traceId": "tr-…",
    "parentInvocationId": null
  }
}
```

| 字段 | 必填 | 说明 |
| --- | --- | --- |
| `protocol` | 是 | 固定 1；不匹配返回 `protocol.version_unsupported` |
| `id` | 是 | 调用方生成的请求关联串（1–128 字符，不可解析）；响应原样带回 |
| `method` | 是 | `invoke` / `cancel` / `status` / `ping` / `shutdown` / `resolve_approval` |
| `params.capability` | 是 | 能力 id（**不含** `@major`） |
| `params.major` | 是 | 契约主版本，正整数 |
| `params.input` | 是 | 按契约 `request` 校验；可为空对象 |
| `params.principal` | 否 | 缺省 = 连接身份；跨主体代理时必须显式（`spec/09`） |
| `params.timeoutMs` / `params.deadline` | 否 | 二选一：**同时出现必须拒绝**（不判断两者是否等价 —— 等价性取决于同一时钟，跨设备不可靠） |
| `params.budget` | 否 | 见 §7 |
| `params.binding` | 否 | `{"policy":"pinned"\|"compatible"\|"dynamic"}` + 可选 `providerId`/`providerVersion`/`contractDigest` |
| `params.idempotencyKey` | 否 | 1–128 字符不透明串；只在契约 `idempotency=caller_key` 时合法 |
| `params.expectedContractDigest` | 否 | 锁定契约修订；不符返回 `contract_mismatch` |
| `params.traceId` | 否 | 跨段追踪；缺省由宿主生成 |
| `params.parentInvocationId` | 否 | 子调用必须填写 |

### 3.1 迁移别名（协议 v1 接受，v2 移除）

| 别名 | 规范形态 | 说明 |
| --- | --- | --- |
| `capability: "kitx.example.greet@1"` | `capability` + `major` | 内联 `@major`；同时给 `major` 必须一致否则拒绝 |
| `params.params` | `params.input` | M0 桌面草案字段名 |
| `params.input` 与 `params.params` 同时出现 | 拒绝 | `protocol.error` |

M0 的两种 invoke 形状归一后才进入状态机；归一逻辑属于传输层，不属于 Kernel。

## 4. 结果信封

```json
{
  "protocol": 1,
  "id": "r-1",
  "invocationId": "inv-01JB8Q…",
  "status": "succeeded",
  "output": { "message": "Hello, Dynesshely!" },
  "binding": {
    "capability": "kitx.example.greet", "major": 1,
    "contractDigest": "sha256:…",
    "providerId": "kitx.example.hello-kitx", "providerVersion": "0.1.0-m1",
    "node": "node-local"
  },
  "traceId": "tr-…",
  "replayed": false,
  "timing": { "startedAt": "2026-12-18T00:00:00.000Z", "endedAt": "2026-12-18T00:00:00.012Z", "durationMs": 12 }
}
```

| 字段 | 必填 | 说明 |
| --- | --- | --- |
| `status` | 是 | 终态名（`succeeded`/`failed`/`cancelled`/`timed_out`/`unknown`） |
| `output` | `succeeded` 时必填 | 按契约 `response` 校验 |
| `error` | 非 `succeeded` 时必填 | `spec/07` 的错误对象；`layer` 只能是 `contract`/`permission`/`resource`（`spec/07 §2`），`status` 与 `code` 的对应见 `spec/07 §7` |
| `invocationId` | 是 | 全局唯一、不可解析（见 §4.1） |
| `binding` | 是 | 实际绑定；审计与排障依赖它 |
| `replayed` | 是 | 是否由幂等重放产生（未重新执行） |
| `timing` | 否 | 供观测；不得用于判定成功 |

### 4.1 标识

| 标识 | 形态 | 唯一性作用域 | 生成方 |
| --- | --- | --- | --- |
| 请求 `id` | 任意不透明串（1–128） | 单连接 | 调用方 |
| `invocationId` | `inv-` + 26 位 Crockford Base32（ULID 形状） | 全局 | 宿主 |
| `traceId` | 宿主生成时为 `tr-` + ULID 形状；调用方自带时可为 ≤128 字符的不透明串 | 全局 | 根调用方/宿主 |

- `invocationId` 与 `traceId` 必须可排序（时间前缀）以便审计聚合，但调用方**不得**解析它们做业务判断。
- M0 的 `call-0001` 形式**不再是** M1 的形态（不满足全局唯一），M2 起替换。

### 4.2 绑定前失败（pre-binding）

有些失败发生在**绑定实现之前**：能力不存在（`capability_unavailable`）、主版本不支持（`version_not_supported`）、或策略在解析实现前就拒绝（`permission.denied`）。它们没有"实际执行的 Provider"，但结果信封的形状必须保持稳定 —— `binding` 仍然是必填字段。

**pre-binding 的合法表示**（errata E7）：

| 字段 | 规则 |
| --- | --- |
| `binding.providerId` | 固定为 **`kitx.host.unbound`**（宿主保留身份；真实 Provider 不得使用该 id，`spec/05 §2`） |
| `binding.providerVersion` | **宿主（Node）版本**，不是 Provider 版本；validator 不校验它与任何 manifest 的对应关系 |
| `binding.contractDigest` | 契约已解析 → 该契约的**真实摘要**（与普通绑定同样校验）；契约未解析 → **全零哨兵** `sha256:` + 64 个 `0`（记 `NO_CONTRACT`），validator **不比对**本地契约摘要 |
| `binding.capability` / `binding.major` | 调用方请求的那一组（不是"解析出来的"），用于三态解析（`spec/12 §2.2`） |

约束（validator 必须**按表中顺序短路**判定：先判 `providerId`，再判摘要）：

| # | 情形 | 检查 | 不符时 |
| --- | --- | --- | --- |
| 1 | `providerId == kitx.host.unbound` 且 `contractDigest == NO_CONTRACT` | 契约未解析：**不比对**本地契约；要求 `status=failed` 且 `error.code ∈ {capability_unavailable, version_not_supported} ∪ permission.*` | `invalid_argument` |
| 2 | `providerId == kitx.host.unbound` 且 `contractDigest != NO_CONTRACT` | 契约已解析：摘要必须等于本地契约摘要 | `contract_mismatch` |
| 3 | `providerId != kitx.host.unbound`（已绑定） | 摘要必须等于解析出的契约摘要 —— **包括摘要恰好是 `NO_CONTRACT` 的情况**（此时必然不符） | `contract_mismatch` |
| 4 | 任意 `providerId == kitx.host.unbound` | `status` 不得为 `succeeded`（没有实现就不可能有权威成功） | `invalid_argument` |

三条必须写进实现的理解（errata E7a —— 上一版把第 1 条写成了无条件的，导致"已绑定 Provider 给 NO_CONTRACT"会先被判成 `invalid_argument`）：

- 第 1 条**只对 `providerId == kitx.host.unbound` 生效**。已绑定 Provider 出现 `NO_CONTRACT` 走第 3 条，判定是 `contract_mismatch`，不是 `invalid_argument`。
- `NO_CONTRACT` 的语义是「**契约未解析**」，不是「摘要算不出来」或「摘要不匹配」。已绑定还保留它属于实现违约。
- 任一 `providerId` 都适用第 4 条（pre-binding 的定义就是"还没有实现"）。

机器常量：`KITX_HOST_UNBOUND = "kitx.host.unbound"`、`KITX_NO_CONTRACT_DIGEST = "sha256:" + 64×"0"`（`definitions/kitx-types.json` 的 `binding` 节是机器可读副本）。

为什么不用"允许 `binding` 缺失"：结果信封若时而带、时而不带 `binding`，每个消费方都要写两套分支，且审计记录会出现"不知道是谁执行的"的空洞；用**显式的 unbound 身份 + 显式的 NO_CONTRACT 哨兵**，缺失语义就变成了可判定的值。

## 5. 幂等

| 契约 `idempotency` | 允许 `idempotencyKey` | 宿主行为 |
| --- | --- | --- |
| `none` | **否**（给了就拒绝：`invalid_argument`，`reason="idempotency_unsupported"`） | 不去重 |
| `natural` | 可以 | 仍用键去重（相同键 + 相同摘要 → 重放） |
| `caller_key` | **必须**（`effects ∈ {external, destructive}` 时缺失就拒绝） | 按 §5.2 去重 |

### 5.1 去重键

```text
dedupScope = (nodeIdentity, principalId, capability@major)
requestDigest = "sha256:" || hex(SHA256(KCJ({"capability","major","principalId","input"})))
```

- 去重记录必须存在于**执行节点**。跨设备重试必须回到同一绑定（`binding.policy=pinned`）；换到别的节点无法取得同一去重记录时，宿主必须返回 `outcome_unknown` 而不是"再来一次"。
- 保留窗口：默认 24h，最小 10min；由 Provider 声明或宿主配置，必须在能力文档可见。

### 5.2 判定

| 情形 | 结果 |
| --- | --- |
| 键未见过 | 正常执行，记录 `(键, requestDigest, 结果)` |
| 键相同、摘要相同、记录为权威终态 | **重放**：返回记录结果，`replayed=true`，不重新执行 |
| 键相同、摘要不同 | `idempotency_conflict`，**不执行** |
| 键相同、记录为 `unknown` | 不得重放；先对账（§10），拿不到就返回 `outcome_unknown` |
| 键相同、记录为 `timed_out` 且契约 `cancellation=immediate` | 可重放 `timed_out`（已确认无副作用） |

### 5.3 何时允许自动重试

必须同时满足：`retryable` 为真 + 幂等 + 同键 + 未超过重试上限 + 未拿到权威终态。`outcome_unknown` 永远不自动重试。

## 6. 取消

取消是**请求**，不是命令。**只有执行方确认后才能报告 `cancelled`。取消不承诺回滚。**

| 时序 | 结果 |
| --- | --- |
| 取消早于 `scheduled` | 直接 `cancelled`，`details.reason="not_started"`，不产生副作用 |
| 取消在 `running`，契约 `cancellation=cooperative` | 置取消标志；Provider 在检查点停止 → `cancelled`；若已产出权威结果 → 以结果为准 |
| 取消在 `running`，`cancellation=immediate` | 宿主可在检查点强制中止；仍以"是否已产生权威结果"为准 |
| 取消在 `running`，`cancellation=none` | 拒绝：`cancelled=false`，`reason="not_cancellable"`；调用继续到终态 |
| 取消与完成竞态 | **完成优先**：权威终态已确定则取消无效，返回 `cancelled=false`，`reason="already_completed"` |
| 取消遇到 `unknown` | `cancelled=false`，`reason="outcome_unknown"`（无法确认） |
| 重复取消 | 幂等：返回与首次一致的 `cancelled` 值与 `reason` |

取消帧：

```json
{ "protocol": 1, "id": "c-1", "method": "cancel", "params": { "requestId": "r-1" } }
{ "protocol": 1, "id": "c-2", "method": "cancel", "params": { "invocationId": "inv-01JB8Q…" } }
```

响应：

```json
{ "protocol": 1, "id": "c-1", "invocationId": "inv-01JB8Q…",
  "cancelled": true, "reason": "not_started" }
```

- `requestId` 与 `invocationId` 二选一；都给必须拒绝。`requestId` 在受理 invoke 时即建立映射，**取消可以早于结果帧**，不需要 `started` 帧。
- `reason` ∈ `not_started` / `cancelled_by_provider` / `not_cancellable` / `already_completed` / `outcome_unknown` / `not_found`。
- 找不到在途调用返回 `cancelled=false, reason="not_found"`，**不是错误**（M0 行为保持）。

## 7. 期限与预算

### 7.1 期限

- `timeoutMs`（相对）与 `deadline`（绝对 UTC）二选一；**同给即 `invalid_argument`**（不判断是否等价，判定顺序见 `spec/03 §7.1 0.7`）。
- 宿主把期限夹到契约 `[1, maxDeadlineMs]`；缺省用 `defaultDeadlineMs`。
- 期限到期：
  1. 已拿到权威终态 → 按终态返回（期限不覆盖结果）。
  2. 未开始执行，或契约 `cancellation=immediate` 且已确认无副作用 → `timed_out`。
  3. 否则 → `unknown`，`error.code="outcome_unknown"`，并要求后续对账。

### 7.2 预算

```json
{ "maxCalls": 4, "maxDepth": 3, "maxBytes": 1048576, "costUnits": 100 }
```

| 字段 | 含义 | 缺省 |
| --- | --- | --- |
| `maxCalls` | 允许的子调用总数（含孙调用） | 0（不允许子调用） |
| `maxDepth` | 调用链深度上限 | 1 |
| `maxBytes` | 允许传输的资源字节总量 | 0 |
| `costUnits` | 计费单位上限（`cost=metered` 时生效） | 0 |

- 超限返回 `budget_exceeded`（契约层，退出码 5），`details.limit` 给出撞到的项。
- 预算在子调用中**只减不增**：子预算 ⊆ 父剩余预算。

## 8. 事件

```json
{ "protocol": 1, "invocationId": "inv-01JB8Q…", "event": "progress",
  "seq": 3, "at": "2026-12-18T00:00:00.500Z", "payload": { "percent": 40 } }
```

| `event` | 载荷 | 说明 |
| --- | --- | --- |
| `progress` | `{percent?}` 或自定义 open 载荷 | 尽力交付，可丢弃 |
| `approval_required` | `{requestId, scopes[], expiresAt}` | 调用进入 `waiting_for_approval` |
| `log` | `{level, message}` | 面向开发者的诊断，已脱敏 |

- `seq` 在单个 `invocationId` 内严格递增，从 0 开始；接收方必须丢弃 `seq` 倒退或重复的事件。
- 事件是**尽力**语义：允许丢失。只有结果帧与 `status` 查询是权威。
- 事件帧不消耗调用方的 `id`。

审批应答：

```json
{ "protocol": 1, "id": "a-1", "method": "resolve_approval",
  "params": { "requestId": "ap-1", "approved": true } }
```

拒绝 → `permission.approval_denied`；审批超时 → `timed_out`。

## 9. 子调用与衰减

- 子调用必须携带 `parentInvocationId`，并继承**收窄**的授权范围、期限、深度与预算。
- 子调用范围必须 ⊆ 父范围；否则 `permission.scope_exceeded`。
- 子调用的 `effects` 视为父调用的一部分：父调用被取消/超时时，宿主应当级联取消子调用（SHOULD）。
- `traceId` 贯穿全链；`parentInvocationId` 用于重建调用树。

## 10. 对账（`unknown` 的唯一出路）

```json
{ "protocol": 1, "id": "s-1", "method": "status",
  "params": { "idempotencyKey": "greet-20261218-001" } }
```

响应：`{ "found": true, "status": "succeeded", "output": …, "binding": … }` 或 `{ "found": false }`。

规则：

- 只允许对**同一去重作用域**（§5.1）查询；跨节点查询不到时必须如实返回 `found=false`，**不得**伪造结果。
- 对账得到权威终态后，该 Invocation 的 `unknown` 可以被改写为权威结果（§2 规则 3），并记一条审计。
- M1 只定义协议；实现（Kernel 的对账表）在 M2。

## 11. 观测与记录

- 每次调用一条 `[kitx-record]`（`spec/07 §9`）。
- 记录字段：`invocationId`、`parentInvocationId`、`traceId`、能力、绑定、主体、输入摘要、输出摘要、状态、错误码、耗时。
- 记录**不得**包含输入原文（可能含隐私）；需要复现时用样例键 + 摘要。
- 时钟：跨设备链路的 `deadline` 允许 ±2s 偏差，宿主必须按"宁早勿晚"处理（提前触发超时）。
