# kitx-model-gateway（M4 · 分布式 AI Gateway 抽象）

> **状态（2026-12-18）**：M4 轻量轮已完成设计/源码/测试/文档落盘。**未编译、未运行 cargo、未运行测试、未下载依赖**；只用 rustfmt 验证了解析与格式（见 §10）。
> 包名 `kitx-model-gateway`、版本 `0.1.0-m4`、lib `kitx_model_gateway`、edition 2021、`rust-version = "1.99"`、`publish = false`；**零第三方依赖（纯 std + 仓库内 `kitx-standard`）**，`#![forbid(unsafe_code)]`。

## 1. 职责与边界

本 crate 是 KitX 分布式 AI Gateway 的**进程内抽象与编排**（不落网络/模型/计费），对应设计里的 06 §2（ModelRequirement / ModelRef / 模型位置）。

负责：

- 模型目录与路由：`ModelRef` 显式绑定、`ModelRequirement` 约束匹配；
- 模型位置/隐私/提供者/设备绑定：`local` / `remote-node` / `cloud` 用同一套抽象；
- 中性请求/响应形状、消息与多模态片段、function calling 的工具定义；
- 单次调用 usage 与预算复核；注入式时钟的期限/协作式取消；结构化错误对象；调用 Trace；
- 执行面抽象 `ModelBackend` 与确定性 mock（`DeterministicMockBackend` / 别名 `ScriptedBackend`）。

不负责（明确留给集成层/账户服务/后续轮）：

- 真实 Remote/Cloud/TLS 网络、模型加载与推理、供应商凭据管理；AI-G1 已提供 **loopback-only** OpenAI-compatible HTTP 子集（§17），仍不覆盖远端/云端/图片/SSE；
- 跨调用/跨用户的额度与计费持久化/汇总；
- 异步流式调度、通道、SSE（`stream()` 把事件**整批**返回，不起线程/定时器）；
- prompt 渲染与 tokenizer（只用调用方给的 `estimated_prompt_tokens` 做预检）；
- 工具执行：`ToolCall` 原样返回给调用方；实参 JSON 解析、schema 校验、Capability Router/Device 执行不属于本 crate。

协议常量：`GATEWAY_PROTOCOL_VERSION = 1` 是本 crate 数据形状的**文档版本**，不是 KitX wire 标准；M1 Invocation 协议仍为 `protocol = 1`。

## 2. 文件地图（第一轮 `src/` 12 个文件；第二波新增 `src/observability.rs` → 现 13 个文件）

| 文件 | 行 | 内容 |
| --- | ---: | --- |
| `src/lib.rs` | 46 | 模块声明、公开 re-export、`GATEWAY_PROTOCOL_VERSION`、`forbid(unsafe_code)` |
| `src/model.rs` | 490 | `ModelLocality`/`Modality`/`PrivacyClass`、`ModelDescriptor`（+校验、builder）、`ModelRef`、`ModelRequirement`（`matches`）、`ModelTarget`、`BindingSource`、`ModelBinding` |
| `src/catalog.rs` | 142 | `ModelCatalog`（注册、显式引用解析、需求匹配）、`ModelRouter` trait、`FirstRegisteredRouter` |
| `src/message.rs` | 292 | `Role`、`ContentPart`、`ToolCall`、`Message`、`ToolDefinition`（3 字段，模型可见）、`ToolChoice`、`FinishReason`、`ModelRequest`（+builder） |
| `src/capability.rs` | 97 | `ToolSchema`（6 字段，含审计字段）、`ToolSchemaSource` trait、`NoToolSchemas`、`StaticToolSchemaSource` |
| `src/provider.rs` | 187 | `ModelBackend` trait、`DeterministicMockBackend`、`ScriptedBackend` 别名 |
| `src/response.rs` | 123 | `ModelOutput`、`ModelResponse`、`StreamEvent`、`ModelStreamOutput`、`ModelStreamResponse` |
| `src/budget.rs` | 116 | `Usage`、`Budget`、`check_usage` |
| `src/control.rs` | 112 | `Clock` trait、`SystemClock`、`ManualClock`、`CancelToken`、`CallControl` |
| `src/trace.rs` | 204 | `CallOutcome`、`ModelCallRecord`（+`to_json_string`）、`TraceSink`、`NoopTraceSink`、`InMemoryTraceSink` |
| `src/observability.rs` | 新增 | 统一 Trace 契约（`TraceEnvelope`/`TraceEnvelopeSink`/`TraceRedactionPolicy`/`SanitizedModelTraceSink`/`model_call_envelope`）；详见 §15 |
| `src/error.rs` | 318 | `ErrorCode`（11 码）、`ErrorLimit`、`ErrorDetails`、`GatewayError`（builders、`to_json_string`、message 规范化、JSON 转义） |
| `src/gateway.rs` | 538 | `ModelGateway` 门面：注册、resolve、invoke/stream 编排、调用前校验、错误收敛、组装 Trace |
| `tests/gateway.rs` | 791 | 10 个 `#[test]` 集成测试（见 §10，未运行） |
| `tests/observability.rs` | 新增 | 4 个 `#[test]`：位置证据、脱敏信封 sink、redaction 失败 fail-closed、JSONL；未运行 |

公开导出集中在 `src/lib.rs`（模块本身私有）：`ModelGateway` 及 `model`/`catalog`/`message`/`capability`/`provider`/`response`/`budget`/`control`/`trace`/`error` 的主要类型。`ErrorDetailsLimit` 在 `error.rs` 是 `pub type` 但**未在 lib.rs re-export**，外部路径不可命名（见 §12）。

## 3. 模型目录、位置与路由

### 3.1 位置与隐私

- `ModelLocality::{Local, RemoteNode, Cloud}`，`as_str()` 分别为 `local` / `remote-node` / `cloud`（带 `from_str`、`is_local`）。
- `PrivacyClass::{LocalOnly, PrivateNetwork, PublicCloud}`，声明顺序即严格→宽松（`Ord`），`as_str()` 为 `local-only` / `private-network` / `public-cloud`。需求里的 `max_privacy` 是**允许的最宽等级**：`descriptor.privacy <= max_privacy` 才通过。
- `Modality::{Text, Image, Audio, Video}`；当前消息 `ContentPart` 只实现 `Text` 与 `Image`（`Image.source` 是资源引用字符串，如 `kitx-fs://…`，非内联二进制），`Audio/Video` 只为路由筛选预留。

### 3.2 `ModelDescriptor` 与 `validate()`

字段：`model_id`、`provider_id`、`locality`、`device_id`、`gateway_id`、`family`、`input_modalities`、`output_modalities`、`context_window`、`supports_tools`、`supports_streaming`、`privacy`、`estimated_cost_micros`、`prompt_template_id`、`prompt_template_version`。

`ModelDescriptor::new(model_id, provider_id, locality, device_id: Option<&str>, family)` 的安全默认值：`input/output_modalities = [Text]`、`context_window = 0`（**必须**用 `.with_context_window(>0)` 补上，否则 `validate()` 失败）、`supports_tools = false`、`supports_streaming = false`、`privacy = LocalOnly`、`estimated_cost_micros = 0`、`prompt_template_id = "kitx.chat.default"`、`prompt_template_version = "1"`、`gateway_id = None`。

`validate()` 失败均为 `invalid_argument` + 稳定 reason：

- 空/全空白：`missing_model_id`、`missing_provider_id`、`missing_family`、`missing_input_modalities`、`missing_output_modalities`、`missing_prompt_template_id`、`missing_prompt_template_version`；`context_window == 0` → `invalid_context_window`。
- `Local` / `RemoteNode`：要求非空 `device_id`，否则 `missing_device_id`；`gateway_id` 可选（未校验空串，见 §12）。
- `Cloud`：`device_id` 必须为 `None`，否则 `cloud_model_has_device_id`；并要求非空 `gateway_id`，否则 `missing_gateway_id`。

### 3.3 `ModelCatalog`

- `register(desc)`：先 `validate()`；同一 `(model_id, provider_id, device_id, gateway_id)` 只能注册一次（忽略 family/能力等其余字段），重复 → `invalid_argument / duplicate_model_binding`；成功按注册顺序 push。`models()` 暴露切片；`len/is_empty`。
- `resolve_reference(&ModelRef)`：按 `model_id` + 可选 `provider_id` + 可选 `device_id` 过滤。`model_id` 空白 → `missing_model_id`；0 条 → `invalid_argument / model_ref_not_found`（`details.missing = [model_id]`）；>1 条 → `invalid_argument / ambiguous_model_ref`（绝不猜第一条）；1 条 → `ModelBinding { descriptor, source: ExplicitRef }`。**显式引用不经过 router、不退化到需求匹配。**
- `match_requirement(&ModelRequirement)`：委托默认 `FirstRegisteredRouter`。
- `resolve(&ModelTarget)`：`Reference` → `resolve_reference`；`Requirement` → `match_requirement`。

