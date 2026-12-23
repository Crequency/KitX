# runtime/session · kitx-agent-session

状态：2026-12-18，M4 Intelligence 第一轮轻量设计 / 写码。**未编译、未运行测试、未提交、未修改根 Cargo.toml / Cargo.lock。**
责任人：m4-session-memory；写范围：`runtime/session/**` 与本模块记录（仓库外的 relaunch 记录，不随仓库分发）。

## 1. 定位

本 crate 是 Agent Runtime 的**会话与长期记忆存储层**（06 §5、08 §7）：

- 会话（Session）：host 私有的逐条对话时间线，追加式 JSONL，带单写者租约、幂等追加、崩溃尾部恢复与上下文窗口裁剪；
- 长期记忆（Memory）：node 级的用户偏好与 Workflow 草稿（含 pending / confirmed / rejected 确认状态），可查询、带来源与时间、可清除；
- 敏感字段：写入前经可注入的 redaction hook；hook 失败即中止写入（fail-closed）。

**会话 transcript 与长期记忆是两套数据、两套目录、两套锁**。transcript 不会自动变成记忆；记忆只能经显式 API 写入，并必须携带来源。

明确不做：host 所有权鉴权、跨设备写入限制、模型调用、tokenizer、Workflow IR 校验 / 保存、Grant 授权、自动确认草稿、安全擦除。

## 2. 目录布局

Node 数据目录由 Agent Runtime 决定；本 crate 接收两个根路径：

```text
<node-data>/
  sessions/                          SessionStore root
    <session-id>/
      session.json                   元数据（schemaVersion/id/title/hostNodeId/createdAtUnixMs）
      transcript.jsonl               权威时间线；一行一条 TranscriptEntry，以 LF 结尾
      session.lock                   写者锁文件（OS 文件锁；空内容）
      quarantine/                    显式 recover_session 移出的损坏后缀 / 旧元数据
  memory/                            MemoryStore root
    memory.json                      记忆快照（原子覆盖）
    memory.lock                      记忆写事务锁
```

会话 id 只允许 ASCII 字母、数字、`-`、`_`，长度 1..=64，可直接作为目录名；不会出现路径分隔符或 `..`。

## 3. 时间线格式

`transcript.jsonl` 每行是一个紧凑 JSON 对象：

```json
{"seq":1,"entryId":"e_7f3...","kind":"user","atUnixMs":1766000000000,"payload":{"text":"把照片做成水彩画"},"group":"turn-1","pinned":true,"tokenEstimate":42}
```

- `seq`：从 1 开始、连续递增；由存储层分配；
- `entryId`：会话内唯一幂等键；1..=128 字符；可由调用方提供，缺省生成 `e_<24 hex>`；
- `kind`：记录类型；`kinds` 提供 user / assistant / tool_call / tool_result / approval / system / summary / note 约定；也允许自定义；
- `payload`：任意 JSON；具体 schema 由 kind 的使用方决定；写入前经过 redaction；
- `group`（可选）：连续且相同的 group 是上下文裁剪的原子组；
- `pinned`（可选，缺省 false）：固定在上下文窗口；
- `tokenEstimate`（可选）：调用方给出的成本；缺省时用 `payload` 序列化字符数 / 4 的粗估。

`session.json` 只保存创建时常量与可变 title。时间线与记录条数是权威状态，`revision == entries.len()`；append 不需要回写元数据，因此不存在“追加成功但元数据没写”的裂口。

## 4. 公开 API 速览

### 会话

```rust
use kitx_agent_session::{
    AppendRequest, ContextWindowPolicy, CreateSessionRequest, SessionStore,
};

let sessions = SessionStore::open(node_data_dir.join("sessions"))?;
let mut session = sessions.create_session(
    CreateSessionRequest::new()
        .with_title("水彩壁纸")
        .with_host_node_id(node_id),
)?;

session.append(
    AppendRequest::new("user", user_payload).with_entry_id("turn-1/user"),
)?;
session.append(
    AppendRequest::new("tool_result", result_payload)
        .with_group("turn-1")
        .with_token_estimate(900),
)?;

let window = session.context_window(&ContextWindowPolicy::new(8192).with_reserve(1024));
let snapshot = sessions.load_snapshot(session.id())?; // 无锁只读视图
// drop(session) 释放写者锁
```

关键方法：

