# Invocation 样例

这里只放**规范信封**（`spec/06 §3`）。

| 文件 | 说明 |
| --- | --- |
| `request.greet.json` | 最小合法请求（compatible 绑定） |
| `request.greet.pinned.json` | 锁定契约摘要与 Provider 版本（pinned 绑定） |
| `request.greet.idempotent.json` | 携带幂等键的请求 |
| `result.succeeded.json` | 成功结果 |
| `result.failed.invalid-argument.json` | 参数非法 |
| `result.unknown.json` | 结果未知（必须对账） |
| `result.failed.permission-denied.json` | 权限拒绝：`status=failed` + `layer=permission`（errata E6） |
| `result.unbound.capability-unavailable.json` | 绑定前失败：`providerId=kitx.host.unbound` + `contractDigest=NO_CONTRACT`（errata E7） |
| `cancel.request.json` / `cancel.result.json` | 取消请求与"受理但未确认"的结果 |
| `event.progress.json` | 进度事件（尽力语义） |

## 别名不在本目录

`spec/06 §3.1` 列出的迁移别名（`capability: "x@1"`、`params.params`）由**传输层归一**后再进来。它们不是合法信封，因此不出现在样例里：

- 桌面 M0 的旧形状在 M2 迁移期间仍会被接受；
- 同时给出 `input` 与 `params` 必须拒绝（`protocol.error`）；
- 两个字段都给且不一致的 `major` 必须拒绝。

## 占位摘要

样例里的 `contractDigest` 与 `expectedContractDigest` 与 `samples/contracts/` 中对应契约的摘要逐字一致；改契约后必须同步（`spec/10 §2.3`）。
