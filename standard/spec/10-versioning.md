# 10 · 版本与兼容规则

## 1. 三条版本轴

| 轴 | 载体 | 形态 | 语义 |
| --- | --- | --- | --- |
| **Standard** | `standard/VERSION.json` | SemVer（`1.0.0-draft.1`） | 本目录规范的版本：类型系统、编码、调用语义、错误模型 |
| **Protocol** | 每帧的 `protocol` 字段 | 整数（当前 `1`） | 传输帧的语法与字段集合 |
| **Contract** | 能力标识与契约文档 | `@major` + 文档内 `minor` | 单个能力的调用维兼容性 |

三者独立：标准升 minor 不代表协议升版；协议升版不代表任何能力契约要改。

另有两条**不是版本、但常被误当版本**的东西：

- **Provider 版本**（SemVer）：实现包的版本，可以被单独升级，只要仍实现同一 `contractDigest`。
- **契约摘要**（`sha256:`）：内容寻址的"这一版"，用于绑定锁定。同一个 `@major.minor` 只要文档改了一个字，摘要就变。

## 2. 契约兼容性规则

### 2.1 必需（在同一 `@major` 内）

| 变更 | 允许？ | 说明 |
| --- | --- | --- |
| 新增 **optional** 字段到 `open` 对象 | ✅ minor | 旧实现忽略未知字段 |
| 新增 **optional** 字段到 `closed` 载荷 | ❌ | 旧实现会拒绝 → 必须升 major |
| 新增必填字段 | ❌ | 直接破坏旧请求/响应 |
| 删除字段 | ❌ | 破坏旧实现 |
| 重命名字段 | ❌ | 等价于删 + 增 |
| 改变字段类型（含放宽/收紧约束） | ❌ | 值域变化即语义变化 |
| 放宽约束（如 `maxLength` 64→128） | ❌ | 旧实现会拒绝新值，行为不一致 |
| 收紧约束 | ❌ | 旧实现会接受新实现拒绝的值 |
| 新增 enum 值 | ✅ minor | 旧实现见到未知值会拒绝；因此**只在调用方可控的枚举上安全**，响应枚举新增需评估 |
| 删除/改名 enum 值 | ❌ | major |
| 新增 union 变体 | ✅ minor（若旧实现能忽略未知变体） | 否则 major；判定标准：旧的请求端能否安全忽略 |
| 宿主层新增错误码（`<layer>.<name>`） | ✅ minor | 调用方必须容忍未声明的宿主层码 |
| 契约 `errors` 增加新码 | ❌ | 可声明集合固定为 `invalid_argument`/`execution_failed`（`spec/04 §4`） |
| 删除 / 改名任何错误码 | ❌ | major；码的语义永不复用 |
| 修改 `semantics`（含默认值） | ❌ | 这是行为变化，必须 major |
| 修改 `summary`/`description` | ✅ | 但摘要会变，见 §2.3 |
| 新增 `types` 命名类型（未被引用） | ✅ minor | 悬空类型不允许，必须被引用 |
| 新增 `permissions` | ❌ | 授权面变化，必须 major |
| 修改 `resources` 的 `ttlMs` 下调 | ❌ | 削弱承诺 |

### 2.2 判定口径

"兼容"的定义是：**旧实现遇到新对端时，仍然产生与旧规范一致的判定**（接受/拒绝与错误码一致），而不是"不崩溃"。

### 2.3 摘要与措辞

- 任何文档变更都会改变 `contractDigest`。
- 纯措辞变更（不改类型、不改语义、不改样例语义）允许**不升 minor**，但所有 Provider 必须重新声明新摘要；旧摘要的实现视为 `contract_mismatch`。
- 因此**建议**把措辞修订与类型变更分开提交，避免"看不出为什么要重新发版"。

## 3. 主版本升级（major）

触发任何 §2.1 的 ❌ 项。升级要求：

