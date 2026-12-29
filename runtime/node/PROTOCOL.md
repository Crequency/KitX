# KitX Node · 本地 IPC 协议（stdio NDJSON）

> 适用：M2 Kernel（标准 `1.0.0-draft.1`，协议 `1`）。本文件是 `runtime/node` 的传输层契约；
> 能力调用的语义、错误码与结果信封以 `standard/spec/06-invocation.md`、`standard/spec/07-error-model.md` 为准。
> 本文只补充「本地 stdio 传输怎么把那些帧装进去」。

## 0. 信任边界（同 OS 用户可信的本地 stdio IPC）

- Node 的 stdin/stdout 是与所属 Console 进程之间的私有管道；**stdin owner 是 authority**。
- **无 caller 认证、无 token、不校验 uid/进程**：同一 OS 用户能写该 Node stdin 的任何本机进程都可以控制这个 Node（invoke、grants.revoke、grants.list、audit.list、invocations.list 等全部本地方法）。
- **stdout 不应交给其他进程**（不要重定向/转发给别的程序，也不要让多个 Console 进程共享同一个 Node 的 stdio）。每个 Console 应启动并独占自己的 Node 子进程。
- 未来若要多 client 共享一个 Node、跨用户本机服务或网络暴露：必须重新设计 caller 认证/授权、服务端会话与访问控制；当前实现不具备这些能力。
- grants.revoke 无强认证，因此其审计记录的 actor 只是标签 `local_user/local-stdio` + binding=`local-stdio`，不构成身份证明。

## 1. 传输

- 进程：`kitx-node --stdio`（或等价子命令 `kitx node`）。无 UI、无网络、无桌面会话依赖；只用标准输入输出。
- 编码：UTF-8，无 BOM，每行一个 JSON 对象（NDJSON）；行结束 `\n`（读到 `\r\n` 时容错去掉 `\r`）。
- **stdout 只出现协议帧**；日志、`[kitx-record]` 调用记录、诊断一律走 **stderr**。
- 帧大小上限 **4 MiB（4 × 1024 × 1024 字节，不含行结束符）**。Node 读取时用 BufRead 的 fill_buf/consume 分块有界缓存（不再用无界 read_until）；超过 4 MiB payload 的超长行不会被继续缓存/解析，Node 回 `protocol.frame_too_large`（未解析出 id 时省略 `id`）后关闭连接。与 Console `NodeIpcClient.MaxFrameBytes = 4 MiB` 对齐（该客户端超限时也会关闭 stdin/连接）。
- 宿主可以在 `ready` 之前写请求；Node 在进入 `ready` 后按序处理（与 M0 行为一致）。
- 同一连接内 `id` 在途期间不得重复；重复时回 `protocol.error`（`details.reason="duplicate_request_id"`，不进入契约错误）。
- 节点可以**乱序**回帧（长调用不阻塞后续 invoke/cancel）；宿主应以 `id` 关联 invoke 的结果，以 `invocationId` 关联事件与取消。
- stdin EOF 视为宿主结束：取消在途调用，尽力收尾，退出码 0。
- 收到 `shutdown` 并回包后：停止受理新请求，取消在途调用，等待收尾后退出。

### 1.1 帧大小与解析错误

| 情形 | 回包 `error.code` | 连接 |
| --- | --- | --- |
| 行不是合法 JSON / 根不是对象 / 缺 `method` | `protocol.error` | 继续 |
| 同一对象出现重复键 | `protocol.duplicate_key` | 继续（该帧不执行） |
| 缺失或非 1 的 `protocol` | `protocol.error`（缺失）/ `protocol.version_unsupported`（其它值） | **关闭连接**（spec/10 §4） |
| 帧超过 4 MiB（不含行结束符） | `protocol.frame_too_large`（`id` 省略，因未解析巨行） | **关闭连接**（回包后结束服务；不再读余下行；与 NodeIpcClient MaxFrameBytes 对齐） |
| 缺 `id`、`id` 非字符串或长度 >128 | `protocol.error`（`id` 省略） | 继续 |
| `method` 未知 | `protocol.error` | 继续 |

## 2. 帧类型一览

| 帧 | 方向 | 形状 |
| --- | --- | --- |
| `ready` | Node → 宿主，启动后第一帧 | 见 §2.1 |
| `InvokeResult` | Node → 宿主，回答 `invoke` | spec/06 §4 的完整结果信封（原样 + `protocol`、`id`） |
| `CancelResult` | Node → 宿主，回答 `cancel` | spec/06 §6 的取消响应 |
| `ControlResult` | Node → 宿主，回答 `capabilities`/`ping`/`shutdown`/`status` | `{protocol,id,result}` |
| `ErrorFrame` | Node → 宿主 | `{protocol:1, id?, error}`，`error` 用 spec/07 §1 的错误对象 |
| `Event` | Node → 宿主（保留） | spec/06 §8：`{protocol,invocationId,event,seq,at,payload}`；M2 未产生，接收方必须容忍 |

### 2.1 `ready`

```json
{"protocol":1,"event":"ready","standardVersion":"1.0.0-draft.1","nodeVersion":"0.1.0-m2",
 "instanceId":"node-01J...","capabilities":2,
 "principal":{"kind":"local_user","id":"u-test-..."},
 "grants":1,"isolatedTestIdentity":true}
```

- `protocol`、`event`、`standardVersion`、`nodeVersion`、`instanceId`、`capabilities`（能力条数）是 spec/10 §4 要求；其余为本地传输附加字段（信封 open）。
- `principal` 是本连接的缺省主体；`isolatedTestIdentity` 为真时表示这是隔离测试身份（见 §5）。
- `instanceId` 形如 `node-<26 位 ULID 形状>`，每次启动生成，不持久。

### 2.2 `ErrorFrame`

```json
{"protocol":1,"id":"r-4","error":{"code":"protocol.error","layer":"protocol",
 "retryable":false,"message":"frame method is missing","details":{"reason":"missing"}}}
```

- `error` 的 `code`/`layer`/`retryable` 必须符合 spec/07；`message` 单行、英文、稳定短语，不含路径/主机名/凭据/用户数据。
- 无法从请求中取到合法 `id` 时省略 `id` 字段（不写 null）。
- 协议级失败不产生 `invocationId`，也不产生 `[kitx-record]` 调用记录。

### 2.3 `ControlResult`

```json
{"protocol":1,"id":"c-1","result":{...}}
```

- 只用于 `capabilities` / `ping` / `shutdown` / `status`。`invoke` 永远回 spec/06 §4 的扁平结果信封；`cancel` 回 spec/06 §6 的扁平取消响应。
- 不出现 `status` 字段（那是 invoke 的终态字段，不要混用）。

## 3. 请求

所有请求都有：

```json
{"protocol":1,"id":"req-1","method":"invoke","params":{...}}
```

