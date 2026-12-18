# 12 · 一致性测试

M1 的验收是："Rust、C#、Dart 实现互读同一组样例，对正常请求、非法输入和不兼容版本给出一致判定。" 本规范定义这组样例**是什么形状**、**怎么判定**、**怎么比较**。

## 1. 为什么需要独立的判定套件

- 三个语言各自写单测只能证明"自己的实现符合自己的理解"，不能证明"与别人一致"。
- 契约文档本身是 JSON，很容易出现"看起来能解析、但校验结论不同"的分歧（`1.0` 对整数、`null` 对可选字段、未知字段、UTC 偏移）。
- 把判定收敛成**同一份输入 + 同一份期望**，分歧立刻变成红点。

## 2. 套件形态

```text
conformance/
  README.md              套件说明与覆盖矩阵
  runner-contract.md     运行器与适配器的进程协议
  cases/
    <kind>-<subject>-<slug>.json
  index.json             （可选，生成物，不参与判定）
```

每个用例是一个 JSON 文件，由 `schemas/conformance-case.schema.json` 校验。

### 2.1 用例字段

```json
{
  "schema": "kitx.conformance-case/1",
  "id": "valid/contract/greet-document",
  "kind": "valid",
  "subject": "contract",
  "standard": "1.0.0-draft.1",
  "input": { "ref": "samples/contracts/kitx.example.greet@1.contract.json" },
  "expect": { "accepted": true },
  "note": "正式契约文档必须能通过契约 schema 校验"
}
```

| 字段 | 必填 | 说明 |
| --- | --- | --- |
| `id` | 是 | `<kind>/<subject>/<slug>`，全局唯一，稳定不重命名 |
| `kind` | 是 | `valid` / `invalid` / `incompatible` |
| `subject` | 是 | `encoding`/`digest`/`contract`/`manifest`/`invocation`/`result`/`error`/`resourceRef`/`grant` |
| `type` | 否 | 该用例要按哪个 KTM 类型校验输入。`subject=encoding` 里**值层**用例必需；**帧层**用例（坏 JSON、重复键、根非对象）只测 `spec/03 §7.1`，不需要 `type` |
| `input` | 是 | 三选一：`value`（内联 JSON）、`text`（原始文本，用于坏 JSON）、`ref`（相对 `standard/` 的文件） |
| `expect.accepted` | 是 | 是否应被接受 |
| `expect.code` | `accepted=false` 时必填 | 期望的错误码字符串 |
| `expect.reason` | 否 | 期望的 `details.reason` |
| `expect.canonical` | 否 | 期望的 KCJ 文本（字符串，精确字节比较） |
| `expect.digest` | 否 | 期望的 `sha256:` 值 |
| `platforms` | 否 | 只在特定平台适用的用例（`["windows"]` 等） |
| `note` | 否 | 给人看的一句话 |

### 2.2 三个约定

