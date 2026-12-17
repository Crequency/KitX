# 02 · 类型系统（KTM）

KTM 是 KitX 的类型系统，也是所有绑定的唯一来源。它的实例是一段 JSON（类型表达式），由 `schemas/kitx-type.schema.json` 校验；抽象类型表与各语言映射在 `definitions/kitx-types.json`。

## 1. 总则

1. 类型集合是**封闭**的。新增类型构造或基本类型 = 升 `standard.major`（`spec/10`）。
2. 每个类型表达式必须有 `kind` 字段；未知 `kind` 必须被拒绝（不得回退为 `json`）。
3. 类型表达式是纯声明、无副作用；不得携带实现提示（实现提示放 manifest）。
4. 所有“可选”必须是显式 `optional` 包装，**不得**靠"字段缺失 + 实现自行解释"。
5. 线形状由类型唯一决定：同一类型在不同语言、不同传输上必须产生同一 JSON 形状。

## 2. 基本类型

| `kind` = `primitive` 的 `name` | 线形状（JSON） | 取值与规范形式 | Rust | C# | Dart |
| --- | --- | --- | --- | --- | --- |
| `Bool` | `true` / `false` | 仅这两个字面量 | `bool` | `bool` | `bool` |
| `Int32` | JSON 整数 | `-2147483648..=2147483647`；禁指数、禁 `.0`、禁字符串 | `i32` | `int` | `int` |
| `Int64` | **JSON 字符串** | 规范十进制：可选 `-`、无 `+`、无前导零（`"0"` 除外）、无 `-0`、禁指数/小数点 | `i64` | `long` | `int` |
| `UInt32` | JSON 整数 | `0..=4294967295` | `u32` | `uint` | `int` |
| `UInt64` | **JSON 字符串** | 规范十进制，`0..=18446744073709551615` | `u64` | `ulong` | **`BigInt`** |
| `Float32` | JSON 数字 | 有限值；禁 `NaN`/`Inf`/`-0`；允许指数（`1e-7`）；必须能经 binary32 无损往返 | `f32` | `float` | `double` |
| `Float64` | JSON 数字 | 同上，经 binary64 | `f64` | `double` | `double` |
| `Decimal` | **JSON 字符串** | 定点十进制，见 §3；禁指数、禁前导零、禁 `-0` | `String` + 语义包装 | `string` + `decimal`/`BigDecimal` | `String` + 语义包装 |
| `String` | JSON 字符串 | UTF-8，长度以 **Unicode 标量值** 计（不是字节、不是 UTF-16 单元） | `String` | `string` | `String` |
| `Bytes` | JSON 字符串 | 标准 base64（含 `=` 填充），无空白、无换行；空字节 = `""` | `Vec<u8>` | `byte[]` | `Uint8List` |
| `DateTime` | JSON 字符串 | RFC 3339 UTC，见 §4 | 语义包装（纳秒） | `DateTimeOffset` | `DateTime`（微秒，见 §4.3） |
| `Duration` | JSON 对象 | `{"seconds":"<Int64>","nanos":<Int32 -999999999..999999999>}`；符号规则见 §4.2 | `KitxDuration`（i64 秒 + i32 纳秒） | `TimeSpan` | `Duration`（微秒） |
| `Uuid` | JSON 字符串 | 小写带连字符 `8-4-4-4-12`；全零允许 | `Uuid` 语义包装 | `Guid` | `String` |
| `Url` | JSON 字符串 | 绝对 URI；scheme 必须在 `constraints.schemes` 内（默认 `["https"]`）；规范化见 §5 | `String` 语义包装 | `Uri` | `Uri` |
| `FsPath` | JSON 字符串 | `scope: "kitx-fs"`（默认）以 `kitx-fs://` 开头；`scope: "host"` 为绝对 OS 路径并使用 `/` 归一 | `String` 语义包装 | `string` | `String` |
| `Json` | 任意 JSON 值 | **受限逃逸舱**：只允许出现在 `ext` 字段与 manifest 元数据；载荷语义不得依赖其内容 | `JsonValue` | `JsonElement` | `Object?` |