- `SessionStore::open` / `open_with_config(root, SessionStoreConfig)`；
- `create_session(CreateSessionRequest) -> SessionHandle`（新建并持锁）；
- `open_session(&SessionId) -> SessionHandle`（恢复并持锁；自动截断未完成尾行）；
- `load_snapshot(&SessionId) -> SessionSnapshot`（无锁只读）；
- `list_sessions() -> Vec<SessionSummary>`（发现用；跳过损坏目录）；
- `recover_session(&SessionId, RecoveryStrategy)`（显式隔离损坏后缀）；
- `SessionHandle::append` / `append_checked` / `set_title` / `context_window` / `snapshot` / `entry_by_id` / `entry_by_seq`。

### 长期记忆

```rust
use kitx_agent_session::{
    MemoryQuery, MemorySource, MemoryStore, MemoryStoreConfig, NewDraft,
};

let memory = MemoryStore::open(node_data_dir.join("memory"))?;
let user = MemorySource::new("user").with_session(session_id.clone()).with_entry("turn-1/user");
// 调用方用自己的 JSON 构造器生成 value（本 crate 复用 kitx-standard 的 JsonValue）。
memory.set_preference("image.style", user_preference_json, user.clone())?;

let draft = memory.create_draft(NewDraft::new(
    "手机照片 -> 水彩画 -> 桌面壁纸",
    workflow_ir_draft,
    MemorySource::new("trace").with_session(session_id.clone()).with_trace(trace_id),
))?;
// 草稿保持 pending；只有用户预览 / 试运行后由宿主显式确认。
// 确认是两阶段的：宿主先签发一次性凭证（token 只出现在返回值里，落盘只有摘要），
// 再拿它换取 confirmed 事实；模型 / 调用方无法自签，也无法重放。
let challenge = memory.begin_confirmation(
    NewConfirmation::new(draft.draft.draft_id.clone(), "user:local")
        .with_ttl_ms(5 * 60 * 1_000)
        .with_acknowledge_review(true),
)?;
memory.confirm_draft(&challenge.credential(), Some("looks good"))?;

let hits = memory.query_memories(&MemoryQuery::new().with_text("watercolor"))?;
memory.clear_by_session(&session_id)?;
```

## 5. 单写者 / 会话锁

- `FileLockBackend` 直接用 std 在 Rust 1.89 稳定的 `File::try_lock`（Unix `flock`；Windows `LockFileEx`）。
  锁随句柄关闭 / 进程崩溃由 OS 自动释放，不存在需要人工清理的“死锁文件”。
- `SessionHandle` 在创建 / 打开时获取独占锁，并在整个句柄生命周期内持有；`Drop` 释放。
  因此同一时刻只有一个 writer 能持有一个会话（同进程的不同句柄也互斥）。
- `LockMode::Reject`（默认）：第二个 writer 立即得到 `SessionError::Locked { code: "session.locked" }`；
- `LockMode::Queue { timeout_ms }`：轮询等待（10 ms 间隔），超时得到 `session.lock_timeout`。
- 只读 `load_snapshot` 不获取写者锁；它依赖“追加一行 + 尾行忽略”看到一致的前缀。
- 锁文件是本地进程间互斥，**不是安全边界**。跨设备“只有 host 可写”由 Agent Runtime / kitx-fs 的所有权判定负责；本 crate 只记录 `hostNodeId`。

长期记忆的写入是短事务：每次 mutation 获取 `memory.lock`，重新加载快照，修改，原子覆盖，释放。不会因并发写丢失更新；Reject / Queue 语义与会话锁一致。

## 6. 幂等、revision 与恢复

### 重复加载 / 重复追加

- 重复 `load_snapshot` 返回完全相同的时间线，不会产生副作用或追加记录；
- 同一 `entryId` + 相同 kind / payload / group / pinned / tokenEstimate 重放：返回 `AppendOutcome { appended: false }`，不写盘；
- 同一 `entryId` + 不同内容：`session.idempotency_conflict`，不会静默覆盖；
- `append_checked(expected_revision, request)`：`revision == entries.len()` 的乐观并发检查；失败返回 `session.revision_conflict`。
  注意：如果同时需要 entryId 幂等重放，应使用 `append`，不要依赖 `append_checked` 的跨重试语义。

### 损坏恢复矩阵