- `protocol`：**必须**为 1。缺失 → `protocol.error`；其它值 → `protocol.version_unsupported` 并关闭连接。
- `id`：调用方生成的关联串，1–128 字符，不可解析；Node 原样带回。
- `method`：`invoke` / `cancel` / `status` / `capabilities` / `ping` / `shutdown` / `resolve_approval`（已 deprecated，映射见 §3.7）；`approvals.*` / `run.*` 见 §3.7。
- Console 本地 API（协议 1 additive）：`grants.list` / `grants.revoke` / `audit.list` / `invocations.list`，见 §3.6；`approvals.list` / `approvals.resolve` / `run.start` / `run.status` / `run.cancel` / `run.authorize` / `run.trace` / `workflow.validate` 见 §3.7。
 后补的 `devices.list`（只读账户设备）见 §3.8，`discovery.list`（只读发现表快照）见 §3.9。

### 3.1 `invoke`

`params` 即 spec/06 §3 的 invoke 参数（完整字段表以该规范为准）：

| 字段 | 必填 | 本地传输说明 |
| --- | --- | --- |
| `capability` | 是 | 不含 `@major` 的能力 id；**v1 迁移别名**：可写成 `capability@major`，此时 `major` 可省或必须一致 |
| `major` | 是 | 正整数（≥1） |
| `input` | 是 | JSON 对象，按契约 `request` 校验；**v1 迁移别名**：`params.params` = `input`（M0 桌面字段），同时给 `input` 与 `params` → `protocol.error` |
| `principal` | 否 | 缺省 = 连接主体（`ready.principal`） |
| `timeoutMs` / `deadline` | 否 | 二选一；**同给即拒** → 结果 `invalid_argument`（不是协议错误） |
| `budget` | 否 | 见 spec/06 §7.2 |
| `binding` | 否 | `{policy, providerId?, providerVersion?, contractDigest?}` |
| `idempotencyKey` | 否 | 1–128 字符；是否允许由契约 `idempotency` 决定 |
| `expectedContractDigest` | 否 | 不符 → `contract_mismatch` |
| `traceId` | 否 | 缺省由 Node 生成 `tr-<ULID>` |
| `parentInvocationId` | 否 | 子调用填写 |

未知的**信封**字段忽略（open）；`input` 内未知字段由契约校验拒绝。

回包是 spec/06 §4 的完整 `InvokeResult`，并带 `protocol` 与 `id`：

```json
{"protocol":1,"id":"req-1","invocationId":"inv-01J...","status":"succeeded",
 "output":{"...":"..."},
 "binding":{"capability":"kitx.system.info","major":1,"contractDigest":"sha256:...",
            "providerId":"kitx.builtin.system","providerVersion":"0.1.0-m2","node":"node-01J..."},
 "traceId":"tr-01J...","replayed":false,
 "timing":{"startedAt":"2026-12-18T00:00:00.000Z","endedAt":"2026-12-18T00:00:00.003Z","durationMs":3}}
```

- `status` ∈ `succeeded` / `failed` / `cancelled` / `timed_out` / `unknown`；`succeeded` 必有 `output`，其余必有 `error`。
- `binding` 必填；能力/版本不可用等**绑定前失败**的 `binding` 取值由 Kernel 统一给出（见 §7 与记录）。
- `invocationId` 一律 `inv-<26 位 Crockford Base32>`，由 Node 生成（M0 的 `call-NNNN` 不再产生）。

### 3.2 `cancel`

```json
{"protocol":1,"id":"c-1","method":"cancel","params":{"requestId":"req-1"}}
{"protocol":1,"id":"c-2","method":"cancel","params":{"invocationId":"inv-01J..."}}
```

- `requestId` 与 `invocationId` **二选一**；同给/都不给 → `protocol.error`。
- 在受理 invoke 时就建立 `requestId → invocationId` 映射，因此 **cancel 可以早于结果帧**，不需要 started 帧。
- 响应（spec/06 §6）：`{"protocol":1,"id":"c-1","invocationId":"inv-...","cancelled":true,"reason":"not_started"}`。
- `reason` ∈ `not_started` / `cancelled_by_provider` / `not_cancellable` / `already_completed` / `outcome_unknown` / `not_found`；重复取消幂等，返回与首次一致的 `cancelled` 值与 `reason`。
- 找不到在途调用：`cancelled=false, reason="not_found"`（不是错误帧）；此时若只知道 requestId，`invocationId` 字段省略（标准 schema 的已知缺口，记入记录）。
- 取消是请求：只有执行方确认才报告 `cancelled` 终态；完成优先。

### 3.3 `capabilities`

```json
{"protocol":1,"id":"c-1","method":"capabilities","params":{"includeTestOnly":false}}
```

- `params` 可省；`includeTestOnly` 缺省 `false`（`flags.testOnly` 的能力默认不展示）。
- 回包：

```json
{"protocol":1,"id":"c-1","result":{
  "standardVersion":"1.0.0-draft.1","nodeVersion":"0.1.0-m2","instanceId":"node-01J...",
  "capabilities":[
    {"capability":"kitx.system.info","major":1,"id":"kitx.system.info@1",
     "summary":"Return basic information about the running Node.",
     "contractDigest":"sha256:...","providerId":"kitx.builtin.system",
     "providerVersion":"0.1.0-m2","permissions":[],"testOnly":false,
     "deprecated":false,"experimental":false}
  ]}}
```

- 顺序稳定：按 `(capability, major)` 升序。
- `testOnly`/`deprecated`/`experimental`/`permissions` 信息来自 manifest/契约；未知时省略对应字段，不编造。

### 3.4 `status`（对账）

```json
{"protocol":1,"id":"s-1","method":"status","params":{"idempotencyKey":"greet-20261218-001"}}
```

- `params`: `idempotencyKey` 或 `invocationId`，二选一。
- 回包 `ControlResult.result`：`{"found":true,"status":"succeeded","output":...,"binding":...}` 或 `{"found":false}`（spec/06 §10）。
- M2 若宿主未提供对账表，回 `ErrorFrame` `lifecycle.unsupported_operation`（不伪造 `found=false`）。

### 3.5 `ping` / `shutdown` / `resolve_approval`

```json
{"protocol":1,"id":"p-1","method":"ping"}
→ {"protocol":1,"id":"p-1","result":{"pong":true,"state":"ready","nodeVersion":"0.1.0-m2","instanceId":"node-01J..."}}

{"protocol":1,"id":"s-1","method":"shutdown"}
→ {"protocol":1,"id":"s-1","result":{"shuttingDown":true}}  然后进程取消在途并退出
```

- `resolve_approval` 为 deprecated 兼容别名：`{requestId, approved}` 映射到 approvals.resolve 的一次性决议（详见 §3.7）；不再回 unsupported。

### 3.6 Console 本地 API（协议 1 additive；只读 + Grant 撤销）

这些方法复用 ControlResult / ErrorFrame，均为本地控制面方法（非能力调用，不产生 invocationId）。
Node 由组合根注入与 Kernel 共享同一 GrantStore 的 governance Authorizer；未注入时 grants.list / grants.revoke / audit.list 回 ErrorFrame lifecycle.unsupported_operation（不伪造空列表）。UI 不能签发 Grant。