“语义包装”指：绑定必须暴露一个专用类型（newtype / 带 `FromStr` 校验），不得裸奔成 `String`，以免调用方绕过校验。允许它有 `Into<String>` / `ToString`。

### 2.1 为什么 Int64 / UInt64 / Decimal 走字符串

- IEEE 754 双精度只能精确表示到 2^53，JS/JSON 生态（含 AI 工具链、网页调试器）普遍用 double 解析 JSON 数字，`9007199254740993` 会静默变形。
- 契约要求"同一份输入在任何语言里得到同一判定"，静默失真不可接受；字符串让"是否合法"变成显式校验而不是"运气"。
- 代价是编码侧多一次格式化。M0 的 `JsonValue` 已明确拒绝浮点与指数，本规则是它的直接延续。

### 2.2 数值边界

- 解码时必须先做**字面量形态检查**（是否整数形态 / 是否规范十进制），再做**范围检查**。两者错误原因不同，且顺序不可交换（`spec/03 §7` 阶段 3 → 6）：形态错 → `type_mismatch`（Int64/UInt64 写成数字则固定为 `int64_must_be_string`）；超范围 → `out_of_range`。
- 编码器不得输出 `+1`、`01`、`1.`、`.5`、`1e3`（整数位）。
- 负零：`-0`、`-0.0`、`"-0"` 一律拒绝。
- `Float32` 的编码必须输出能**精确还原到同一 binary32 位型**的最短十进制；解码器必须按 binary32 舍入，不得先按 binary64 解析再比较（否则 0.1 的往返会不一致）。

## 3. Decimal 规范形式

```text
decimal   := '-'? int '.' frac | '-'? int
int       := '0' | [1-9][0-9]*
frac      := [0-9]+
```

附加约束（由 `constraints` 给出，缺省即"任意 scale"）：

| 约束 | 含义 | 规范形式要求 |
| --- | --- | --- |
| `scale` | 小数位数，0..18 | 若声明，则**必须**恰好这么多位（`"12"` 对 `scale=2` 必须写成 `"12.00"`） |
| `precision` | 有效数字上限，1..38 | 超出必须拒绝 |
| `minimum` / `maximum` | 十进制字符串边界，含端点 | 比较用十进制数值比较，不得转 float |
| `multipleOf` | 十进制步长 | 用整数缩放后取模，不得用浮点余数 |

未声明 `scale` 时，编码器必须输出**无多余尾随零**的形式（`"1.50"` → `"1.5"`，`"1.000"` → `"1"`）；这使同一数值只有一个规范表示。

## 4. DateTime 与 Duration

### 4.1 DateTime 线形状

```text
YYYY-MM-DD 'T' HH:MM:SS ('.' 1*9DIGIT)? 'Z'
```

- 必须是 UTC（`Z`）。`+08:00` 这类偏移必须被**拒绝**，不是"转换后接受"——避免同一时刻出现两种线形状。
- 小数秒仅允许 0、1–9 位；规范形式只使用 0/3/6/9 位，且不写全零小数（`"…T00:00:00.000Z"` 必须写成 `"…T00:00:00Z"`）。
- 秒必须是 `00..=59`（不表达闰秒；闰秒按所在整秒处理）。
- 年份范围 `0001..=9999`。
- 精度：默认粒度 `ms`；契约需要微秒/纳秒时必须在 `constraints.granularity` 声明 `ms|us|ns`，超精度输入必须被拒绝（不得截断后接受）。

### 4.2 Duration 线形状

```json
{ "seconds": "-3", "nanos": -500000000 }
```

- `seconds` 是 `Int64` 规范十进制字符串；`nanos` 是 **`Int32` 有符号 JSON 整数**，取值 `[-999999999, 999999999]`。
- **符号规则（MUST）**：`|nanos| < 1e9`，且 `nanos == 0 || sign(nanos) == sign(seconds)`。
  - `nanos = 0` 与任何 `seconds` 组合都合法（整秒、零时长都走这条）。
  - `seconds = 0` 时 `nanos` 可正、可负、可为 0（`{"seconds":"0","nanos":-500000000}` 是 -0.5s，`{"seconds":"0","nanos":0}` 是零时长）。
  - `seconds != 0` 且 `nanos != 0` 时必须同号：`-3.5s` 只能是 `{"seconds":"-3","nanos":-500000000}`，`{"seconds":"-3","nanos":500000000}` 与 `{"seconds":"-4","nanos":500000000}` 都必须拒绝。