| 情况 | load_snapshot | open_session | recover_session |
|---|---|---|---|
| 末尾缺换行的半条记录 | 忽略，报告 tail_discarded_bytes | 持锁后截断到有效前缀，再打开写者；报告 tail_discarded_bytes | 把尾段移入 quarantine/ 后截断 |
| 中间某完整行 JSON / seq / entryId 损坏 | `session.corrupt`（fail-closed） | `session.corrupt`（不写盘） | 从第一处坏行的起点到 EOF 原样移入 quarantine/，时间线保留此前可验证前缀 |
| session.json 缺失 / 非法 / id 不匹配 | `session.corrupt` | `session.corrupt` | 旧文件隔离，按时间线首条时间戳重建（title / hostNodeId 丢失） |
| transcript.jsonl 缺失 | `session.corrupt` | `session.corrupt` | 重建空时间线（仍报告 0 条） |
| 两个 writer 竞争 | 不受影响 | `session.locked` 或 `session.lock_timeout` | 同 open_session |

恢复策略是显式的：正常打开绝不跳过坏记录，避免“看似恢复了、其实丢了中间数据”。`quarantine/` 下的文件保留原始字节，供取证 / 手工修复。

记忆快照损坏时 **fail-closed**：`memory.json` 非法 JSON / 未知 schemaVersion 会返回 `session.corrupt`，不会自动清空用户偏好与草稿。需要操作员隔离 / 修复该文件；本 crate 不自动丢弃长期记忆。

### 写失败

每次 append 都是“先写一行完整 JSON + sync_data，再更新内存状态”。写 / sync 失败会尽力 `set_len` 回滚到写前长度；最坏情况留下可被下一次 open_session 自动截断的尾行。

## 7. 上下文窗口裁剪

`context_window(entries, policy)` 是纯函数，确定性、可单测：

- 可用预算 = `max_tokens - reserve_output_tokens`；
- 连续且 group 相同的相邻记录是一个原子组；组内任一记录 pinned，则整组 pinned；
- pinned 组永远保留并计入 used_tokens；若 pinned 本身超预算，结果仍包含它们且 `over_budget = true`；
- 非 pinned 组从最新向最旧纳入；第一组放不下就停止，更旧的组全部省略（保留最近的连续后缀）；
- 没有 tokenizer 依赖：优先用调用方 `tokenEstimate`，否则用 payload 紧凑 JSON 字符数 / 4 的粗估。CJK / 代码可能低估，精确预算必须由调用方提供估算。

该策略刻意不拆分原子组：一个工具调用及其结果不会被裁成一半。

## 8. 敏感字段 / redaction

- 接口：`trait RedactionHook { fn redact(&self, surface, &mut JsonValue) -> Result<RedactionReport, String>; }`；
- 默认 `RedactionPolicy`：字段名归一化（只保留 ASCII 字母数字、小写）后包含敏感片段就整体替换为 `[REDACTED]`；
  片段：password / passwd / passcode / secret / token / authorization / cookie / credential / apikey / accesskey / secretkey / privatekey / bearer / sessionkey；
- 保守优先：`Authorization`、`apiKey`、`set-cookie`、`refreshToken`、`dbPassword` 都会命中；`maxTokens` 不会；`tokenCount` 会（宁可多脱敏）；
- 写入面：
  - transcript：对整个 `payload` 应用 hook；
  - 记忆偏好：以偏好 key 作为顶层字段名应用 hook（敏感 key 的值整体替换）；
  - Workflow 草稿：对 `{title, workflow}` 应用 hook（workflow 内部敏感字段递归替换）；
- 返回值 `AppendOutcome.redacted_fields` / `PreferenceWrite.redacted_fields` / `DraftWrite.redacted_fields` 记录被替换字段的 JSON pointer 风格路径（不含原值）；
- hook 返回 Err 时写入中止：`session.redaction_rejected`，文件不变；
- `session.json` 的 title 是宿主 UI 元数据，不经过 redaction；不要在其中放密钥；
- redaction 只处理“字段名”与自定义 hook 能识别的内容，不做文本模式扫描、不可逆擦除；日志 / trace / 模型上下文仍可能包含调用方未脱敏的副本。

## 9. 长期记忆模型

### 偏好 Preference

`key`（1..=128 字符）唯一；`value` 任意 JSON；`source` 记录 kind / sessionId / entryId / traceId / detail；`createdAtUnixMs` / `updatedAtUnixMs` 保留首次与最近更新时间。相同 value + source 的重放是幂等的，不增 revision。

### Workflow 草稿 WorkflowDraft

