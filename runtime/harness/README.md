# kitx-harness · M4 Trace→Workflow 与最小 Harness

> 责任人：`m4-trace-harness`（收尾 `m4-harness-select-fix`）｜2026-12-20｜状态：**第五/六波：真实执行结果 → Draft + R9-P2-1 Redacted fail-closed 已落盘；未编译、未运行测试**（M4 共同约束，由集成 owner 收口）。
> 写范围：`runtime/harness/**`（package `kitx-harness`）与本模块记录（仓库外的 relaunch 记录，不随仓库分发）；未改其它模块、未改 `standard/**`。
> 依据：`roadmap.md` M4 验收、`06-ai-native-runtime.md` §1–§6、`capability-and-workflow.md` §3–§5、`08-kernel-execution-roadmap.md` §4–§7。

## 0. 一句话

`kitx-harness` 把「一次成功执行」变成「可复用、可审查、可重跑的工作流」：Agent 按能力索引规划 → 解析绑定并指出缺失实现 → 按 AutonomyLevel 申请安装/授权 → 执行并写结构化 Trace → **从 Trace 提取 Workflow 草稿**（脱敏、标注敏感与非确定性）→ 用户确认后提升为 Workflow（锁定绑定）→ 换一张照片实例化重跑并核对模型位置、权限与实际绑定。

## 1. 代码地图

| 文件 | 内容 |
|---|---|
| `src/json.rs` | 零依赖 JSON 编码（Trace/Draft 导出与演示输出；正式实现应复用 `kitx-standard` 的 `JsonValue`） |
| `src/value.rs` | `Value` / `ResourceRef`、FNV-1a 64 位摘要（**不是**密码学，`DIGEST_SCHEME` 显式标注）、`types_compatible`、路径启发式 |
| `src/model.rs` | `ModelLocation`（local / remote-node / cloud）、`ModelPlacement`、`ModelDescriptor`、`ModelRunRequest/Response`、`ModelUsage` |
| `src/capability.rs` | `CapabilityCard`（含 `traits.selection`）、`Device`、`Implementation`、`BindingInfo`、`PackageOffer`、`Requirement/Constraints`、`Resolution`、`BindingPolicy` |
| `src/autonomy.rs` | `AutonomyLevel` 三档、`ActionClass`、`ActionFacts`、`PolicyOutcome`、`ApprovalRequest/Decision/Scope`、`AutonomyPolicySet` |
| `src/trace.rs` | 结构化 Trace：`Span`（capability/binding/inputs/outputs/approval/control/modelUsage/cost/耗时）、`InputSource`、`ApprovalRef`、`ControlInfo`、`Trace` 与 JSON/文本渲染 |
| `src/observability.rs` | 第三波：`Trace`/`Span` → `kitx.trace/v1` 信封 + 默认脱敏 + `valueDigest`/`intentDigest`；`sanitized_harness_trace_json`（见「第三波」） |
| `src/traits.rs` | 与外部模块的缝：`CapabilityIndex`、`Registry`、`DeviceDirectory`、`BindingResolver`、`ModelGateway`、`Installer`、`GrantStore`、`AutonomyPolicy`、`Approver`、`Session`、`Executor`、`Clock` |
| `src/draft.rs` | **Trace → WorkflowDraft 提取器** + 审查项/诊断 + `confirm()` 守卫 + JSON/文本渲染 |
| `src/import.rs` | 第五波：`kitx_workflow::RunResult` / `run --json` / `--trace-out` JSONL → harness `Trace`；Control span 还原 select、`[REDACTED]` → `Value::Redacted`、workflow 可选、`CatalogCapabilityIndex`（见 §12） |
| `src/workflow.rs` | 确认后的 `Workflow`、`WorkflowInstance`（重跑：重验绑定、重查 Grant、select 值汇合 + when 守卫/Skipped 事实、写 Trace）、`RunError` |
| `src/export.rs` | `Workflow::to_engine_workflow()`：把 `NodeRole::Select` 展开为 `kitx_workflow` 四件套（compare IsProvided → branch → `when=gate.else` → select），缺守卫报错；写副作用/需审批节点生成 `<n>__approval` Approval（`approvalCapability` 指向该能力、节点 `when=approval.approved`；原守卫移到 Approval 上） |
| `src/fakes.rs` | 内存假实现：能力索引、设备、Provider 注册表、规则解析器、本地模型网关、安装器、Grant、自主性策略、审批日志、执行器、相册/桌面、`FakeWorld` 组合体 |
| `src/harness.rs` | `Agent`/`KeywordAgent`/`Plan`、`Harness`（检索 → 解析 → 补装 → 审批 → 执行 → Trace） |
| `src/scenario.rs` | 验收场景编排与 24 项检查、文本/JSON 报告 |
| `src/bin/kitx-harness-demo.rs` | `cargo run --bin kitx-harness-demo` 打印完整过程；检查失败时非零退出 |
| `tests/draft_extraction.rs` | 提取器单测（8 个，未运行） |
| `tests/scenario.rs` | 验收/重跑/绑定篡改测试（6 个，未运行） |
| `tests/select_guard.rs` | P1-6：显式照片跳过 gallery / 未给照片执行 / 缺守卫阻塞 / 导出 JSON 与 `kitx_workflow::Engine` 对拍 / 确认后守卫仍在；P1-R2-C：验收图导出 validate 通过且 set-wallpaper 有 Approval 祖先、denied 时 set-wallpaper invoker 0 次（7 个，未运行） |
| `tests/observability.rs` | 第三波：Span/Trace 信封脱敏 + digest、兼容视图、fail-closed、统一 sink（5 个，未运行） |
| `tests/import.rs` | 第五/六波：run JSON 无 workflow / 有 workflow / JSONL envelope / 脱敏占位 / typed `RunResult` / 未知顶层字段 / 真实 scenario trace（select+approval+ResourceRef）/ Redacted 拒绝确认与导出（8 个，未运行） |

