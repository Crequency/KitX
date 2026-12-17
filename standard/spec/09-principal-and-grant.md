# 09 · Principal 与 Grant

认证回答"你是谁"，授权回答"你能做什么"。二者**独立**：设备认证成功不等于能力可用，Grant 有效也不等于实现就绪。

## 1. Principal

```json
{ "kind": "agent_session", "id": "as-01J…", "accountId": "acct-…",
  "deviceId": "dev-…", "onBehalfOf": { "kind": "local_user", "id": "u-…" } }
```

| `kind` | id 形态 | 含义 |
| --- | --- | --- |
| `account` | `acct-…` | 账户身份（跨设备） |
| `device` | `dev-…` | 设备身份（证书绑定） |
| `local_user` | `u-…` | 宿主本地登录用户 |
| `provider_instance` | `pi-…` | Provider 在某 Node 上的实例（自身发起的子调用） |
| `workflow_instance` | `wf-…` | 一次工作流运行 |
| `agent_session` | `as-…` | 一次 AI 会话 |

规则：

- `onBehalfOf` 表示代理：实际发起者 ≠ 权限来源。**权限不得因此放大**（见 §5）。
- 调用链必须同时记录**发起方、代理方、实际执行方**（`08 §3` 的审计要求）。
- `id` 不可解析、不可猜测；不得用邮箱/主机名/用户名作为 id。

## 2. Grant

```json
{
  "grantId": "grant-01J…",
  "issuer": { "kind": "account", "id": "acct-…" },
  "subject": { "kind": "device", "id": "dev-…" },
  "capabilities": [ "kitx.screen.capture@1", "kitx.image.*@1" ],
  "resources": [ { "kind": "display", "pattern": "*" },
                 { "kind": "path", "pattern": "~/Documents/**" } ],
  "constraints": {
    "expiresAt": "2027-01-01T00:00:00Z",
    "maxCalls": 100,
    "maxConcurrency": 1,
    "maxBytes": 10485760,
    "costUnits": 0,
    "timeWindow": { "from": "09:00", "to": "18:00", "timeZone": "Asia/Hong_Kong" },
    "requireApproval": false
  },
  "delegable": false,
  "delegationChain": []
}
```

| 字段 | 必填 | 规则 |
| --- | --- | --- |
| `grantId` | 是 | 全局唯一 |
| `issuer` | 是 | 只能由有权授予的主体签发（账户服务、本地用户、上层调用） |
| `subject` | 是 | 被授予的 Principal；不含 `onBehalfOf` 链 |
| `capabilities` | 是 | 能力模式列表，语法见 §3 |
| `resources` | 是 | 资源模式列表（可为空数组 = 不涉及资源） |
| `constraints` | 否 | 缺省即"无额外限制"；见 §4 |
| `delegable` | 是 | 是否允许转授权，**默认 false** |
| `delegationChain` | 否 | 转授权时的来源链（每跳一个 grantId） |
| `revokedAt` | 否 | 撤销时刻；非空即失效 |

## 3. 匹配语法

### 3.1 能力模式

```text
pattern := '*'
         | <segment> ('.' <segment>)* ('@' <majorOrStar>)?
segment := [a-z][a-z0-9]* | '*'
```

- 缺省 `@major` 等价于 `@*`（表示所有主版本）——**注意与调用侧不同**：调用侧必须显式 `major`，授权侧允许宽匹配。
- 例：`kitx.image.*@1`、`kitx.screen.capture@1`、`*@1`。
- 通配只能出现在整段位置，不支持 `kitx.im*.resize` 这类段内通配。

### 3.2 资源模式

| `kind` | `pattern` 语法 | 例 |
| --- | --- | --- |
| `path` | glob：`~` 开头为本地用户目录；`/**` 结尾表示递归；**禁止裸 `*`** | `~/Documents/**`、`C:/Temp/*.png` |
| `display` | `*` 或显示器 id | `*` |
| `media` | mediaType 前缀 | `image/*` |
| `device` | 设备 id 或 `*` | `dev-…` |
| `resource` | 引用 owner 或 `*` | `acct-…` |
| `network` | `host:port` 或 `*.domain` | `*.example.com:443` |

