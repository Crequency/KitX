# ADR-0001：IDL 与线格式选型

- 状态：**已采纳（M1）**，可在 M7 前用同一份一致性套件复核
- 日期：2026-12-18
- 决策者：M1 `m1-standard-core`；影响 Rust Node、C# 桌面、Dart 移动、SDK、AI Tool Schema、绑定生成器
- 关联：`spec/02`（类型系统）、`spec/03`（编码）、`spec/11`（生成）、`spec/12`（一致性）

## 1. 要解决的问题

M0 已有可跑的 JSON/NDJSON 调用链（Rust Kernel + stdio，C# 桌面 Smoke、Dart 骨架共用 7 个 wire code）。M1 要把它升级成**能跨三种语言实现并互相判定同一组样例**的正式契约。约束来自现状与阶段：

1. **线已经存在**：`kitx-node` 用一行一个 JSON 对象（NDJSON）通信，CLI `--json` 也是 JSON 信封。
2. **三语言必须同权**：Rust / C# / Dart 都要能读同一份定义、生成同构类型、做出相同校验判定；不能"Rust 一等、另两门凑合"。
3. **派生面多**：同一来源要产出语言绑定、编解码、**AI Tool Schema**（模型工具调用直接吃 JSON Schema 形状）、蓝图引脚、测试夹具。
4. **本阶段不装工具链**：不跑 cargo/dotnet/flutter，不引入 protoc / wasm-tools 之类必须安装的代码生成前端。
5. **语义必须写清楚**：必填与缺省、空值、大整数、时间精度、Decimal、未知字段、摘要规范化、版本兼容。

## 2. 候选与评估

评分：✅ 满足，◐ 需额外约定或工具，❌ 不满足。

| 维度 | Protobuf (proto3) | WIT / Component Model | JSON Schema 2020-12 子集（采纳） | TypeScript 类型 | CDDL |
| --- | --- | --- | --- | --- | --- |
| 与现有 NDJSON 线的距离 | ❌ 需换线或双线 | ❌ 无 JSON 编码规范 | ✅ 就是它 | ✅ | ✅ |
| 三语言类型生成 | ✅ 成熟（prost / Grpc.Tools / protoc_plugin） | ❌ C#、Dart 无一等绑定生成 | ◐ 自己写生成器（规则简单、确定） | ❌ 只有 TS 原生 | ◐ 工具稀少 |
| 免工具链（离线/本阶段可实施） | ❌ 需要 protoc + 各语言插件 | ❌ 需要 wasm-tools / cargo-component | ✅ 纯文本 + 自写校验器 | ✅ | ◐ |
| 必填与"字段缺失" | ❌ proto3 无 required；presence 靠 optional/包装类型 | ✅（record 字段必填） | ✅ required 数组 | ◐ `?` 只表示可缺省，不区分 null | ✅ |
| 空值（null） | ❌ 无 null，只能靠 wrapper | ✅ option | ✅ 可显式禁止 null | ◐ | ✅ |
| 大整数精度 | ◐ int64 在 JSON 映射里是 string，但仍可写数字，实现易分歧 | ✅ 定长整型 | ✅ **强制 Int64/UInt64 走字符串** | ❌ number 只有 53 位 | ✅ |
| Decimal | ❌ 无原生（要 string 或第三方） | ◐ 需自定义 | ✅ 字符串定点 + 规范化规则 | ◐ | ◐ |
| 时间/时长精度 | ◐ Timestamp/Duration 有定义，但 JSON 映射是字符串 | ✅ | ✅ 显式 RFC 3339 与 `{seconds,nanos}` | ◐ | ◐ |
| 判别联合（Union） | ◐ oneof，无显式标签且 JSON 映射特殊 | ✅ variant | ✅ 带 `kind` 标签的 oneOf | ✅ | ✅ |
| 未知字段策略可声明 | ❌ 全局忽略，不可按类型声明 | ✅ | ✅ 每个 record 可 `closed`/`open` | ❌ | ◐ |
| AI Tool Schema 派生 | ❌ 需 proto→JSON Schema 转换器，且会丢约束 | ❌ | ✅ 同源直接产出 | ◐ 需 zod 之类 | ❌ |
| 契约文档可自校验 | ◐ descriptor 二进制 | ◐ | ✅ 用 schema 校验 schema 实例 | ❌ | ◐ |
| 多 runtime Provider（.NET/Python/WASM） | ✅ | ❌ 绑死 component model | ✅ | ✅ | ✅ |
| 版本与兼容规则 | ✅ 字段号规则成熟 | ✅ | ◐ 需自定义（本 ADR 与 `spec/10` 补） | ❌ | ◐ |

### 2.1 为什么不选 Protobuf

- **线要换两次**：要么放弃 NDJSON（桌面/CLI/移动全部改二进制），要么维护 JSON 与 proto 双线并保证两者语义一致 —— 后者是最常见的长期漂移源。
- **必填与空值不存在**：proto3 取消了 required，字段无法区分"没传"与"传了默认值"。KitX 的契约语义（`name` 必填、`expiresAt` 可缺省但不可为 null）无法在 proto3 里表达，只能靠文档约定，而文档约定正是本次要消灭的东西。
- **代码生成带着工具链**：protoc 必须安装，Rust 还要额外 prost/tonic 构建依赖。这与"离线可构建、轻量阶段不装工具"直接冲突，也把契约的可用性绑到了 CI 镜像。
- **AI Tool Schema 仍要转译**：模型侧吃 JSON Schema；从 proto 转过去会丢掉 pattern/range/oneOf 标签等约束，工具调用参数校验就和契约不一致了。
- **唯一真正的好处（紧凑、schema 演进规则成熟）在 M1 用不上**：调用是本地 IPC 与局域网，JSON 体积不是瓶颈；字段号演进规则可以按 `spec/10` 用字段名 + 兼容规则达到同等效果。