## 2. 契约（trait 表）

| trait | 谁实现（本轮 / 真实） | 说明 |
|---|---|---|
| `CapabilityIndex::search/card` | `InMemoryIndex` / M4 `capability-index` | 按**契约**检索卡片；不充当权限依据，不编造能力 |
| `Registry::implementations/offers` | `InMemoryRegistry` / kernel catalogue + packages | Provider × 设备可用性、可安装包 |
| `DeviceDirectory` | `InMemoryDevices` / M3 identity + network directory | 设备角色、信任等级、在线状态 |
| `BindingResolver::resolve` | `RuleResolver` / kernel router | 硬约束过滤（隐私、角色、模型、成本）→ 绑定或明确缺口 |
| `ModelGateway::catalog/run` | `LocalModelGateway` / M4 `model-gateway` | 模型目录与推理；`ModelPlacement` 记录落点 |
| `Installer::propose/install` | `InMemoryInstaller` / M2 `kitx-packages` | 安装必须带用户批准；签名/信任等级在审批卡展示 |
| `GrantStore::status/record` | `InMemoryGrants` / governance | Grant 与 AutonomyLevel 分开；AI 不能自己发 Grant |
| `AutonomyPolicy::level/decide` | `DemoAutonomy` / M4 `agent-runtime` | 三档；`ModelDecides` 自动决定必须留痕 |
| `Approver::review` | `ApprovalLog`（模拟用户）/ Console/Harness UI | 挂起 → 审批卡 → 决定 + Scope |
| `Session::id/append/messages` | `InMemorySession` / M4 `session-memory` | 消息与审批记录；持久化/会话锁不在本 crate |
| `Executor::binding_status/execute` | `FakeExecutor` / kernel + provider runtime | 执行前核验绑定仍有效；执行后返回输出/费用/模型用量 |
| `Agent::plan` | `KeywordAgent` / M4 `agent-runtime` | 意图 → 步骤（Requirement + 参数 + 依赖） |
| `Clock` | `ManualClock` / 真实时钟 | 演示可复现的时间线 |

## 3. Trace → WorkflowDraft 规则

提取是确定性的：同一 Trace + 同一索引必得同一草稿（`tests/scenario.rs::extraction_is_deterministic_for_the_same_trace`）。

| # | 规则 | 依据 |
|---|---|---|
| 1 | 只保留 `Succeeded` 的 capability span；Agent 对话 / 纯模型规划 span 丢弃；审批、安装 span 不是工作流节点 | 06 §6「去掉纯聊天内容」 |
| 2 | 输入 `Upstream` → 连线；若上游是 `select` 控制节点 → 按当次 `selected` 还原：`if_true` 生成显式输入 + `provided-input` 审查项，`if_false` 连到该支能力节点 | Trace `InputSource` + `Span.control` |
| 3 | 输入 `UtteranceDerived` → 常量 + Info 审查项（说明来自用户原话，确认后固化） | 06 §6「自由参数提炼为 inputs」 |
| 4 | 输入 `Constant` / `Environment` → 常量（`Environment` 另加审查项） | 同上 |
| 5 | 契约 `traits.selection`（如 `kitx.gallery.latest-image`）且输出被下游消费 → 节点标 `NodeRole::Select{input}` + **`guard = SelectElse{自己}`**，输出提炼为带 `default_selector` 的输入；**真实执行 trace 里的 Control span（`if_false` 上游）同样触发该提升**，不依赖卡片 traits；导出为四件套（见 §5） | 01 §4「不确定部分保留显式节点」/ engine `NodeKind::Select` |
| 6 | 引脚类型按契约检查；不兼容写成 **blocking** `type-mismatch` 诊断 | 01 §3.1 类型检查 |
| 7 | 上游 span 不在草稿中 → **blocking** `unresolved-input`（不允许悄悄丢依赖） | 同上 |
| 8 | 读个人数据 / 模型推理 / 写副作用 → Warning 审查项；模型落点写成 Info | 08 §7.3「脱敏 Trace」 |
| 9 | 路径类文本与「非机器可读」的个人数据文本脱敏；枚举/模式类 token 与资源摘要保留 | 08 §7.3、用户全局「内容卫生」 |
| 10 | 含模型或副作用 → `BindingPolicy::Pinned`；否则 `Compatible` | 08 §5 绑定策略 |
| 11 | 节点超过上限 → blocking `too-many-nodes`；空 Trace → blocking `empty-draft` | 本 crate 防御 |

诊断码：`empty-draft` / `too-many-nodes` / `type-mismatch` / `unknown-capability` / `missing-binding` / `unresolved-input` / `select.unselected_branch_runs`（缺守卫，**blocking**）/ `select.guard_invalid`（守卫引用不对，blocking）/ `redacted-value`（参数是脱敏占位，**blocking**；见 §12.6）。