#### grants.list

Request: {"protocol":1,"id":"g-1","method":"grants.list"}（params 可省或 {}）

ControlResult.result:
    {"grants":[
      {"grantId":"grant-...",
       "issuer":{"kind":"local_user","id":"operator"},
       "subject":{"kind":"device","id":"node-1","accountId":"issuer/account","deviceId":"node-1"},
       "capabilities":["kitx.system.info@1"],
       "resources":[{"kind":"device","pattern":"camera","spec":"device:camera"}],
       "constraints":{"expiresAt":1890000000000,"maxCalls":4,"maxConcurrency":null,"maxBytes":4096,"costUnits":0,"requireApproval":false,"timeWindow":null},
       "delegable":false,"delegationChain":[],
       "revokedAt":null,
       "usage":{"callsUsed":0,"bytesUsed":0,"costUnitsUsed":0,"activeCalls":0},
       "remaining":{"calls":4,"bytes":4096,"concurrency":null,"costUnits":0}}
    ],"total":1,"nowUnixMs":1790000000000}

- 数据来自 Authorizer::store() 的 GrantStore::list() + usage()；字段与 Grant/Constraints 模型一致。grants.list **不分页**：返回该 GrantStore 全部 Grant（本地 store 通常很小，当前无 limit/offset）。
- revokedAt 是 Unix epoch 毫秒或 null（撤销后保留已撤销记录，不复活）。
- remaining 仅对显式限值 saturating_sub(usage)；无该限值时为 null（表示无限）。usage 原样来自 GrantStore::usage。

#### grants.revoke

Request: {"protocol":1,"id":"g-2","method":"grants.revoke","params":{"grantId":"grant-..."}}
Result: {"grantId":"grant-...","revoked":true,"alreadyRevoked":false,"revokedAt":1790000000000}

- 调用 Authorizer::revoke → GrantStore::revoke（立即语义、不可复活、重复调用幂等，alreadyRevoked=true 且 revokedAt 保持首次撤销时间）。
- 不存在 grant：ErrorFrame code=invalid_argument，details={reason:"grant_not_found",grantId}（不伪装成功）。
- 没有 grants.create / grant.issue 等方法。

#### audit.list

Request: {"protocol":1,"id":"a-1","method":"audit.list","params":{"limit":50,"offset":0}}（params 可省）
limit 缺省 50，范围 1..=200（大于 200 为 protocol.error）；offset 缺省 0。
ControlResult.result:
    {"records":[
      {"atMs":1790000000000,
       "principal":{"kind":"local_user","id":"u-test","onBehalfOf":[]},
       "capability":"kitx.tmpfs.read","major":1,"grantId":"grant-x","capabilityPattern":"kitx.tmpfs.read@1",
       "matchedResources":["resource:acct-photo"],"requestedResources":["resource:acct-photo"],
       "decision":"deny","errorCode":"permission.denied","reason":"quota_exceeded","missing":[],
       "approvalId":null,"inputDigest":"sha256:...","binding":"kitx.tmpfs.read",
       "traceId":"trace-1","runId":null,"nodeId":"node-test"}
    ],"total":2,"limit":50,"offset":0,"hasMore":false,"newestFirst":true}

- 来源是 Authorizer::audit_records() 的审计环形缓冲（最多 1024 条）；newestFirst=true 即新→旧。
- 只返回 AuditRecord 摘要字段：不含 input/output 原文（inputDigest 仅为摘要），无密钥/资源字节。
- decision 除 authorize 的 allow/deny/waiting_for_approval 外，还可能有 operator 撤销审计记录 revoked：此时 capability="grants.revoke"、major=0、principal=local_user/local-stdio、grantId=被撤销 grant、capability_pattern=原 grant capabilities 逗号拼接、matched_resources=原 grant resources、reason="operator_revoked"、binding="local-stdio"。它不是 authorize 判定结果；仅真实首次撤销成功时写一条（重复幂等调用不重复写）。并发 grants_revoke 由 GrantStore::revoke_with_outcome 在同一写锁内原子判定：只有把 revoked_at 从 None 改成 Some 的 NewlyRevoked 调用写审计，其他 AlreadyRevoked 调用不写（同一时刻至多一条）。

#### invocations.list

Request: {"protocol":1,"id":"i-1","method":"invocations.list","params":{"limit":50,"offset":0,"status":"succeeded","capability":"kitx.system.info","major":1,"traceId":"trace-x","agentRunId":"run-..."}}
所有 params 可省；limit 缺省 50、范围 1..=200；status/capability/major/traceId/agentRunId 是可选过滤（全部 AND）。agentRunId 精确匹配 AgentRunHost observer 条目（普通 invoke 该字段为 None → 永不匹配）；未知 run 值返回真实空列表（total=0, invocations=[], hasMore=false），不是错误；空字符串/非字符串与其它可选 string filter 同口径 validation 拒绝（protocol.error）。total/limit/offset/hasMore 均按过滤后的集合计算。
ControlResult.result:
    {"available":true,"source":"in-memory",
     "retention":"in-memory; newest MAX_RECENT_INVOCATIONS; cleared on node restart","maxRetained":200,
     "invocations":[
       {"invocationId":"inv-01J...","requestId":"q-1","capability":"kitx.system.info","major":1,
        "status":"succeeded","traceId":"trace-x","principal":{"kind":"local_user","id":"u-local"},
        "startedAtUnixMs":1790000000000,"timing":{"startedAt":"...","endedAt":"...","durationMs":5},
        "replayed":false}
     ],"total":1,"limit":50,"offset":0,"hasMore":false}

- 数据源：Node 内存 VecDeque 保留最近 200 条摘要（201 条时丢最旧）；重启即清空，不持久化。无历史时 invocations=[]、total=0（真实空列表）。
- 新→旧（按受理顺序）；offset/limit 分页，hasMore = offset+返回数 < total。
- 每项是摘要（不含 output/error.message/binding；不是 status 的替代）；running 表示在途，终态后 status/timing/errorCode/replayed 来自 InvocationResult。
- invocations.list 不依赖 governance Authorizer：即使未注入 governance，Node 内存历史仍返回 available=true/source=in-memory；只有 grants.*/audit.list 在该情形返回 lifecycle.unsupported_operation。
- 若后续 Node 移除内存历史结构，必须以 available=false / 结构化 not_available 返回而非编造；当前实现 available 恒 true 且 source=in-memory。
- AgentRunHost 内部 tool call：Node 注入 AgentRunHost 时，run 收尾会把 report trace 的 `tool_call_finished` 摘要经 observer 写入**同一个** recent_invocations ring（不是第二套历史）：条目额外带可选 `agentRunId`（=runId）；`principal` 为 `agent_session(runId)` / `onBehalfOf`；含 `invocationId`、`capability`、`major`、`status`、`traceId`、`startedAtUnixMs`、`timing.durationMs`、可选 `errorCode`、`requestId="agent-<invocationId>"`、`replayed:false`，**不含 input/output**。普通 invoke 条目没有 `agentRunId`（字段省略）。两类条目共享同一 200 条 newest-first cap。未进入 Kernel 的 deny/cancel 不产生条目；进入 Kernel 但被 governance Deny 的 tool call 记录为 `status:"failed"` + `errorCode`（不伪装成功）。observer 是 run 收尾批量写，不是逐步实时。

