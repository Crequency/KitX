# kitx-workflow（M4 · Workflow IR 与执行引擎）

类型化数据流图的 IR、图校验与确定性执行引擎。**IR 是唯一真相**：蓝图编辑器、
文本 DSL、Trace 提取、AI 生成，产出的都是同一种 `Workflow` JSON。

-- 只依赖 `kitx-standard`（JSON 与 KTM 类型校验）与 `kitx-model-gateway`（仅统一 Trace
  信封/默认脱敏契约，见第三波）；与 Kernel / Provider / Remote 全部通过 trait 解耦，
  kernel 适配器在 `kernel-adapter` feature 后提供。
- 零第三方依赖，风格与 `runtime/kernel`、`sdk/rust` 一致（手写 JSON、无 serde）。

## 模块

| 文件 | 内容 |
|---|---|
| `src/ir.rs` | `Workflow` / `Node` / `NodeKind` / `Source` / 声明与构造器 |
| `src/codec.rs` | IR 的 JSON 编解码（`to_json` / `from_json` / `load`）与边规范化 |
| `src/types.rs` | `PortType`：复用 KTM 类型表达式 + workflow 的 `unit`，赋值兼容判定与值校验 |
| `src/validate.rs` | 图校验：结构、端口、类型、引用、权能、资源、无环、需求清单 |
| `src/engine.rs` | 执行引擎：拓扑调度、数据传递、失败/取消/超时/预算、每节点记录 |
| `src/run.rs` | `RunResult` / `RunRecord` / `NodeRunRecord` / `TraceEvent` |
| `src/draft.rs` | `WorkflowDraft`：Trace/Agent 提取的候选图，确认后才 `accept` |
| `src/ports.rs` | 四个接缝 trait + `Budget` / `Usage` / `CancelToken` / `ActorRef` |
| `src/kernel_adapter.rs` | `KernelCatalog` / `KernelInvoker`（feature `kernel-adapter`） |
| `src/observability.rs` | 第三波：`TraceEvent` / `RunRecord` / `RunResult` → `kitx.trace/v1` 信封 + 默认脱敏 + digest（见「第三波」） |

## 图模型要点

- **节点**：`capability`（能力实例 + 端口绑定）、`branch`、`compare`、`map`、
  `constant`、`approval`。
- **连线**：`Edge { fromNode, fromPort, toNode, toPort }`。作者只写
  `{"kind":"ref","node":"n1","port":"os"}` 也可以：`normalize()` 会派生缺失的边，
  校验报告的 `normalizedEdges` 会如实记录补了几条。
- **端口类型**：直接使用能力契约的 KTM 类型表达式；`unit` 是 workflow 扩展（仅内部）。
  赋值兼容只允许三种放宽：`Json` 接受一切、`T → Optional<T>`、`List<Json>` 接受任意元素
  类型的列表。**不做隐式数值/字符串转换**，类型不匹配必须显式插入转换能力节点。
- **条件**：`compare` 产出 `Bool`；`branch` 把条件展开成互斥的 `then` / `else` 两个
  `Bool` 端口；下游节点用 `when` 引用其一。这样「分支」不需要表达式语言。
- **显式输入判定**：`CompareOp::IsProvided` 的左操作数必须是 `Source::Input`，语义是
  「该名字是否出现在 `RunOptions.inputs`」——**不含**引擎补的默认值。
- **汇合**：`NodeKind::Select { condition, if_true, if_false, ty }` 是纯节点，按条件选一支输出
  `value`；只解析被选中的分支、也只等它的上游就绪，`ty` 显式声明时对两个分支做类型检查，
  Trace 的 `node.succeeded.detail.selected` 记录选中了哪一支。**它不裁决执行**：未选分支的
  节点仍会跑，要跳过必须给那个节点加 `when` 守卫（见「执行语义 4.2」）。典型用法：「默认取最新照片，输入显式给了
  照片就直接用」——这是图上可静态检查的汇合，不是引擎偷偷跳过节点。
- **控制依赖**：`when` 与模板占位符 `{{node.port}}` 引用上游时，`normalize` 会补一条伪端口边
  （`__when` / `__dep`），保证拓扑序正确；伪端口不参与能力输入，蓝图应渲染成控制线。
- **循环**：只有 `map`（对列表逐项调用同一个能力，`maxItems` 保护）。**图内不允许环**，
  校验用 Kahn 排序检测并报 `edge.cycle`。
- **并行**：并行是图的属性（一个节点有多个上游即可并行），`policy.maxConcurrency`
  是声明的上限。当前引擎是确定性串行执行器，不拥有线程。

## 样例（M4 验收场景）

`tests/fixtures/photo-to-wallpaper.json` 用到的能力全部是 `standard/samples/contracts/` 里的**正式 ID**
（kebab-case；能力标识 = 命名空间 + 名称 + 主版本）：

| 节点 | 正式能力 ID | 契约 effects / approval |
|---|---|---|
| gallery | `kitx.gallery.latest-image@1` | reads / optional |
| style | `kitx.image.style-transfer@1` | reads / optional |
| wallpaper（及 approval 的目标） | `kitx.desktop.set-wallpaper@1` | writes / required |

