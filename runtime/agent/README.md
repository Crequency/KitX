# kitx-agent-runtime（M4 · Agent Runtime）

Agent Runtime 的最小状态机：`Goal` → 能力检索 → 模型决定 → 策略/审批 → 工具调用 → 观察 → 继续/完成；
含自主性三档、审批、预算/期限/取消、结构化 Trace 与能力缺口。依赖 `kitx-standard`、`kitx-kernel`、
`kitx-model-gateway`（统一 Trace 契约与位置证据，无第三方依赖）。

## 模块

| 文件 | 内容 |
|---|---|
| `src/runtime/mod.rs` | `AgentRuntime` 状态机、`RunOutcome`、`AgentRunResult`、`AgentRuntimeConfig` |
| `src/trace.rs` | `TraceEvent` / `TraceEventKind` / `TraceLog` / `TraceSink`（`try_record` 可失败出口） |
| `src/observability.rs` | 统一 `kitx.trace/v1` 信封适配 + 默认脱敏 + 共享 JSONL sink 入口 |
| `src/model.rs` | `ModelClient` / `ModelDecision` / `ModelTurn` / `ModelLocation` + `LocationEvidence` |
| `src/capability.rs` | `CapabilityIndex` / `ToolInvoker` / `ToolOutcome` / `GrantRequest` 等 |
| `src/approval.rs` / `src/autonomy.rs` | 审批请求/记忆；`AutonomyLevel::{Forbidden, Ask, ModelDecides}` |
| `src/budget.rs` / `src/state.rs` / `src/host.rs` / `src/error.rs` | 预算、状态机、宿主桥、错误 |

## 统一 Trace（`kitx.trace/v1`）

所有对外 Trace 都先脱敏、再输出；`TraceEnvelope` 形状由 `kitx-model-gateway` 的 `observability` 模块定义：
`{schema:"kitx.trace/v1", schemaVersion:1, traceId?, kind, atMs, payload, redaction:{policy, fields[]}}`。

### 单事件 / 列表

- `trace_event_envelope(trace_id, &TraceEvent)` / `trace_event_envelope_with(trace_id, &TraceEvent, &dyn TraceRedactor)`：
  `TraceEvent::to_json()` → 补 `inputDigest`（`tool_call_started`）/ `outputDigest`（`tool_call_finished` / `run_finished`）→ 默认脱敏 → `TraceEnvelope`。
- `trace_log_envelopes(&TraceLog)` / `trace_log_envelopes_with(&TraceLog, &dyn TraceRedactor)`：每条事件一个信封；
  任一条脱敏失败 → 整体 `Err(RedactionFailure)`（不返回部分结果）。

### 整条 TraceLog 的聚合信封 / CLI 文档

- `trace_log_envelope(&TraceLog)` / `trace_log_envelope_with(...)`：单个聚合信封，kind=`agent.trace`（`AGENT_TRACE_ENVELOPE_KIND`）；
  payload=`{traceId, events:[<与 sanitized_trace_json 同形的脱敏事件>]}`；`redaction.fields` 聚合为 `/events/<i>...`；`atMs`=各事件 `at_ms` 最大值。
- `agent_trace_envelopes_document(&TraceLog)`：`{schema:"kitx.trace/v1", schemaVersion:1, traceId, kind:"agent.trace", envelopes:[<TraceEnvelope JSON>...]}`，
  供 CLI 直接放进 `agent run` payload 的 `trace` 字段。

### 兼容视图（未改）

- `sanitized_trace_json(&TraceLog)` / `TraceLog::to_sanitized_json()` / `AgentRuntime::sanitized_trace_json()`：
  `{traceId, events:[...], redaction:{policy, fields}}`（与旧 `TraceLog::to_json()` 同形，仅脱敏）。
- 原始 `TraceLog::to_json()` / `TraceEvent::to_json()` **不变**（Harness 提炼 Workflow 仍需原值）；
  **对外展示 / 落盘 / 跨设备导出必须走脱敏视图、信封或 sink**。

### 统一 sink 与共享 JSONL

- `SanitizedTraceSink<O: TraceEnvelopeSink>`：实现 agent `TraceSink`，实时把事件脱敏成信封写 `TraceEnvelopeSink`；
  `record` 脱敏失败即丢弃并计数（`dropped()` / `last_error()`），`try_record` 返回 `Err`。
- `emit_trace_log_envelopes(&TraceLog, &dyn TraceEnvelopeSink)`：先全部构造信封再写（脱敏失败一条都不写）。
- `write_trace_log_jsonl(path, &TraceLog)`：用共享 `JsonlTraceEnvelopeSink::write_all` 追加（每条事件一行）。
- `kitx_model_gateway::observability::JsonlTraceEnvelopeSink::{new, write_all, write}` 与 `append_trace_envelopes_jsonl(path, &[TraceEnvelope])`
  是跨 agent / workflow / harness 的共享 JSONL 出口；`JsonlTraceEnvelopeSink` 在 crate 根也 re-export。
- 脱敏策略 `TraceRedactionPolicy`（默认）按字段名（token/password/secret/email/phone/path/…）与值模式（路径、任意 `scheme://`、
  邮箱、手机号、身份证号、Bearer/sk- 等）整值替换为 `[REDACTED]` / `[REDACTED:<rule>]`；深度/节点超限 → `RedactionFailure`（fail-closed）。

## 测试

```powershell
(Get-Process -Id $PID).PriorityClass = 'BelowNormal'
cargo test -j 4 -p kitx-agent-runtime -- --test-threads=4
```