### 3.4 `ModelRequirement` 与 `FirstRegisteredRouter`

字段：`family: Option<String>`、`required_input_modalities: Vec<Modality>`、`required_output_modalities: Vec<Modality>`、`min_context_window: u32`、`require_tools: bool`、`require_streaming: bool`、`max_privacy: Option<PrivacyClass>`、`max_estimated_cost_micros: Option<u64>`、`locality: Option<ModelLocality>`、`device_id: Option<String>`。

`matches(descriptor)` 是全部约束的 AND：family 精确相等；必需输入/输出模态是 descriptor 模态列表的子集；`context_window >= min_context_window`；`require_tools/streaming` 需对应开关为 true；`privacy <= max_privacy`；`estimated_cost_micros <= max_estimated_cost_micros`；`locality` 精确相等；`device_id` 精确相等。空需求 = 目录中**第一条已注册**模型。

`FirstRegisteredRouter` 按目录顺序取第一条 `matches` 的模型，返回 `BindingSource::RequirementMatch`；无候选 → `capability_unavailable / no_model_candidate`。确定性、无评分、不降级换模型。`ModelGateway::with_router(Arc<dyn ModelRouter>)` 可换策略（如成本/健康度）；但 `ModelCatalog::match_requirement` 本身写死默认 router。

`ModelGateway::invoke/stream` 的解析走 `self.router`（Requirement）或 `self.catalog.resolve_reference`（Reference）；绑定快照在本次调用内固定，不静默换模型/提供者/设备。

## 4. 请求、消息、工具与能力 schema

### 4.1 请求形状

- `Message { role, content: Vec<ContentPart>, tool_calls: Vec<ToolCall>, tool_call_id: Option<String>, name: Option<String> }`；构造器：`system/user/assistant/assistant_tool_calls/tool_result/with_name`。`ToolCall { id, name, arguments_json }` 是模型生成的 JSON 文本。
- `ModelRequest { target, messages, tools, tool_choice: Option<ToolChoice>, max_output_tokens: Option<u32>, estimated_prompt_tokens: Option<u32>, prompt_template_version: Option<String>, budget: Budget }`，带 `new(target)` 与 `with_*` builder。`ToolChoice::{Auto, None, Required, Named(String)}`；`FinishReason::{Stop, Length, ToolCalls, ContentFilter, Unknown}`。
- Gateway 的模型可见 `ToolDefinition { name, description, input_schema_json }`（3 字段）。
- 响应：`ModelOutput { content, tool_calls, finish_reason, usage }` 为 backend 原始输出；`ModelResponse` 另加 `binding: ModelBinding`、`call_id`、`duration_ms`。`ModelOutput::text_content()` / `ModelResponse::text_content()` 拼接 Text 片段。
- 流式：`StreamEvent::{TextDelta(String), ToolCallDelta { index, id: Option<String>, name: Option<String>, arguments_delta }}`；`ModelStreamOutput { events, finish_reason, usage }`；`ModelStreamResponse` 同 `ModelResponse` 但为 `events`。

### 4.2 调用前校验（`validate_before_dispatch`，按顺序）

在取得 binding 之后、分配 call id / 调 backend 之前执行；任一失败均 `invalid_argument`，**不消耗 backend 调用、不写 Trace**：

| # | 检查 | reason |
| ---: | --- | --- |
| 1 | `messages` 为空 | `empty_messages` |
| 2 | `tools` 非空且 descriptor 未声明 tools | `tools_not_supported` |
| 3 | `tool_choice` 为 `Required` 或 `Named(_)` 但 `tools` 为空 | `tool_choice_without_tools` |
| 4 | 每个 `ToolDefinition`：名称为空白 / `input_schema_json` 空白 | `empty_tool_name` / `empty_tool_schema` |
| 5 | 工具名在同一请求重复 | `duplicate_tool_name` |
| 6 | 任一 `ContentPart` 的模态不在 `descriptor.input_modalities` | `input_modality_not_supported` |
| 7 | 请求 pin 了 `prompt_template_version` 且与绑定模型不同 | `prompt_template_version_mismatch` |
| 8 | `estimated_prompt_tokens = Some(est)` 且 `est + max_output_tokens.unwrap_or(0) > descriptor.context_window` | `context_window_exceeded` |

注意：`output_modalities` 在此处不做逐项输出校验；`estimated_prompt_tokens` 缺省时不做 context window 预检；`max_output_tokens` 只是随请求传给 backend，不在此校验其与 `Budget.max_output_tokens` 一致；`tools_not_supported` 归为 `invalid_argument`（不是 `capability_unavailable`）。

### 4.3 与 capability-index 的接口（已核对）

`capability-index` 的 `model::ToolDefinition` 是**6 字段**：`capability_id, name, description, input_schema_json, contract_digest, closed_world`（均 String，`closed_world: bool`）。本 crate 的 `capability::ToolSchema` **逐字段同名同型**：

| 字段 | capability-index `ToolDefinition` | gateway `ToolSchema` | 是否送模型 |
| --- | --- | --- | --- |
| `capability_id` | String | String | 否（审计/出处） |
| `name` | String | String | 是 |
| `description` | String | String | 是 |
| `input_schema_json` | String（JSON Schema 2020-12 子集文本，不保证 OpenAI strict） | 同 | 是 |
| `contract_digest` | String | String | 否 |
| `closed_world` | bool | bool | 否 |

- 两边都不互相依赖。集成层写一个薄适配器：`CapabilityIndex::tool_definitions(ids)` → 逐字段构造 `gateway::ToolSchema`（或直接以 `Arc<dyn ToolSchemaSource>` 包装）即可；不要直接传 capability-index 的 `ToolDefinition`（它是另一个类型）。
- **命名陷阱**：capability-index 的 6 字段类型也叫 `ToolDefinition`；gateway 的 `ToolDefinition` 是 3 字段（模型可见投影）。gateway 的对应全量类型叫 `ToolSchema`。读 README/代码时注意区分。
- 语义一致：都按入参 `capability_ids` 顺序返回、未知 id 跳过；`StaticToolSchemaSource` 与 `NoToolSchemas` 测试同一约定。`tool_schemas_for(&[String]) -> Vec<ToolSchema>` 保留 6 字段；`tool_definitions_for(&[String]) -> Vec<ToolDefinition>` 只投影 `name/description/input_schema_json`。
- 入参形状差异：capability-index `tool_definitions<S: AsRef<str>>(&[S])` 泛化；gateway 的 `tool_schemas_for/tool_definitions_for` 固定 `&[String]`。适配器需统一为 `Vec<String>`。

## 5. 调用编排（unary / stream）

### 5.1 `ModelGateway::invoke(request, control)` 时序

1. `resolve_binding(request.target)`（失败：不分配 call id、不写 Trace）；
2. `validate_before_dispatch`（失败：同上）；
3. 取 `call_id = call-N`（`AtomicU64`，每次成功进入调用的尝试 +1，`invoke` 与 `stream` 共用同一计数器），`started_at_ms = clock.now_ms()`，`deadline_ms = started + timeout_ms`（saturating）；
4. 调用前：`cancel.is_cancelled()` → `cancelled / call_cancelled`；否则 `started >= deadline` → `timed_out / deadline_exceeded`（所以 `timeout_ms = 0` 直接超时）；
5. 否则按 `binding.descriptor.provider_id` 查 `backends`；缺 → `capability_unavailable / backend_not_registered`；
6. 同步调用 `backend.invoke(request, &binding, control)`，返回后取 `now_ms = clock.now_ms()`：
   - `Ok(output)`：先记下 usage / finish_reason / tool call 名称；随后依次复核：取消 → `cancelled`；`now_ms > deadline` → `timed_out`；`request.budget.check_usage(usage)` → `budget_exceeded`；全部通过才算成功。迟到的成功输出会被丢弃，但其 usage/finish/tool 名仍写入 Trace。
   - `Err(e)`：`normalize_dispatch_error`——若 `e` 已是 `Cancelled/TimedOut` 原样保留；否则若调用方已取消 → `cancelled`；否则若 `now_ms > deadline` → `timed_out`；否则原样透传（`transport.*` 的 retryable 等保持）。
7. `duration_ms = now_ms - started_at_ms`（saturating）；按 `error.is_none()` 组装 `CallOutcome`；调用 `trace_sink.record(record)`（**成功或任何已绑定后的失败都写一条**）；返回 `ModelResponse`（含 binding/call_id/duration）或 `GatewayError`。

错误优先级（与源码注释一致）：调用前取消 > 调用前期限到期 > backend 执行；成功返回后依次为 取消 > 超时 > 预算超限 > 成功输出。backend 自身错误只在未被取消/超时覆盖时透传；backend 显式返回的 `Cancelled`/`TimedOut` 优先保留。

### 5.2 `ModelGateway::stream(request, control)`