### 3.7 Console approvals 与 Agent/Workflow run（协议 1 additive）

新增本地控制面方法：approvals.list / approvals.resolve / run.start / run.status / run.cancel / run.authorize / run.trace / workflow.validate。全部走 ControlResult / ErrorFrame，不是 invoke 信封；只在 stdio 控制面使用（Remote listener 不暴露）。信任边界见 §0（无 caller auth，stdin owner authority）。Node 未注入 Agent run host 时这些方法回 lifecycle.unsupported_operation（不伪造空）。

#### approvals.list

{"protocol":1,"id":"a-1","method":"approvals.list","params":{"status":"pending","runId":"run-...","source":"agent","includeResolved":false,"limit":50,"offset":0}}
params 全部可选。status ∈ pending|all|approved|denied|expired|cancelled，默认 pending；status=all 等同 includeResolved=true。limit 1..=200（缺省 50），offset ≥0。未知 status 回 invalid_argument。
ControlResult.result:
    {"approvals":[
      {"approvalId":"apr-...","requestId":"apr-...","source":"agent","kind":"...","status":"pending",
       "runId":"run-...","traceId":"...","nodeId":null,"capability":"kitx.desktop.setWallpaper@1",
       "provider":"...","summary":"...","reason":"...","permissions":[...],"effects":"writes",
       "requiresApproval":true,"createdAtMs":...,"expiresAtMs":...,"resolvedAtMs":null,"resolution":null,
       "cardDigest":"sha256:...","action":{...已去除 input，只有 inputDigest/摘要/权限/baseline...},"workflow":null}
    ],"total":1,"pending":1,"nowUnixMs":...,"hasMore":false,"retention":{"terminal":256,"maxPending":64}}

- 卡片一律来自 ApprovalRegistry 的 ApprovalView 投影：**绝不包含 ActionRequest.input 原文/文件内容/token**；只含 inputDigest、summary、permissions/effects/baseline 等白名单字段。
- 默认只 pending；终态保留（in-memory，最多 256 条 terminal）。pending 按 expiresAtMs asc/createdAtMs asc；resolved 按 resolvedAtMs desc。total 是过滤后总数，pending 是过滤后 pending 总数。
- 空列表是合法真实空（没有 pending 时 approvals=[]）。状态过期由服务端读取时结算；没有 producer 时不会伪造对象。
- **authorizationScope（只读 hint）**：pending 的 eligible Agent 普通工具卡可带 `authorizationScope` 对象 `{eligible:true,reason:null,subject,capabilities:[...],resources:[{kind,pattern,spec}],maxCalls:1,expiresAtMs}`；非 eligible / 非 pending 卡为 null。它由 Node 从 card + kernel contract 派生，**不参与 cardDigest**，客户端不能传、服务端签发时也不信任它（run.authorize 重新派生）。round27 起 workflow 审批卡也可带同形 hint：仅当 host 有 shared grant_store+issuer 且卡上 capability 能在该 run 的 workflow+gates 派生唯一 scope（每个 gate 都是同 capability 的普通 Capability 节点、无 retry、无 Map）时 eligible=true：subject=run 的 local_user actor，capabilities=[card.capability]，resources=contract permission_resources，maxCalls=gates.len()，expiresAtMs=card.expiresAtMs。generic 多 capability / Map / retry gate → eligible:false + reason:"workflow_scope_ambiguous"（不签发 grant）；无 store/issuer → eligible:false + reason:"grants_unavailable"。
- **Workflow 审批卡**：workflow 图的 approval 节点由 WorkflowApprovalBroker 调 `ApprovalView::from_workflow_request` 注册：`source:"workflow"`、`kind:"workflow_approval"`、`runId/traceId/nodeId/capability` 有值、`reason` 空，`workflow` 是脱敏材料 `{prompt,permissions,effects,gates,inputs,resources,materialDigest,...}`（`inputs` 是摘要/结构，不含原文）；`approvals.list` 的 `source=workflow` 可筛出它，`approvals.resolve`（可带 expectedCardDigest）唤醒 broker。round27 起 `run.authorize` 也适用于 source=workflow 的 pending workflow_approval 卡：node 按 pending card.source 分发到 WorkflowRunHost::authorize；仅 authorizationScope.eligible 的窄 scope 可签（见 run.authorize）。**approval 是两把钥匙**：grant 只解决 governance 的 Grant 匹配；即使已 authorize，仍必须 approvals.resolve approve（WorkflowRecordingBroker 写 ApprovedCapability ticket 按 trace/run/requestId/effects/principal 全匹配）才能放行 gated capability。只 approve 不 authorize → permission.denied；只 authorize 不 approve → 仍停在 Approval 节点等待，不会调用被门禁能力。

#### approvals.resolve

{"protocol":1,"id":"a-2","method":"approvals.resolve","params":{"approvalId":"apr-...","decision":"approve","reason":"ok","expectedCardDigest":"sha256:..."}}
- approvalId 或 requestId 二选一（同时给且不同 → invalid_argument）；requestId 是 Phase 1 兼容别名。
- decision 仅 approve|deny；不支持 session/always。reason 可选，≤512 字符，去控制字符，仅作审计/展示。expectedCardDigest 可选，不匹配 → approval.stale。
- ControlResult.result: {"approvalId":"...","status":"approved|denied","decision":"approve|deny|null","scope":"once","resolvedAtMs":...,"resolvedBy":"local-stdio","reason":...,"alreadyResolved":false}。
- 一次性（scope=once），resolvedBy 固定 "local-stdio" 标签（不是强认证身份）。结果只表示审批状态已落定，不表示工具/run 完成；Console 继续轮询 run.status/approvals.list。
- 结构错误（ErrorFrame code 以及 details.reason 同值）：approval.not_found / approval.not_pending / approval.expired / approval.already_resolved / approval.stale / approval.ambiguous_request_id / approval.limit_exceeded / approval.invalid。details.status 给出当前状态。
- 旧 resolve_approval {requestId, approved} 仍可用，作为 deprecated 别名映射到 resolve_legacy：先 exact approvalId，再唯一 requestId；0/多匹配 → approval.not_found / approval.ambiguous_request_id。

#### run.start / run.status / run.cancel

{"protocol":1,"id":"r-1","method":"run.start","params":{"kind":"agent","goal":"...","goalId":"...","traceId":"...","script":[{"kind":"..."}]}}
← {"protocol":1,"id":"r-1","result":{"runId":"run-<ULID>","traceId":"...","status":"running"}}