1. **契约解析（三态算法，仅 `invocation`/`result`）**：`subject ∈ {invocation, result}` 的用例，先确定 `capability`+`major` 的来源，再按三态解析：

   | subject | `capability`/`major` 来源 |
   | --- | --- |
   | `invocation` | `input.value.params.capability` / `params.major` |
   | `result` | 信封顶层 `capability`+`major` 优先；缺失时（当前 51 条用例全部如此）取 `result.binding.capability` / `result.binding.major` |

   解析目标固定为 `<standard>/samples/contracts/<capability>@<major>.contract.json`，判定三态：

   | 情形 | 判定 |
   | --- | --- |
   | 精确文件存在 | 解析并校验，进入正常判定 |
   | 精确文件不存在，但 `samples/contracts/` 下存在**同一 capability 的其它 major** | `version_not_supported`（`details.reason="major_not_supported"`） |
   | 该 capability 任何 major 都不存在 | `capability_unavailable` |

   适配器**允许列出** `samples/contracts/` 目录来做第 2/3 态判定；不得只看单文件是否存在就下结论。

   **`subject=contract` 不走三态解析**：输入文档**本身**就是被校验对象，适配器不得去 `samples/contracts/` 找同名文件，也不得因为「找不到」判 `capability_unavailable`。契约文档按 `spec/03 §7.3` 的顺序校验（保留类型 → schema → 摘要 → 语义）。因此 `invalid/contract/missing-semantics`（内联 `kitx.example.broken`）判 `invalid_argument`、`incompatible/version/reserved-stream`（内联 `kitx.example.streamy`）判 `version_not_supported`，与用例期望一致。这条算法同时解释了为什么 `kitx.example.greet@2` 是 `version_not_supported`（`@1` 存在）而 `kitx.example.absent@1` 是 `capability_unavailable`（该能力从未存在）。

   对 `result` 用例，`binding` 的校验规则（errata E7 / E7a；**按表中顺序短路**，先判 `providerId` 再判摘要）：

   | 情形 | 规则 | 拒绝码 |
   | --- | --- | --- |
   | `providerId != kitx.host.unbound` | `binding.contractDigest` 必须等于解析出的契约摘要 | `contract_mismatch` |
   | `providerId == kitx.host.unbound` 且 `contractDigest != NO_CONTRACT` | 同上（契约已解析，校验真实摘要） | `contract_mismatch` |
   | `providerId == kitx.host.unbound` 且 `contractDigest == NO_CONTRACT` | 不比对契约；要求 `status=failed` 且 `error.code ∈ {capability_unavailable, version_not_supported} ∪ permission.*` | `invalid_argument` |
   | 任意 `providerId == kitx.host.unbound` | `status` 不得为 `succeeded` | `invalid_argument` |

   三态解析与 `result` 期望的关系：**`accepted` 问的是"这个结果信封本身是否合法"，不是"契约是否存在"**。

   | 三态 | 合法的 `result` |
   | --- | --- |
   | 有契约 | 走上面的 digest 规则；五个终态都可，但要满足 `spec/07 §7` 的状态↔码映射 |
   | 同 capability 其它 major 存在 | 只能是 pre-binding 失败：`status=failed`、`error.code=version_not_supported`、`providerId=kitx.host.unbound`、`contractDigest=NO_CONTRACT` |
   | 该 capability 不存在 | 同上但 `error.code=capability_unavailable` |

   不符合上表的 `result` 用例按对应三态码拒绝（`version_not_supported` / `capability_unavailable`）。

   对 `subject=invocation`/`result`，**`protocol` 版本检查先于一切**：`protocol != 1` → `protocol.version_unsupported`（`spec/03 §7.1 0.4`）。

2. **resourceRef 用例**：`subject=resourceRef` 的判定 = `schemas/resource-ref.schema.json` 的**结构**校验 + `definitions/kitx-types.json` 里 `kitx.core.ResourceRef` 的**语义**约束。典型是 `revision`：schema 的 `pattern` 接受 `"0"`（它只描述"十进制串"），范围约束由 KTM 的 `minimum: "1"` 负责 → `"0"` 判 `invalid_argument` / `out_of_range`（`spec/03 §7.2 6.1`）。实现不得用 schema pattern 代替范围判定。
3. **授权用例形状**：`subject=grant` 的 `input.value` 必须是 `{ "grant": <Grant>, "request": { "capability": …, "major": …, "resources": [ … ] } }`，适配器只跑 `spec/09 §5` 的判定算法（第 1–5 步，不涉及文件系统与审批）。

### 2.3 kind 的语义

| `kind` | 期望 | 允许的 `expect.code` |
| --- | --- | --- |
| `valid` | `accepted=true` | 无 |
| `invalid` | `accepted=false` | 任意契约层或协议层码 |
| `incompatible` | `accepted=false` | 仅 `version_not_supported` / `contract_mismatch` / `protocol.version_unsupported` |