- 不得出现 `-0`：`nanos` 为 0 时只能写 `0`；解码阶段遇到 JSON 文本 `-0` 一律拒绝（`invalid_argument`，`details.reason="negative_zero"`）。
- `nanos` 必须是 JSON 整数：`0`、`-500000000` 合法；`0.5`、`5e8`、`"-500000000"` 必须拒绝（`invalid_argument`，`details.reason="type_mismatch"` 或 `"duration_sign_mismatch"`，判定顺序见 §4.2.2）。
- 不用 ISO 8601 文本（`P1DT2H`）：月份/年份在 ISO 里是近似值，跨语言解析会分歧。

### 4.2.1 为什么 nanos 必须有符号

一旦规定"非零 nanos 与 seconds 同号"，负时长就只有唯一表示；若 `nanos` 是无符号的，`-3.5s` 会同时存在 `{"seconds":"-3","nanos":-500000000}` 与 `{"seconds":"-4","nanos":500000000}` 两种写法，判定无法跨语言一致。

这也是 **errata-1** 的根因：M1 初版把它写成 `UInt32 0..999999999` 却又要求同号，自相矛盾；三份材料（`spec/02`、`definitions/kitx-types.json`、`schemas/invocation.schema.json`）对 `nanos` 的有符号性也各说各话。裁决后统一为 **`Int32` 有符号，`[-999999999, 999999999]`**。

**唯一表示的检验**（同一时长只有一种写法）：

| 时长 | 合法写法 | 必须拒绝的写法 |
| --- | --- | --- |
| -3.5s | `{"seconds":"-3","nanos":-500000000}` | `{"seconds":"-4","nanos":500000000}` |
| -0.5s | `{"seconds":"0","nanos":-500000000}` | `{"seconds":"-1","nanos":500000000}` |
| 1s | `{"seconds":"1","nanos":0}` | `{"seconds":"0","nanos":1000000000}`（越界） |
| 0s | `{"seconds":"0","nanos":0}` | `{"seconds":"0","nanos":-0}`（负零文本） |

### 4.2.2 判定顺序

1. 形状：必须是对象，且恰有 `seconds`、`nanos` 两个键（`closed`）。
2. `seconds` 是 Int64 规范十进制字符串；`nanos` 是 JSON 整数且在 `[-999999999, 999999999]` 内。
3. 符号：`|nanos| < 1e9` 且 `nanos == 0 || sign(nanos) == sign(seconds)` → 不符报 `invalid_argument` + `details.reason="duration_sign_mismatch"`。

### 4.3 语言精度差异

| 语言 | 原生类型 | 精度 | 处理规则 |
| --- | --- | --- | --- |
| Rust | `OffsetDateTime` / 自写 | 纳秒 | 直接承载 |
| C# | `DateTimeOffset` | 100ns tick | 纳秒需取整到 tick；契约声明 `ns` 时必须用自定义类型，不得静默丢精度 |
| Dart | `DateTime` | 微秒 | 契约声明 `ns` 时必须用自定义类型；默认 `ms` 粒度下无损 |

**Dart 的 `DateTime` 只有微秒**，这是必须显式处理的跨语言差异，不能靠"应该够用"。

## 5. Url 与 FsPath 规范化

- `Url`：scheme 与 host 小写；保留 punycode 形式；百分号编码的大写十六进制；不写默认端口；不写空 `?` / `#`；路径中的 `.`/`..` 必须已折叠（编码器负责）。
- `FsPath`（host scope）：绝对路径，分隔符统一 `/`（Windows 盘符写成 `C:/`）；不做大小写折叠（是否大小写敏感由目标 OS 决定，且必须在能力文档里说明）。
- 二者都是**字符串语义包装**，不是 `ResourceRef`：路径表示"现在在哪"，引用表示"哪一版"（`spec/08`）。

