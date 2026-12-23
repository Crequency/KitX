# 运行器与适配器进程协议

运行器（runner）负责喂输入、收集结论、比对期望。它**不实现任何 KitX 语义**。M1 只定义协议；实现（Rust，零依赖）在 M2。

## 1. 命令行

```text
kitx-conformance run --standard <dir> --adapter <command> [--filter <glob>] [--out <file>] [--timeout-ms <n>] [--index]
```

| 参数 | 必填 | 说明 |
| --- | --- | --- |
| `--standard` | 是 | 标准根目录（含 `conformance/`、`samples/`） |
| `--adapter` | 是 | 适配器命令（含参数，按 shell 词法拆分） |
| `--filter` | 否 | 按 `id` 过滤，glob（`invalid/*`） |
| `--out` | 否 | 写 `conformance-report.json` |
| `--timeout-ms` | 否 | 单用例超时，默认 2000 |
| `--index` | 否 | 额外生成 `conformance/index.json` |

退出码：`0` 全部通过；`1` 存在失败；`2` 运行器自身错误（找不到目录、适配器无法启动）。

## 2. 用例选择

1. 读取 `conformance/cases/*.json`（按文件名排序）。
2. 跳过 `retired: true`。
3. `platforms` 不含当前平台 → 计入 `skipped`。
4. 解析 `input`：`ref` 相对 `--standard` 解析并读为文本；`value` 序列化为紧凑 JSON；`text` 原样。

## 3. 适配器协议

启动一次，进程内处理全部用例（不逐条启动，保证性能与状态一致）。

**stdin**（每行一个 NDJSON 对象）：

```json
{"caseId":"valid/contract/greet-document","subject":"contract","input":{"kind":"ref","text":"…文件原文…"}}
{"caseId":"invalid/encoding/duplicate-key","subject":"encoding","input":{"kind":"text","text":"{\"a\":1,\"a\":2}"}}
```

| 字段 | 说明 |
| --- | --- |
| `caseId` | 用例 id，原样回传 |
| `subject` | 让适配器路由到对应校验器 |
| `type` | 可选：该用例的 KTM 类型上下文。`subject=encoding` 的**值层**用例必有；**帧层**用例（坏 JSON / 重复键 / 根非对象）可无 |
| `input.kind` | `value`（`value` 字段）/ `text`（`text` 字段） |
| `input.value` / `input.text` | 输入内容（`ref` 已由 runner 展开为 `text`） |

适配器的职责边界：

1. **契约解析（三态）**：`subject ∈ {invocation, result}` 时按 `<standard>/samples/contracts/<capability>@<major>.contract.json` 解析；来源：
   - `invocation` → `params.capability` / `params.major`；
   - `result` → 顶层 `capability`/`major`，缺失时回落 `binding.capability` / `binding.major`（现有用例全部走回落）。

   判定三态：精确文件存在 → 解析校验；不存在但同 capability 的其它 major 存在 → `version_not_supported`；该 capability 完全不存在 → `capability_unavailable`。适配器可以列目录做这个判定。`result` 用例还要校验 `binding.contractDigest` 与解析出的契约摘要一致，不一致判 `contract_mismatch`。

   **三态解析只适用于 `invocation`/`result`**：`subject=contract` 的输入文档**本身**就是被校验对象，适配器**不得**去 `samples/contracts/` 找对应文件、也不得因为「找不到同名文件」判 `capability_unavailable`。契约文档按 `spec/03 §7.3` 校验：保留类型 → schema → 摘要 → 语义。
2. **协议版本先行**：`invocation`/`result` 的 `protocol != 1` → `protocol.version_unsupported`，先于任何其它检查。
3. **encoding 的两种用例**：值层（带 `type`）→ 按 `spec/03 §7.2` 逐阶段校验并规范化；帧层（无 `type`：坏 JSON / 重复键 / 根非对象）→ 只按 `spec/03 §7.1` 判定，不做类型校验。
4. **授权判定**：`subject=grant` 时 `input.value` 形如 `{"grant":…,"request":{"capability":…,"major":…,"resources":[…]}}`，只跑 `spec/09 §5` 的算法，不访问文件系统。

**stdout**（每行一个 NDJSON 对象，顺序不限，但必须每个 caseId 恰好一次）：

```json
{"caseId":"…","accepted":true}
{"caseId":"…","accepted":false,"code":"invalid_argument","reason":"unknown_field"}
{"caseId":"…","accepted":true,"canonical":"{\"a\":1,\"b\":\"x\"}","digest":"sha256:…"}
```

| 字段 | 必填 | 说明 |
| --- | --- | --- |
| `caseId` | 是 | 原样回传 |
| `accepted` | 是 | 该输入在本实现里是否被接受 |
| `code` | `accepted=false` 时必填 | 实现判定的错误码（逐字） |
| `reason` | 否 | `details.reason` |
| `canonical` | `subject ∈ {encoding, digest}` 且被接受时必填 | KCJ 文本（无尾随换行） |
| `digest` | `subject = digest` 时必填 | `sha256:` 值 |

- 适配器**不得**输出未请求的字段之外的内容到 stdout；诊断信息走 stderr。
- 适配器可以并行处理，但同一 caseId 只能输出一次。

## 4. 超时与崩溃

- 每用例超时：runner 记录 `timeout`，该用例 fail，继续等待后续（不重启适配器）。
- 适配器进程退出：所有未回复用例 fail（`adapter_exited`）；若还有用例待发，runner 终止并报 `2`。
- 适配器启动失败：立即 `2`。

## 5. 报告

```json
{
  "schema": "kitx.conformance-report/1",
  "standardVersion": "1.0.0-draft.1",
  "adapter": "<命令行>",
  "platform": "windows-x86_64",
  "startedAt": "2026-12-18T00:00:00Z",
  "summary": { "total": 24, "passed": 24, "failed": 0, "skipped": 0 },
  "cases": [
    { "id": "…", "kind": "valid", "subject": "contract", "result": "pass" },
    { "id": "…", "result": "fail", "observed": { "accepted": false, "code": "internal" },
      "expected": { "accepted": true } }
  ]
}
```

- `result` ∈ `pass`/`fail`/`skip`。
- 失败必须同时给出 `observed` 与 `expected`，便于直接定位。
- 报告不得包含输入原文（可能含隐私），只保留 `id` 与结论。

## 6. 三语言比对

```text
run(rust-adapter)   → report-rust.json
run(dotnet-adapter) → report-dotnet.json
run(dart-adapter)   → report-dart.json
compare 三者 cases[].{id,result,observed.code}
```

比对规则：任一用例的 `(result, observed.code)` 在三份报告里不完全相同 → 整体失败（`cross_language_mismatch`）。

## 7. 最小适配器实现指南（给语言模块）

1. 读 `stdin` 逐行解析 JSON；`subject` 路由到：
   - `encoding` → 解析 + 规范化；
   - `digest` → 规范化 + SHA-256；
   - `contract` → 契约 schema 校验 + 类型表达式解析；
   - `manifest` → manifest 校验 + 摘要比对；
   - `invocation`/`result` → 信封校验与别名归一；
   - `error` → 错误对象校验 + 码表查表；
   - `resourceRef` → 引用校验 + URI 派生；
   - `grant` → 授权判定（纯函数）。
2. 拒绝时填 `code`（有 `details.reason` 就一并填）。
3. 每行输出后 flush，避免 runner 等待。
4. 收到 EOF 退出 0。
