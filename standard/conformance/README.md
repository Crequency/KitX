# 一致性套件

M1 的跨语言判定标准。规范正文见 [`spec/12-conformance.md`](../spec/12-conformance.md)，进程协议见 [`runner-contract.md`](runner-contract.md)。

## 现状

- 用例数：**51**（`valid` 25 / `invalid` 22 / `incompatible` 4）。2026-12-18 M4 场景契约追加 4 条 `valid`（3 contract + 1 manifest），既有 47 条未改。
- 标准版本：`1.0.0-draft.1`
- 状态：M1 基线 + M4 场景样例。M2 由生成器补齐字段级边界用例。

## 怎么用

```powershell
# 只看用例清单与覆盖
Get-ChildItem -Force conformance\cases\*.json | ForEach-Object {
  (Get-Content -Raw -LiteralPath $_.FullName | ConvertFrom-Json) |
    Select-Object id, kind, subject
} | Format-Table -AutoSize

# 三语言各自实现适配器后（M2）：
#   kitx-conformance run --standard . --adapter "<adapter 命令>" --out report.json
```

## 用例清单（按 subject 分组）

| subject | valid | invalid | incompatible |
| --- | --- | --- | --- |
| `encoding` | 5 | 9 | 0 |
| `digest` | 2 | 0 | 0 |
| `contract` | 5 | 1 | 1 |
| `manifest` | 3 | 1 | 0 |
| `invocation` | 1 | 5 | 3 |
| `result` | 5 | 3 | 0 |
| `error` | 2 | 1 | 0 |
| `resourceRef` | 1 | 1 | 0 |
| `grant` | 1 | 1 | 0 |

> 表格随用例增减必须同步更新；`index.json` 由 runner 生成，不作为事实源。
> M4 场景契约的正式 ID / 旧名映射见 [`../samples/scenarios/README.md`](../samples/scenarios/README.md)。

## 判定差异的允许范围

- **不允许**：错误码不同、接受/拒绝不同、canonical 字节不同、digest 不同。
- **允许**（且必须在 `note` 里写清）：用例的 `platforms` 限定；适配器不支持某 subject 时显式 `skip`（计入 skip 而非 pass）。

## 禁止

- 不得为了让某语言通过而修改用例的 `expect`。要么改实现，要么按 `spec/10` 升版本并说明原因。
- 不得在适配器里读取 `expect`（runner 不传，也不应绕路读文件）。