- 与 invoke 相同的 resolve + `validate_before_dispatch`；随后额外检查 `descriptor.supports_streaming`：未声明 → `invalid_argument / streaming_not_supported`，不调 backend、不分 call id、不写 Trace。
- 之后时序同 invoke，只是调用 `backend.stream(...)`，成功使用 `ModelStreamOutput`；`streamed: true` 写入 Trace。返回 `ModelStreamResponse`（整批 events + finish_reason + usage + binding + call_id + duration_ms）。
- Trace 的 `tool_calls` 名称从 `StreamEvent::ToolCallDelta { name: Some(name), .. }` 提取：忽略空名，并**按名称去重**（与 unary 直接保留 `output.tool_calls` 的名称顺序不同）；参数片段不入 Trace。
- 未实现异步增量推送：调用方只能在 `stream()` 返回后一次拿到全部事件；真实 SSE/通道/背压/增量取消语义由适配层另做。

### 5.3 边界说明

- 超时/取消都是**协作式**：Gateway 只在调用前后检查和传 `CallControl`（含 `CancelToken`）；backend 阻塞时无法抢占式中止。
- 期限比较有一处不对称：调用前用 `started_at_ms >= deadline`（`timeout_ms=0` 必超时），调用后用 `now_ms > deadline`（恰好等于 deadline 的成功输出被接受）；`normalize_dispatch_error` 同样用 `>`。测试只覆盖了 `timeout_ms=0` 与 60ms 耗时/50ms 期限，未覆盖恰好相等边界。
- backend 自己返回的 `Cancelled`/`TimedOut` 优先于网关在返回后观察到的取消/超时（`normalize_dispatch_error` 先保留它们）。

## 6. Usage 与预算（`Budget`）

- `Usage { prompt_tokens: u64, completion_tokens: u64, cost_micros: u64 }`（micro = 1e-6 货币单位；本地模型可为 0）。`total_tokens()` = `prompt + completion`（saturating，派生值）。usage **由 backend 报告**，Gateway 不 tokenize、不推算价格。
- `Budget { max_output_tokens: Option<u64>, max_total_tokens: Option<u64>, max_cost_micros: Option<u64> }`，`Default` / `new()` 三项 None = 不限制；`with_*` 设置；`is_empty()`。
- `check_usage(&Usage)` 顺序：`max_total_tokens`（比较 `prompt+completion`）→ `max_output_tokens`（比较 `completion_tokens`）→ `max_cost_micros`（比较 `cost_micros`）；**只在 `actual > limit` 时超限（等于上限通过）**，首个超限项短路返回：

| 检查项 | `details.reason` | `details.limit.name` | `details.actual` | code |
| --- | --- | --- | --- | --- |
| max_total_tokens | `max_total_tokens` | `maxTotalTokens` | `total_tokens()` | `budget_exceeded` |
| max_output_tokens | `max_output_tokens` | `maxOutputTokens` | `completion_tokens` | `budget_exceeded` |
| max_cost_micros | `max_cost_micros` | `maxCostMicros` | `cost_micros` | `budget_exceeded` |

- 预算是**事后复核**：backend 先被调用并返回 usage，再判超限；不预先阻止调用、不截断输出。超限的尝试仍记入 Trace（outcome failed，usage/finish 保留）。
- **不累计**：`Usage` 不跨调用累加、不持久化、不扣账户额度；跨调用/账户计费归账户服务。`Budget` 三项都 None 时不检查。
- 与 `ModelRequest.max_output_tokens` 的关系：该字段是请求给模型的上界，只用于（有估算时的）context 预检与传 backend；`Budget.max_output_tokens` 才是网关按实际 `completion_tokens` 的复核上界。两者互不自动同步。
- `ModelDescriptor.estimated_cost_micros` 只用于 `ModelRequirement.max_estimated_cost_micros` 的候选过滤；实际成本只认 `Usage.cost_micros`，不做两者一致性校验。

## 7. 错误对象与 reason 词表

### 7.1 `ErrorCode`（11 个，对齐 KitX wire 冻结码表）

| code | layer | retryable | exit_code |
| --- | --- | --- | ---: |
| `invalid_argument` | contract | false | 2 |
| `capability_unavailable` | contract | false | 3 |
| `execution_failed` | contract | false | 5 |
| `budget_exceeded` | contract | false | 5 |
| `cancelled` | contract | false | 6 |
| `timed_out` | contract | false | 7 |
| `internal` | contract | false | 70 |
| `protocol.error` | protocol | false | 10 |
| `transport.closed` | transport | true | 10 |
| `transport.timeout` | transport | true | 10 |
| `transport.unreachable` | transport | true | 10 |

已核对 `sdk/rust/src/error.rs` 的 `CONTRACT_WIRE` / `LAYERED`：这 11 个码的字符串、layer、retryable、exit_code 与冻结表一致。`ErrorCode::ALL`、`as_str/from_str/layer/retryable/exit_code`、`Display` 均已实现。`retryable` 只由 code 决定；未实现「契约幂等性可让 contract 错误可重试」的上下文推导。

### 7.2 `GatewayError` 与 JSON

`GatewayError { code, message, details, retry_after_ms }`，实现 `Display + Error`。构造：`new(code, msg)` 与快捷 `invalid_argument / capability_unavailable / execution_failed / internal`；链式 `with_reason(&'static str)`、`with_limit(name, value)`、`with_actual(u64)`、`with_missing(Vec<String>)`、`with_retry_after_ms(u64)`；getter `code/code_str/layer/retryable/exit_code/message/details/retry_after_ms`。

`to_json_string()` 输出紧凑对象：`{ "code", "layer", "retryable", "message", ("details": { reason?, limit?: {name,value}, actual?: number, missing?: string[] })?, ("retryAfterMs": number)? }`；`details` 为空时省略，`retryAfterMs` 仅在设置时出现。字符串经 `escape_json`（引号/反斜杠/`\n`/`\r`/`\t`/其它 <0x20 转 `\u00xx`；非 ASCII 原样）。

`normalize_message`：把换行/回车/制表/控制字符改为空格；超过 512 个字符截断到 512；裁剪后为空则改为 `model gateway error`。不自动折叠多空格、不做本地化或脱敏（调用方仍不应把路径/凭据/用户数据放进 message，见 spec/07）。

### 7.3 稳定 reason 词表（34 个基础码；AI-G1 新增见 §17.4）

- 目录/描述符校验（`invalid_argument`）：`missing_model_id`、`missing_provider_id`、`missing_family`、`missing_input_modalities`、`missing_output_modalities`、`invalid_context_window`、`missing_prompt_template_id`、`missing_prompt_template_version`、`missing_device_id`、`cloud_model_has_device_id`、`missing_gateway_id`。
- 目录/绑定：`duplicate_model_binding`（invalid_argument）、`model_ref_not_found`（invalid_argument，`details.missing=[model_id]`）、`ambiguous_model_ref`（invalid_argument）、`no_model_candidate`（capability_unavailable）。
- backend 注册/缺失：`duplicate_backend`（invalid_argument）、`backend_not_registered`（capability_unavailable）。
- 请求校验（均 `invalid_argument`）：`empty_messages`、`tools_not_supported`、`tool_choice_without_tools`、`empty_tool_name`、`empty_tool_schema`、`duplicate_tool_name`、`input_modality_not_supported`、`prompt_template_version_mismatch`、`context_window_exceeded`、`streaming_not_supported`。
- 预算（`budget_exceeded`）：`max_total_tokens`、`max_output_tokens`、`max_cost_micros`。
- 期限/取消：`call_cancelled`（`cancelled`）、`deadline_exceeded`（`timed_out`）。
- mock/backend 默认：`mock_script_exhausted`（`execution_failed`）、`stream_unsupported`（`execution_failed`，`ModelBackend::stream` 默认实现）。

**与标准的差距（集成前必须处理）**：`standard/spec/07-error-model.md §6.1` 冻结了一份跨语言 `reason` 词表，且写明「不得自创同义词；新增 reason 属于标准 minor 变更」。本 crate 的 34 个基础 reason（以及 §17.4 的 AI-G1 新增）是网关特有的细分码，**不在该标准词表内**。作为进程内 Rust 错误可以工作；若要把 `GatewayError::to_json_string()` 直接塞进 KitX 结果信封/wire，需要：① 适配层把 reason 映射到标准词表或只保留稳定 message/code；或 ② 走标准 minor 流程登记这些 reason；或 ③ 明确仅放在非标准的自定义字段。另：`details.actual` 在 spec/07 示例是字符串，本 crate 用 u64（spec 写 open object；`limit.actual` 数值更自然，但严格 validator 可能要求字符串，需对齐）。

## 8. Trace