- 两种 kind：kind=agent（现行，goal/goalId/traceId/script）与 kind=workflow（inline 定义）。其它 kind → lifecycle.unsupported_operation。不接受客户端 principal / policy / grant / providerManifests / candidatePackage* 字段（invalid_argument）。
- **kind=agent**：goal 非空 ≤4096、script 非空 JSON 数组 ≤128；无效 agent.script_invalid；缺 provider manifest→agent.provider_runtime_missing；缺 governance store/issuer→agent.governance_missing（fail closed）。runId 服务端生成；traceId 缺省=runId。kind=agent **不接受** workflow/inputs/runId/deadline/authorizationPlanDigest（invalid_argument）。
- **kind=workflow**：params：
    {"protocol":1,"id":"r-w","method":"run.start","params":{"kind":"workflow","workflow":{...}或"JSON文本","inputs":{"name":value},"runId":"可选≤63 chars","traceId":"可选≤128 chars","deadline":可选绝对 Unix ms,"authorizationPlanDigest":"可选 sha256:<64hex>"}}
  → ControlResult.result: {"runId":"run-...","traceId":"...","status":"running","workflowId":"...","workflowRevision":1,"authorizationPlanDigest":"...或null","authorizationGrants":2}。workflow 必填（object 或 JSON text string；inline，无 store）；inputs 可选 object（键=声明 input 名；未知/缺失/类型不符→invalid_argument details.reason=workflow_input_unknown|workflow_input_missing|workflow_input_type_mismatch）；runId 缺省 run-<ULID>（显式 >63 chars → workflow_run_id_too_long；重复 → workflow_run_duplicate），traceId 缺省=runId；deadline=绝对 Unix 毫秒（缺省无）；kind=workflow 不接受 goal/goalId/script（invalid_argument）。
  workflow IR 解析/校验/输入在 start 同步检查，失败不建 run：invalid_argument details.reason=workflow_parse_error（含 irCode/path/message）|workflow_invalid（details.issues 附），并可能是 workflow_run_id_invalid/workflow_trace_id_invalid/workflow_trace_id_in_use/workflow_principal_invalid；内部错误 internal。worker 在线程中推进；错误结果通过 run.status/approvals.list。workflow run 不写 invocation 的 `agentRunId`；trace 走 run.trace。
  **run 级授权（round27）**：唯一新增客户端授权字段是 `authorizationPlanDigest`（string；sha256:<64 hex>），它是用户对 workflow.validate 返回的 server-derived authorizationPlan 的同意；绝不接受客户端 scope/capability/resources 数组（`scope`/`capabilities`/`resources`/`grants`/`authorizationPlan`/`authorizationScope` 会被 invalid_argument 拒）。带 digest 时 start 重新派生 plan 并比对：格式非法→invalid_argument details.reason=authorization_plan_digest_invalid；不匹配→invalid_argument details.reason=authorization_plan_mismatch + details.expectedPlanDigest；派生失败→invalid_argument reason=authorization_plan_unresolved。匹配后在启动 worker 前为该 plan.entries 的每个 ungated capability 安装一张窄 Grant：grantId=grant-workflow-plan-<ULID>；subject=本 run actor 的 kind/id（V1 local_user，如 u-local 或 dev-test identity）；issuer=grant_issuer；capability 精确 id@major；resources=contract permission_resources；maxCalls=entry.maxCalls（该 capability 图中节点次数上界；含 retry.maxAttempts 与 Map maxItems）；expiresAt=min(now+300000ms, run deadline)；requireApproval=false；delegable=false；authorizationGrants 返回安装数；insert 失败→internal reason=authorization_plan_install_failed（已装的全部回滚）。无 grant_store/grant_issuer 却有 digest→agent.governance_missing details.reason=authorization_plan_unavailable。**无 digest**：照常 start，但一条 plan grant 都不装（后续会 permission.denied，fail closed）。plan **不含 gated** capability（contract approval=required 或 Approval 下游 effectful）：它们仍必须由卡 `run.authorize` 签 requireApproval=true 的窄 grant，再由 approvals.resolve approve 的 WorkflowRecordingBroker ticket 放行。
  **授权（两把钥匙）**：workflow 不自动继承 wildcard。dev-test `--identity` 的隔离测试身份 wildcard Grant 仍可驱动成功（testOnly/dev 验证，不是 production 授权成功；u-local grants=0 会 permission.denied）。production 路径显式：workflow.validate 看 authorizationPlan→run.start 带 authorizationPlanDigest 安装 ungated plan grants→到 workflow 卡后 run.authorize 签 gated grant→approvals.resolve approve（ticket）→该 capability Allow；只 approve 不 authorize→permission.denied；只 authorize 不 approve→仍停在 Approval 节点，wallpaper 不会被执行。workflow 的 approval 节点批准由 host recorder 桥到 governance challenge（按 traceId 路由），仅实际批准上下文可满足 requireApproval=true 的 challenge。
  **授权生命周期**：plan grants 与 card grants 都在 run 终态（finished/cancel/failed 等）或 expiry sweep 撤销（grant 留在 in-memory GrantStore，revokedAt 置位）；不能跨 run 复用/不续期/不持久化；不创建 wildcard、不是通用 grants.create。plan grant 到期 (≤300s 或 deadline)由 governance 拒；Node 重启后消失。
- run.start 立即返回；stdio 主循环不阻塞。未注入对应 host（agent 缺 AgentRunHost；workflow 缺 WorkflowRunHost）→ lifecycle.unsupported_operation（不构造假 run）。
- {"protocol":1,"id":"r-2","method":"run.status","params":{"runId":"run-..."}}：先查 agent 表再查 workflow 表（merge by runId；未知→ErrorFrame run.not_found）。
  agent result: {runId,traceId,status,startedAtMs,endedAtMs?,exitCode?,error?,pendingApprovals,cancelRequested}（status 例：running|completed|failed|blocked|cancelled）。
  workflow result: {kind:"workflow",runId,traceId,status,startedAtMs,endedAtMs,exitCode,error,pendingApprovals,cancelRequested,workflowId,workflowRevision,stepCount,steps:[{nodeId,status,durationMs,errorCode,capability}],usage}；status=succeeded|partial_failure|failed|cancelled|deadline_exceeded|budget_exceeded|invalid；**不含 outputs/record/trace 原文**（trace 用 run.trace）。
- {"protocol":1,"id":"r-3","method":"run.cancel","params":{"runId":"run-..."}}：agent 优先，再 workflow。agent result 原形；workflow result {kind:"workflow",runId,cancelled,cancelRequested,pendingApprovalsCancelled,status,note}。会取消该 run 的 pending approval 并置 cancelRequested/取消 token；不冒充完整 cooperative cancel（正在进行的能力调用不一定立刻中断）；worker 收尾后 status 变 cancelled（exitCode 6）。未知→run.not_found。

#### workflow.validate