### 2.2 为什么不选 WIT

- **三语言不同权**：WIT 的组件模型绑定以 Rust、C 为代表；C# 侧依赖实验性的组件化工具链，Dart 没有官方 WIT 绑定生成器。选它等于让移动端先出局，而移动端是 M3/M5 的验收对象。
- **绑死实现形态**：WIT 是"组件接口"，用它会隐含要求所有 Provider 都以 WASM 组件形态存在。而 `04` 明确允许 .NET / Python / WASM 多 runtime，`08` 的 Restricted 只是三种信任等级之一。IDL 不该替运行时选实现形态。
- **没有 JSON 线规范**：WIT 只定义接口形状，不定义字节。我们仍需自己定一套 JSON 编码 —— 那就等于在 WIT 之上再叠一套自定义规范，收益为负。
- **工具链依赖**：`wasm-tools`、`cargo-component` 本阶段不能装，也无法在三语言侧验证。
- 保留观察：若 M4 之后 Provider 统一以组件形态分发，可再评估 WIT 作为**实现层**接口（而非对外契约）。

### 2.3 为什么不选 TypeScript / CDDL / 自定义 DSL

- **TypeScript 类型**：只对 TS 生态原生；`number` 无法表达 Int64/Decimal；没有独立的契约文档形态；引入 Node 成为生成链的硬依赖。
- **CDDL**：表达力不错、JSON 映射自然，但工具生态稀少，C#/Dart 侧没有可靠生成器，最终仍要自写解析器 —— 不如直接把定义写成 JSON（无需写解析器）。
- **自定义 DSL**：解析器、错误报告、编辑器支持、版本兼容全要自建，且必然出现"DSL 规范与实现不一致"。这是旧工程跨语言漂移的同款问题。

## 3. 决定

1. **契约源 = KTM（KitX Type Model）**：JSON Schema 2020-12 的一个**封闭子集**，实例形态为 JSON。类型表达式的元 schema 是 `schemas/kitx-type.schema.json`；抽象类型表与各语言映射在 `definitions/kitx-types.json`。
2. **线格式 = 规范 JSON（UTF-8，无 BOM）**，沿用 NDJSON 的一行一对象帧，帧语义升级为 `spec/06`。
3. **摘要 = SHA-256 over RFC 8785 (JCS) 规范化字节**，前缀 `sha256:`。契约摘要用于绑定锁定（`spec/05`、`spec/10`）。
4. **未知字段策略按对象声明**：信封开（忽略未知），能力载荷关（拒绝未知）。理由见 `spec/03 §5`。
5. **数值编码显式化**：Int32/UInt32 走 JSON 整数；**Int64/UInt64/Decimal 走字符串**；Float 走 JSON number 且禁 NaN/Inf/-0；禁止指数形式与 `.0`。
6. **不使用二进制编码**（CBOR/MessagePack/protobuf）作为 M1 线格式；留作 `transport` profile 的后续扩展位，不进入契约层。

## 4. 代价与缓解

| 代价 | 缓解 |
| --- | --- |
| 没有现成生成器，要自写 | 生成规则简单且封闭（子集只有 12 种类型构造）；先由本目录样例 + `spec/11` 驱动，M2 实现生成器；一致性套件保证三语言不漂移 |
| JSON 校验器实现分歧（尤其 `oneOf`、`pattern`） | 只允许 2020-12 的一个子集；`pattern` 限定为 ECMA-262 兼容且禁止 `\p{...}`；`oneOf` 只用于判别联合且必须带 `kind` |
| JSON 体积与解析成本 | 本地 IPC 不是瓶颈；大对象走 ResourceRef（`spec/08`），不进 JSON |
| 数字语义容易写错 | 规范里把每类数字的线形状写成 MUST，并提供 `invalid/` 一致性用例；M0 已有"拒绝浮点/指数"的严格实现可复用 |
| 无内建版本演进规则 | `spec/10` 给出与 protobuf 字段规则等价的显式清单（只增可选字段、不改类型、不复用名字） |

## 5. 复核触发条件

出现下列任一情况时重新评估本 ADR（而不是默默打补丁）：

1. 单次调用载荷中位数超过 256 KiB，或 NDJSON 解析占用超过端到端预算的 10%；
2. 出现必须在 M1 类型系统里表达、但 KTM 无法承载的结构（例如 `Stream<T>` 成为必需而不是保留位）；
3. C#/Dart 出现成熟的 WIT 或 Protobuf 双向绑定，且三语言工具链可以离线安装；
4. M3 跨设备链路实测表明 JSON 编码成为瓶颈。

## 6. 不在本 ADR 范围内

- Provider 隔离等级、runtime 选型（见 `08` 与 M2）
- 会话与传输安全（mTLS、证书）——属于 M3
- Workflow IR 的形状 —— 属于 M4，但**必须复用 KTM**
- 包格式（KXP v2）的容器与签名 —— 属于 M2/M6，manifest 语义在 `spec/05`