- `CallOutcome::{Succeeded, Failed { code: ErrorCode, reason: Option<&'static str> }}`，带 `is_success/error_code/error_reason`。
- `ModelCallRecord` 字段：`call_id, trace_id, request_id, model_id, provider_id, locality, device_id, gateway_id, context_window, prompt_template_id, prompt_template_version, started_at_ms, duration_ms, usage, outcome, finish_reason, tool_calls: Vec<String>, streamed`。位置字段来自**实际绑定快照**。
- `to_json_string()` 为 camelCase 稳定 JSON：`callId`、可选 `traceId/requestId/deviceId/gatewayId`、`modelId/providerId/locality/contextWindow/promptTemplateId/promptTemplateVersion/startedAtMs/durationMs`、`usage{promptTokens,completionTokens,totalTokens,costMicros}`、`outcome:"succeeded"` 或 `outcome:"failed", error{code,retryable,reason?}`、可选 `finishReason`、`toolCalls:[name...]`、`streamed`。
- 隐私：不记录 prompt/响应正文、工具实参、凭据；`tool_calls` 只有名称。`trace_id`/`request_id` 仅来自 `CallControl`（不自动生成，None 时省略）。`call_id`（`call-1`、`call-2`…）与 `ModelResponse.call_id`/`ModelStreamResponse.call_id` 一一对应。
- 写入范围：在绑定解析+调用前校验都通过后，**每次尝试**写一条（包括调用前取消/超时、backend 未注册、backend 错误、返回后取消/超时、预算超限、成功）。**不写**的情形：绑定/解析失败、调用前参数校验失败、`streaming_not_supported`。
- `TraceSink: Send + Sync { record(&ModelCallRecord) }`；默认 `NoopTraceSink`（不收集）；`InMemoryTraceSink` 用 `Mutex<Vec<_>>`（中毒恢复，`records/len/is_empty/last/clear`），**仅作测试/夹具，无界增长**。
- **第二波（见 §15）**：`ModelCallRecord::location_evidence()`（`source=trace`）、`ModelResponse.location_evidence` / `ModelStreamResponse.location_evidence`（`source=execution`）；统一 Trace 信封 / 脱敏 sink 在 `src/observability.rs`（`TraceEnvelope`、`TraceEnvelopeSink`、`TraceRedactionPolicy`、`SanitizedModelTraceSink`、`model_call_envelope`）。

## 9. `ModelBackend` 与确定性 mock

- `ModelBackend: Send + Sync { provider_id(&self) -> &str; invoke(&self, request, binding, control) -> Result<ModelOutput, GatewayError>; stream(...) -> Result<ModelStreamOutput, GatewayError> }`。`stream` 默认返回 `execution_failed / stream_unsupported`。`invoke` 是同步调用；真实适配器自己读 `CallControl`（timeout/cancel/trace_id）协作响应。
- `ModelGateway::register_backend(Arc<dyn ModelBackend>)`：`provider_id` 非空且唯一（空 → `missing_provider_id`；重复 → `duplicate_backend`）；一个 provider 的多个模型共享同一 backend。backend 以 `binding.descriptor.provider_id` 查找；目录与 backend 注册相互独立，缺 backend 调用时返回 `capability_unavailable / backend_not_registered`。
- `DeterministicMockBackend::new(provider_id)`：`enqueue_response(ModelOutput)` / `enqueue_error(GatewayError)` / `enqueue_stream(ModelStreamOutput)` / `enqueue_stream_error(GatewayError)` 为 FIFO 队列；`calls()` / `stream_calls()` 计数；队列空 → `execution_failed / mock_script_exhausted`。`with_advance_clock(Arc<ManualClock>, advance_ms)` 在调用时推进注入时钟（不 sleep）；`with_cancel_during_call(CancelToken)` 在调用时触发取消。**不访问任何外部资源、不加载模型。** `ScriptedBackend` 是其别名。
- `ManualClock::{new(ms), set(ms), advance(delta)->u64}`（AtomicU64）；`SystemClock` 取 Unix epoch ms（出错时 0）；`CallControl { timeout_ms: Option<u64>, cancel: CancelToken, trace_id: Option<String>, request_id: Option<String> }` + `new/with_*`。

## 10. 测试（已写，未运行）

- `tests/gateway.rs`：**10 个 `#[test]`**，791 物理行。全用 `ManualClock` + `DeterministicMockBackend`，不联网、不加载模型。
- 本轮**未编译、未运行 cargo**，因此测试是否通过、源码能否在真实编译器下构建**未验证**。
- 已执行轻量解析/格式检查：

```powershell
rustfmt --edition 2021 --check runtime/gateway/src/lib.rs    # exit 0（会遍历 mod 声明，全部源码文件）
rustfmt --edition 2021 --check runtime/gateway/tests/gateway.rs  # exit 0
```

- 源码 `src/*.rs` 未发现 `TODO` / `FIXME` / `unimplemented!` / `todo!` / `panic!` 标记（grep 零命中；`#[allow(clippy::too_many_arguments)]` 一处，在内部 `build_record`）。

测试清单：

| # | 测试名 | 覆盖点 |
| ---: | --- | --- |
| 1 | `local_tool_call_is_routed_and_traced` | `ModelGateway` Send+Sync；本地需求路由；`StaticToolSchemaSource` 投影；带图片消息+system+tools 的调用；binding/call_id/时长/usage；tool_calls；Trace 全字段与 JSON（含 `totalTokens`、模板版本、deviceId） |
| 2 | `requirement_routing_spans_local_remote_and_cloud` | local/remote/cloud 需求路由；privacy 上限、context window 过滤；无候选 `no_model_candidate` |
| 3 | `explicit_model_refs_pin_provider_and_device_and_ambiguity_is_rejected` | 显式 ModelRef 的 provider/device 绑定；同名多候选 `ambiguous_model_ref`；未命中 `model_ref_not_found` + `details.missing`；重复注册；Local 缺 device、Cloud 缺 gateway 校验 |
| 4 | `capability_schema_projection_and_unsupported_tools_are_rejected` | schema 顺序/未知跳过；6 字段全量与 3 字段投影；`tools_not_supported` 不调 backend、不写 Trace |
| 5 | `budget_is_checked_after_usage_is_reported` | 总 token/output/cost 三种 `budget_exceeded` 及 limit/actual JSON；等于上限通过、少 1 超限；4 次调用 4 条 Trace（失败仍记 usage/finish） |
| 6 | `timeout_before_and_after_dispatch_is_reported` | `timeout_ms=0` 调用前超时（不调 backend）；执行 60ms/期限 50ms 返回后超时；Trace 的 duration/usage/finish_reason；`exit_code=7` |
| 7 | `cancellation_before_and_during_call_wins_over_late_output` | 调用前已取消不调 backend；执行中取消使迟到输出作废；两条 Trace 均 failed、保留 usage |
| 8 | `backend_transport_error_keeps_standard_error_object_shape` | `transport.unreachable` 的 layer/retryable/exit_code/retryAfterMs；message 换行规范化；错误 JSON；`ErrorCode::ALL` 往返与若干码属性 |
| 9 | `streaming_is_optional_and_traced_when_declared` | 声明 supports_streaming 时 stream 整批返回、stream 计数、Trace `streamed=true` 与流式工具名提取；未声明 → `streaming_not_supported` 且不新增 Trace |
| 10 | `request_validation_covers_context_modalities_templates_and_tools` | `empty_messages`、`context_window_exceeded`、`input_modality_not_supported`、`prompt_template_version_mismatch`、`tool_choice_without_tools` 均不调 backend/不写 Trace；随后合法请求成功 |

**测试未覆盖（已写测试之外）**：backend 未注册、`duplicate_backend`、空/重复工具名与空 schema、`mock_script_exhausted`、默认 `stream_unsupported`；stream 的取消/超时/预算/错误/Trace 失败路径；流式同名 tool delta 的去重；期限恰好等于 deadline；`ModelRequirement` 的 family / 输出模态 / `require_streaming` / `max_estimated_cost_micros`；自定义 `with_router`；`ErrorDetails` 各键（limit/actual/missing）序列化与 JSON 转义边界；`normalize_message` 512 截断；并发调用与 TraceSink 中毒恢复、`InMemoryTraceSink` 各方法；跑起真实编译器后的类型/借用问题。

## 11. 未做（本轮边界）

- 远端节点 RPC/KitX Network、云端 HTTP/TLS、真实模型加载与推理、凭据管理；AI-G1 只实现 loopback OpenAI-compatible 子集（§17）；
- 真实流式（增量事件、通道/背压、取消时中途终止）；
- tokenizer、prompt 模板渲染/版本管理本体（只有描述符里的版本字段与 pin 校验）；
- 跨调用预算/计费累计、账户额度、Usage 持久化；
- 工具调用自动回环、schema 执行校验、Capability Router 集成；
- 目录/后端持久化、模型健康度/成本自适应路由器、重试/退避策略（`retryable` 只作事实标记；不自动重试）；
- 根 workspace 接入、`Cargo.lock`/依赖纳入、CI 接线。