- 路径模式在**本机语义**下判定（Windows 不区分大小写，Linux 区分）；实现必须按目标 OS 判定，并在审计里记录判定依据。
- 路径规范化后再匹配：展开 `~`、折叠 `./`、统一分隔符；**不得**跟随符号链接去扩大范围（跟随需要在实现里显式声明）。

## 4. 约束

| 字段 | 含义 | 缺省 |
| --- | --- | --- |
| `expiresAt` | 绝对过期时刻 | 无（不过期） |
| `maxCalls` | 该 Grant 下累计调用次数上限 | 无限 |
| `maxConcurrency` | 并发上限 | 无限 |
| `maxBytes` | 累计资源传输字节 | 无限 |
| `costUnits` | 计费上限 | 0（不计费能力不受影响） |
| `timeWindow` | 允许的时间窗（本地时区） | 无 |
| `requireApproval` | 每次调用都需确认 | `false` |

约束**只减不增**：派生 Grant 的每个约束都必须 ⊆ 父约束（`maxCalls` ≤ 父剩余、`expiresAt` ≤ 父、资源模式是父的子集）。

## 5. 有效范围判定（必须按序执行的算法）

```text
effective = 用户权限 ∩ 设备 Grant ∩ 组件限制 ∩ 任务授权 ∩ 当前上下文
```

实现步骤（每步失败都必须给出**具体**的拒绝原因，不得笼统"无权限"）：

1. **解析主体**：确定 `principal`（含 `onBehalfOf` 链）。链上任一主体自身被禁用 → `permission.denied`，`details.reason="principal_disabled"`。
2. **定位 Grant**：取所有 `subject` 匹配且未撤销、未过期的 Grant。
3. **能力匹配**（§3.1）：无匹配 → `permission.denied`，`details.missing=["<capability>@<major>"]`。
4. **资源匹配**（§3.2）：契约声明的每个资源要求都要被覆盖；否则 `permission.denied`，`details.missing=<缺的模式>`。
5. **约束判定**：次数/并发/字节/费用/时间窗任一超限 → `permission.denied`（`reason="quota_exceeded"` / `"outside_time_window"`），`details.limit` 指明项。
6. **审批判定**：`requireApproval=true` 或契约 `approval=required` → 进入 `waiting_for_approval`（不是错误）。
7. **撤销新鲜度**：若本地缓存无法证明 Grant 未撤销、且操作风险高（`effects ∈ {external, destructive}`）→ 必须在线复核或拒绝（`permission.revoked` / 要求在线）。M1 只定义规则，实现在 M2/M3。

### 5.1 子调用衰减

- 子调用的 `principal` 可以是 `provider_instance` / `workflow_instance`，其范围必须 ⊆ 父调用的**剩余**范围。
- 提权尝试 → `permission.scope_exceeded`，并在审计里记录父/子范围差异。
- 转授权链必须保留完整 `delegationChain`；原授予方撤销任一跳 → 整链失效。

## 6. 撤销

- 撤销是**立即**语义：执行节点获知后必须拒绝后续调用（`permission.revoked`），包括已经在 `scheduled` 但未开始的调用。
- 已在进行中的调用：宿主 SHOULD 请求取消；不得声称"已撤销的副作用被回滚"。
- 撤销**不复活**：重新授权必须产生**新的 grantId**，旧记录永久保留为审计事实。
- 设备证书吊销与会话失效视同撤销（M3）。

## 7. 审计

每次授权判定都必须留下可追溯记录（不落原文）：

```text
who(principal + onBehalfOf) · when · which capability@major · which resource pattern matched
· which grantId · decision(allow/deny) · denyReason · binding(provider) · inputDigest
```

- 用户必须能查询"谁在什么时候用了什么能力"并撤销对应 Grant。
- 审计里不得出现输入原文、绝对路径全集、凭据；用摘要与模式代替。

## 8. M1 未决（M2/M3 定）

- Grant 的存储与查询接口（`GetGrants` 之类）属于账户/本地存储设计，不在本规范。
- 离线窗口与"必要可用性"配额（07 的额度机制）留给 M3。
- 组织角色（RBAC）叠加在本模型之上，不引入第二套判定算法。