- `draftId`、`title`、`workflow`（IR 对本 crate 不透明）、`source`、时间戳；
- 新草稿恒为 `Pending`；
- `confirm_draft(&credential, note)`：**唯一可审计的确认入口**，只接受 `begin_confirmation` 签发的一次性凭证；仅 Pending -> Confirmed，把 at / by（来自凭证签名对象）/ note 与 `evidence = { kind: "credential", confirmationId, scope, issuedAtUnixMs, expiresAtUnixMs }` 一起写入；Rejected 后再确认返回 `memory.invalid_transition`；
- 旧路径 `confirm_draft_unverified(&draft_id, by, note)`：调用方直接声称「用户已确认」，**不校验任何凭证**，只写下 `evidence = legacy-unverified`。保留它只为兼容既有调用点与历史测试；审阅 / 验收必须把它当「不可审计」，新代码一律走凭证；
- `reject_draft`：对称；重复拒绝幂等；Confirmed 后再拒绝返回 invalid_transition；
- `update_pending_draft`：仅 Pending 可改 title / workflow，已确认或已拒绝的内容不会被后续修改“漂移”；
- 确认只记录**用户确认事实**；不授予权限、不自动保存 Workflow、不改变 AutonomyLevel。保存为可执行 Workflow 必须由用户显式触发，并由 Workflow 引擎校验 IR。

### 可审计确认（一次性凭证，P1-5）

两阶段，凭证**只能由宿主签发**：

1. `begin_confirmation(NewConfirmation { draft_id, principal, scope, ttl_ms, acknowledge_review, display_digest })`
   → `ConfirmationChallenge { confirmation_id, token, draft_id, principal, scope, issued_at_unix_ms, expires_at_unix_ms, acknowledge_review }`；
   `token` 是 32 字节随机材料的 hex，**只在这一次返回值里出现**，落盘只存 `tokenSha256`；同时记录签发时草稿内容的 `draftDigest`。
   只接受 `scope == "draft.confirm"`；`ttl_ms` 默认 5 分钟、上限 1 小时；草稿必须存在且 Pending。
2. `confirm_draft(&ConfirmationCredential, note)` 依次核对：凭证存在 → token 摘要（常量时间比较）→ 未被消费 / 吊销 → 未过期 → principal → draft → scope → 草稿内容未被改过 → 草稿仍 Pending。
   任何一项不通过返回 `SessionError::ConfirmationRejected { reason }`（`code()` = `session.confirmation_rejected`，子码 `unknown|forged|expired|principal_mismatch|draft_mismatch|scope_mismatch|replayed|revoked|draft_changed`），且**不消费凭证、不改草稿**。

审计事实：草稿的 `confirmation` 变成 `Confirmed { atUnixMs, by, note, evidence }`，`evidence.confirmationId` 指向被消费的凭证；`confirmation(id)` / `list_confirmations(Some(draftId))` 可回看凭证记录（`issued | consumed | revoked`）。删除草稿或 `clear_all` 会连带删除它的凭证，避免残留可重放凭证。

只读校验（P1-R4-A 配套）：`verify_confirmation(draft_id, &ConfirmationCredential) -> Result<ConfirmationRecord, SessionError>` 用**同一套判据**（`check_credential_binding` + 草稿状态/内容摘要）但不改任何状态 —— 草稿仍 Pending、凭证仍 Issued，可重复调用；重放 / 吊销 / 过期 / 伪造 / 主体不符 / 草稿被改返回与 `confirm_draft` 相同的子码。它供 harness `ConfirmationAuthority::verify` 使用：harness 先 `verify_confirmation` 再跑自己的门禁，门禁拒绝时凭证不会被烧掉；真正的消费只发生在 `confirm_draft`（`memory.lock` 内重新校验 + 原子消费）。**Node 侧 live 认证仍未接**（host 适配器不在本 crate）。

信任边界：本 crate 不鉴权 —— 「谁有权调用 `begin_confirmation`」是 host（Node / CLI）的职责。凭证不可自签依赖两点：token 只在返回值里出现、且落盘只有摘要。

### 查询与清除

- `get_preference` / `list_preferences` / `get_draft` / `list_drafts(status)`；
- `query_memories(MemoryQuery { text, kind, source_session_id, draft_status })`：文本大小写不敏感匹配偏好 key/value 或草稿 title/workflow；`draft_status` 设置时只返回草稿；
- `clear_all()`：清空全部偏好与草稿，revision 单调递增；
- `clear_by_session(&SessionId)`：只删除 `source.sessionId` 匹配的记忆；
- 清除是逻辑删除 + 原子覆盖快照，不保证物理擦除（SSD / 快照 / 备份可能保留旧块）。

## 10. 与其他 M4 模块的接缝