`confirm()` 的顺序（**两阶段调权威**，P1-R4-A 修复后）：凭证与本草稿不匹配（跨草稿 / 错 scope）→ `ConfirmationMismatch`；宿主权威 `verify`（**只读**，不消费）拒绝（伪造 / 未知 / 过期 / 重放 / 吊销 / 主体或草稿不符）→ `ConfirmationRejected { code, detail }`；权威返回的 claims 与请求不自洽、或 harness 侧过期复检不通过 → `ConfirmationMismatch` / `ConfirmationRejected{code:"expired"}`；然后是**三道门禁**（全部在消费之前判定）：有 blocking 诊断（含 `confirm()` 现场重算的 `select_guard_diagnostics()`，防手改草稿绕过）→ `BlockingDiagnostics`（**不可绕过**）；空草稿 → `EmptyDraft`；Warning 未确认（看 claims.acknowledge_review）→ `ReviewNotAcknowledged`；节点缺绑定 → `MissingBinding`；**门禁全过、马上就能返回 `Workflow` 时才 `consume`**（消费凭证 + 宿主落 confirmed 事实；`consume` 只返回 `Result<(), ConfirmationRejection>`，批准事实取自已校验的 `claims`，消费成功后没有可失败步骤）；通过后生成 `Workflow`（每节点锁定实际绑定与守卫，并把批准事实写进 `workflow.approval`）。

**P1-R4-A 的语义保证**：草稿被 harness 拒绝时凭证**不被烧掉** —— 宿主存储仍是 `issued`、草稿仍是 `pending`，同一张未过期凭证对同一 `draft_id` 的干净草稿仍可确认（回归：`tests/confirm_credential.rs` 的 `rejected_draft_does_not_consume_the_credential_and_the_same_credential_still_works`、`review_and_binding_gates_do_not_consume_the_credential`、`blocked_draft_cannot_be_confirmed_even_with_valid_credential`；session 侧对应只读入口 `MemoryStore::verify_confirmation`）。

## 4. 验收场景（`scenario::run_acceptance`）

```text
用户：把手机最新照片用电脑本地模型处理成水彩画，设为电脑壁纸
  ① KeywordAgent 用索引检索三段能力（并记录查询→命中）
       kitx.gallery.latest-image@1 (phone) / kitx.image.style-transfer@1 (pc) / kitx.desktop.set-wallpaper@1 (pc)
  ② RuleResolver 解析：
       s1 → phone-1 内置实现
       s2 → 手机实现 unavailable（显存不足）；云端实现被 PersonalDevicesOnly 排除；pc-1 无实现但有可安装包
       s3 → pc-1 内置实现
  ③ AutonomyLevel：InstallPackage=Ask / GrantPermission=Ask / ModelInvocation=ModelDecides
       审批 #1 安装 kitx.styles.watercolor（Isolated、签名、权限、体积）
       审批 #2 允许读手机相册（media.read）
       模型调用：ModelDecides 自动放行（本地、零费用、无写副作用），写审计 span
       审批 #3 允许写桌面壁纸（desktop.wallpaper.write）
  ④ 执行 s1→s2→s3，写 Trace（capability + binding + inputs来源 + outputs + 费用 + 模型用量）
  ⑤ WorkflowDraft::extract → 3 节点 / image 输入（默认「手机最新」）/ 脱敏 / 三类审查标注
  ⑥ 宿主签发一次性凭证 → confirm() 校验通过后生成 Workflow（Pinned 绑定 + approval 事实）
       伪造 token 被拒（forged）；同一凭证重放被拒（replayed）；只签发 1 张凭证
  ⑦ 换一张照片：RunInputs{ image: 相册最早一张 } → select 走 if_true；gallery 带 `guard=SelectElse` → when=false → `Skipped(condition_false)`、执行器 0 次、`not_executed=[n1]` → 重验绑定 → 复用 Grant（无审批）→ 写 trace-m4-2
```

`scenario::AcceptanceReport` 提供 27 项 `Check`（能力检索、缺失实现、设备选择、审批策略、Trace 覆盖、草稿结构、脱敏、确认守卫（伪造 / 重放 / 可审计事实 / 只签发一张）、换照片、模型位置、权限复用、绑定一致、壁纸实际状态、重跑再提炼 …）。`AcceptanceReport::passed()` 为真才是一次通过的预览。

## 5. 重跑语义（对应验收句后半段）