{"protocol":1,"id":"w-1","method":"workflow.validate","params":{"workflow":{...}或"JSON文本"}}
→ ControlResult.result: {workflowId,workflowRevision,valid,errorCount,warningCount,issues,order,requirements,normalizedEdges,availability:[{capability,available,testOnly,reason}],runnable,authorizationPlan,authorizationPlanError?}
- 静态预检：解析 + 类型/契约/能力校验 + availability；**不建 run、不执行、不授权**。语义 invalid 仍 Ok {valid:false,errorCount≥1,issues:[...],runnable:false,authorizationPlan:null}；IR 解析失败/缺 workflow/类型不对→ErrorFrame invalid_argument（详见 workflow_parse_error）。
- **authorizationPlan（round27，server-derived）**：valid 且派生成功时 `{schema:"kitx.workflow-authorization-plan/1",planDigest:"sha256:...",workflowId,workflowRevision,entries:[{capability:"id@major",resources:["media:image/*"],maxCalls:1,requireApproval:false}],gated:["..."],empty:false}`；valid=false 时 null；valid 但派生失败时 null + `authorizationPlanError`（reason）。entries 仅含 **ungated** capability（按 capability 排序，resources=contract permission_resources，maxCalls=图中该 capability 的调用次数上界，含 retry.maxAttempts；Map=maxItems×attempts，至少1），gated 列被 contract approval=required 或 Approval 下游 effectful 保留为卡授权的 capability（不进 entries）。planDigest=对 `{schema,workflowId,workflowRevision,entries[capability,resources(sorted),maxCalls],gated(sorted)}` 的 canonical JSON sha256；不绑 expires、不含客户端 scope。plan 只是给用户看的同意材料/不装 Grant；真正安装只在 run.start 带 authorizationPlanDigest 且重派生匹配时发生。
- include_test_only **不从 params 收**（params 里未知字段按查询 parser 忽略）；availability 由 Node 装配决定：默认 testOnly 隐藏（available:false）；显式 with_scenario_providers（或 with_simulated_camera）才可 available:true/testOnly:true。runnable=false 表示无可用 offer/依赖问题。未注入 workflow host → lifecycle.unsupported_operation。

#### run.trace

{"protocol":1,"id":"t-1","method":"run.trace","params":{"runId":"run-...","afterSeq":可选,"limit":可选}}
→ ControlResult.result: {runId,traceId,available,events:[脱敏 workflow TraceEvent...],total,returned,truncated,redaction?: {policy,fields},afterSeq?}
- 只读 workflow run（agent run 走 invocation/status；对 agent runId 返回 run.not_found）。返回 workflow 的 **sanitized** trace 兼容视图（事件含 seq/atMs/runId/traceId/kind/nodeId?/capability?/detail 等，已脱敏，可能带 detailDigest，绝不回退 raw）。
- 未知 runId → ErrorFrame run.not_found；run 仍 running → Ok {runId,traceId,available:false,reason:"run_running",events:[],total:0,returned:0,truncated:false}；脱敏失败 fail-closed → available:false, reason:"trace_redaction_failed"（不回退原始）。
- afterSeq 只返回 seq > afterSeq 的事件；limit clamp 1..=2000（默认 50 页；大 trace 可翻页）；total 为存储总数、returned=本页数；truncated = 还有未返回/存储已截断。status 不内嵌 giant trace。

- 未注入 workflow host → lifecycle.unsupported_operation。

#### run.authorize（显式 run 绑定窄授权；不是批准）

{"protocol":1,"id":"g-1","method":"run.authorize","params":{"runId":"run-...","approvalId":"apr-...","expectedCardDigest":"sha256:..."}}

