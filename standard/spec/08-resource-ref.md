# 08 · ResourceRef 与资源生命周期

**路径表示位置，引用表示版本。** `FsPath` 指向"现在在哪"，`ResourceRef` 指向"哪一版"。二进制不进 JSON；能力接口里传的是结构化 `ResourceRef`，不是裸字符串。

## 1. 结构

```json
{
  "owner": { "account": "acct-…", "device": "dev-…" },
  "fileId": "9f1c2d3e-4b5a-4c6d-8e7f-001122334455",
  "revision": "3",
  "digest": "sha256:6b86b273ff34fce19d6b804eff5a3f5747ada4eaa22f1d49c01e52ddb7875b4b",
  "size": "20480",
  "mediaType": "image/png",
  "immutable": true,
  "uploadedAt": "2026-12-18T00:00:00Z",
  "expiresAt": "2026-12-18T00:10:00Z"
}
```

| 字段 | 必填 | 规则 |
| --- | --- | --- |
| `owner` | 是 | `{account, device}`；owner 是**权限与生命周期策略的责任主体**，不是存储位置 |
| `fileId` | 是 | `Uuid`；在同一 owner 内唯一 |
| `revision` | 是 | `UInt64` 字符串，**从 1 起**递增；同一 `fileId` 的每次不可变发布产生新 revision。`"0"` 非法：schema 只校验十进制串形态，范围由 KTM 的 `minimum: "1"` 判定 → `invalid_argument` / `out_of_range`（`spec/03 §7.2 6.1`） |
| `digest` | 是 | `sha256:<64 hex>`，对**字节内容**计算（不是对 JSON） |
| `size` | 是 | `UInt64` 字符串，字节数；`0` 合法 |
| `mediaType` | 是 | 小写 `type/subtype`，可带 `;charset=` 等参数；禁止空值 |
| `immutable` | 是 | 引用指向的版本是否不可变；缺省 `true` |
| `uploadedAt` | 是 | 发布时刻（`DateTime`，UTC） |
| `expiresAt` | 否 | 绝对过期时刻；缺省表示"到撤销或回收为止" |
| `storage` | 否 | `{"kind":"node"\|"object"\|"disk", "id":…}`，**仅作提示**；不得据此推断可访问性 |

### 1.1 没有 `uri` 字段

设计稿里的 `kitx-tmpfs://<owner>/<fileId>@<revision>` 是**派生表示**，不是 wire 字段：

- 一旦字段里同时有结构化引用和字符串，就会出现"两者不一致听谁的"的问题；
- URI 只用于日志、调试、UI 展示；任何需要它的地方都必须能由 §1 的字段确定性拼出；
- 授权判定**不得**以 URI 字符串为准（`URI 不是授权凭证`）。

派生规则（实现必须一致）：

```text
kitx-tmpfs://<owner.account>/<owner.device>/<fileId>@<revision>
```

## 2. 不可变性

- `immutable=true` 时，同一 `(owner, fileId, revision)` 的字节永不改变；已发出的引用永远指向同一内容。
- owner 若允许修改，每次修改必须发布**新 revision**，旧 revision 保留到过期或回收；已发出的引用不受影响。
- 引用不携带"当前最新版"的语义。需要最新版就重新调用能力拿新引用，不要用不带 revision 的形式。

## 3. 获取与校验（接收方必须做的五件事）

1. 校验 `digest` 与 `size`：取回字节后重算 SHA-256，不符 → `resource.digest_mismatch`。
2. 校验 `expiresAt`：过期 → `resource.expired`。
3. 校验 `mediaType` 是否为契约声明的类型（例如 `image/*`）→ 不符 → `invalid_argument`。
4. 通过会话身份 + Grant 取得读取许可（见 `spec/09`）→ 无许可 → `resource.denied`。
5. 按自己的策略限制大小与内容（不要因为"来自 KitX"就无条件信任内容）。

**URI 与引用都不是授权凭证**：能拼出 URI 不等于能读。

## 4. 生命周期

```text
draft(create/write) → publish(policy) → readable → expired / revoked / collected
```

- **发布是原子的**：发布前对其他人不可见，不会读到半截内容。
- `expiresAt` 是**可用性承诺**，不是安全擦除承诺；擦除是存储层的实现细节。
- 回收（GC）不得回收仍被有效 `Lease` 或 `Pin` 保护的 revision。
- 撤销：owner 可以立即撤销读取权（不是删除内容），之后读取返回 `resource.denied`。

## 5. 租约（Lease）与钉住（Pin）

跨设备交接常出现"引用还有 10 分钟过期，而工作流在等用户选图 30 分钟"。协议提供两个动作（M1 定义语义，M2 实现）：

```json
{ "protocol": 1, "id": "l-1", "method": "resource.lease",
  "params": { "resource": { … }, "ttlMs": 600000, "holder": "wf-01J…" } }
```

响应：

```json
{ "leaseId": "lease-01J…", "resource": { … }, "expiresAt": "2026-12-18T00:20:00Z",
  "renewable": true }
```

```json
{ "protocol": 1, "id": "l-2", "method": "resource.release",
  "params": { "leaseId": "lease-01J…" } }
```

规则：

- `lease` 只能由持有读取权的主体申请；**租约不扩大权限**，只延长可用性并阻止回收。
- 续租不得使 `expiresAt` 超过 owner 的策略上限；不获批准时必须返回失败，让调用方提示"重新取材"，**不得**静默继续用过期引用。
- `release` 幂等；租约过期自动失效。
- `Pin` 是"无限期租约"的特例，只能由 owner 或更高权限主体发起。

## 6. 跨设备传输

- 传输走会话（M3），受同一 Grant 约束；不因为"局域网直连"而放宽。
- 支持按范围读取（range）与流式传输；摘要校验始终针对**完整内容**。
- 传输失败与内容不完整必须映射为 `resource.unavailable` / `resource.digest_mismatch`，不得返回截断内容当作成功。
- 传输字节计入调用的 `budget.maxBytes`（`spec/06 §7.2`）。

## 7. 大小与上限

| 项 | 上限 |
| --- | --- |
| 单次能力调用内引用的资源数 | 64 |
| 单个资源（M1 内联传输） | 2 GiB（超出必须走分块/流，M3） |
| 引用对象自身 JSON 大小 | 4 KiB |
| `mediaType` 长度 | 255 |

超过上限必须拒绝，不得截断。

## 8. 与错误模型的关系

| 情况 | 错误 |
| --- | --- |
| 引用格式合法但对象不存在 | `resource.not_found` |
| 已过 `expiresAt` | `resource.expired` |
| 无读取许可 | `resource.denied` |
| owner/存储暂不可达 | `resource.unavailable`（可重试，带 `retryAfterMs`） |
| 内容与摘要不符 | `resource.digest_mismatch`（可重试一次，通常意味着损坏） |
| `mediaType` 与契约不符 | `invalid_argument` |

## 9. 常见误用（必须拒绝或明确不支持）

- 把二进制塞进 `Bytes` 字段做"大对象传输"——应产出 `ResourceRef`。
- 用 `FsPath` 当版本引用（同一路径的内容会变）。
- 省略 `revision`/`digest` 做异步交接（无法确认拿到哪一版）。
- 把 `expiresAt` 当成"过期后会自动删除"的承诺。