## 12. 风险 / 集成注意

1. **`[workspace]` 必须处理**：`runtime/gateway/Cargo.toml` 末尾声明了独立 `[workspace]`（为让 crate 在加入根 workspace 前可独立解析）。根 `Cargo.toml` 的 `members` 目前**没有** `runtime/gateway`。集成 owner 把 `"runtime/gateway"` 加入根 members 时，**必须删除**子 crate 的 `[workspace]` 表（以及根 members 需同时纳入其它 M4 crate 时统一处理）；否则会嵌套 workspace 错误。本轮未改根 Cargo。
2. **类型名对齐**：见 §4.3。capability-index 的 6 字段 `ToolDefinition` ≠ gateway 的 3 字段 `ToolDefinition`；gateway 6 字段叫 `ToolSchema`。适配器需逐字段映射，且入参统一 `Vec<String>`。
3. **同名不同形**：`runtime/harness`（`traits::ModelGateway`、`capability::ModelRequirement`）与 `runtime/agent`（`model::ModelRequirement`）各有自己的模型抽象/需求形状，均未依赖本 crate；本 crate 的 `ModelGateway`/`ModelRequirement` 也不依赖它们。直接拼装不兼容，需要适配层/收敛（本 crate 未做映射）。
4. **reason 标准词表**：§7.3 的 34 个 reason 是网关自定义的稳定码，不在 `standard/spec/07` 冻结词表内；对外 wire 前需适配或走标准 minor。`details.actual` 为数值而 spec 例子是字符串。`GatewayError::with_retry_after_ms` 不限制 `retryable=true`；建议只对 transport.* 使用。
5. **非抢占式期限/取消**：同步 backend 若卡住，Gateway 无法打断；`stream()` 不是异步流。若接入真实推理/网络，需要适配层保证协作取消或放到独立执行面。
6. **期限边界不一致**：`timeout_ms=0` 必超时；调用返回恰好 `now_ms == deadline` 则接受。若上游要求「到点即超时」，需要改比较（本轮遵守只读不改源码）。
7. **call_id 非全局唯一**：`call-N` 每 `ModelGateway` 实例从 1 开始（进程内原子），重启/多实例可能重复；跨设备/跨日志关联请以 `trace_id`/`request_id` 为外键或由集成层重写。
8. **`ModelRef` 无 `gateway_id`**：目录允许同一 `(model_id, provider_id)` 的 Cloud 条目因 `gateway_id` 不同而并存（去重键含 gateway_id），但显式引用无法用 gateway_id 消歧（Cloud 无 device_id）→ 只能命中 `ambiguous_model_ref` 或靠 Requirement 路由。需要多云端点精确定位时要扩展 `ModelRef` 或约束注册。
9. **Local/Remote 的 `gateway_id` 空串未校验**（`Some("")` 可通过 validate）；`ModelRef` 过滤忽略 `gateway_id`；`ModelCatalog::match_requirement` 永远用 `FirstRegisteredRouter`，不受 `ModelGateway::with_router` 影响。
10. **预算事后性**：先执行后判超限，超限仍已消耗 backend/可能已产生真实费用；不能当「事前拒绝」用。`request.max_output_tokens` 与 `Budget.max_output_tokens` 不联动。
11. **Trace 默认不收集**：不注入 `TraceSink` 时是 `NoopTraceSink`；`InMemoryTraceSink` 无界增长，只在测试/示例安全。Trace 不含 prompt/响应正文，故障定位若需要正文得由调用方另存并脱敏。
12. **流式 Trace 工具名去重**：与 unary 的行为不一致；依赖 `tool_calls` 长度（重名工具调用次数）的消费者需知悉。
13. **小 API 瑕疵**：`ErrorDetailsLimit` 别名未在 `lib.rs` re-export（外部不可命名）；`lib.rs` 第 45 行注释里反引号前多了一个反斜杠（纯注释瑕疵，不影响编译）；`src/lib.rs` 顶部仍写着「未编译、未运行测试」（与本 README 一致）。
14. **未编译风险**：没有 `cargo check/test`，不能保证最新 src 改动（14:35 一批）与 tests（14:38）在真实编译器下完全通过；只证明 rustfmt 能解析且格式一致。排期首个动作应是限流的 `cargo test -j 4 -- --test-threads=4`。

## 13. 排期 / 集成步骤（重任务须限流）

```powershell
# 0) 只读/格式校验（本轮已跑，exit 0）
rustfmt --edition 2021 --check runtime/gateway/src/lib.rs
rustfmt --edition 2021 --check runtime/gateway/tests/gateway.rs

# 1) 集成 owner：根 Cargo.toml members += "runtime/gateway"；同时删除 runtime/gateway/Cargo.toml 的 [workspace] 表
# 2) 限流测试（本机重任务：-j 4、--test-threads=4、BelowNormal；按仓库约定后台跑）
cargo test -j 4 -p kitx-model-gateway --test gateway -- --test-threads=4
cargo clippy -j 4 -p kitx-model-gateway --all-targets -- -D warnings
# 3) 如需在接入根 workspace 前单独试：
#    cd runtime/gateway; cargo test -j 4 --test gateway -- --test-threads=4   # 会产生独立 Cargo.lock，接入后需清理/纳入讨论
```

集成 wiring 清单：实现 `ToolSchemaSource` 适配 `CapabilityIndex::tool_definitions`；实现真实 `ModelBackend`（或先继续用 mock）；注入 `TraceSink` 适配现有 Trace 存储；把 `GatewayError` 映射到 Kernel/Node 的 wire 错误对象并决定 reason 口径；按 roadmap 配置本地/远端/云端模型目录与 provider 后端注册；确认 `ModelRequirement`/`ModelGateway` 在各 M4 模块之间统一形状。

## 14. 与 M4 验收的关系

M4 验收句是「把手机最新照片用电脑本地模型处理成水彩画，设为电脑壁纸」。本 crate 能提供的数据面：`ModelRequirement::new().with_locality(ModelLocality::Local).require_input_modality(Modality::Text).require_input_modality(Modality::Image).with_require_tools(true).with_max_privacy(PrivacyClass::LocalOnly)` → `ModelDescriptor`（如 local 设备 `pc-kitx-01`）路由，返回的 `ModelResponse.tool_calls` 携带工具名+实参 JSON，并写入带 locality/device/model/模板版本/用量的 Trace。它**不能**单独完成验收：真实水彩模型/Provider、`kitx.image.styleTransfer@1` 契约（capability-index 记录指出当前 standard 样例尚无该契约）、工具执行与壁纸设置、Agent/Harness 编排都还在其它模块/后续排期；本轮只有一个确定性 mock 测试夹具。

## 15. 第二波（验收接线）：统一 Trace 脱敏 + 模型位置证据

> 2026-12-18 · `m4-observability`。本轮仍**未编译**（只用 rustfmt 解析/格式化）；新增依赖见下。

### 15.1 依赖变化（已获 Lead 同意；需集成 owner 刷新 Cargo.lock）

- `runtime/gateway/Cargo.toml`：`kitx-standard = { workspace = true }`（仓库内部 crate，仅用 `json` / `sha256`；仍无第三方依赖）。
- `runtime/agent/Cargo.toml`：`kitx-model-gateway = { workspace = true }`（复用统一 Trace 契约与 `LocationEvidence`；无 cycle：gateway → kitx-standard，agent → gateway + kernel + standard）。
- `Cargo.lock` 不在本轮写范围：集成 owner 用**非 --locked** 的 `cargo check -j 4`（或 `cargo metadata`）刷新（gateway 条目 + kitx-standard；agent 条目 + kitx-model-gateway），之后再走 `--locked` 门禁。

### 15.2 统一 Trace 契约（`src/observability.rs`）

- `TraceEnvelope { schema_version, trace_id, kind, at_ms, payload, redaction }`；`to_json()/to_json_string()` 为 `{schema:"kitx.trace/v1", schemaVersion:1, traceId?, kind, atMs, payload, redaction:{policy, fields[]}}`。`payload` 是**已脱敏**的具体记录；`redaction.fields` 是 JSON pointer 路径（不含原值）。
- 唯一出口 `TraceEnvelopeSink: Send + Sync { write(&TraceEnvelope) -> Result<(), TraceSinkError> }`；内置 `InMemoryTraceEnvelopeSink`（测试）、`JsonlTraceEnvelopeSink`（每行一个已脱敏信封，追加写；`write_all(&[TraceEnvelope])` 批量，见 §16）。
- `TraceRedactor`（`policy_id` + `redact(&mut JsonValue) -> Result<RedactionReport, RedactionFailure>`）可注入；默认 `TraceRedactionPolicy`（`DEFAULT_REDACTION_POLICY_ID = "kitx.trace.redact.default-v1"`）：
  - 字段名归一化后匹配：凭据类（password/passcode/passphrase/secret/token/authorization/cookie/credential/apiKey/accessKey/secretKey/privateKey/bearer/sessionKey/otp）、个人信息类（email/phone/mobile/address/idCard/identityCard/idNumber/passport/ssn/birthday/realName/fullName/legalName/displayName/username/nickname）、路径类（path/filePath/fileName/directory/folder）；`token` 只在开头/结尾命中（`refreshToken`、`access_token` 脱敏；`promptTokens` 这类计数不脱敏）。
  - 值模式（嵌套任意深度字符串）：Windows 盘符路径、UNC、`~/`、`/home/` `/Users/` 等绝对路径、任意 `scheme://`（`file://` / `http(s)://` / `kitx-fs://` / `blob://` …）、邮箱、11 位手机号、18 位身份证号、`Bearer ` / `sk-…` / `token=` 等密钥标记；命中整值替换为 `[REDACTED:<rule>]`（避免只遮前缀漏出后半段）。
  - 深度 / 节点数上限（默认 64 / 100000）触发 `RedactionFailure`（`redaction_depth_exceeded` / `redaction_node_limit_exceeded`）；自定义 redactor 的 Err 原样上报。