## 6. 复合构造

### 6.1 Record

```json
{ "kind": "record", "closed": true, "description": "...",
  "fields": [ { "name": "name", "type": { "kind": "primitive", "name": "String" },
                "required": true, "description": "被问候的姓名" } ] }
```

- `fields` 顺序在文档里有意义（用于文档与 UI 展示），**线上顺序无意义**（按 `spec/03` 规范化后排序）。
- `closed` 缺省为 `true`：解码必须**拒绝**未声明的字段（`invalid_argument`，`details.reason = "unknown_field"`）。
- `open: true` 时解码必须忽略未知字段，但编码器不得凭空写入未知字段。
- `required` **必须显式给出**（不得依赖缺省），避免"这个字段到底是不是必填"看实现。
- `required: true` 的字段缺失 → 拒绝；`required: false` 且缺失 → 视为"不存在"，**不是 null**。
- `default` 只允许用于文档与生成器的便捷取值（如 `defaultValue` 常量）；**解码器不得自动填充**，线上必须是显式值或缺失。
- 一个 record 最多 256 个字段；嵌套深度上限 32（`spec/03 §8`）。

### 6.2 Enum

```json
{ "kind": "enum", "values": ["ok", "degraded", "failed"] }
```

- 线形状是字符串，取值为 `values` 之一，逐字比较。
- 未知取值必须被拒绝（不是"归到默认项"）。
- 枚举**只增不改**：新增值属于 minor；删除或改名属于 major（`spec/10`）。
- 不得用整数枚举：整数枚举与"这个数字代表什么"的映射会成为第二份事实源。

### 6.3 Union（判别联合）

```json
{ "kind": "union", "tag": "kind",
  "variants": [
    { "tag": "image", "type": { "kind": "ref", "name": "ImageResult" } },
    { "tag": "text",  "type": { "kind": "ref", "name": "TextResult" } } ] }
```

- 变体类型**必须是 record**（或 `optional` 包裹的 record），以便展开。
- 线形状：变体 record 的字段**平铺**，外加标签字段 `tag`（默认 `kind`，值取 `variants[].tag`）。不写成 `{"kind":"image","value":{...}}` 的嵌套形式 —— 嵌套会让 AI Tool Schema 与蓝图引脚多一层无用包装。
- 标签缺失、标签不在变体集、或出现其它变体的专属字段 → 拒绝。
- 标签字段名在整份契约里必须唯一，不得与任何变体字段重名。

### 6.4 List / Map

```json
{ "kind": "list", "items": { "kind": "primitive", "name": "String" }, "constraints": { "maxItems": 64 } }
{ "kind": "map",  "values": { "kind": "ref", "name": "Entry" }, "constraints": { "maxEntries": 256 } }
```

- `List<T>`：JSON 数组，保序，允许重复；`maxItems` 缺省 4096。
- `Map<K,V>`：JSON 对象，**键只能是 `String`**（M1 不支持非字符串键；需要时用 `List<Entry>` 显式建模，避免"Map 的键在 JSON 里被字符串化"的语义漂移）；值按 `values` 校验；键必须匹配 `^[A-Za-z0-9_.:@-]{1,128}$`；`maxEntries` 缺省 1024。
- 空集合编码为 `[]` / `{}`，不得省略。

### 6.5 Optional

```json
{ "kind": "optional", "inner": { "kind": "primitive", "name": "DateTime" } }
```

- 语义是"可以缺席"。**JSON `null` 不是合法取值**：出现 `null` 必须拒绝（`invalid_argument`，`details.reason = "null_not_allowed"`）。
- 若需要表达"存在但为空"，用显式的 record 或 enum（例如 `{"kind":"empty"}`），不要用 null 或空串兼作两种含义。

### 6.6 ResourceRef

```json
{ "kind": "resourceRef", "constraints": { "mediaType": "image/png", "immutable": true } }
```