- **不硬编码照片**：`image` 是 Workflow 输入；首次运行由选择器取「手机最新」，重跑由调用方给显式值（演示用相册最早一张）。
- **select 只做值汇合**：`NodeRole::Select{input}` 在输入已提供时走 `if_true`，否则走 `if_false`；两种情形都写 `SpanKind::Control` 的 `selected`，与引擎 `node.succeeded.detail.selected` 同形。**是否执行取数能力由该节点的 `guard: Option<NodeGuard>` 决定**：`SelectElse{select_node}` 等价于引擎的 `when = gate.else`，只在输入未显式提供时执行；没有守卫时 `if_true` 也照常执行取数节点。
- **P1-6｜内存运行时已与引擎对齐**：`if_true` 且有守卫 → gallery 记录 `SpanKind::Capability + SpanStatus::Skipped + skip_reason="condition_false"`（不再调用 Executor），Control 仍为 `selected="if_true"`；`if_true` 无守卫 → gallery 正常执行，`not_executed` 为空。`RunOutcome.not_executed` **只由 skip 事实得出**，不再由 select 分支推断。
- **P1-6｜导出四件套**：`Workflow::to_engine_workflow() -> Result<kitx_workflow::Workflow, ExportError>` 对每个 Select 节点生成：`compare("<n>__provided", IsProvided, Input(image))` → `branch("<n>__gate", ref(provided,"result"))` → 能力节点 `<n>.when = ref(gate,"else")` → `select("<n>__pick", condition=ref(gate,"then"), ifTrue=Input(image), ifFalse=ref(<n>, <output pin>), type=<pin 类型>)`；下游连线改指 `pick.value`。缺守卫返回 `ExportError::MissingGuard`；草稿阶段对应 blocking `select.unselected_branch_runs`。导出 JSON 与 `kitx_workflow::Workflow` 双向一致，`tests/select_guard.rs` 用同一个 `kitx_workflow::Engine` 对拍显式/未给照片两路。
- **P1-R2-C｜写副作用节点显式带 Approval**：引擎要求 effectful 节点有 Approval 祖先，但 harness `NodeRole` 只有 Step|Select。导出时为 `flags.writes_side_effects`、effects 呈 `writes|external|destructive|write:*`（或显式 `requires_approval` 且非读个人数据/模型）的节点生成 `<n>__approval`：`NodeKind::Approval{prompt, approvalCapability=该能力}`，并把节点改为 `when = ref(approval, "approved")`。若原节点已有 `when`（如 SelectElse），守卫先挂到 Approval 上（条件不成立时审批也跳过）。读个人数据/模型仍走 harness 运行期 Grant/ModelDecides，不注入引擎写门禁（保持 P1-6 的 gallery `Skipped/condition_false` 对拍）。`tests/select_guard.rs` 的 catalog 现由 `include_str!` 的 standard 三份正式契约 JSON 构建（同 Node `IndexCatalog` 的字段映射：request/response KTM、digest、effects、idempotency、approval、permissions、resources），导出验收图在真实契约形状下 `validate` 通过；`DenyAllBroker` 拒绝时 set-wallpaper invoker 0 次，`AllowAllBroker` 时三能力各执行一次。
- **R4-B｜正式能力 ID（无旧别名）**：harness 能力卡、注册表、Provider offer、plan、executor、场景与测试统一改用 `kitx.gallery.latest-image` / `kitx.image.style-transfer` / `kitx.desktop.set-wallpaper`（major 1）；端口同步 `photo`→`image`（gallery 另返回 `capturedAt`）、wallpaper `result`→`applied: Bool`，默认 select 输入名随输出引脚变为 `image`。旧内部名 `media.latestPhoto` / `image.styleTransfer` / `desktop.setWallpaper` **未保留 alias**（harness 无兼容映射，旧名字符串无残留）。导出 `port_type` 对 `ResourceRef<image>` 生成带 `immutable:true` 的 standard 资源类型、`DateTime`→`PortType::datetime()`，这样真实 catalog 的 KTM 精确比较能匹配；`tests/select_guard.rs` 的 catalog 直接 `include_str!` 三份 standard 契约并映射为 `CapabilitySignature`。
- **绑定必须重新核验**：`Executor::binding_status` 比较 Provider 版本与契约 revision；不一致返回 `NeedsRebind`，运行失败而不是静默换实现（`tests/scenario.rs::pinned_binding_detects_provider_upgrade`）。
- **权限复用**：Grant 记录 Scope（`Session`/`Always`）；第二次运行命中既有 Grant，不再弹审批（`manual_approvals` 为空）。
- **模型位置核对**：`RunChecks.model` 记录模型 id / 设备 / 位置，并与绑定的 pin 比对（`matched`）。

## 6. 明确没做的事（本轮边界）

