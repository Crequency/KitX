# 07 · 统一错误模型

错误必须**可分类、可重试判定、可跨语言逐字比较**。M0 的 7 个 wire code 是本模型的契约层子集，M1 补上非契约层与重试语义。

## 1. 错误对象

```json
{
  "code": "invalid_argument",
  "layer": "contract",
  "retryable": false,
  "message": "missing required parameter: name",
  "details": { "parameter": "name", "reason": "missing" }
}
```

| 字段 | 必填 | 规则 |
| --- | --- | --- |
| `code` | 是 | 见 §3/§4；形态由 `layer` 决定 |
| `layer` | 是 | `contract` / `protocol` / `lifecycle` / `permission` / `resource` / `transport` |
| `retryable` | 是 | 由 `code` 唯一决定（§5）；`layer=contract` 时也受契约的 `idempotency` 影响 |
| `message` | 是 | 单行、英文、面向开发者的稳定短语；**不得**含绝对路径、主机名、凭据、用户数据；不得本地化（本地化在客户端做） |
| `details` | 否 | `open` 对象；键为 lowerCamelCase；见 §6 |
| `retryAfterMs` | 否 | 仅 `retryable=true` 时有意义；正整数 |

- 错误对象是 `open` 的：可以新增字段，读取方忽略未知字段。
- `code` 是**跨端常量**：客户端只读不改。C# 绑定可以给枚举，但序列化必须还原成同一个字符串。

## 2. 分层

| `layer` | 谁产生 | 载体 | 是否进调用结果 | 典型场景 |
| --- | --- | --- | --- | --- |
| `contract` | Provider 或宿主（在调用语义内） | 结果信封 `error` | 是 | 参数非法、执行失败、取消、超时 |
| `protocol` | 宿主传输层 | 协议错误帧 | 否（没有属于该调用的结果） | 坏 JSON、超大帧、重复键 |
| `lifecycle` | 宿主生命周期 | 协议错误帧 | 否 | Node 未就绪、关停超时 |
| `permission` | 宿主授权层 | 调用结果 | 是 | 无 Grant、Grant 已撤销 |
| `resource` | 宿主资源层 | 调用结果 | 是 | 资源过期、摘要不符 |
| `transport` | 宿主会话层 | 协议错误帧 | 否 | 连接关闭、不可达 |

**关键分工**：`protocol`/`transport` 级失败**不是**契约错误 —— 它们不进入 `spec/04` 的 `errors` 列表，客户端也不得把它们当"能力返回的错误"上报。M0 ffi 草案的同一原则继续有效。

**进入结果信封的 `layer` 只有三个**：`contract`、`permission`、`resource`（errata E6）。`protocol`/`transport`/`lifecycle` 没有"这一次调用"的权威结论，只能走协议错误帧；把它们的码塞进 `result.error` 是非法的，validator 必须拒绝（`spec/07 §7`、`spec/06 §4.2`）。

## 3. 契约层错误码（扁平 snake_case）

本层的码都出现在调用结果里，但**只有 `invalid_argument` 与 `execution_failed` 可以在契约的 `errors` 中声明**；其余码由宿主在调用语义内产生，任何调用都可能遇到，契约不得声明（`spec/04 §4`）。

| code | 退出码 | 产生方 | retryable | 含义 |
| --- | --- | --- | --- | --- |
| `invalid_argument` | 2 | provider / host | 否 | 参数缺失、类型不符、约束不满足、未知字段、null 出现在非 nullable 位置 |
| `capability_unavailable` | 3 | host | 否 | 该 Node 上没有可用实现（未安装、未注册、平台不兼容、trust 不可用） |
| `version_not_supported` | 4 | host | 否 | 能力存在但不支持请求的主版本；或使用了保留类型（`Stream`/`Handle`/`Result`） |
| `contract_mismatch` | 4 | host | 否 | `expectedContractDigest` 与实际实现不符 |
| `execution_failed` | 5 | provider | 否（除非契约幂等） | 执行阶段失败；业务性失败（例如目标不存在） |
| `cancelled` | 6 | 调用方 / host | 否 | 已确认取消 |
| `timed_out` | 7 | host / 调用方 | 视契约幂等性 | 超过期限且**确认未产生副作用**（否则应为 `outcome_unknown`） |
| `idempotency_conflict` | 12 | host | 否 | 同幂等键、不同请求摘要 |
| `outcome_unknown` | 13 | host | 否（需对账） | 期限已到/连接中断且**可能已产生副作用**，拿不到权威结果 |
| `budget_exceeded` | 5 | host | 否 | 撞到调用预算（`spec/06 §7.2`），`details.limit` 指明项 |
| `internal` | 70 | host / provider 适配层 | 否 | 宿主内部错误：panic 被捕获、编码失败、不变量破坏 |

## 4. 非契约层错误码（`<layer>.<name>`）

