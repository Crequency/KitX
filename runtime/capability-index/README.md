# kitx-capability-index

M4 Intelligence 的**能力索引与动态工具发现**（crate：`kitx-capability-index`，库名 `kitx_capability_index`）。

设计依据：KitX-Docs `pandecta/06-ai-native-runtime.md` 第 3 节、`pandecta/08-kernel-execution-roadmap.md` 第 5 节与 `capability-and-workflow.md` 第 4 节。它是 Node 侧的**确定性索引**：把能力契约、Provider 实现声明、本机可用性与远端目录汇总成可检索条目，供 Agent Runtime / Harness / Workflow 作者按需发现工具；不执行调用、不发授权、不产生 Trace。

## 1. 事实源与合并规则

| 来源 | 贡献 | 关键约束 |
| --- | --- | --- |
| Capability Contract（`standard/samples/contracts` 或 Provider 包内契约） | 索引键 `capability@major`、summary/description、KTM request/response、错误码、effects/idempotency/cancellation/approval/cost、permissions、resources、contract digest | 由 `kitx_standard::contract::validate_contract_document` 校验；同 key 不同 digest **拒绝**（`IndexError::ContractConflict`），不静默替换 |
| Provider manifest | providerId/version、packageDigest、提供的能力声明、`platform.os/arch`、`trust.level`、testOnly/deprecated | manifest 是“实现声明”，不代表实例在运行；新 offer 默认 `available=false`，原因 `availability_not_observed`；不替代标准 manifest 校验 |
| 本机 `Kernel::catalogue()` | 本机 Provider 可用性、unavailableReason、testOnly、deprecated | 只接受带 `providerId` 的条目；与同 provider/version 的 manifest 合并为**一个 offer**，catalogue 的可用性是本机权威观察 |
| M3 `RemoteDirectory` | 远端 nodeId 的广告能力、契约摘要、available、unavailableReason、lastSeenUnixMs | 只是**对端广告/线索**；`sync_remote_directory` 以快照替换 remote 来源的 offers；调用时目标 Node 仍要复核 |

不变量：

1. **索引键是契约**；同一契约的多实现只出现在 `offers`。没有契约的 manifest/远端广告可以临时保存，但不生成 schema、不算可用能力。
2. `offer.contract_digest == record.digest` 才可能被当作该契约的实现；摘要不同的实现不会冒充可用。
3. 发现返回的 `available` 来自 catalogue/对端广告；授权预检只调用 `kitx_governance::Authorizer::preview`（只读、不占额度），真正执行前仍由 Kernel 的 `authorize` 复核。
4. 不使用隐藏的 LLM/向量服务；检索是确定性词法打分，卡片和 schema 全部来自契约事实，不编造。

## 2. 公开 API（摘要）

能力 id 文本统一为 `capability@major`，例如 `kitx.image.resize@1`。

### 索引与汇总

- `CapabilityIndex::new(local_node_id)`
- `ingest_contract_document(&JsonValue) -> Result<CapabilityKey, IndexError>`
- `ingest_standard_contracts(&Standard) -> Result<usize, IndexError>`
- `ingest_manifest(&JsonValue, device_id) -> Result<ManifestIngest, IndexError>`
- `ingest_local_manifest(&JsonValue) -> Result<ManifestIngest, IndexError>`
- `ingest_local_catalogue(&[CatalogueEntry]) -> usize`
- `ingest_remote_entries(&[RemoteCapabilityEntry]) -> usize`
- `sync_remote_directory(&RemoteDirectory) -> RemoteSyncReport`
- `register_device(DeviceInfo)` / `remove_device` / `remove_provider` / `remove_contract`
- `get_entry`、`entries`、`offers_for`、`get_contract`、`get_contract_by_parts`、`card`、`len`

### 动态工具发现

- `search_capabilities(&CapabilityQuery) -> SearchResult`
  - `CapabilityMatch { card, score, matched_terms }`
  - `CapabilityGap { reason: NoMatchingCapability | ContractMissing | NoAvailableOffer, description, needed_inputs, needed_outputs, suggestions }`
  - 默认过滤 deprecated/removed、testOnly、不可用；可显式 `include_*` 或按 deviceId/platform 过滤。
- `explain_gap(&CapabilityNeed) -> Option<CapabilityGap>`
  - 区分“契约缺失”（没有实现/未定义）与“契约在但没有可用实现”；`needed_inputs/needed_outputs` 用于向人/模型解释所需形状。
- `get_capability_schema(&CapabilityKey) -> Option<&CapabilitySchema>`
- `get_capability_schema_by_id(&str) -> Option<&CapabilitySchema>`
- `tool_definitions(&[String]) -> Vec<ToolDefinition>`、`tool_definition(&str)`
  - `CapabilitySchema` 含 `input_schema`/`output_schema`（JSON Schema 2020-12 子集）与 `closed_world`。
  - `ToolDefinition` 字段：`capability_id, name, description, input_schema_json, contract_digest, closed_world`；直接供模型网关映射。

### 设备选择