- params 必须**恰好**这三个非空字符串 key；任何其它 key（capabilities/resources/subject/issuer/expiry/maxCalls/principal/policy/reason 等）→ invalid_argument。requestId 不是别名。
- **分发**：Node 先看 pending card.source（ApprovalRegistry.pending_view）→ source=agent 走 AgentRunHost；source=workflow 走 WorkflowRunHost::authorize；其它 source → invalid_argument details.reason=run.authorize_not_eligible。卡已 terminal/过期/未知时 pending_view 无 source，Node 以 run 归属（workflow host.has_run 且非 agent run）选 workflow host，保留 workflow 的 approval.not_pending/expired；run 已终态 → run.authorize.run_not_running。
- **Agent 分支**：仅当前 run 的 pending Agent 普通工具卡（kind=read_only_tool|side_effect_tool、可解析 capability）可由 AgentRunHost 授权；GrantRequest/Install/其它卡 → invalid_argument details.reason=run.authorize_not_eligible。
- **Workflow 分支**：仅 pending workflow_approval 卡且卡上 capability（approvalCapability）能为该 run 派生唯一简单 scope：view.workflow.gates 每个 gate 必须是该 run 的普通 Capability 节点、能力@major 与卡一致、无 retry（Map/generic 多 capability/0 gate → invalid_argument details.reason=workflow_scope_ambiguous；无 capability → run.authorize_not_eligible）。subject=run actor principal 的 kind/id（V1 `local_user`，例如 u-local 或 dev-test identity；不是 agent_session，不带 accountId/deviceId/onBehalfOf）；issuer=grant_issuer（local_user/account）；capabilities=[card.capability]；resources=kernel.contract permission_resources；maxCalls=gates.len()（每个普通 gate 一次）；expiresAtMs=card.expiresAtMs；requireApproval=true；delegable=false；grantId=`grant-workflow-<ULID>`。workflow 卡 scope 的 hint 也是同样规则（见 approvals.list authorizationScope）；空/ineligible hint 绝不能被信任成授权。
- scope 由 host 从 pending card + kernel.contract 重新派生（授权从不由 authorizationScope 字段决定）：subject=agent_session(runId).on_behalf_of(default user)；issuer=grant_issuer（local_user/account）；capabilities=[id@major]；resources=kernel.contract.permissions[].resource（只取有 resource 的权限项，scope-only 权限不参与；contract 只有 scope、无 resource 时为空数组）。例：`kitx.desktop.set-wallpaper@1` 是 side_effect_tool，契约有 resource.read → `media:image/*` 与 scope-only `desktop.wallpaper.write`，授权仅派生 `[{kind:"media",pattern:"image/*",spec:"media:image/*"}]`（不是 wildcard）。；constraints={maxCalls:1, expiresAtMs:min(card.expiresAtMs, run deadline), requireApproval:true}；delegable=false。
- 原子性：与 approvals.resolve / expire / cancel 共享 ApprovalRegistry 同一锁；terminal/expired → 不再 reused。同 pending card + digest 的重复 run.authorize → 原 grantId + reused:true，不二次签发；digest 不匹配 → approval.stale；未知 approval → approval.not_found；已 terminal → approval.not_pending(details.status)；expired → approval.expired；run 未知 → run.not_found；run 非 running/cancel_requested → run.authorize.run_not_running；contract 缺失/资源无效 → invalid_argument details.reason=contract_missing|resource_invalid；其它 run.authorize.*。
- ControlResult.result 形状（agent 例）：
    {"runId":"...","approvalId":"...","grantId":"grant-...","reused":false,
     "issuer":{"kind":"local_user","id":"..."},
     "subject":{"kind":"agent_session","id":"run-...","onBehalfOf":{"kind":"local_user","id":"..."}},
     "capabilities":["kitx.system.info@1"],"resources":[],
     "constraints":{"maxCalls":1,"expiresAtMs":1790000000000,"requireApproval":true}}
  workflow 分支同形：grantId 前缀 `grant-workflow-`，subject 是 `{"kind":"local_user","id":"u-local"}`（无 onBehalfOf），capabilities=[卡上 capability]（如 kitx.desktop.set-wallpaper@1），resources=[media:image/*]，maxCalls=gates 数，requireApproval=true，expiresAtMs=卡 expiresAtMs。同 pending 卡重复 authorize → 同 grantId+reused:true。
- **这不是 approvals.resolve（两把钥匙）**：Agent 分支仍需另行 approvals.resolve(approve, expectedCardDigest) 解除 AgentRuntime 的 Ask；workflow 分支 grant 只解决 governance 的 Grant 匹配，仍必须 approvals.resolve approve 触发 workflow Approval 节点，WorkflowRecordingBroker 写 ApprovedCapability ticket（trace/run/requestId/effects/principal 全匹配）后才放行 gated capability。常规 UI 顺序 authorize → resolve。只 approve 不 authorize → permission.denied（无 Grant）；只 authorize 不 approve → 仍停在 Approval 节点（不会调用 gated capability）。require_approval=true 的 challenge 不产生第二张人工卡。
- 生命周期：Grant 写入共享 GrantStore（in-memory）；run 终态 completed/failed/cancelled、run.cancel、或 expiry 会自动 revoke 本 run 的所有 run.authorize Grant 与 authorizationPlan 安装的 plan grants（revokedAt 置位）；不能跨 run 复用、不续期、不持久化；不自动继承 local_user wildcard；不是通用 grants.create（grants.* 仍无 create）。workflow plan grants 的 subject 也是本 run actor 的 local_user kind/id；不新增长期 grant。
- 审计：AgentRunHost 另记独立的 grant.issued / grant.revoked 事件（不是 governance allow/deny；当前未提供独立 wire 查询方法）。

审批 TTL 默认 300000 ms（5 分钟），实际 expiresAtMs = min(now+TTL, run deadline)。终态 pending→approved|denied|expired|cancelled 一次且不可变；stdin EOF / shutdown 会把 pending 标 cancelled(node_shutdown) 并唤醒 worker。审批审计保留在 ApprovalRegistry（非 governance AuditRecord 的 allow/deny 判定）。

### 3.8 `devices.list`（协议 1 additive；只读账户设备）

`devices.list` 是本地 stdio 控制面方法（ControlResult / ErrorFrame，不产生 invocationId；Remote listener 不暴露）。
它只读账户副本的 **confirmed** 设备快照；不是在线发现 / peer 列表，也不提供 pairing / revoke / rename / sync。

Request: {"protocol":1,"id":"d-1","method":"devices.list"}（params 可省、null 或 {}；v1 无分页/无过滤；非 object 的 params → protocol.error）

ControlResult.result（有 AccountResolver）:
    {"available":true,"source":"account_replica",
     "scope":{"issuerId":"issuer.test","accountId":"acct-1"},
     "selfNodeId":"node-a","revision":12,
     "devices":[
       {"nodeId":"node-a","displayName":"Laptop","nameRevision":7,
        "preferenceRevision":2,"renameConflictCount":0}
     ],
     "unavailableReason":null}

未配置 account state（Node 没有注入 AccountResolver）时**不是** ErrorFrame，而是成功 ControlResult:
    {"available":false,"source":"account_replica","scope":null,"selfNodeId":null,
     "revision":null,"devices":[],"unavailableReason":"account_state_not_configured"}

- 数据源是 Node 注入的可选 AccountResolver：scope/selfNodeId/revision 来自 `get_account()`，devices 来自
  `get_devices()` 的 confirmed snapshot 投影（snake_case → camelCase）。**不含** pending 的乐观改名/未确认操作；
  `devices=[]` 且 available=true 表示已加载状态但确认快照里没有设备。v1 不返回 revoked_devices 墓碑、preferences、
  nameActorNodeId、nameOperationId（只给显示所需字段；preferenceRevision 仍给出）。
- revision 是同步位置 revision（number）；nameRevision/preferenceRevision 取自 snapshot 修订（snapshot 内是十进制字符串，
  wire 上是 number）；renameConflictCount 是 snapshot 中 rename_conflicts 的条数（只计数，不回传冲突内容）。
- devices 按 nodeId 升序（snapshot BTreeMap 迭代顺序）。UI 可用 selfNodeId 与 device.nodeId 比较标记本机。
- 只读：devices.list 不写 account state、不触发 sync、不改变 AccountReplica 语义。它读的是 Node 启动时加载的
  confirmed snapshot；Node 运行期间 account state 文件更新不会自动反映（v1 无 reload）。
- resolver 自身调用失败 → ErrorFrame；「未配置」与「失败」分开：未配置永远是 available:false 的成功结果。
- 组合根注入：`kitx node --stdio --account-state <file>`（或等价 `kitx-node --account-state <file>`）；
  缺省不加载、不读 KITX_ACCOUNT_STATE / 不自动扫描用户文件。`--account-state` 读不了/JSON 非法 → 启动前
  invalid_argument（exit 2）。
- 信任边界同 §0（本地 stdio 控制面，stdin owner 是 authority；不是联网方法）。

### 3.9 `discovery.list`（协议 1 additive；只读发现表快照）

`discovery.list` 是本地 stdio 控制面方法（ControlResult / ErrorFrame，不产生 invocationId；Remote listener 不暴露）。
它只读注入的 `DiscoveryRunner::snapshot()` 内存发现表快照；**不是**账户已确认设备列表，也**不是**在线状态。
不提供 pairing / trust 升级 / revoke / 同步写操作，也不返回 event push（v1 不分页、无过滤）。

Request: {"protocol":1,"id":"dl-1","method":"discovery.list"}（params 可省、null 或 {}；非 object 的 params → protocol.error）

ControlResult.result（Node 经 `kitx node --listen ... --discover ...` 启动，runner 的只读视图已注入）:
    {"available":true,"source":"network_discovery",
     "selfNodeId":"<43 字符 base64url>","nowUnixMs":1766990000000,"tableTtlMs":7000,
     "peers":[
       {"nodeId":"<43 字符 base64url>","endpoints":["192.168.1.20:24040"],
        "trust":"discovered","seq":12,"lastAnnouncedUnixMs":1766989999000,
        "expiresAtUnixMs":1766990006000,"certificateExpiresAtUnixMs":null,
        "account":null,"fresh":true,"dialable":true}
     ],"unavailableReason":null}

未启用 discovery（默认 Node / 未传 `--discover` / 纯 `--stdio`）时**不是** ErrorFrame，而是成功 ControlResult:
    {"available":false,"source":"network_discovery","selfNodeId":null,"nowUnixMs":1766990000000,
     "tableTtlMs":null,"peers":[],"unavailableReason":"discovery_not_enabled"}

- 数据源是组合根注入的可选 `DiscoverySource`：`kitx node --listen <addr> --discover ...` 启动 `DiscoveryRunner` 后，
  把 `runner.view()`（只读 `DiscoveryView`）注入同一个 Node；runner 仍由 CLI 持有，`serve_stdio` 返回后按原顺序 stop。
  Node 自身不持有 identity / crypto / clock，不会自行启动 discovery；不传 `--discover` 不 bind UDP、不起线程。
- `selfNodeId` 是发现身份（本地 identity 证书视图的 NodeId）；未启用为 null。`nowUnixMs` 是 Node 生成响应时的本机时间；
  `tableTtlMs` 是当前 runner 的发现表 TTL（未启用 null）。`peers` 按 nodeId 升序（发现表 BTreeMap 顺序）；未启用为 []。
- `lastAnnouncedUnixMs` 来自公告里的 **sender timestamp**，不是接收方本机观测时间；`expiresAtUnixMs = lastAnnouncedUnixMs + tableTtlMs`。
  `fresh` 由 Node 按本次响应的 `nowUnixMs` 计算：`expiresAtUnixMs > nowUnixMs`；快照可能短暂包含已过期记录，
  v1 **不隐藏**，只标 `fresh:false`。`certificateExpiresAtUnixMs` / `account`（`{issuerId,accountId}`）通常为 null，
  只在 `mark_session_verified` 后才有值。
- `trust` 取值 `discovered|verified|shared|blocked|revoked`；收到合法签名公告只产生 `discovered`。
  `dialable = trust ∈ {discovered,verified,shared} && endpoints 非空`，只是拨号候选：不是已连接、不是已验证身份、
  不是账户已确认或已配对。`discovered` 不能当 verified / online。
- 不返回 `lastSource`（UDP 源地址）、证书、签名、私钥或本地 UDP bind 地址。
- 只读：不调用 `mark_session_verified` / `mark_revoked` / `tick` / `stop`，不改变账户副本或 devices.list 语义；
  `devices.list` 仍只讲 account confirmed snapshot，不含 online/discovered 字段（UI 后续按 nodeId 合并）。
- 组合根 live 测试：`clients/cli/tests/discovery_list_cli.rs`；Node 投影/dispatch 测试：`runtime/node/tests/discovery_list.rs`。
- 信任边界同 §0（本地 stdio 控制面，stdin owner 是 authority；不是联网方法）。

## 4. 最小会话示例

```text
← {"protocol":1,"event":"ready","standardVersion":"1.0.0-draft.1","nodeVersion":"0.1.0-m2","instanceId":"node-01J...","capabilities":2,"principal":{"kind":"local_user","id":"u-test-..."},"isolatedTestIdentity":true}
→ {"protocol":1,"id":"q1","method":"capabilities"}
← {"protocol":1,"id":"q1","result":{"standardVersion":"1.0.0-draft.1","capabilities":[{"capability":"kitx.system.info","major":1,"id":"kitx.system.info@1",...}],...}}
→ {"protocol":1,"id":"q2","method":"invoke","params":{"capability":"kitx.system.info","major":1,"input":{}}}
← {"protocol":1,"id":"q2","invocationId":"inv-01J...","status":"succeeded","output":{...},"binding":{...},"replayed":false,...}
→ {"protocol":1,"id":"q3","method":"cancel","params":{"requestId":"long-1"}}
← {"protocol":1,"id":"q3","invocationId":"inv-01J...","cancelled":false,"reason":"not_found"}
→ {"protocol":1,"id":"q4","method":"shutdown"}
← {"protocol":1,"id":"q4","result":{"shuttingDown":true}}
```

## 5. 隔离测试身份

- 无账户 / 无 UI 的 headless Node 使用**隔离测试身份**（见 `runtime/node/README.md` 的启动参数与 `identity.rs`）。
- 该身份不是登录账号，不读用户目录凭据，不触网；状态目录由调用方显式给出（`--state-dir`），默认在进程内内存态（退出即清空）。
- 缺省主体是 `local_user`，id 形如 `u-test-<16 hex>`，只用于本机隔离测试；不得用于 M3 跨设备账户身份。
- 具体身份与 Grant 语法以 `runtime/governance` 的接口为准；本层只负责把连接主体放进 `principal`，并在 `invoke` 时允许调用方显式覆盖（须由授权层判定）。

## 6. 与 M0 NDJSON 的差异（迁移表）

| M0 | M2（协议 1） |
| --- | --- |
| 请求没有 `protocol` | **必须** `"protocol":1`；缺失 `protocol.error` |
| 结果 `{id, ok:true, result:{...}}` / `{id, ok:false, error:{...}}` | spec/06 §4 扁平结果信封（`invocationId`,`status`,`output`|`error`,`binding`,`replayed`） |
| `call-NNNN` | `inv-<ULID>` |
| 错误 `{code,message,retryable:false}` | spec/07 错误对象（`code`,`layer`,`retryable`,`message`,`details?`） |
| `cancel` → `{id, ok:true, result:{cancelled,...}}` | spec/06 §6 扁平 `{protocol,id,invocationId,cancelled,reason}` |
| `ping`/`shutdown` → `ok/result` | `ControlResult` `{protocol,id,result}` |
| 7 个 wire code + `protocol_error`/`node_not_ready` | spec/07 全部码：契约 11 + 分层 `protocol.*`/`lifecycle.*`/`permission.*`/`resource.*`/`transport.*` |
| `capability:"x@1"` + `input` 别名 | v1 **继续接受**；同时给 `major`/`params` 冲突则拒绝 |
| 没有 capabilities 方法 | 新增 `capabilities` / `status` |

## 7. 已知标准缺口（本轮不改 standard，交 Lead 裁决）

1. **绑定前失败的 `binding`**：`invokeResult` schema 把 `binding` 列为必填并要求 `contractDigest`/`providerId`/`providerVersion`，但 `capability_unavailable`/`version_not_supported` 没有可绑定的实现。建议允许 `binding:null` 或省略（或提供 `binding:{}`）。本层暂按 Kernel 统一返回的 binding 原样透传；若 Kernel 无法给出，Node 在结果里写 `binding:{}` 并记入风险。
2. **`cancel` 的 `not_found` 响应**：schema 要求 `invocationId`，但 `requestId` 未知时没有可填的值。本层在未知时省略该字段（见 §3.2）。
3. **`protocol.error` 的细分**：M1 没有为「重复在途 requestId / 方法参数形状错」定义独立 reason。本层用 `details.reason="duplicate_request_id"` 等补充，仅作诊断，不进跨语言一致性判定。
4. **`capabilities` 方法没有标准 schema**：本协议 §3.3 是本地传输的定义，字段是建议性的（信封 open）。
5. **`shutdown` 没有标准响应形状**：本协议用 `ControlResult {shuttingDown:true}`。