| code | 退出码 | retryable | 含义 |
| --- | --- | --- | --- |
| `protocol.error` | 10 | 否 | 帧不是合法 JSON / 根不是对象 / 缺 `method` |
| `protocol.frame_too_large` | 10 | 否 | 超过 4 MiB |
| `protocol.duplicate_key` | 10 | 否 | 对象出现重复键 |
| `protocol.version_unsupported` | 10 | 否 | 帧的 `protocol` 与宿主不兼容 |
| `transport.closed` | 10 | 是（若幂等） | 连接被关闭 |
| `transport.timeout` | 10 | 是（若幂等） | 传输层等待超时（与 `timed_out` 区分：后者是调用期限） |
| `transport.unreachable` | 10 | 是（带退避） | 目标 Node 不可达 |
| `lifecycle.not_ready` | 11 | 是（带退避） | Node 未进入 ready |
| `lifecycle.stopping` | 11 | 否 | Node 正在关停 |
| `lifecycle.shutdown_timeout` | 11 | 否 | 关停等待超时（被抑制的在途调用按本地 `closed` 结算） |
| `lifecycle.unsupported_operation` | 11 | 否 | 当前平台/runtime 不支持该操作（例如移动端 `suspend`） |
| `permission.denied` | 8 | 否 | 无匹配 Grant；`details.missing` 给出缺的作用域 |
| `permission.revoked` | 8 | 否 | Grant 已撤销或设备已吊销 |
| `permission.scope_exceeded` | 8 | 否 | 子调用请求了超出父调用范围的权限（衰减被拒） |
| `resource.not_found` | 9 | 否 | ResourceRef 指向的对象不存在 |
| `resource.expired` | 9 | 否 | 超过 `expiresAt` |
| `resource.denied` | 9 | 否 | 能定位但不能取（URI 不是授权凭证） |
| `resource.unavailable` | 9 | 是（带 `retryAfterMs`） | owner 暂时不可达、存储暂不可用 |
| `resource.digest_mismatch` | 9 | 是 | 取回内容摘要与引用不符（传输损坏或篡改） |

## 5. 重试判定

重试是**客户端责任**，且必须同时满足三个条件：

1. `code` 的 `retryable` 为真；
2. 调用在契约上是幂等的（`idempotency ∈ {natural, caller_key}`）且重试携带同一个 `idempotencyKey`；
3. 有次数与退避上限（客户端决定，SHOULD 指数退避）。

禁止自动重试的情形：

- 任何 `layer=contract` 且 `retryable=false` 的码；
- `outcome_unknown`（必须对账或人工确认，不能盲目重发）；
- `effects ∈ {external, destructive}` 且 `idempotency=none`；
- 已经拿到终态结果（`succeeded`/`failed`）的调用。

## 6. details 的已知键

| 键 | 用于 | 例 |
| --- | --- | --- |
| `reason` | 机器可读的细分原因 | `"out_of_range"`、`"unknown_field"`、`"null_not_allowed"` |
| `parameter` / `field` | 出错的具体参数/字段路径 | `"name"`、`"input.timeout"` |
| `expected` / `actual` | 期望与实际（短字符串，不含敏感值） | `"int32"` / `"string"` |
| `missing` | 缺的权限/依赖集合 | `["screen.capture"]` |
| `limit` | 超限值 | `{"name":"maxItems","value":4096}` |
| `retryAfterMs` | 退避建议（同名字段优先） | `1500` |
| `invocationId` / `traceId` | 关联上下文 | `"inv-01J…"` |

### 6.1 规范 reason 词表

`reason` 是跨语言可比的机器值，**不得**自创同义词。M1 冻结以下取值：

| reason | 用于 | 典型 code |
| --- | --- | --- |
| `missing` | 必填字段缺失 | `invalid_argument` |
| `unknown_field` | closed record 出现未声明字段 | `invalid_argument` |
| `null_not_allowed` | 出现 `null` | `invalid_argument` |
| `type_mismatch` | 形状不符（数字/字符串/对象） | `invalid_argument` |
| `int64_must_be_string` | Int64/UInt64 写成 JSON 数字 | `invalid_argument` |
| `out_of_range` | 超出范围（含指数溢出） | `invalid_argument` |
| `not_utc` | DateTime 带非 Z 偏移 | `invalid_argument` |
| `duration_sign_mismatch` | Duration 的 `nanos` 与 `seconds` 符号冲突 | `invalid_argument` |
| `negative_zero` | 出现 `-0` / `-0.0` / `"-0"` 文本 | `invalid_argument` |
| `limit_exceeded` | 超出尺寸/深度/数量上限 | `invalid_argument` |
| `json_not_allowed` | `Json` 类型出现在禁止位置 | `invalid_argument` |
| `idempotency_unsupported` | 契约不支持幂等键 | `invalid_argument` |
| `binding_unavailable` | pinned 绑定不可用 | `capability_unavailable` |
| `needs_rebind` | compatible 绑定需重新选择 | `capability_unavailable` |
| `busy` | 并发超限 | `execution_failed` |
| `quota_exceeded` | Grant 配额用尽 | `permission.denied` |
| `outside_time_window` | 不在允许时间窗 | `permission.denied` |
| `principal_disabled` | 主体被禁用 | `permission.denied` |
| `may_have_executed` | 结果未知的原因 | `outcome_unknown` |
| `stream_not_supported` / `handle_not_supported` / `result_not_supported` | 使用保留类型（`spec/02 §7`） | `version_not_supported` |
| `unknown_type_kind` | 类型表达式出现未定义的 `kind`（不是保留类型） | `invalid_argument` |
| `unknown_enum_value` | 枚举值不在集合内 | `invalid_argument` |
| `union_tag_invalid` | 联合标签缺失/未知，或混入其它变体字段 | `invalid_argument` |
| `constraint_violation` | 长度 / `pattern` / `scale` / `precision` 不满足 | `invalid_argument` |
| `major_not_supported` | 该能力存在、但没有请求的主版本 | `version_not_supported` |