- `select_device(&CapabilityKey, &SelectionRequest, Option<&Authorizer>) -> SelectionOutcome`
  - `SelectionRequest` 支持：`preferred_device`、`preferred_kinds`、`preferred_location`、`allowed_devices`、`allowed_kinds`、`allowed_trust_levels`、`platform`、`allow_local`/`allow_remote`、`allow_approval_required`、`allow_test_only`、`prefer_lower_privilege`、`max_advertisement_age_ms`、`principal`、`now_ms`、`time_context`、`bytes`、`cost_units`。
  - 结果：`chosen`（若有）、`candidates`（rank 1..n）、`rejected`（每条带原因）、`explanation`。
  - 排序：用户首选设备/类别/位置 → 授权预检 `allowed` 优先于 `approval_required` → 更低执行特权（可关）→ deviceId/providerId/providerVersion 字典序。
  - 排除原因代码示例：`contract_digest_mismatch`、`offer_unavailable`、`test_only`、`local_not_allowed`、`remote_not_allowed`、`platform_mismatch`、`platform_unverified`、`trust_unverified`、`trust_not_allowed`、`stale_advertisement`、`authorization_denied`、`approval_required_not_allowed`、`contract_removed`。

## 3. 与其它 M4 模块的接口

- **模型网关**（m4-model-gateway）：`CapabilityIndex::tool_definitions(ids)` 逐字段映射到 gateway 的 `ToolSchema { capability_id, name, description, input_schema_json, contract_digest, closed_world }`；`strict` 由网关自行决定（本索引不声称 OpenAI strict 兼容）。
- **Workflow 引擎**（m4-workflow-engine）：`get_contract_by_parts(capability, major)` 暴露 `digest`、`semantics`、`permissions`、`resources`，以及契约原始 `request_type`/`response_type`（KTM 表达式）和 `type_definitions`；读取是 `&self` 的 O(log n) BTreeMap 查询，集成层用 `Arc<RwLock<CapabilityIndex>>` 在锁内取 owned 签名。
- **Agent / Harness**：先 `search_capabilities` 拿卡片；需要工具时 `get_capability_schema`/`tool_definitions`；执行前 `select_device` 做设备与授权预检；缺能力时把 `CapabilityGap` 回给用户/规划器，不自动安装。

## 4. 未实现 / 边界（首版）

- 不做调用、取消、审批 challenge、Grant 写入、Trace 持久化、Provider 安装；这些分别归 Kernel/Agent Runtime/Governance/Harness。
- 授权只按 `(principal, capability@major, 契约资源需求)` 调用 governance preview；没有引入“设备维度”的 Grant（设备可信度只作为 offer 属性/偏好，当前由传入的 `DeviceInfo` 与远端目录表达）。
- governance preview 只覆盖 capability 与 resource pattern；契约里没有 `resource` 的 scope-only 权限（如 `clipboard.read`）无法由本层单独预检，需 Kernel/Agent 在计划/授权阶段补充。
- 检索是确定性词法（ASCII 词 + CJK 二元组），不是语义向量；中文同义词/近义词召回有限，后续可由可选 Curator 生成缓存卡片，但缓存不能编造能力。
- 远端目录只表达“对端广告”；没有在索引里保存完整会话/证书链。`DeviceInfo` 的 reachability/认证状态不由本 crate 推断。
- M3 `RemoteCapabilityEntry` 目前不携带 providerId/version、`trust.level`、`testOnly`、deprecated；因此远端 offer 无法参与 trust allowlist（会被 `trust_unverified` 排除），远端 testOnly 也无法由本层过滤。若 M4 需要，需扩展 M3 目录字段或由集成层另喂 manifest。
- `sync_remote_directory` 把传入的 RemoteDirectory 当作**全局远端快照**（替换所有 remote 来源 offers）；若集成层按 peer 维护多个目录，应改用 `ingest_remote_entries` + `remove_device`，或由 Lead 决定扩展 sync API。
- `tool_definitions` 对未知 id 静默跳过（不抛错），调用方应另行检查缺失 id；这是为网关批量组装工具集时的容错选择。
- 轮询/同步由集成层驱动；本 crate 不常驻线程、不联网、不读写用户文件（测试读取仓库内 standard 样例）。

## 5. 测试（本轮未运行）

集成测试（未编译/未运行）：

- `tests/capability_index.rs`
  - standard 契约索引 + JSON Schema（ResourceRef / 可选字段 / closed_world / 文本 round-trip）
  - `tool_definitions` 顺序、未知 id 跳过
  - 同 key 不同 digest 冲突拒绝且不覆盖
  - manifest + local catalogue 合并为一个 offer（信任/平台/可用性保留）
  - RemoteDirectory 快照同步与移除
  - search/gap：`NoAvailableOffer` vs `NoMatchingCapability` vs `ContractMissing` + suggestions
- `tests/selection.rs`
  - 首选 Desktop、本地 offer、authorization preview allowed、排序理由
  - 无 Grant → permission.denied 全部排除
  - requireApproval → 保留/按策略排除
  - unavailable / 授权未评估 / stale remote advertisement

排期命令（需先把 crate 加入根 `Cargo.toml` members，并由集成 owner 统一纳管；本轮未执行）：

```powershell
# 在仓库根
cargo fmt --all
cargo check -p kitx-capability-index -j 4
cargo test -p kitx-capability-index -j 4 -- --test-threads=4
```

## 6. 文件

- `src/lib.rs`：模块与公开导出
- `src/model.rs`：纯数据结构（契约记录、offer、卡片、schema、tool definition、设备）
- `src/schema.rs`：KTM → JSON Schema（closed record、optional、union、递归 `$defs`、ResourceRef、Int64/UInt64/Decimal/Duration 等）
- `src/index.rs`：聚合/合并/同步/设备注册
- `src/search.rs`：确定性检索与 capability gap
- `src/selection.rs`：设备/实现选择与 governance preview 只读预检
- `src/error.rs`：索引/schema 错误

记录：`records/m4-capability-index.md`（仓库外，不随 crate 分发）。