测试里的 `CapabilitySignature` 是**替身**（类型与语义字段按正式契约要点抄录，不宣称一致性）：
其中 `set-wallpaper` 的 `approval=required` 在测试替身里只声明了 `writes`（同样会被
`check_approval_gates` 要求审批祖先），`contract.approval_required` 的强制路径另用
`kitx.fs.write` 的替身覆盖。

## 执行语义

1. `Engine::run` **先 `validate` 原始图**（这样冲突数据边 `edge.duplicate_input` 不会被
   normalize 静默去重掉），再 clone + `normalize` 交给调度；不通过则 `RunStatus::Invalid`，
   一个节点都不执行（这是「拒绝执行比执行一半好」的取舍）。
2. 补齐工作流输入的缺省值；缺必填输入同样 `Invalid`。
3. 按拓扑序逐节点：取消检查 → 运行级期限检查 → 上游可用性 → `when` → 解析输入 →
   预算检查 → 调用。上游非 `Succeeded` 时下游 `Skipped`（数据不可用，不猜）。
4. 失败按节点 `onError`：`fail` 终止整次运行，`continue` 继续但该节点不产出数据
   （校验已禁止它有下游数据依赖）。
4.1 **副作用必须先审批（fail-closed）**：只有 `pure` / `reads` 视为不改变状态；其余
   （`writes` / `external` / `destructive` / **未知词** / **未声明 effects**）都要求节点有
   Approval 祖先（沿任意入边可达），否则 Error `node.missing_approval_gate`；契约声明
   `semantics.approval = required` 的能力更严格，报 `contract.approval_required`。
   IR 里**没有**任何豁免字段——作者与 AI 都不能在图上给自己开审批后门。
   审批被拒绝时该节点是 Failed，下游被跳过，所以副作用不会发生。能力契约解析不到时发
   `capability.effects_unknown` 警告（不伪造"已审核"）。
4.1.1 **审批声明必须与门禁对象一致**：Approval 节点带了 `approvalCapability`（例如
   `kitx.desktop.set-wallpaper@1`）时，它门禁的 effectful 节点必须是同一 `capability@major`
   （不一致报 `approval.capability_mismatch`）；省略 `approvalCapability` 即**通用审批**，
   对任意需要审批的节点有效。这样"挂一个审批声明别的能力"不能用来冒充门禁。
4.1.2 **审批卡材料与 approvalId**（R3-P2-2 / R7 审批上下文）：`ApprovalRequest` 除了 prompt /
   capability / permissions / effects，还带
   - `approvalId`（`approval_id_for(run_id, node_id)` = `<run_id>/<node_id>`；`approval.requested`
     与 `approval.decided` 两个事件、以及 `ApprovalReport.approval_id` 都用同一个 id，可逐卡批准/对账）；
   - `gates`：被这张卡门禁的节点 id（从 Approval 节点沿边可达、需要审批的节点，按图序）；
   - `inputs`：每条 `ApprovalInputSummary` = node / port / type / source / resolved / digest / description；
   - `resources`：每条 `ApprovalResourceSummary` = fileId / mediaType / size / revision / digest（资源自身摘要）；
   - `materialDigest`：整包材料的 sha256（没有 gates 时为 None）。
   **只给摘要与结构描述，不给原文**：字符串只说「string · N 字符」，对象只说字段名，资源只说元数据；
   `digest` 是 KCJ 规范化 JSON 的 sha256 —— 审批卡能核对"是不是这张图"，但拿不到图片/文本原文。
   审批时来源节点尚未成功的输入 `resolved=false`（只记引用，不伪造 digest）。
   `approval.decided` 的 detail 里同样带 `approvalId` 与 `materialDigest`。
4.2 **汇合节点只做值汇合**：`Select` 不裁决执行——未选分支的源节点仍会按图执行（可能取照片、
   触发权限）。想让它不执行，就给该节点加 `when` 守卫（`compare(IsProvided) → branch → when`），
   `Select` 会只等被选中分支；校验对"分支源是能力节点且无守卫"给
   `select.unselected_branch_runs` 告警。
5. 取消是请求：节点边界立即生效；已开始节点的取消由 invoker 协作确认
   （`InvokeError::Cancelled`）。
6. 超时是绝对期限：`node.timeoutMs` 与运行级 deadline 取小，通过
   `InvokeContext.deadline_ms` 传给 invoker。**结果已拿到但超过期限时保留结果并记录**
   `deadlineOverran`（对应 08 §3 的 Unknown 边界，不假装遵守）。
7. 预算：`maxNodes` / `maxCalls` / `maxBytes` / `costUnits`，为 0 表示不设上限。

## 最小用法

```rust
use kitx_workflow::{CapabilityRef, Engine, Node, RunOptions, Source, Workflow};

let workflow = Workflow::new("wf-greet", "打招呼")
    .with_node(Node::capability("info", CapabilityRef::new("kitx.system.info", 1)))
    .with_node(
        Node::capability("greet", CapabilityRef::new("kitx.example.greet", 1))
            .with_binding("name", Source::reference("info", "os")),
    );

let engine = Engine::with_defaults(&invoker, &catalog);
let result = engine.run(&workflow, &RunOptions::default());
assert!(result.succeeded());
```

