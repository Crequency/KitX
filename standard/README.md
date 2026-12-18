# KitX Standard · 跨语言契约基线

> 状态：**M1 草案（`1.0.0-draft.1`）**，可被 Rust / C# / Dart 直接实施，尚未冻结。
> 维护：M1 模块 `m1-standard-core`。上一阶段的临时契约见 `examples/hello-kitx/contract/manifests/`，本目录是它们的正式替代。

本目录是 KitX 的**唯一契约事实源**。运行时、客户端、SDK、绑定生成器、AI Tool Schema、蓝图引脚与一致性测试都必须从这里的机器可读文件派生；任何语言实现都不得另行定义类型、错误码或调用语义。

## 1. 结论先行

| 问题 | 结论 |
| --- | --- |
| 用什么 IDL | **JSON Schema 2020-12 的受限子集**（下称 **KTM**，KitX Type Model），其类型表达式由 `schemas/kitx-type.schema.json` 定义 |
| 线格式 | **规范 JSON（UTF-8）**；摘要用 **RFC 8785 (JCS)** 规范化后再取 SHA-256 |
| 为什么不是 Protobuf / WIT | 见 [ADR-0001](decisions/ADR-0001-idl-and-encoding.md)：现有 NDJSON 线、AI Tool Schema 派生、三语言免工具链、proto3 无必填/空值语义、WIT 无 C#/Dart 一等绑定 |
| 契约主版本 | 能力标识 `kitx.<vendor>.<name>[.<sub>]@<major>`；`@1` 与构建版本无关 |
| 错误码 | 契约层为扁平 snake_case（M0 七码是其子集），非契约层用 `<layer>.<name>` |
| 未知字段 | **信封开、载荷关**：信封类对象忽略未知字段，能力请求/响应默认拒绝未知字段 |

## 2. 目录地图

```text
standard/
  README.md                     本文件：入口、路线、消费方式
  VERSION.json                  标准自身的版本三元与状态
  decisions/
    ADR-0001-idl-and-encoding.md   IDL 选型评估与决定（必读）
  spec/                         规范正文（MUST / SHOULD / MAY 用 RFC 2119 语义）
    01-conventions.md           术语、标识符、命名、保留字
    02-type-system.md           KTM 类型系统与各语言映射
    03-json-encoding.md         JSON 编码、规范化、摘要、未知字段
    04-capability-contract.md   Capability Contract 文档结构
    05-provider-manifest.md     Provider Manifest 与绑定声明
    06-invocation.md            调用状态机、幂等、取消、截止与预算
    07-error-model.md           统一错误模型与退出码
    08-resource-ref.md          ResourceRef、租约与生命周期
    09-principal-and-grant.md   Principal、Grant、有效范围判定
    10-versioning.md            版本与兼容规则
    11-binding-generation.md    绑定/AI Schema 生成规范
    12-conformance.md           一致性测试套件与适配器协议
  definitions/
    kitx-types.json             抽象类型表 + 每语言映射表（生成器输入）
  schemas/                     机器可读 schema（JSON Schema 2020-12）
    kitx-type.schema.json       KTM 类型表达式的元 schema
    capability-contract.schema.json
    provider-manifest.schema.json
    invocation.schema.json      调用信封 + 结果信封 + 事件
    error.schema.json           错误对象
    resource-ref.schema.json
    principal-grant.schema.json
    conformance-case.schema.json
  samples/                      合法样例（会被 schema 与一致性套件引用）
    README.md                   样例索引（含 M4 场景契约与模拟 Provider）
    contracts/  providers/  invocations/  resources/  security/  scenarios/
  conformance/                  跨语言判定套件
    README.md  runner-contract.md  cases/
```

## 3. 怎么用（给语言模块）

1. **读** `spec/02`、`spec/03`、`spec/06`、`spec/07` —— 这四份决定实现形态。
2. **生成**类型与编解码：输入是 `definitions/kitx-types.json` + `samples/contracts/*.json`，输出是目标语言类型、编解码器、校验器、AI Tool Schema。规则见 `spec/11`。
3. **校验**自己的实现：跑 `conformance/` 同一组用例，逐条与 `expect` 比对；三语言结果必须一致（见 `spec/12`）。
4. **禁止**：手写第二份类型定义；在语言侧改写错误码字符串；在契约外自定义调用语义。

校验 schemas 时的约定：各 schema 用 `$id` 互相引用（如 `capability-contract.schema.json` → `kitx-type.schema.json`）。实现必须先按 `$id` 预注册 `schemas/*.schema.json` 再解析，**不得**访问网络取 schema。当前 `$id` 前缀为 `https://kitx.dev/standard/draft/`。

## 4. 覆盖的 M1 交付物

| roadmap M1 交付物 | 落点 |
| --- | --- |
| 类型系统与 IDL | `spec/02`、`spec/03`、`definitions/kitx-types.json`、`schemas/kitx-type.schema.json`、ADR-0001 |
| Capability Contract | `spec/04`、`schemas/capability-contract.schema.json`、`samples/contracts/` |
| Provider Manifest | `spec/05`、`schemas/provider-manifest.schema.json`、`samples/providers/` |
| Invocation（状态/错误/幂等/取消） | `spec/06`、`schemas/invocation.schema.json`、`samples/invocations/` |
| ResourceRef | `spec/08`、`schemas/resource-ref.schema.json`、`samples/resources/` |
| Principal 与 Grant | `spec/09`、`schemas/principal-grant.schema.json`、`samples/security/` |
| 统一错误模型 | `spec/07`、`schemas/error.schema.json` |
| 版本兼容规则 | `spec/10` |
| 绑定生成方案 | `spec/11` |
| 一致性测试样例 | `spec/12`、`conformance/` |

## 5. 变更流程

- 任何语义变更先改 `spec/`，再改 `schemas/` 与 `samples/`，最后改 `conformance/cases/`，四者必须在同一个变更里一致。
- 破坏性变更升 `VERSION.json` 的 `standard.major`；新增可选能力升 minor；措辞澄清升 patch。
- 每次变更必须让 `conformance/` 的既有用例结论保持不变，除非用例本身被显式修订并记录原因。
- 公共结论最终整理进 `KitX-Docs/pandecta`；本目录只放可执行的规范与样例。

## 6. 与 M0 临时实现的关系

| M0 临时物 | M1 正式物 | 处置 |
| --- | --- | --- |
| `examples/hello-kitx/contract/manifests/kitx.example.greet.contract.json` | `samples/contracts/kitx.example.greet@1.contract.json` | 语义保持（`{name}→{message}`），形状换成正式契约 |
| `.../provider-manifest.json` | `samples/providers/kitx.example.hello-kitx.provider.json` | 换成正式 manifest |
| `.../invocation-envelope.json` | `spec/06` + `schemas/invocation.schema.json` | 扁平限制取消（支持嵌套/数组/字符串化大整数） |
| `.../error-codes.json` | `spec/07` | 七码保留为契约层子集，新增层与码 |
| 扁平 JSON 编解码器（`contract/src/wire.rs`） | `spec/03` 的规范编解码 | M2 起由生成器产物替换 |

替换在 M2 进行；M1 只落规范，不改 `runtime/`、`clients/`、`examples/`。