- 糖：等价于 `ref: kitx.core.ResourceRef` 加上对 `mediaType`/`immutable` 的附加约束。
- 结构定义见 `spec/08`；`constraints.mediaType` 支持精确值或 `image/*` 形式的前缀；
  `constraints.digestRequired` 缺省 `true`。
- `ResourceRef` 永远指向**某个版本**，不得省略 `revision` 与 `digest`（异步交接场景）。

### 6.7 Ref（命名类型）

```json
{ "kind": "ref", "name": "kitx.example.greet.Request" }
```

- 命名类型在契约文档的 `types` 表里定义（`spec/04 §3`），或引用 `kitx.core.*` 内建类型。
- 解析顺序：契约 `types` → `definitions/kitx-types.json` 的 `core` 表 → 失败即拒绝（不得回退成 `Json`）。
- 命名类型之间不得形成循环引用（除经 `ResourceRef` 或 `optional` 的间接自引用，且深度受 `spec/03 §8` 限制）。

### 6.8 Json（逃逸舱）

- 只允许出现在：`ext` 字段、manifest 的 `metadata`、`details` 里的自由字段。
- 违反时定义校验必须拒绝（`invalid_argument`，`details.reason = "json_not_allowed"`）。

## 7. 保留类型（M1 不实现）

| 名称 | 计划 | 规则 |
| --- | --- | --- |
| `Result<T,E>` | 不需要：错误走 `spec/07` 的带外通道 | 出现即 `version_not_supported`，`details.reason="result_not_supported"` |
| `Stream<T>` | M3+ 事件/流（`08 §3`） | 出现即 `version_not_supported`，`details.reason="stream_not_supported"` |
| `Handle<T>` | M3+ 长生命周期资源句柄 | 出现即 `version_not_supported`，`details.reason="handle_not_supported"` |

保留类型的存在是为了让后续里程碑**扩展而不破坏**现有实现：今天的解码器对它们报"不支持"是合法行为，而不是崩溃或静默降级。

**判定顺序（MUST）**：保留类型的识别发生在**第 1 阶段**——早于类型表达式的元 schema 校验、早于契约 schema 校验、早于摘要比对（`spec/03 §7.2 1.1`、`§7.3 1`）。原因：`Stream` 这类 `kind` 在元 schema 里没有分支，若先做 schema 校验，实现必然把它报成"格式错误"，与"暂不支持"混淆，三语言就会给出不同码。

**非保留的未知 `kind`**（例如拼错的 `"records"`）是**格式错误**，不是版本问题：`invalid_argument` + `details.reason="unknown_type_kind"`。

## 8. 命名与各语言映射

- **线上**一律 lowerCamelCase 字段名、lower_snake_case 枚举值。
- **绑定**里类型名一律 PascalCase；字段按语言习惯转换：

| 语言 | 字段 | 类型名 |
| --- | --- | --- |
| Rust | `snake_case` + `#[serde(rename_all="camelCase")]` 等价的 canonical 名映射 | PascalCase struct |
| C# | PascalCase 属性 + 显式 `[JsonPropertyName("camelCase")]` | PascalCase class/record |
| Dart | `lowerCamelCase`（线上同名） | PascalCase class |
| TypeScript | 与线上同名 | `type` / `interface` |

- **规范名 = 线上名**。任何语言转换都是单向派生，不得反过来用语言习惯重新定义契约。
- 缩写一律小写处理（`url`、`id`、`uuid`→字段 `uuid`，类型 `Uuid`）；不得写 `URL`/`ID` 这类全大写字段名。

## 9. 尺寸与深度上限（与 `spec/03 §8` 一致）

| 项 | 上限 |
| --- | --- |
| 单帧字节数 | 4 MiB |
| 嵌套深度 | 32 |
| 单个 record 字段数 | 256 |
| 单个 list 元素数 | 4096（可由 `maxItems` 收紧） |
| 单个 map 条目数 | 1024（可由 `maxEntries` 收紧） |
| 单个字符串标量值 | 1 MiB |
| 单个 Bytes 字段解码后 | 2 MiB |

超限必须拒绝（`invalid_argument` / `details.reason = "limit_exceeded"`），不得截断。