1. **没有接内核**：路由、授权、取消、幂等、资源租约都在真实 Kernel / governance；本 crate 的 `Executor` 是内存假执行器。
2. **没有真实模型**：`LocalModelGateway` 用 (模型 id, 输入摘要, style, strength, 设备) 生成确定性输出摘要；它是「假模型」，不是水彩画。
3. **没有真实密码学**：资源摘要 FNV-1a 64 位；包签名是固定字符串；没有验签、没有隔离、没有沙箱。
4. **没有持久化**：Workflow / Session / Grant 都在内存；重启即丢。
5. **没有 UI**：审批卡由 `ApprovalLog` 模拟「用户点批准」。
6. **没有并发**：全部 `RefCell` + 单线程；trait 未加 `Send`/`Sync` 约束。
7. **重跑草稿会少一个节点**：显式照片重跑走 `select.if_true` 且 gallery 被守卫跳过（Trace 里有 `Skipped/condition_false` 的 gallery span），提取器不把 Skipped 能力调用当节点，因此 `draft2` 只有 2 个节点；提取器据 `select` 控制 span 生成 **无默认值的 `image` 显式输入**（`provided-input`），不产生悬空上游或阻塞诊断。若 `if_true` 分支的取数节点本身读个人数据，`draft2` 的输入敏感标记会退化为「无」（该节点没跑、Trace 里没有它的契约）；`draft1` 仍标记为个人数据。
8. **用户确认已凭证化（P1-5 已处理，剩接线）**：`ConfirmRequest` 里**没有** `user_confirmed` 布尔，只有宿主签发的一次性凭证（`ConfirmationCredential { confirmation_id, token, principal, draft_id, scope }`）+ 校验它的 `ConfirmationAuthority` 实现。
   - `WorkflowDraft::confirm(&ConfirmRequest::new(&credential, &authority, now_ms))`：先比对凭证绑定的草稿 / scope；再 `authority.verify`（只读校验 token 摘要、一次性、过期、principal、draft、scope，**不消费**）；复核 claims 与请求自洽并再查一次过期；**跑完三道门禁**（阻塞诊断 / Warning 审查项 / 绑定完整）；**最后**才 `authority.consume`（消费凭证、宿主落 confirmed 事实；返回 `Result<(), ConfirmationRejection>`，消费成功后无任何可失败步骤）。权威一旦拒绝，或门禁拒绝，凭证都不会被消费。
   - 批准事实绑进 `Workflow.approval`（`ConfirmedApproval`，字段私有、只能由 `confirm()` 构造）：`confirmationId / principal / draftId / scope / issuedAtMs / expiresAtMs / approvedAtMs / acknowledgedReview`；`Workflow::to_json()` 带 `approval`，`render_text()` 也打印。
   - 本 crate 只定义 trait：`ConfirmationAuthority::{verify, consume}`。生产实现是 **Node 侧适配器 → `kitx-agent-session`**：`verify` = `MemoryStore::verify_confirmation`（只读，不改状态），`consume` = `MemoryStore::confirm_draft`（在 `memory.lock` 内重新校验 + 原子消费 + 落盘 confirmed 事实；token 摘要 SHA-256 落盘）。`fakes::DemoConfirmationAuthority` 只是同语义的内存替身（FNV-1a 演示摘要，非密码学）。**Node 适配器**（`runtime/node/src/confirmation.rs`，由 m4-node-link 另写）已有初版，但它实现的是旧单方法 `approve`；本 trait 拆成 `verify` / `consume` 后该适配器需同步迁移（映射见上，迁移清单见仓库外的 relaunch 记录）。
   - **边界**：谁有权调用 `begin_confirmation` 是 host 的职责（本轮不涉及 Node CLI live 认证）；`ConfirmRequest::default()` / `user_confirmed` 这类自证路径已删除，旧调用点全部改为凭证路径。

## 7. 接线映射（交给 Lead 协调）

| 本 crate | 应替换为 | 需要的接口 |
|---|---|---|
| `CapabilityIndex` | `m4-capability-index` 的检索器 | `search(query, limit) -> Vec<Card>`、`card(cap, major) -> Option<Card>`；卡片需带 `traits.selection` |
| `Registry` | `kitx-kernel` catalogue + `kitx-packages` | 按契约列实现（含设备、版本、revision、模型落点）与可安装包 |
| `BindingResolver` | kernel 路由 / 08 §5 候选过滤 | `resolve(requirement) -> Bound/Missing(reasons, offers)/NoCandidate` |
| `Executor` | kernel `invoke` + provider runtime | 执行返回 outputs/cost/modelUsage；并暴露「绑定是否仍有效」的只读检查 |
| `ModelGateway` | `m4-model-gateway` | `catalog()` 与 `run()`；返回 `ModelUsage{model,node,location}` |
| `Installer` | `kitx-packages` | `propose/install`，安装前后都要审批与签名校验 |
| `GrantStore` | governance | `status/record`；生产实现要处理 `Once` 的消费与撤销 |
| `AutonomyPolicy` | `m4-agent-runtime` | 三档 + `decide()`；自动决定写审计 |
| `Session` | `m4-session-memory` | 追加消息/审批；host 单写者在 session crate |
| `ConfirmationAuthority` | Node 适配器 → `m4-session-memory`：`MemoryStore::begin_confirmation`（签发）/ `verify_confirmation`（= verify，只读）/ `confirm_draft`（= consume，原子消费 + 落盘） | `verify(draft_id, credential) -> Result<ApprovalClaims, ConfirmationRejection>`（**只读**，不改状态，可重复）；`consume(draft_id, credential) -> Result<(), ConfirmationRejection>`（原子重校验 + 消费；失败不置 consumed；批准事实取自已校验的 `ApprovalClaims`）。拒绝子码与 session 的 `REASON_*` 同字符串；harness 只在三道门禁全过后才调 `consume`，且要求两次 claims 一致 |
| `Trace` | `m4-trace-harness`（本 crate）+ `kitx_workflow` 的 `RunRecord`/`TraceEvent` | `sources[{port,source}]` → `InputSource`（`Ref→Upstream`、`Input→UserChosen`、`Literal→Constant`）；`binding.model` → `ModelPlacement`；`approval.decided.automatic→auto` |
| `WorkflowDraft/Workflow` | `kitx_workflow::WorkflowDraft`（`from_run`/`from_trace` + `validate`→`accept`） | 导出入口 `Workflow::to_engine_workflow()`（`src/export.rs`）：节点只写 inputs 绑定、不手写 edges；`NodeRole::Select` 展开为 `compare(IsProvided)` + `branch` + `when=gate.else` + `select{condition, ifTrue, ifFalse, type}`，下游读 `pick.value` |