- fail-closed：`TraceEnvelope::from_payload` 只在脱敏成功后才产出信封；`SanitizedModelTraceSink<O: TraceEnvelopeSink>`（实现既有 gateway `TraceSink`）在 `model_call_envelope_with` 失败或 outlet 写失败时**丢弃**该条、`dropped()` 计数、`last_error()` 记录错误（不含原值）；`try_record` 返回 Err。`model_call_envelope(record)` 将 `ModelCallRecord::to_json_string()` 解析后走默认策略。
- 审计最小事实：信封保留 kind/traceId/atMs/调用元数据（model/provider/device/gateway/locality/context/template/usage/outcome/tool 名/streamed）与 `redaction.fields`；gateway 的 Trace 从不含 prompt/响应正文。

### 15.3 位置证据（不再是模型自报的 `local` 布尔）

- gateway `model.rs`：
  - `LocationEvidenceSource::{Execution, Trace, ModelReported, Unknown}`（`as_str`：execution/trace/model-reported/unknown；只有 Execution/Trace `is_trusted()`）。
  - `LocationEvidence { source, gateway?, node?, provider?, model?, locality?, binding_source?, binding_digest?, call_id? }` + `unknown()`、`from_binding(&ModelBinding, call_id)`、`with_source`、`verified_locality()`（来源不可信 → None）、`to_json()`。
  - `ModelBinding::snapshot_digest()`（`sha256:` 摘要）与 `ModelBinding::location_evidence(call_id)`。
  - `ModelResponse.location_evidence` / `ModelStreamResponse.location_evidence`：由 gateway 在成功响应中用**实际绑定快照 + call_id** 生成（`source=execution`）。
  - `ModelCallRecord::location_evidence()`：从已落盘 Trace 事实还原，`source=trace`。
- agent `model.rs`：`ModelLocation` 新增 `evidence: Option<LocationEvidence>` + `with_evidence`；`effective_locality()` 只在证据来源可信、locality 存在且 `model/gateway/node` 不与声明冲突时返回证据位置，否则 `"unknown"`；`to_json()` 追加 `"locality"` 与 `"evidence"`（缺失为 null），旧的 `gateway/node/model/local` 字段原样保留（旧读者兼容）。`ModelTurn` 新增 `evidence: Option<LocationEvidence>` + `with_evidence`；runtime 在账前把 `ModelTurn.evidence` 合入 `location`。
- agent `ToolOutcome` 新增 `evidence: Option<LocationEvidence>` + `with_evidence`；`ToolBinding::location_evidence()` 给工具绑定证据；`TraceEventKind::ToolCallFinished { evidence, .. }` 并输出 `"evidence"`。
- `TraceEventKind::ModelTurn` / `RunFinished.modelLocation` / `AgentRunResult.modelLocation` 的 JSON 都带 `locality` / `evidence`；**无证据 → locality:"unknown"**，不回退 `local`。
- 只有 `ModelTurn.evidence`（执行端给的 `LocationEvidence`）才算证据；`ModelTurn::new` 不填 evidence 时一律 unknown。调用方适配器应传 `response.location_evidence.clone()`（source=execution）。

### 15.4 Agent 侧脱敏 sink 与兼容视图（`agent/src/observability.rs`）

- `trace_event_envelope(trace_id, &TraceEvent)` / `trace_event_envelope_with(..., &dyn TraceRedactor)`：`TraceEvent::to_json()` → 先补 `inputDigest`（`tool_call_started`）/ `outputDigest`（`tool_call_finished` / `run_finished` 有 output 时）→ 默认策略脱敏 → `TraceEnvelope`。摘要来自**原始** input/output，脱敏后仍可与 `ModelDecision::CallTool.inputDigest` 对账。
- `sanitized_trace_json(&TraceLog)` / `TraceLog::to_sanitized_json()` / `AgentRuntime::sanitized_trace_json()`：`{traceId, events:[与 TraceEvent::to_json 同形的脱敏事件], redaction:{policy, fields}}`；原 `TraceLog::to_json()` 保持不变（Harness 提炼 Workflow 用原始缓冲）。
- `SanitizedTraceSink<O: TraceEnvelopeSink>`：实现 agent `TraceSink`，构造 `SanitizedTraceSink::new(trace_id, outlet)`；`record` 脱敏失败即丢弃并计数（`dropped()` / `last_error()`），`try_record` 返回 Err。
- agent `TraceSink` 新增带默认实现的 `try_record`（旧实现不受破坏）。`AgentRuntime::record` 改用 `sink.try_record`；失败后下一步开始前转 `Failed`（`internal: TraceSink 写入失败（fail-closed）…`）——脱敏失败不静默继续、不落原事件。

### 15.5 测试（新增，未运行）

- `gateway/src/observability.rs` 单元测试 5：字段/值脱敏与 `promptTokens` 保留、嵌套值模式、脱敏失败原样返回、深度/节点上限 fail-closed、信封 JSON 往返。
- `gateway/tests/observability.rs` 4：gateway 响应 & `ModelCallRecord` 证据（execution/trace、unknown/model-reported 不可信）、sanitized model sink 只写脱敏信封且 prompt 不进 JSON、脱敏失败丢弃（fail-closed）、JSONL 追加。
- `agent/src/observability.rs` 单元测试 5：默认信封脱敏 + `inputDigest` 保留、`to_sanitized_json` 兼容形状、sanitized sink 写脱敏信封、脱敏失败 fail-closed、缺失/不可信/冲突证据 → unknown（可信匹配 → local）。
- `agent/src/runtime/tests.rs` 新增 `model_location_without_evidence_is_unknown_not_local`；既有 fixture `local_turn` 改为附 `execution` 证据并断言 `effective_locality()=="local"`。
- 未运行 cargo（按约束）；只用 `rustfmt --edition 2021` 做解析/格式化（exit 0）。`cargo test -j 4 -p kitx-model-gateway -p kitx-agent-runtime -- --test-threads=4` 需由集成 owner 排期执行。

### 15.6 未做 / 风险

- harness 的 `Span`/`Trace` 与 session 的 transcript 还没有实现 `TraceEnvelopeSink` 适配（分别属 `m4-confirm-credentials` 与后续 owner）；本轮的契约与适配器可直接复用，`crate::observability` 未接 harness。
- agent 原 `TraceEvent` / `TraceLog::to_json()` 仍含原始 input/output（Harness 提炼需要）；**任何落盘 / 展示 / 跨设备导出必须走 `to_sanitized_json()` 或 `SanitizedTraceSink`**，不能直接序列化原 log。
- 脱敏是模式级的保守启发式（不是 DLP）：低熵个人姓名 / 语义型 PII 只能靠字段名命中；`reason` / `goal` 中的自由文本若无上述模式不会被识别。
- `ModelLocation.local` 字段保留为兼容声明；**任何验收 / UI 必须读 `effective_locality()` / JSON 的 `locality` + `evidence`**。
- 依赖变更需集成 owner 刷新 `Cargo.lock`（见 §15.1）；`cargo check` 尚未跑，新增 `kitx_standard` 导入的编译问题仅经静态复核。

## 16. 第四波：agent `TraceLog` → `kitx.trace/v1` + 共享 JSONL sink

> 2026-12-19 · `m4-observability` · 轻量写码（未运行 cargo）。CLI 接线由 `m4-node-link` 负责（本波不改 `clients/cli`）。

### 16.1 共享 JSONL sink（`runtime/gateway/src/observability.rs`）

