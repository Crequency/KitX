# 11 · 绑定生成

同一份 KTM 定义必须产出所有语言与所有消费面的同构产物。**手写第二份类型定义是不允许的**：任何手写都会被下一个字段变更落下来。

## 1. 输入

| 输入 | 位置 | 用途 |
| --- | --- | --- |
| 抽象类型表 | `definitions/kitx-types.json` `core` | 基本类型、语言映射、规范化规则 |
| 类型表达式元 schema | `schemas/kitx-type.schema.json` | 校验契约里的类型表达式 |
| 契约文档 | `samples/contracts/*.json` 与未来的能力目录 | 生成强类型 API |
| 错误码表 | `spec/07 §3–§4`（机器可读副本见 `definitions/kitx-types.json` `errors`） | 生成错误枚举与退出码映射 |
| 标准版本 | `VERSION.json` | 生成物头部标记 |

## 2. 产物

对每个语言 `L` 与每个契约 `C`：

```text
types        C 的请求/响应类型 + 命名类型 + 错误枚举
codec        编码器（KTM 值 → 规范 JSON）+ 解码器（JSON → KTM 值，做全部校验）
validator    值校验（供宿主在调用边界复核）
tool-schema  AI Tool Schema（JSON Schema 子集）
doc          人类可读的参数表（从 description 派生）
fixtures     样例的本地化形式（供单测）
```

命名与目标位置由各语言的 SDK 仓库决定（`sdk/rust`、`sdk/dotnet`、`sdk/dart`），但**生成物必须可重建**。

## 3. 命名映射

| KTM 概念 | Rust | C# | Dart | TypeScript |
| --- | --- | --- | --- | --- |
| 命名类型 `kitx.example.greet.Request` | `GreetRequest`（去 vendor 前缀，保留最后两段） | `GreetRequest` | `GreetRequest` | `GreetRequest` |
| record | `struct` + `impl` 编解码 | `sealed record` / `class` | `final class` | `interface` |
| enum | `enum` + `as_str/from_str` | `enum` + `[JsonStringEnumMemberName]` 等价的显式映射 | `enum` + 字符串编解码 | 字符串联合类型 |
| union | `enum`（每变体带字段） | 抽象基类 + 变体子类 | `sealed class` + 子类 | 判别联合 |
| optional | `Option<T>` | `T?`（引用类型）/ `Nullable<T>` | `T?` | `T \| undefined` |
| list | `Vec<T>` | `IReadOnlyList<T>` | `List<T>` | `T[]` |
| map | `BTreeMap<String, T>`（确定性） | `IReadOnlyDictionary<string,T>` | `Map<String,T>` | `Record<string,T>` |
| ResourceRef | `ResourceRef` | `ResourceRef` | `ResourceRef` | `ResourceRef` |

**类型名冲突**：两个契约有同名末段（如都叫 `Request`）时，生成器必须加契约前缀（`GreetRequest` / `ResizeRequest`）而不是产生两个同名类型。

## 4. 生成器必须保证的行为

1. **确定性**：同一输入产生逐字节相同的输出（不写时间戳、不依赖文件系统遍历顺序、键排序固定）。
2. **幂等**：重复生成不产生 diff。
3. **头注释**：每个生成文件头部必须写入
   ```text
   // 由 kitx-standard 生成，勿手改。
   // standard: 1.0.0-draft.1
   // source: <相对路径> @ sha256:<契约摘要>
   ```
4. **失败即失败**：输入不合法（悬空 `ref`、重复字段名、保留类型）时生成器必须退出非零并指出位置，**不得**跳过或降级为 `Json`。
5. **不猜**：没有声明的字段不生成；不生成"保留未知字段"的兜底字段（除非该对象是 `open` 且有 `ext`）。

## 5. 解码器必须实现的校验（生成物的一部分）

**检查顺序不在这里定义，也不得各语言自行决定**：唯一来源是 `spec/03 §7` 的"解码检查顺序"表（帧层 0.1–0.5、类型层 1.1–7.1、契约文档 1–4）。生成器产出的解码器必须按该表逐阶段实现，并把每项的 `code`/`reason` 写成常量，供一致性套件逐字比对。

生成物至少要覆盖：

1. 帧层的 5 项（`protocol.*`）；
2. 类型层 1.1–1.3（保留类型 / 未知 kind / 类型表达式不合法）；
3. 值层 2.1–7.1（`null` 单独归类、线形状、规范形式、记录结构、枚举/联合、范围、约束、上限）。

两条实现约束：

- **不得重排**：例如先把数值转成 `double` 再判断范围，会让越界值在形态阶段就失真；必须先按 §3 的线形状判定（字符串/整数形态），再做范围比较。
- **`null` 不得被语言的可空类型吞掉**：语言绑定里 `T?` 的"缺省"与 JSON 的 `null` 是两件事；解码入口必须先判断 `null` 并报 `null_not_allowed`，再交给绑定类型。

## 6. AI Tool Schema 映射

| KTM | Tool Schema |
| --- | --- |
| record | `{"type":"object","properties":{…},"required":[…],"additionalProperties":false}` |
| optional | 不进 `required` |
| enum | `{"type":"string","enum":[…]}` |
| union | `{"oneOf":[…],"discriminator":{"propertyName":"kind"}}` 或展开为 `oneOf`；不得嵌套 `value` 层 |
| list/map | `array` / `object` with `additionalProperties` |
| Int64/UInt64/Decimal | `{"type":"string","pattern":"…"}` + description 说明 |
| ResourceRef | `{"type":"object"}` + 各字段；描述里写明"先获取再读取" |
| DateTime | `{"type":"string","format":"date-time"}`（并保留我们的 UTC 约束说明） |

- Tool Schema **只用于模型生成参数**，不能替代服务端校验：宿主仍必须用生成物校验。
- 生成 Tool Schema 时必须保留 `description`，否则模型会瞎猜。

## 7. 版本一致性

- 生成物头部的 `standard` 与 `source` 摘要必须与实际文件一致；CI 应当验证"重新生成无 diff"（M2 接入 Cheese）。
- 升级 `standard` 后必须重新生成全部语言；不允许某语言停在旧版本。

## 8. M1 的交付边界

M1 只交付：本规范、输入（`definitions/`）、样例（`samples/`）、判定套件（`conformance/`）。生成器本身在 M2 实现（Rust 优先，因为它要跑在 CI 与 Cheese 里，且能零依赖）。

生成器的验收标准（M2）：

1. 对 `samples/contracts/` 全量生成成功，确定性可复现。
2. 生成的三语言编解码器全部通过 `conformance/` 套件。
3. 破坏性输入（悬空 ref、重复字段、保留类型）能被拒绝并给出位置。