跨模块请求（需要 Lead 转）：
1. **`m4-workflow-engine`**：已对齐（2026-12-18 两轮消息）：来源、模型落点/用量、审批 scope/auto、跳过节点值、权限/副作用均由 `kitx_workflow` Trace 自证；仅剩「用户原话派生参数」无标注（降级为常量）；`Select/IsProvided` 四件套已按 16:20 回传定稿导出（§5）。
2. **`m4-agent-runtime`**：确认 AutonomyLevel 的落点与审计格式；`ActionFacts` 的字段是否够写审批卡。
3. **`m4-capability-index`**：卡片需要 `traits.selection`、`effects`、`permissions`、`revision` 四项（提取器直接依赖）。
4. **集成 owner**：`runtime/harness` 已在根 workspace；本 crate 现仅新增 workspace 内 `kitx-workflow` 依赖（用于导出类型与引擎对拍），无外部包。

## 8. 构建 / 测试（重任务，必须限流）

```powershell
(Get-Process -Id $PID).PriorityClass = 'BelowNormal'
cargo test -j 4 -p kitx-harness -- --test-threads=4
cargo test -j 4 -p kitx-harness --test draft_extraction -- --test-threads=4
cargo test -j 4 -p kitx-harness --test scenario -- --test-threads=4
cargo test -j 4 -p kitx-harness --test select_guard -- --test-threads=4
cargo test -j 4 -p kitx-harness --test confirm_credential -- --test-threads=4
cargo run -j 4 -p kitx-harness --bin kitx-harness-demo
```

> 本轮（P1-6 收尾 + P1-R2-C 第二轮）按约束**没有编译/没有运行任何测试**：新增 `kitx-workflow` 依赖与 `src/export.rs`、`tests/select_guard.rs`、`workflow.rs` 运行期改动都只做了人工静态核对。上面命令由集成 owner 执行；若 add dependency 后出现编译问题，优先检查 `export.rs` 的类型映射、Approval 节点构造与 `record_select_control` 的借用。

## 9. 风险与待定

| 风险 | 说明 | 处理 |
|---|---|---|
| 未编译 | 本轮约束下没跑 `cargo`；新增 `kitx-workflow` 依赖、`export.rs` 与运行时改动虽已人工核对，仍可能有编译错误 | 集成 owner 一次 `cargo check -j 4 -p kitx-harness` + 上述测试命令收口 |
| 真实模型位置 | `ModelLocation` 只记录声明位置，无法证明 provider 真在本机跑 | 生产需 kernel 侧校验（进程/设备）并把证据写 trace |
| Grant 一次性 | 内存 `GrantStore` 不消费 `Once` | 真实实现必须在用后作废（governance） |
| select 语义 | 显式输入重跑后草稿少一步（gallery 被守卫 `Skipped/condition_false`，提取器丢弃 Skipped 节点） | 见 §6.7；`if_true` 下的输入敏感标记会退化为「无」，需要 engine 侧 `select` 事件补 type/契约信息（P2-14） |
| **P1-6 select 语义差** | 引擎 Select 只做值汇合；旧 harness 在 if_true 短路取数节点 | **已修**：Select 节点带 `guard=SelectElse`，运行时记录 Skipped/condition_false 且 `not_executed` 由 skip 得出；`to_engine_workflow()` 导出四件套并拒绝缺守卫（草稿 blocking） |
| **P1-R2-C 导出无 Approval** | 引擎新规则要求 effectful 节点有 Approval 祖先；旧导出无 Approval，验收图 validate 报 `node.missing_approval_gate` | **已修**：写副作用/需审批节点导出为 `<n>__approval` Approval（`approvalCapability` 指回该能力）并令节点 `when=approval.approved`；验收图 validate 通过、denied 时 invoker 0 次 |
| 导出仅图语义 | `to_engine_workflow()` 生成节点/连线/类型，但不写引擎 `BindingDecl` 的 provider pin（harness `BindingInfo` 仍保存在原 `Workflow`） | 绑定冻结/重验仍由 harness 的 `WorkflowInstance::run` 负责；接入真实引擎路由前需另做 `BindingSnapshot` 映射，见 §7 |
| **用户确认不可验证（P1-5）** | `ConfirmRequest` 的 `user_confirmed` 是调用方可构造的布尔 | **已修**：改成宿主签发的一次性凭证 + `ConfirmationAuthority` 校验，`Workflow.approval` 带 confirmationId / principal / 时间；负向矩阵见 `tests/confirm_credential.rs`。且 harness 的门禁（阻塞诊断/Warning/绑定）全部在 `consume` 之前判定（**P1-R4-A 已修**，门禁拒绝不消费凭证）。剩余接线：Node 适配器实现 `ConfirmationAuthority::{verify,consume}` 并分别调 session 的 `verify_confirmation` / `confirm_draft`（见 §6.8、§7） |
| 审批卡信息量 | `ActionFacts` 字段可展示但未做 UI 布局 | 交给 Harness UI（M5） |

## 10. 与验收句的对照