- **m4-agent-runtime**：每轮对话持有 `SessionHandle`，把用户消息 / 助手消息 / 工具调用 / 工具结果 / 审批事件 append 为不同 kind；上下文交给模型前调用 `context_window`；注入自定义 redaction hook；不要用 `set_title` 存敏感内容。
- **m4-trace-harness**：从 Trace 生成 Workflow 草稿后调用 `MemoryStore::create_draft`，`source` 带 traceId / sessionId / entryId，草稿保持 Pending；确认只能由宿主在用户操作后 `begin_confirmation` + `confirm_draft`（harness 侧对应 `ConfirmationAuthority::{verify, consume}`：`verify` → `verify_confirmation`，`consume` → `confirm_draft`；Node 适配器状态与迁移说明见仓库外的 relaunch 记录）。
- **m4-workflow-engine**：`workflow` 字段自始至终是 opaque JSON；session 层不校验 IR、不保存可执行 Workflow；确认后的草稿保存 / 绑定由 Workflow 引擎与 Agent Runtime 处理。
- **M4 集成 owner**：`runtime/session` 已是根 Cargo 的 member（`members` + `workspace.dependencies` 都有 `kitx-agent-session`）；本 crate 只依赖 `kitx-standard`（path = ../../sdk/rust），无第三方依赖。新增确认凭证 API 后如需在 Node 侧接线，只加 `kitx-agent-session` 依赖即可，不需要改本 crate 的依赖图。
- **Node / kitx-fs**：会话目录只允许 host 写；其他设备只能通过 kitx-fs 只读读取 `load_snapshot` 视图（本 crate 不直接暴露文件协议）。

## 11. 未实现 / 已知限制

- 不提供删除会话目录的 API（避免在 Windows 上删除持锁目录的歧义）；如需清理，由 Node 宿主在无活动句柄时执行，并配合 `clear_by_session` 清理记忆；
- 不做加密存储；默认策略只削减字段级密钥，且无法保证调用方没有在 payload 的其他位置放同一密钥；
- 不做日志 / 审计 sink；加载报告与错误码交给上层记录；
- 不做 tokenizer、上下文摘要生成、自动摘要回填；
- 不做会话迁移 / host 转移 / 跨设备锁；这些属于 Agent Runtime、kitx-fs 或后续阶段；
- 不做长期记忆事件溯源与压缩；`memory.json` 是当前状态快照，每次有改动整文件原子重写；
- 不自动修复损坏的 `memory.json`，避免静默丢失用户数据；
- 无文件大小 / 记录数配额、无老化 / TTL。

## 12. 测试（本轮未运行）

- `src/redact.rs`：默认字段命中断言、递归数组、自定义片段、非敏感字段保留；
- `src/lock.rs`：双句柄互斥、Reject 错误码、Queue 超时；
- `src/context.rs`：组原子性、最近后缀、reserve 预算、pinned 超预算、超大最新组、缺省估算；
- `src/transcript.rs`：entry / meta JSON 往返、尾行、seq 断档、重复 entryId；
- `tests/session_store.rs`：创建 / 追加 / 重载、幂等重放与冲突、revision CAS、锁拒绝 / 排队、尾行截断、中间行损坏与显式恢复、元数据重建、默认 / 失败 redaction、通过句柄的上下文裁剪；
- `tests/memory_store.rs`：偏好幂等、草稿 pending -> confirmed / rejected、重复确认幂等、跨状态拒绝、持久化重载、文本 / 类型 / 来源 / 状态查询、按会话与全量清除、偏好与草稿 redaction、记忆锁拒绝 / 排队、损坏快照 fail-closed。

后续（需要集成 owner 先加入 workspace，重任务必须限流、串行、BelowNormal）：

```powershell
(Get-Process -Id $PID).PriorityClass = 'BelowNormal'
cargo fmt -p kitx-agent-session -- --check
cargo check -j 4 -p kitx-agent-session
cargo clippy -j 4 -p kitx-agent-session --all-targets
cargo test -j 4 -p kitx-agent-session -- --test-threads=4
```

## 13. 与 M4 验收的关系

验收句子中的会话 / 记忆部分由本模块承担：

- 用户意图、设备选择、缺失实现、安装 / 授权审批、工具调用与结果都作为时间线记录留痕，供 Trace 与 UI 展示；
- 上下文窗口按预算裁剪，避免多轮工具结果撑爆模型上下文；
- “水彩画 / 壁纸”等用户偏好可经 `set_preference` 跨会话复用；
- Trace 提取的 Workflow 草稿以 Pending 状态保存，用户确认后才进入 Confirmed；
- 换一张照片重复运行时，host 通过新会话 / 新草稿记录实际绑定与权限，不会静默复用敏感输入。

更多设计决定与风险见仓库外的 relaunch 记录（不随仓库分发）。