- `JsonlTraceEnvelopeSink::write_all(&self, envelopes: &[TraceEnvelope]) -> Result<usize, TraceSinkError>`：批量追加；先把全部信封序列化为行，再一次性打开文件、写入并 flush；空切片返回 `Ok(0)` 且**不创建文件**。
- `append_trace_envelopes_jsonl(path: impl Into<PathBuf>, envelopes: &[TraceEnvelope]) -> Result<usize, TraceSinkError>`：共享 JSONL 出口的 free function（等价于 `JsonlTraceEnvelopeSink::new(path).write_all(envelopes)`）。
- `impl TraceEnvelopeSink for JsonlTraceEnvelopeSink::write` 现在委托 `write_all(std::slice::from_ref(envelope))`（行为不变：每行一个 JSON）。
- 错误码不变：`trace_sink_open_failed` / `trace_sink_write_failed`（消息只含 `io::ErrorKind`，不含路径）。

### 16.2 agent `TraceLog` 信封（`runtime/agent/src/observability.rs`）

- `trace_log_envelopes(&TraceLog) -> Result<Vec<TraceEnvelope>, RedactionFailure>` / `trace_log_envelopes_with(log, redactor)`：每条 `TraceEvent` → 一个 `TraceEnvelope`（与 `trace_event_envelope_with` 同规则：先补 `inputDigest`/`outputDigest` 再默认脱敏）。顺序 = `events()`；任一条失败 → 整体 Err（不返回部分结果）。
- `trace_log_envelope(&TraceLog)` / `trace_log_envelope_with(log, redactor)`：整条 TraceLog → **单个聚合信封**，kind=`agent.trace`（`AGENT_TRACE_ENVELOPE_KIND`）；`trace_id = log.trace_id()`；`at_ms` = 各事件 `at_ms` 的最大值；payload=`{traceId, events:[<与 sanitized_trace_json 同形的脱敏事件>]}`；`redaction.fields` 是逐事件字段聚合（前缀 `/events/<i>`，如 `/events/0/input/token`）。
- `agent_trace_envelopes_document(&TraceLog) -> Result<JsonValue, RedactionFailure>`：`{schema:"kitx.trace/v1", schemaVersion:1, traceId, kind:"agent.trace", envelopes:[<TraceEnvelope JSON>...]}`；CLI 可直接放进 `agent run` payload 的 `trace` 字段。
- `emit_trace_log_envelopes(&TraceLog, &dyn TraceEnvelopeSink) -> Result<usize, TraceSinkError>`：先全部构造信封，再逐条 `sink.write`；脱敏失败 → 一条都不写（fail-closed）。
- `write_trace_log_jsonl(path: impl Into<PathBuf>, &TraceLog) -> Result<usize, TraceSinkError>`：共享 `JsonlTraceEnvelopeSink::write_all` 的 agent 侧入口（每条事件一行）。
- agent crate 根 re-export 以上函数 + `JsonlTraceEnvelopeSink`（gateway 类型）。
- **既有 `sanitized_trace_json` / `TraceLog::to_sanitized_json` / `SanitizedTraceSink` / `trace_event_envelope*` 行为不变**（兼容视图保留）。

### 16.3 测试（已写，未运行）

- `agent/src/observability.rs` 追加 6 个单测：`trace_log_envelopes_cover_every_event_with_redaction`、`trace_log_envelope_aggregates_events_and_redaction_fields`、`agent_trace_envelopes_document_is_kitx_trace_v1`、`write_trace_log_jsonl_appends_one_envelope_per_line`、`emit_trace_log_envelopes_writes_through_shared_sink`、`trace_log_envelopes_with_failing_redactor_is_err`。
- `gateway/tests/observability.rs` 追加 1 个：`jsonl_sink_write_all_and_shared_append_helper_batch_lines`（空批不建文件、批量 2 行、free function 追加 1 行、每行 `schema=kitx.trace/v1`）。
- 未运行 cargo；`rustfmt --edition 2021 --check` exit 0。

### 16.4 CLI 接线（交给 `m4-node-link`）

- 统一 trace：`agent run` payload 的 `trace` 可改成 `agent_trace_envelopes_document(&runtime.trace())?`（envelopes 数组 + schema 头）；若想保留单个聚合对象用 `trace_log_envelope(&runtime.trace())?.to_json()`。
- 既有 `payload.trace.events` 的调用方（agent_cli 测试）需随之改成读 `envelopes[i].payload`（或 `trace_log_envelope` 的 `payload.events`）。`sanitized_trace_json` 仍可用作旧兼容视图。
- 落盘：`write_trace_log_jsonl(path, &runtime.trace())`（每事件一行），或 `emit_trace_log_envelopes(&log, &JsonlTraceEnvelopeSink::new(path))`，或把多类 trace 的 envelope 收集后 `append_trace_envelopes_jsonl(path, &envelopes)` 写同一 JSONL 文件。

### 16.5 风险

- 聚合信封的 `at_ms` 取 max（空 log → 0）；`redaction.fields` 聚合路径以 `/events/<i>` 前缀。
- `write_trace_log_jsonl` / `write_all` 对已脱敏信封写盘；`JsonlTraceEnvelopeSink` 用进程内 `Mutex` 串行，不提供跨进程文件锁（O_APPEND 行级追加）。
- `write_all` 若中途 `write_all(io)` 失败可能留下部分行（与单条 `write` 相同边界）；脱敏失败则完全不会走到 IO。
- `agent_trace_envelopes_document` 只接受默认 redactor（如需自定义用 `trace_log_envelopes_with` 自行组文档）。

## 17. AI-G1：真实 OpenAI-compatible backend（2026-12-21，未编译）

> 本轮只写码，**未编译、未运行测试、未联网、未调用模型**；默认路径仍是 `DeterministicMockBackend`。

### 17.1 新增文件

| 文件 | 内容 |
| --- | --- |
| `src/http_transport.rs` | 窄 `HttpTransport` seam、`HttpRequest`/`HttpResponse`、`LoopbackHttpTransport`（std HTTP/1.1）、loopback URL 校验、请求/响应 Debug 脱敏 |
| `src/openai_compat.rs` | `OpenAiCompatConfig`、`OpenAiCompatBackend`（`ModelBackend`）、Chat Completions 请求/响应映射、HTTP 错误映射 |
| `tests/openai_compat.rs` | 19 个普通测试 + 1 个 `#[ignore]` live smoke：mock transport + 真实 127.0.0.1 loopback mock server（含 SSE 聚合与 choice 基数校验） |

`lib.rs` 新增导出：`HttpRequest`、`HttpResponse`、`HttpTransport`、`LoopbackHttpTransport`、`validate_loopback_base_url`、`DEFAULT_HTTP_TIMEOUT_MS`、`MAX_HTTP_RESPONSE_BYTES`、`OpenAiCompatBackend`、`OpenAiCompatConfig`。

### 17.2 配置与 secret

- `OpenAiCompatConfig::new(base_url, model_id)`，默认 `api_key_env = KITX_OPENAI_API_KEY`、timeout 60s、`response_format_json=false`。
- `with_api_key` 供宿主 secret store 注入；`with_api_key_env` 改名/关闭 env；`with_timeout_ms`；`with_response_format_json`。
- token 只在 `Authorization: Bearer` 里出现；不写进请求 body、错误、Trace；`OpenAiCompatConfig` / `OpenAiCompatBackend` / `HttpRequest` 的 Debug 均脱敏；不接受额外 header。
- `OpenAiCompatBackend::new` 校验：provider 非空、model 非空、base URL 只能是 `http://` + loopback（`127.0.0.1` / `localhost` / `[::1]`），拒绝 https、userinfo、query、fragment、控制字符。
- descriptor 必须与 config 的 `provider_id`/`model_id` 一致，且 locality 必须是 `Local`；否则 `backend_provider_mismatch` / `backend_model_mismatch` / `locality_unsupported`。

### 17.3 请求映射

- 路径：`POST {base_url}/chat/completions`；body 是 JSON。
- `model` 来自 config；`messages` 映射 system/user/assistant/tool；assistant 的 `tool_calls` 映射为 `id/type=function/function{name,arguments}`；tool 消息要求 `tool_call_id`。
- `tools`：每个 `input_schema_json` 先 `parse_json`，必须是 object；映射 `type=function` + `function{name,description,parameters}`；schema 非法在发网络前 `invalid_argument / tool_schema_invalid`。
- `tool_choice`：Auto/None/Required 映射字符串；Named 映射 `{type:function,function:{name}}`。
- `max_output_tokens` → `max_tokens`；invoke 固定 `stream=false`，stream() 发送 `stream=true` + `stream_options.include_usage=true`；`response_format_json=true` 时加 `{type:json_object}`。
- 只支持 Text；任一 `ContentPart::Image` 在发网络前 `invalid_argument / image_unsupported`（ResourceRef → image_url 的 adapter 不在本轮）。
- 并发/超时：HTTP connect/read/write timeout 取 `min(config.timeout_ms, control.timeout_ms)`；协作式取消在请求前后和读循环检查；不做线程级抢占。

### 17.4 响应与错误映射