| 验收要素 | 本 crate 的落点 |
|---|---|
| 检索能力 | `Plan.searches` + `CapabilityIndex::search` |
| 选择设备 | `RuleResolver` + `Implementation`/`Device` + `RunChecks.binding_notes` |
| 指出缺失实现 | `Resolution::Missing{reasons, offers}` + 审批卡「为什么需要」 |
| 按策略申请安装和授权 | `Harness::ask` + `AutonomyPolicy` + `ApprovalLog` |
| 展示结果与 Trace | `Trace::render_lines` / `to_json`、`PlanExecution::render_text` |
| 提取 Workflow 草稿 | `WorkflowDraft::extract` + 审查项/诊断 |
| 确认后换照片重复运行 | `WorkflowDraft::confirm` → `Workflow::instantiate` → `WorkflowInstance::run` |
| 核对模型位置、权限、绑定 | `RunChecks{model, permissions, binding_notes}` + 壁纸实际状态 |

## 11. 第三波：统一 Trace 信封（`src/observability.rs`）

> 2026-12-19 · `m4-observability` · 轻量写码（未运行 cargo）。

- 新增依赖：`kitx-model-gateway = { workspace = true }`（仅用 `kitx_model_gateway::observability`；无第三方依赖、无 cycle）。
- 新增 `pub mod observability`，crate 根 re-export `trace_envelope`、`span_envelope`、`trace_span_envelopes`、
  `sanitized_harness_trace_json`、`emit_trace_envelope`、`emit_trace_envelopes` 等。
- **Span 信封**：`span_envelope(trace_id, &Span)` / `span_envelope_with(..., &dyn TraceRedactor)`；
  kind=`harness.span.<SpanKind>`（如 `harness.span.capability`），`trace_id` 由调用方给；`at_ms = span.started_ms`。
- **Trace 信封**：`trace_envelope(&Trace)`（kind=`harness.trace`）；`trace_span_envelopes(&Trace)` 每个 Span 一个。
- **脱敏前摘要**：每个 input/output 条目加 `valueDigest`（`sha256:`，基于 harness `Json::render()` 原始值），
  Trace 顶层加 `intentDigest`；脱敏后仍保留这些最小审计事实。
- **harness `inputs`/`outputs` 的 name 脱敏**：harness 的输入形状是 `{name, source, value}` 数组（`name` 是值不是键），
  默认按字段名的策略看不到它；适配器先用同一 `TraceRedactionPolicy::is_sensitive_key` 判断条目 `name`，
  命中（如 `token`/`password`/`path`/`email`）就把该条目的 `value` 整体替换为 `[REDACTED]` 并记入 `redaction.fields`，
  然后再跑 redactor 做值级脱敏（路径/邮箱/手机号/…）。
- **脱敏兼容视图**：`sanitized_harness_trace_json(&Trace)` → 与 `Trace::to_json()` 同形（spans 全部脱敏）
  + 顶层 `redaction`；`_with(redactor)` 变体可注入。原始 `Trace::to_json()` / `Span::to_json()` **不变**。
- **统一 sink**：`emit_trace_envelopes(&Trace, &dyn TraceEnvelopeSink)`（先构造全部信封，任一条失败 → 不写任何一条）、
  `emit_trace_envelope(&Trace, ...)`；失败返回 `TraceSinkError`（`trace_redaction_failed`）。
- 测试（未运行）：`tests/observability.rs` 5 个 `#[test]`（Span 脱敏 + digest、兼容视图、Trace/Span 信封、
  fail-closed + emit、harness Json 过标准 JSON）。

## 12. 第五波：真实执行结果导入（`src/import.rs`）

> 2026-12-20 · `m4-trace-harness` · 轻量写码（未运行 cargo）。

目标：CLI 的 `kitx workflow run` / `--trace-out` 产生的**真实执行结果**可以直接变成 harness 草稿，
不再只有 harness 自己的内存 Trace 才能 `WorkflowDraft::extract`。

### 12.1 接口

```rust
// crate::import
pub fn import_run_result(run: &kitx_workflow::RunResult,
                         workflow: Option<&kitx_workflow::Workflow>,
                         options: &ImportOptions) -> Result<ImportedRun, ImportError>;
pub fn import_run_json(text: &str,
                       workflow: Option<&kitx_workflow::Workflow>,
                       options: &ImportOptions) -> Result<ImportedRun, ImportError>;
pub fn import_trace_jsonl(text: &str,
                          workflow: Option<&kitx_workflow::Workflow>,
                          options: &ImportOptions) -> Result<ImportedRun, ImportError>;
```

- `ImportedRun { trace, report }`；`report` 里有 run/trace/workflow id、capability/control span 数、
  skipped、approvals、`redacted_values` 与 warnings。
- **workflow 可选**：只有 run 文件时，从 `record.trace` 的 `node.*.capability` 与 select 的
  `detail.selected` 还原节点；缺 `@major` 时按 `ImportOptions.default_major`（默认 1）并留 warning。
  有 workflow 文件时用 `capability_ref()` / `NodeKind::Select` 得到精确 major 与 select 连线。
- 输入来源只读 `record.nodes[].sources`：`ref → Upstream`、`input → UserChosen`、`literal → Constant`；
  `var`/`template` 降级为常量（引擎没有「用户原话派生」概念）。
- 落盘脱敏值 `[REDACTED:…]` → `Value::Redacted`，不会被当成常量写进草稿；`report.warnings` 记录数量。
- 没有 binding 快照时按 `workflow.invoker@0` 占位并写 span note（不静默丢绑定）。
- `run --json` 现在会嵌入脱敏后的 `workflowDefinition`；导入器只读 `record`，**未知顶层字段一律忽略**，
  CLI 自行解析该字段后用 `Some(&Workflow)` 传入即可获得精确 major/select 连线。