新增 `reason` 属于标准 minor 变更（`spec/10 §7`）。

`details` 里**不得**放原始输入（可能含隐私）。需要审计时用摘要。

## 7. 结果信封里的错误

```json
{
  "protocol": 1,
  "id": "r1",
  "invocationId": "inv-01J…",
  "status": "failed",
  "error": { "code": "invalid_argument", "layer": "contract", "retryable": false,
             "message": "missing required parameter: name", "details": { "parameter": "name" } },
  "traceId": "…"
}
```

- `status` 与 `error` 必须一致：`succeeded` 时不得有 `error`；`failed`/`cancelled`/`timed_out`/`unknown` 必须有 `error`。
- **`status` 与 `error.code` 一一对应**（errata E6；不允许"failed 但码是取消"这类组合）：

| `error.code` | `error.layer` | `status` |
| --- | --- | --- |
| `cancelled` | `contract` | `cancelled` |
| `timed_out` | `contract` | `timed_out` |
| `outcome_unknown` | `contract` | `unknown` |
| `invalid_argument` / `capability_unavailable` / `version_not_supported` / `contract_mismatch` / `execution_failed` / `budget_exceeded` / `idempotency_conflict` / `internal` | `contract` | `failed` |
| `permission.*`（`denied`/`revoked`/`scope_exceeded`/`approval_denied`） | `permission` | `failed` |
| `resource.*`（`not_found`/`expired`/`denied`/`unavailable`/`digest_mismatch`） | `resource` | `failed` |

- **`status=failed` 的 `error.layer` 可以是 `contract`、`permission`、`resource` 三者之一**（这是 errata E6 之前被误写成"只能是 contract 层"的地方）。`cancelled`/`timed_out`/`unknown` 三个状态的码固定在 `contract` 层。
- `error.layer` 与 `error.code` 必须同源：扁平 snake_case 的 `contract` 层码；`permission.` 前缀的只能是 `permission` 层；`resource.` 前缀的只能是 `resource` 层。
- 仍非法的组合（validator 必须拒绝）：`failed` + `cancelled`/`timed_out`/`outcome_unknown`；`cancelled`/`timed_out`/`unknown` 配别的码；`layer` 与 `code` 前缀不符；`protocol.*`/`transport.*`/`lifecycle.*` 出现在结果信封里。

## 8. 退出码（CLI 与脚本）

| 退出码 | 含义 | 对应 code |
| --- | --- | --- |
| 0 | 成功 | — |
| 2 | 参数错误 | `invalid_argument` |
| 3 | 能力不可用 | `capability_unavailable` |
| 4 | 版本/契约不符 | `version_not_supported`、`contract_mismatch` |
| 5 | 执行失败 / 预算耗尽 | `execution_failed`、`budget_exceeded` |
| 6 | 已取消 | `cancelled` |
| 7 | 超时（未确认副作用） | `timed_out` |
| 8 | 权限不足 | `permission.*` |
| 9 | 资源不可用 | `resource.*` |
| 10 | 协议/传输错误 | `protocol.*`、`transport.*` |
| 11 | 生命周期错误 | `lifecycle.*` |
| 12 | 幂等冲突 | `idempotency_conflict` |
| 13 | 结果未知 | `outcome_unknown` |
| 70 | 内部错误 | `internal` |

0/2–7/70 与 M0 CLI 表**逐字兼容**；8–13 是 M1 新增，M0 实现不会产生它们。

## 9. 日志与审计

- 每次调用恰好一条记录：`[kitx-record] id=<invocationId> capability=<cap>@<major> status=<status> code=<code|->`（M0 格式的扩展，仍走 stderr）。
- 审计记录必须包含：发起主体、代理链、最终绑定、实际执行方、输入/输出摘要（不是原文）、错误码。
- `message` 与 `details` 进日志前必须过一遍脱敏（路径、主机名、令牌）。