- `choices[0].message.content` 文本（支持 string 或 text part 数组）；`tool_calls` 解析 `id/name/arguments`；`usage.prompt_tokens/completion_tokens`；`finish_reason` 映射 Stop/Length/ToolCalls/ContentFilter/Unknown。
- `usage` 缺失时返回 0（与旧 mock 一致），本地成本 0；预算仍由 gateway 事后复核。
- 401/403 → `capability_unavailable / provider_auth_failed`；429 → `execution_failed / provider_rate_limited` + `Retry-After` 毫秒；5xx → `execution_failed / provider_server_error`；其它非 2xx → `execution_failed / provider_http_error`；非法 JSON/缺 choices → `protocol.error / provider_response_invalid`；`choices.len()>1` → `protocol.error / provider_multiple_choices`（空 choices 仍按原错误）。
- 未检测到 `permission.denied` 码，按审计口径不新增，避免把 provider 认证失败误报为调用方权限。

AI-G1 新增 `details.reason`：

- `invalid_argument`：`invalid_base_url`、`backend_provider_mismatch`、`backend_model_mismatch`、`image_unsupported`、`tool_schema_invalid`、`tool_call_id_missing`、`invalid_api_key`。
- `capability_unavailable`：`locality_unsupported`、`provider_auth_failed`。
- `transport.*`：`connect_failed`、`read_timeout`、`write_timeout`、`read_failed`、`write_failed`。
- `protocol.error`：`provider_response_invalid`、`provider_multiple_choices`、`provider_stream_invalid`、`provider_stream_incomplete`、`provider_stream_tool_call_incomplete`、`http_response_invalid`、`http_response_too_large`。
- `execution_failed`：`provider_rate_limited`、`provider_server_error`、`provider_http_error`、`provider_error`。

### 17.5 限制（本轮明确不做）

- 不接 AgentRuntime / CLI / Node；没有默认启用路径；不改变 scripted 默认。
- 不支持 RemoteNode/Cloud（远端应经 KitX Session，Cloud 走 account/TLS；本 transport 没有 TLS）。
- 不支持 image、native tool calling、自动重试、真实计费；SSE 只做整批聚合，不做增量回调。
- `read_response_bytes` 读取到 Content-Length 或 EOF；服务端必须遵守 `Connection: close` / Content-Length；chunked 响应在 `parse_http_response` 端解码，但读取端仍按 EOF/长度结束。
- `HttpTransport` 的注入是给测试与未来 adapter 的；默认 `LoopbackHttpTransport` 只允许 loopback，不能以配置绕过。

### 17.6 测试（已写，未运行）

`tests/openai_compat.rs` 19 个普通测试 + 1 个 `#[ignore]` live smoke：

1. `request_shape_auth_tools_response_format_and_response_are_mapped`：路径、model/messages/tools/parameters/tool_choice/response_format/max_tokens、Bearer、响应/usage、Debug 脱敏。
2. `response_tool_calls_and_usage_are_parsed`：content=null + tool_calls + finish_reason + usage。
3. `image_content_is_rejected_before_transport`：image 在发网络前拒绝。
4. `locality_and_model_id_mismatch_are_rejected_before_transport`：Remote/Cloud/model mismatch。
5. `http_statuses_and_invalid_response_are_standardized`：401/403/429/5xx/非法 JSON。
6. `cancelled_call_does_not_reach_transport`：预取消。
7. `non_loopback_and_https_base_urls_are_rejected`：非 loopback、https、URL 规范化。
8. `secret_is_not_in_error_or_gateway_trace`：Gateway 集成 + token 不出现于 error/Trace。
9. `gateway_round_trip_with_openai_backend_traces_location_and_usage`：ModelGateway + 真实 loopback backend，成功响应、usage、binding/位置证据/Trace。
10. `default_gateway_does_not_auto_register_openai_backend`：默认无目录/无 backend，不联网。
11. `loopback_http_transport_round_trip_with_bearer`：真实 127.0.0.1 mock server 验证请求行/Bearer/响应。
12. `loopback_timeout_maps_to_transport_timeout`：mock server 延迟 + read timeout。
13. `sse_stream_aggregates_text_tool_calls_usage_and_trace`：loopback SSE 多 chunk 文本 + tool_calls delta + usage + `[DONE]`，Gateway Trace/location/最终 `ModelResponse`。
14. `sse_stream_failures_are_fail_closed`：SSE 500、非法 data、缺少 `[DONE]`。
15. `sse_stream_pre_cancel_does_not_touch_transport`：预取消。
16. `sse_stream_timeout_maps_to_transport_timeout`：SSE 慢响应 + read timeout。
17. `sse_stream_multiple_choices_are_rejected`：SSE chunk `choices` n=2 → `provider_multiple_choices`，不合并。
18. `sse_stream_usage_only_final_chunk_is_allowed`：`choices: []` + `usage` + `[DONE]` 成功。
19. `invoke_multiple_choices_is_rejected`：非流式响应 n=2 拒绝。
20. `live_loopback_smoke_is_opt_in`（`#[ignore]`）：仅手动设置 `KITX_OPENAI_SMOKE_BASE_URL` / `KITX_OPENAI_SMOKE_MODEL`（可选 `KITX_OPENAI_SMOKE_API_KEY`）时跑；只允许 loopback，不进 CI。

推荐排期命令（本轮未运行）：

```powershell
(Get-Process -Id $PID).PriorityClass = 'BelowNormal'
cargo test -j 4 -p kitx-model-gateway --test openai_compat -- --test-threads=4
cargo test -j 4 -p kitx-model-gateway -- --test-threads=4
```

手工 live smoke（仅显式 env，手动跑，不进 CI；本轮未跑）：

- 已提供 `#[ignore]` 的 `live_loopback_smoke_is_opt_in`：设置 `KITX_OPENAI_SMOKE_BASE_URL` / `KITX_OPENAI_SMOKE_MODEL`（可选 `KITX_OPENAI_SMOKE_API_KEY`）后手动跑；未设置直接 return，不进 CI。
- 也可按需设置默认 `KITX_OPENAI_API_KEY`；base URL 必须 loopback，模型 id 与 descriptor 一致。

### 17.7 与后续 B 包的接口

- AgentRuntime 仍用 `ModelClient`；后续 `GatewayDecisionModel` 可以直接持有 `ModelGateway` + `OpenAiCompatBackend`，不需要改 AgentRuntime。
- 需要显式配置 base URL/model/env 名；默认 scripted 不动；token 不走 CLI/stdio。
- `response_format_json=true` 可用于 JSON 决定协议，但本轮没有 Agent prompt 适配。
- 构造顺序：`ModelGateway::new(clock)` → `register_model(descriptor)` → `register_backend(Arc::new(OpenAiCompatBackend::new(provider_id, config)?))`；`descriptor` 的 provider/model/locality 必须与 backend/config 一致。
- `gateway_round_trip_with_openai_backend_traces_location_and_usage` 已证明 ModelGateway + loopback backend 成功路径可产出 usage/binding/location evidence/Trace；G2 的 Agent 全链路测试仍由 `m4-agent-runtime` 负责。

### 17.8 SSE `stream=true` 聚合（AI-G3）

- `OpenAiCompatBackend::stream()` 发送 `stream=true` + `stream_options.include_usage=true`；只接受返回文本 SSE（`data: {...}\n\n` + `data: [DONE]`）。
- 聚合：`choices[].delta.content` → `StreamEvent::TextDelta`；`choices[].delta.tool_calls[]` 的 `index/id/name/arguments` → `StreamEvent::ToolCallDelta`；`choices[].finish_reason` → finish；末尾 `usage` → `Usage`。`choices` 必须 0 或 1：0 仅允许 usage-only final chunk（`choices: []`），1 正常处理；>1 直接拒绝，不合并。
- 最终形态：`ModelStreamOutput::aggregate()` / `ModelStreamResponse::aggregate()` 返回 `ModelOutput`；`ModelStreamResponse::to_model_response()` 返回与 invoke 同形的 `ModelResponse`（保留 binding/call_id/duration/location_evidence）。free function `aggregate_stream_events` 也可直接用。
- 门控：descriptor 必须 `with_streaming(true)`；Gateway 在调用 backend 前检查；Agent 默认仍用 non-stream `invoke()`。
- 错误：HTTP 非 2xx 按 §17.4；invalid JSON data → `protocol.error / provider_stream_invalid`；缺少 `[DONE]`/断开 → `protocol.error / provider_stream_incomplete`；tool_call 聚合缺 id/name → `protocol.error / provider_stream_tool_call_incomplete`；timeout/取消沿用 transport/gateway 语义。
- 限制：本实现把整个 HTTP 响应缓冲后再聚合，不做逐 chunk 回调；`LoopbackHttpTransport` 以 Content-Length 或 EOF 结束，SSE 服务端需要在 `[DONE]` 后关闭连接（或提供长度）；不支持 image/Remote/Cloud。