### 12.2 能力索引

```rust
pub struct CatalogCapabilityIndex { /* CapabilityCard[] */ }
impl CatalogCapabilityIndex {
    pub fn from_engine_signatures(sigs: impl IntoIterator<Item = CapabilitySignature>) -> Self;
    pub fn insert(&mut self, card: CapabilityCard);
}
pub fn index_for_workflow(workflow: &Workflow, catalog: &dyn CapabilityCatalog) -> CatalogCapabilityIndex;
pub fn index_for_trace(trace: &Trace, catalog: &dyn CapabilityCatalog) -> CatalogCapabilityIndex;
```

- 目录 trait 只能按 `(capability, major)` 解析，不能枚举；因此 `index_for_workflow/trace` 只解析
  图中/trace 里实际出现过的契约。
- `CapabilitySignature` 的 `request/response`（KTM `Record`）映射为 harness `PinSpec`；`ResourceRef`
  在 `types_compatible` 里是媒体大类通配（裸 `ResourceRef` 也接受），`Float64/Int64/UInt64` 与
  harness 的 `Float/Int` 按家族兼容——这些是引擎契约与 harness 值模型的桥。

### 12.3 select 四件套的还原

引擎的一次运行里，`select` 是独立节点（四件套之一）。导入时：

- `select` 节点 → `SpanKind::Control`，**span_id 用引擎节点 id**（下游 `Source::Ref{node:"pick"}`
  正好指向它）；`control.input` 从 `compare(IsProvided, left=Input(name))` 或 `select.if_true` 还原；
  `if_true`/`if_false` 两个分支的来源与值进 span inputs；`selected` 取 `node.succeeded.detail.selected`。
- 提取器在 `promote_control_selects` 里读 Control span 的 `if_false` 上游，把被选中的取数能力节点提升为
  `NodeRole::Select{input}` + `guard = SelectElse{自己}`（与 `traits.selection` 路径同一语义），
  因此真实 trace 不依赖能力卡片的 selection 标记也能导出一张带守卫的图。

### 12.4 会话草稿 / CLI 接线

`WorkflowDraft::to_engine_workflow_unconfirmed()`（`src/export.rs`）把草稿图导出为 `kitx.workflow/1`，
**不产生确认事实**；只供 session pending draft 存储/预览，确认仍由宿主权威 + `confirm()` 负责。
`kitx draft extract <run.json> [--workflow <file>] [--trace-out <jsonl>]` 由 `m4-node-link` 接线：
import → `WorkflowDraft::extract` → `to_engine_workflow_unconfirmed()` → `NewDraft`；
`run --json` / `workflow.run` envelope 里的 `workflowDefinition` 由 CLI 解析后作为 `Some(&Workflow)` 传入，
导入端不需要 schema 版本或未知字段白名单。

### 12.5 测试（未运行，8 个）

`tests/import.rs`：

1. `run_json_without_workflow_reconstructs_select_and_extracts_draft`
2. `run_json_with_workflow_reconstructs_the_same_draft`
3. `trace_out_envelope_payload_is_importable`
4. `sanitized_values_are_not_treated_as_constants`
5. `typed_run_result_import_smoke`
6. `unknown_top_level_fields_do_not_break_import`
7. `real_scenario_trace_imports_select_approval_and_resource_ref`（`tests/fixtures/scenario-select-run.json`，已构建 CLI `--with-scenario-providers` 真实跑出）
8. `redacted_param_blocks_confirm_and_export`

第 1/2 个用例断言：3 个 capability span + 1 个 control span、3 个草稿节点、gallery 为
`Select{input:"photo"}` 且有守卫、无 blocking 诊断、可导出 `gallery__provided/__gate/__pick` 四件套。

第 6 个用例覆盖 CLI 新输出：顶层 `workflowDefinition`（以及未来其它未知字段）被忽略，`record` 照常导入。

### 12.6 R9-P2-1：脱敏占位不得进入草稿/IR

- `Value::contains_redacted()` 递归识别 `Redacted`（含 Record/List 内嵌）。
- `WorkflowDraft::extract` 对每个含 Redacted 的参数产出 **blocking** 诊断
  `redacted-value`（消息注明 capability/参数名）；`blocking_messages()` 与 `is_blocking()` 会
  **现场重算**该事实，手改草稿/清空 diagnostics 也不能绕过。
- `confirm()` 因此直接 `BlockingDiagnostics`，不会消费凭证；`to_engine_workflow_unconfirmed()` /
  `Workflow::to_engine_workflow()` 经 `export_graph` 返回 `ExportError::UnresolvedRedacted{node_id,param}`，
  不再把 `{"redacted":...}` 写进 IR。
- 安全值不受影响：`watercolor`/`0.6` 与 ResourceRef 的 `fileId`/`digest`/`mediaType` 仍按原值进入草稿。
- 真实 trace 回归：`tests/fixtures/scenario-select-run.json` 由已构建 CLI 以
  `--with-scenario-providers --approve-node approve --trace-out ... --json` 跑出（select=if_false、
  gallery/style/wallpaper 全 succeeded、approval.decided 带 approvalId），用于验证 select/approval/ResourceRef。

> 本轮按 Lead 约束**没有编译、没有运行测试**；上面的命令由集成 owner 执行。