1. 新契约使用新的 `@<major+1>`，**旧版本不删除**，标记 `status: deprecated`。
2. 至少保留一个完整发布周期；`removed` 后才能从能力目录消失。
3. 新旧版本可以在同一 Node 上共存；调用方显式选择主版本，宿主不得"自动挑最新的"。
4. 迁移说明写进契约 `description` 或发布说明（M6 由门户承载）。

## 4. 协议版本协商

- 每帧必须带 `protocol`。宿主不认识 → `protocol.version_unsupported`，并关闭该连接（不猜）。
- ready 帧必须声明：`{"event":"ready","protocol":1,"standardVersion":"1.0.0-draft.1","nodeVersion":"…","instanceId":"…","capabilities":N}`。
- 标准版本不匹配时的行为：
  - 宿主比契约**旧** → 拒绝加载该契约/manifest（`version_not_supported`，`details.standardVersion`）。
  - 宿主比契约**新**但同 major → 正常加载（标准 minor 只增不删）。
- 协议主版本变更只允许在 Standard 主版本变更时发生。

## 5. 绑定策略（Pinned / Compatible / Dynamic）

工作流保存的是**选择策略**，每次运行锁定的才是**实际绑定**（`08 §5`）。

| 策略 | 锁定什么 | 允许替换 | 适用 |
| --- | --- | --- | --- |
| `pinned` | 契约摘要 + Node + Provider id/版本 + 包摘要 | 全部不允许 | 财务、不可逆操作 |
| `compatible`（默认） | 契约 `@major` + 已批准的 Provider 集合 | 允许在同 major 内替换实现或升级 Provider | 常规能力 |
| `dynamic` | 仅约束（隐私、费用、平台、能力语义） | 每次运行按候选排序选 | 推理类、可重跑任务 |

规则：

1. 每次运行都必须记录实际绑定（`spec/06 §4` 的 `binding`）；审计可比对"策略允许"与"实际选中"。
2. `pinned` 找不到原绑定时 → `capability_unavailable`（`details.reason="binding_unavailable"`）；**不得**静默换实现。
3. `compatible` 替换时必须核验 `contractDigest` 属于已批准集合；不属于 → `needs_rebind`（以 `capability_unavailable` + `details.reason="needs_rebind"` 表达）。
4. 策略允许重新选择，**不等于**允许重放结果未知的操作（`spec/06 §5.3`）。

## 6. 弃用与移除

```text
draft → stable → deprecated → removed
```

| 状态 | 含义 | 能力目录可见 | 可调用 |
| --- | --- | --- | --- |
| `draft` | 语义未冻结，调用方需显式接受 | 是（标记） | 是（需 `experimental`） |
| `stable` | 受 §2 规则保护 | 是 | 是 |
| `deprecated` | 计划移除，必须给出 `replacedBy` | 是（标记） | 是（告警） |
| `removed` | 不再提供 | 否 | 否（`capability_unavailable`） |

- `deprecated` 必须至少跨一个发布周期才可 `removed`；期间不得再改语义。
- 被移除的能力，其**错误码不复用**给别的含义。

## 7. 标准自身的演进

- `standard.major`：类型构造、编码规则、调用状态机语义的破坏性变更。
- `standard.minor`：新增可选字段到 `open` 对象、**新增宿主层错误码**、新增 `details` 已知键与规范 `reason`、澄清措辞。
- `standard.patch`：纯勘误（不改变任何判定）。
- 每个 `standard` 版本必须附带对应的一致性套件版本；套件用例的 `expect` 不得在 minor 内被改为相反结论（否则等于偷偷改语义）。

## 8. "不兼容版本"在 M1 验收里的三个可观测判定

| 场景 | 期望判定 |
| --- | --- |
| 请求 `kitx.example.greet@2`，实现只有 `@1` | `version_not_supported`（退出码 4） |
| 请求携带的 `expectedContractDigest` 与实现不符 | `contract_mismatch`（退出码 4） |
| 契约文档使用保留类型（`Stream<T>`） | `version_not_supported`（`details.reason="stream_not_supported"`） |

这三条在 `conformance/cases/incompatible-*` 里有对应样例，三语言必须给出一致结论。
