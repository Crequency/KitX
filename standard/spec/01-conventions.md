# 01 · 约定与术语

## 1. 规范用语

采用 RFC 2119：**MUST / MUST NOT / SHOULD / SHOULD NOT / MAY**。中文里分别写作"必须 / 不得 / 应当 / 不应当 / 可以"。凡标 MUST 的条目都有对应的 `conformance/` 用例或可机械检查的规则；标 SHOULD 的条目允许实现偏离，但必须在实现记录里写明理由。

## 2. 术语

| 术语 | 含义 |
| --- | --- |
| **Standard** | 本目录定义的跨语言规范集合（类型、编码、契约、manifest、调用、错误、资源、授权、版本、生成、一致性） |
| **KTM** | KitX Type Model，`spec/02` 定义的类型系统，其类型表达式是 JSON |
| **Capability** | 一个可被调用的功能单元，以 `capability id + 主版本` 唯一标识 |
| **Capability Contract** | 某个 capability 的机器可读契约：输入/输出类型、错误、语义保证 |
| **Provider** | 一组 capability 的实现与分发单位；**ProviderInstance** 是它在某 Node 上的运行实例 |
| **Manifest** | Provider 的机器可读自述：身份、版本、提供的契约与摘要、要求、限制 |
| **Node** | 承载 Kernel 的运行实体（桌面 / 移动 / 无头） |
| **Kernel** | Node 内部的身份、授权、能力目录与路由、Invocation、资源与事件层 |
| **Invocation** | 一次调用及其完整生命周期（状态机见 `spec/06`） |
| **Principal** | 发起或代理一次调用的主体（账户 / 设备 / 本地用户 / Provider 实例 / Workflow 实例 / Agent 会话） |
| **Grant** | 主体对 capability + 资源范围的授权记录（`spec/09`） |
| **ResourceRef** | 指向不可变对象版本的引用（`spec/08`）；二进制不进 JSON |
| **Binding** | 一次运行中锁定的实际实现（契约摘要 + Provider + 版本 + 包摘要） |
| **Standard version** | 本目录规范的版本（`VERSION.json`），与协议版本、契约版本相互独立（`spec/10`） |

## 3. 标识符语法

| 对象 | 语法 | 例 |
| --- | --- | --- |
| Capability id | `^kitx(\.[a-z]([a-z0-9-]*[a-z0-9])?)+$`（至少三段；段内允许连字符，不得以连字符结尾） | `kitx.example.greet`、`kitx.image.resize` |
| Capability 引用 | `<capability id>@<major>`，major 为十进制正整数 | `kitx.example.greet@1` |
| Provider id | 与 Capability id 同一语法 | `kitx.example.hello-kitx` |
| Provider 版本 | SemVer 2.0.0（`MAJOR.MINOR.PATCH[-pre][+meta]`） | `0.1.0-m1` |
| 契约版本 | 只取 `MAJOR`（调用维）+ 文档内 `minor` | `@1` + `"minor": 0` |
| 字段名 | `^[a-z][a-zA-Z0-9]{0,63}$`（lowerCamelCase） | `expiresAt`、`mediaType` |
| 枚举值 / 联合标签 | `^[a-z][a-z0-9_]{0,63}$`（lower_snake_case） | `invalid_argument`、`resource_expired` |
| 错误码（契约层） | 同上 | `invalid_argument` |
| 错误码（非契约层） | `^[a-z][a-z0-9]*\.[a-z][a-z0-9_]*$` | `lifecycle.shutdown_timeout` |
| 摘要 | `^sha256:[0-9a-f]{64}$` | `sha256:3f2a…` |
| 调用/资源 ID | 见 `spec/06 §4`、`spec/08 §2`；均为不可解析的不透明串 | `inv-01J…` |

规则：

1. 标识符大小写敏感，**不得**做大小写折叠或重音折叠。
2. 契约层错误码是跨端 wire 常量：客户端必须逐字透传，**不得**改写大小写、加前缀（如 `kernel.`）或换同义词。
3. 新增命名空间（例如新的 `kitx.<vendor>`）不需要改动本规范；新增**类型构造**、**错误层**属于规范变更。

## 4. 文档命名

- 规范正文：`spec/NN-<topic>.md`，`NN` 为两位序号且不复用。
- Schema：`schemas/<artifact>.schema.json`，`$id` 必须是 `https://kitx.dev/standard/<version>/<artifact>.schema.json` 形式（当前版本 `1.0.0-draft.1` 用 `https://kitx.dev/standard/draft/<artifact>.schema.json`）。
- 样例：`samples/<kind>/<name>.json`，文件名必须与其中声明的 id 对应（例如 `kitx.example.greet@1.contract.json`）。
- 一致性用例：`conformance/cases/<kind>-<subject>-<slug>.json`，`kind` ∈ `valid|invalid|incompatible`。

## 5. 单位与时间

- 所有时间点是**绝对时刻**，用 RFC 3339 UTC（见 `spec/02 §2.7`），不携带本地时区信息。
- 所有时长用 `{seconds, nanos}` 结构，不用裸数字（避免秒/毫秒误解）。
- 字节数、条目数一律用无符号十进制；不使用 `KiB` 这类单位字符串进入线格式。
- 百分比、比例用 `Float64` 或 `Decimal` 显式声明，禁止用"0–100 还是 0–1"的约定隐含。

## 6. 保留字与预留位

- `spec/02 §7` 列出了保留但 M1 **不上线**的类型（`Result`、`Stream`、`Handle`）。实现必须在解码时拒绝它们，而不是静默当成 `Json`。
- 字段名 `ext` 在所有 `open` 对象里预留给扩展数据（`spec/03 §5.1`）；名字冲突的契约不得通过审核。
- 以 `kitx.` 开头的 capability 命名空间归内建能力所有（`kitx.core.*`、`kitx.fs.*`、`kitx.screen.*` 等）；第三方必须使用自有 vendor 段。
