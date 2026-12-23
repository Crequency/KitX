# 03 · JSON 编码

本规范把 KTM 类型映射到字节。线格式是**规范 JSON**：UTF-8、无 BOM、一行一个 JSON 值（NDJSON 帧）。`kitx-node` 的 stdio 协议、CLI `--json`、未来的本地 IPC 与网络会话共用这一套规则。

## 1. 总则

1. 编码必须输出 UTF-8（无 BOM）。解码必须拒绝 BOM、非法 UTF-8 序列与孤立代理项。
2. 一个帧 = 一个 JSON 值 + `\n`。帧内不得出现裸换行（字符串里的换行必须转义）。帧前后不得有空白。
3. 根值必须是对象（M1 只定义对象根；数组/标量根必须拒绝，`protocol.error`）。
4. 对象键必须唯一。**任何解码**（帧、契约文档、manifest、摘要参与物）遇到重复键都必须拒绝为 `protocol.duplicate_key`（退出码 10）；不得静默取最后一个 —— 那是可观测的漂移源。该判定发生在 JSON 解析阶段，与具体类型无关（`spec/07 §4`）。
5. 编码器**从不**输出非法值：编码前必须按 KTM 校验；校验失败是内部错误（`internal`），不得把半合法内容发上线。
6. 不使用 JSON5/JSONC/注释/尾随逗号。

## 2. 字符串