## features

| feature | 作用 |
|---|---|
| `kernel-adapter` | 编译 `KernelCatalog` / `KernelInvoker`（接 `kitx-kernel`） |
| `test-support` | 仅测试/演示：启用 `AllowAllBroker`（无条件批准）。**生产构建不要开** |

`AllowAllBroker` 在默认构建与普通依赖里根本不存在（`#[cfg(any(test, feature = "test-support"))]`），
避免集成方误用它静默放行副作用；真实审批必须由 `ApprovalBroker` 的实现（Agent Runtime / Node）提供。

## 构建 / 测试（重任务，必须限流）

```powershell
(Get-Process -Id $PID).PriorityClass = 'BelowNormal'
cargo test -j 4 -p kitx-workflow -- --test-threads=4
```

**注意**：本 crate 的 `Cargo.toml` 内有 `[workspace]`（与 `sdk/rust` 同样的处理），
因为根 `Cargo.toml` 的 members 本轮未包含 `runtime/workflow`。集成 owner 把它加入
根 members 后，必须删除该 `[workspace]` 段。

## 未实现（详见仓库外 relaunch 记录）

- 变量写回（`var` 目前只读初值）、任意图内循环、`while`、子图/子工作流调用。
- 真实并行执行（不拥有线程）、墙钟强制超时（需 Node 定时器）。
- 绑定解析（`pinned/compatible/dynamic` 只做声明与记录，实际选 Provider 归 capability-index
  与 Kernel）。
- 命名类型 `ref` 的展开（需要契约的 `types` 表；当前按 KTM 表达式原样比较）。

## 第三波：统一 Trace 信封（`src/observability.rs`）

> 2026-12-19 · `m4-observability` · 轻量写码（未运行 cargo）。

- 新增依赖：`kitx-model-gateway = { workspace = true }`（仅用 `kitx_model_gateway::observability`；无第三方依赖、无 cycle）。
- 新增 `pub mod observability`，并从 crate 根 re-export 主要函数。
- **单条事件**：`trace_event_envelope(&TraceEvent)` / `trace_event_envelope_with(..., &dyn TraceRedactor)`。
  `kind = TraceEventKind::as_str()`（`node.skipped` 等），`trace_id = event.trace_id`，`at_ms = event.at_ms`；
  payload 是 `TraceEvent::to_json()` 再加 `detailDigest`（脱敏前 `detail` 的 KCJ/`sha256:` 摘要），随后走默认 redactor。
- **整次运行**：`run_result_envelope(&RunResult)`（kind=`workflow.run`）、`run_record_envelope(&RunRecord)`
  （kind=`workflow.record`）；payload 是 `to_json()` + 摘要：`outputsDigest`、`inputsDigest` / `portsDigest` /
  `outputDigest`（每节点）、`traceDigest`、`detailDigest`（每条 trace），**再**脱敏。
- **事件列表**：`run_record_trace_envelopes(&RunRecord)` / `run_result_trace_envelopes(&RunResult)`
  （每条 trace 一个信封，任一条失败 → 整体 Err，不返回部分结果）。
- **脱敏兼容视图**（与现有 `to_json()` 同形，追加 `redaction`）：
  - `sanitized_workflow_trace_json(&RunRecord)` → `{traceId, runId, events:[脱敏后的 TraceEvent], redaction:{policy,fields}}`；
  - `sanitized_run_result_json(&RunResult)` → 与 `RunResult::to_json()` 同形（outputs / nodes / record / validation 全部脱敏）；
  - `sanitized_run_record_json(&RunRecord)`；以上都有 `_with(redactor)` 变体。
- **统一 sink 写入**：`emit_run_result_envelopes(&RunResult, &dyn TraceEnvelopeSink)`、`emit_run_result_envelope(...)`；
  先全部构造（任一条脱敏失败 → 一条都不写，fail-closed），再逐条 `sink.write`。
- 原始 `TraceEvent::to_json()` / `RunRecord::to_json()` / `RunResult::to_json()` **不变**（Harness 提取草稿仍读原值）；
  对外展示 / 落盘 / 跨设备导出应走脱敏视图或统一 sink。
- 脱敏策略复用 gateway 的 `TraceRedactionPolicy`（字段名 + 值模式：token/password/路径/邮箱/手机号/…）；
  `TraceEvent.detail` 中的 `resolvedInputs`、`RunRecord.nodes[].inputs/ports/output`、`RunResult.outputs` 里的
  路径/凭据/个人信息会被替换为 `[REDACTED]` / `[REDACTED:<rule>]`，敏感原文不落脱敏结果；摘要保留以便对账。
- 测试（未运行）：`tests/observability.rs` 5 个 `#[test]`（事件脱敏 + digest、RunResult 信封、兼容视图、全量脱敏 + emit、失败 redactor fail-closed）。