`incompatible` 单独成一类，是因为"版本不兼容"必须与"输入非法"区分开：前者说明实现选错了对端，后者说明调用方写错了内容。

## 3. 适配器（Adapter）

每个语言实现一个薄适配器，把本语言的编解码/校验能力暴露成统一进程协议：

```text
stdin  (NDJSON) : {"caseId":"…","subject":"contract","input":{…}}
stdout (NDJSON) : {"caseId":"…","accepted":true,"code":null,"canonical":"…","digest":"sha256:…"}
```

规则：

1. 适配器**看不到** `expect`，只看到输入。
2. 每个用例输出恰好一行；`accepted` 必填；`canonical`/`digest` 只在该 subject 需要时给出。
3. 适配器崩溃/超时（默认 2s）→ 该用例判 fail，其余继续。
4. 退出码恒为 0（判定由逐行结果承载）；启动失败才非零。
5. 详细进程协议见 `conformance/runner-contract.md`。

## 4. 判定

```text
pass  ⇔  verdict.accepted == expect.accepted
      ∧  (accepted=false ⇒ verdict.code == expect.code)
      ∧  (expect.reason 存在 ⇒ verdict.reason == expect.reason)
      ∧  (expect.canonical 存在 ⇒ verdict.canonical 逐字节相等)
      ∧  (expect.digest 存在 ⇒ verdict.digest 逐字相等)
```

- **不接受"差不多"**：错误码必须逐字相同；canonical 必须逐字节相同。
- 三语言跑同一套件，输出必须**完全相同**的 `{caseId, accepted, code}` 三元组集合；任一不一致即失败（不是"少数服从多数"）。

## 5. 覆盖矩阵

| subject | 能力 | 必须由哪些实现支持 |
| --- | --- | --- |
| `encoding` | JSON 形态、规范化、上限 | 全部语言 |
| `digest` | KCJ + SHA-256 | 全部语言 |
| `contract` | 契约文档校验 + 类型表达式解析 | 全部语言 |
| `manifest` | manifest 校验 + 摘要比对 | 全部语言 |
| `invocation` / `result` | 信封校验、别名归一、字段冲突 | 全部语言 |
| `error` | 错误对象校验、码表一致性 | 全部语言 |
| `resourceRef` | 引用校验与派生 URI | 全部语言 |
| `grant` | 授权判定算法（纯函数部分） | 全部语言（`grant` 用例只依赖判定算法，不依赖文件系统） |

## 6. 用例必须覆盖的三个面（M1 验收口径）

1. **正常**：合法文档、合法调用、可重放的幂等、成功结果。
2. **非法输入**：坏 JSON、重复键、类型不符、未知字段、超限、null、非 UTC 时间、错摘要。
3. **不兼容版本**：错误主版本、契约摘要不符、保留类型、协议版本不符。

每条都要有至少一个用例；M1 基线共 **47** 条；2026-12-18 M4 场景契约追加 4 条后当前共 **51** 条（`valid` 25 / `invalid` 22 / `incompatible` 4，见 `conformance/cases/`），M2 由生成器补齐到每个字段边界。

## 7. 与 CI 的接法（M2）

```text
cargo/dotnet/flutter 各自的适配器 → runner（Rust 实现，零依赖）→ report.json + exit code
```

- runner 只做"喂输入、收集结论、比对期望、汇总"；不实现任何 KitX 语义。
- CI 必须跑三次（每语言一次）并比对结论集合；任何一次 fail 都阻断。
- 结果文件 `conformance-report.json` 必须包含：`standardVersion`、`adapter`、`pass/fail/skip` 计数、逐条结论、失败时的 observed vs expected。

## 8. 扩展规则

- 新增用例只能**追加**；不得修改既有用例的 `expect` 让实现通过（除非同时按 `spec/10` 升标准版本并记录原因）。
- 用例 `id` 一旦发布不得改名；退役用 `"retired": true` 标记并保留文件。