- 必须转义：`"`、`\`、`U+0000..U+001F`、`U+007F`（DEL，可选但推荐）。
- 可以转义任意 `U+0080` 以上字符（`\uXXXX`）；解码器必须同时接受原字符与 `\u` 形式。
- 代理对：`\uD83D\uDE00` 合法；孤立代理项（`\uD800` 单独出现）必须拒绝。
- **不做 Unicode 规范化**。规范里不存在"先 NFC 再比较"这一步：比较一律按码点逐字（code point exact）。需要 NFC 的能力必须在自己的语义里声明（SHOULD），不得假设协议层做过。
- 长度以 Unicode 标量值计（`spec/02 §2`）；实现不得用 UTF-16 单元数或字节数代替。
- 允许的空白只有 `U+0020`、`U+0009`、`U+000A`、`U+000D`；其它"空白"是普通字符。

## 3. 数字

| 类别 | 必须 |
| --- | --- |
| `Int32`/`UInt32` | 不带小数点、不带指数、不带前导 `+`/前导零 |
| `Int64`/`UInt64`/`Decimal` | **不得**写成 JSON 数字（必须是字符串，见 `spec/02`） |
| `Float32`/`Float64` | 允许 `-`、小数、指数（`e`/`E` 均可，解码器都要接受）；禁止 `NaN`/`Infinity`/`-Infinity` 字面量；禁止 `-0` |
| 任何数字 | 禁止 `01`、`1.`、`.5`、`+1`、`1_000` |

- `Float32` 解码必须按 binary32 舍入后与原文比较是否可还原（一致性套件目前未覆盖该路径，M2 生成器补齐；判定口径见 §7 的第 3 阶段）。
- 极端指数（`1e400`）必须拒绝为 `invalid_argument`（`details.reason="out_of_range"`），不得变成 `Infinity`。

## 4. 规范化（KCJ）与摘要

**KCJ（KitX Canonical JSON）= RFC 8785 (JCS)**，附加以下限制：

1. 文档内不得出现需要指数表示的整数；所有整数字面量必须是纯十进制整数。
2. 不得出现 `NaN`/`Infinity`；`Float32/64` 在**参与摘要的文档**里 SHOULD 避免（当前契约文档没有浮点）。
3. 键排序按 JCS 规则（UTF-16 码元升序）；不允许依赖插入顺序。
4. 无空白；字符串转义按 RFC 8785 §3.2.2.2（`\b \t \n \f \r` 用短转义，其余控制字符用 `\u00xx` 小写十六进制）。

**摘要**：

```text
digest(文档) = "sha256:" || lowercase_hex( SHA-256( UTF8( KCJ(文档去掉自身的 "digest" 字段) ) ) )
```

- 计算摘要时移除文档**顶层**的 `digest` 字段（避免自指）；其余字段一律保留，包括空数组与空对象。
- 契约摘要（`contractDigest`）、manifest 摘要、包摘要使用同一算法。
- 摘要值本身是 `^sha256:[0-9a-f]{64}$` 的字符串，出现在 JSON 里就是普通字符串。

**已知答案**（用于一致性套件）：

```json
{"a":1,"b":"x"}
```

其 KCJ 字节即 `{"a":1,"b":"x"}`（无空白、键已有序）。

已知答案（用于一致性校验收敛）：

```text
输入   : {"message":"Hello, Dynesshely!"}
KCJ    : {"message":"Hello, Dynesshely!"}
SHA-256: sha256:2b58efe8f8a3130bc93593660ef5dbd57aa8bfc9894609331cbf90917d289f7b
```

该值同时出现在 `conformance/cases/valid-digest-known-answer.json`；三语言实现必须算出同一结果。

## 5. 未知字段策略：信封开、载荷关

| 对象类 | `closed` | 语义 |
| --- | --- | --- |
| 调用信封、结果信封、事件、错误对象、manifest、契约文档、能力目录条目 | **open** | 所有者可以新增字段；接收方必须忽略未知字段（并 SHOULD 记入调试日志） |
| 能力请求 / 响应载荷里的 record | **closed**（默认） | 出现未声明字段必须拒绝 |
| 任意 record | 由 `closed` 显式声明 | 缺省 `true` |

理由：

- 信封与 manifest 是"会演进的可扩展容器"，要求旧实现容忍新字段，否则每次加字段都要升 major。
- 能力载荷是"双方共认的数据形状"，容忍未知字段会让"字段拼错"变成静默丢数据 —— 这正是要消灭的故障类。

### 5.1 ext 扩展区

`open` 对象可以有一个名为 `ext` 的字段，类型为 `Map<String, Json>`。规则：

- 语义不得依赖 `ext` 内容；`ext` 不得携带认证/授权信息。
- 未识别 `ext` 键的实现必须原样忽略；`ext` 的总字节不得超过 64 KiB。
- 能力载荷里的 `ext` 属于该 record 的字段声明，同样受 `closed` 约束（即未声明就没有 `ext`）。

## 6. 帧与传输

- NDJSON：每次写一行（`\n`），写入必须是原子的（单次 write 或加锁），不得出现交错半行。
- 读侧必须按 `\n` 切帧；`\r\n` 必须被容忍（按行去除尾部 `\r`）。
- 一帧解码失败不得污染后续帧：错误帧必须带固定的非空合成 id（M0 已定为 `protocol-error`）。
- 空行必须被忽略（不产生帧、不产生错误）。

## 7. 解码检查顺序（跨实现共享，MUST）

同一份输入在任何语言里必须落到同一个 `code` + `reason`。为此本规范固定**检查顺序**：实现不得跳步、不得调整阶段顺序（`spec/12` 的用例期望全部按此表推导）。

### 7.1 帧层与信封层（先于任何类型知识）

| # | 检查 | 失败 |
| --- | --- | --- |
| 0.1 | 非合法 JSON（含非法 UTF-8、孤立代理项、BOM） | `protocol.error` |
| 0.2 | 根不是对象 | `protocol.error` |
| 0.3 | 对象出现重复键 | `protocol.duplicate_key` |
| 0.4 | `protocol` 版本不支持 | `protocol.version_unsupported` |
| 0.5 | 帧超过 4 MiB | `protocol.frame_too_large` |
| 0.6 | 别名冲突：`input` 与 `params` 同时出现，或内联 `@major` 与独立 `major` 不一致 | `protocol.error` |
| 0.7 | 信封参数冲突：`timeoutMs` 与 `deadline` 同时出现（二者互斥） | `invalid_argument` |
| 0.8 | 契约解析：精确 `major` 不存在，但同一 capability 的其它 major 存在 | `version_not_supported` / `major_not_supported` |
| 0.9 | 契约解析：该 capability 任何 major 都不存在 | `capability_unavailable` |
| 0.10 | 调用方给出的期望契约摘要与实际不符 | `contract_mismatch` |

0.8/0.9 只在 `invocation`/`result` 类帧适用（契约文档自身走 §7.3）。0.6/0.7 属于信封规则（`spec/06 §3.1`、`§7.1`）。

### 7.2 类型层（对值解码时）

| # | 阶段 | 检查 | 失败码 / `reason` |
| --- | --- | --- | --- |
| 1.1 | 保留类型 | 类型表达式含 `Result`/`Stream`/`Handle` | `version_not_supported` / `stream_not_supported` 等 |
| 1.2 | 类型表达式 | 未知 `kind`（非保留） | `invalid_argument` / `unknown_type_kind` |
| 1.3 | 类型表达式 | 不合元 schema、悬空 `ref`、重复字段名、`optional` 嵌套 | `invalid_argument` |
| 2.1 | 值形态 | 值是 `null` | `invalid_argument` / `null_not_allowed` |
| 2.2 | 值形态 | 对象/数组/标量 与构造不符（期望 record 却是数组等） | `invalid_argument` / `type_mismatch` |
| 3.1 | 标量线形状 | `Int64`/`UInt64` 写成 JSON 数字 | `invalid_argument` / `int64_must_be_string` |
| 3.2 | 标量线形状 | 其它 primitive 的 JSON 类型不符 | `invalid_argument` / `type_mismatch` |
| 3.3 | 规范形式 | 整数形态错、Decimal 形式错、Base64/UUID 形式错 | `invalid_argument` / `type_mismatch` |
| 3.4 | 规范形式 | 负零（`-0` / `-0.0` / `"-0"`） | `invalid_argument` / `negative_zero` |
| 3.5 | 规范形式 | 时间非 UTC | `invalid_argument` / `not_utc`（纯格式错用 `type_mismatch`） |
| 3.6 | 规范形式 | 时长符号冲突 | `invalid_argument` / `duration_sign_mismatch` |
| 4.1 | 记录结构 | 缺必填字段 | `invalid_argument` / `missing` |
| 4.2 | 记录结构 | `closed` 下出现未声明字段 | `invalid_argument` / `unknown_field` |
| 5.1 | 枚举/联合 | 枚举值不在集合内 | `invalid_argument` / `unknown_enum_value` |
| 5.2 | 枚举/联合 | 联合标签缺失/未知，或混入其它变体字段 | `invalid_argument` / `union_tag_invalid` |
| 6.1 | 范围 | 数值越界（含 `revision < 1`、Int32 越界、`1e400`） | `invalid_argument` / `out_of_range` |
| 6.2 | 约束 | 长度 / `pattern` / `scale` / `precision` 不满足 | `invalid_argument` / `constraint_violation` |
| 7.1 | 上限 | 深度/条目数/字符串或字节大小超限 | `invalid_argument` / `limit_exceeded` |

三条最容易写错的规定：

1. **`null` 在阶段 2 就单独归类为 `null_not_allowed`**，不是 `type_mismatch`。`null` 不是任何类型的取值，包括 `optional`（`spec/02 §6.5`）。
2. **保留类型判定在阶段 1，早于 schema、早于摘要**：含 `Stream` 的文档按定义过不了元 schema，若不先识别保留类型，实现会把"暂不支持"误报成"格式错误"（`spec/02 §7`）。
3. **必填（4.1）先于未知字段（4.2）**：两者同时出现时报 `missing`。同一阶段内的顺序也不得因语言而变。

### 7.3 契约文档的检查顺序

`subject=contract` 校验的是**文档**（不是能力载荷），顺序与 7.2 不同：

| # | 检查 | 失败 |
| --- | --- | --- |
| 1 | 保留类型识别 | `version_not_supported`（`stream_not_supported` 等） |
| 2 | 契约 schema 校验（含 `examples` 条数、`errors` 只能两项） | `invalid_argument` |
| 3 | 摘要重算比对（调用方给了期望摘要时） | `contract_mismatch` |
| 4 | 语义检查（`types` 引用完整性、union 标签唯一、`semantics` 组合合法性） | `invalid_argument` |

"文档是否自洽"与"文档是否与期望一致"是两件事：先格式、再摘要、最后语义。

## 8. 上限

| 项 | 上限 | 超限错误 |
| --- | --- | --- |
| 单帧字节数 | 4 MiB | `protocol.frame_too_large`（`spec/07 §4`） |
| 嵌套深度 | 32 | `invalid_argument`（`limit_exceeded`） |
| 单 record 字段数 | 256 | 同上 |
| 单 list 元素数 | 4096 | 同上 |
| 单 map 条目数 | 1024 | 同上 |
| 单字符串标量 | 1 MiB | 同上 |
| 单 Bytes 解码后 | 2 MiB | 同上 |

上限是**硬上限**：实现不得因为"这次刚好没超"而放宽，也不得截断。

## 9. 编码失败

编码器遇到无法表达的值（例如 `NaN`、超范围整数、`closed` record 里出现未声明字段）必须返回 `internal` 并记录审计，**不得**输出近似值（如把 `NaN` 写成 `0`、把 `2^53+1` 写成浮点）。
