# kitx-account · Account Replica 与 LAP（M3）

`runtime/account/**` 是 M3 Network 的「账户副本 / LAP 选举提议 / 双向同步」最小纯 Rust 库（crate 名 `kitx-account`）。
库本体依赖 `kitx-standard`（JSON 值、KCJ、SHA-256）与 `rustls` 0.23（`ring` provider）+ `webpki-roots`（HTTPS 客户端；不实现密码学原语、不做共识），不负责磁盘持久化。`examples/live_cap_ed25519.rs` 另通过 dev-dependency `kitx-identity` 复用 Ed25519 签名/验签/证书验证。
设计依据：`KitX-Docs/pandecta/07-distributed-account.md`（§2–§5）、`network.md` §2/§5、
`08-kernel-execution-roadmap.md` §5–§9；同步 wire 与 m3-account-service 的
`KitX-Cloud/docs/03-sync-contract.md` + `crates/kitx-account-core/src/sync.rs` 对齐（`kitx-account-sync/v1`）。

> 2026-12-18 经 Lead 授权已编译并跑通 20 个测试（记录 §11）；其后按 m3-review P0-01 新增 `wire` / `snapshot` / `http` 适配与 6 个测试（**尚未编译**，见记录 §12）。

## 文件

| 文件 | 内容 |
| --- | --- |
| `src/lib.rs` | 模块声明与 re-export |
| `src/ids.rs` | `AccountScope { issuerId, accountId }`、标识校验 |
| `src/error.rs` | `ReplicaError`、`AuthorityError` |
| `src/operation.rs` | `OperationEnvelope`（07 §5.1，wire `type` ↔ Rust `kind`）、签名载荷布局、指纹、JSON 值编解码、`OfflineClass`、kind 常量 |
| `src/payload.rs` | 各类 payload 的构造 / 读取辅助 |
| `src/state.rs` | `AccountSnapshot` 与按领域合并（`apply_change` 权威 / `apply_optimistic` 乐观投影） |
| `src/sync.rs` | `kitx-account-sync/v1` 的 Rust 契约视图：`SyncRequest` / `SyncResponse` / `CloudChange` / `OperationReceipt` / `SnapshotRequired`、`AccountAuthority` |
| `src/replica.rs` | `AccountReplica`：`confirmed` 快照、同步位置、pending outbox、账本、`sync_with`、`revalidate_pending`、`SyncNotice` |
| `src/memory.rs` | `InMemoryCap`：按 CAP v1 语义的内存测试替身（游标、分页、幂等、冲突、snapshotRequired） |
| `src/lap.rs` | `LapCache`：LAP 缓存角色；`receive` 回执只代表已缓存；`recover_from` 从可用副本交接恢复 |
| `src/election.rs` | `Election` / `CandidateProfile` / `LapLease` / `LeaseMonitor`：候选资格与确定性排序、已验证成员投票、多数阈值、租约 / 心跳 / 冷却 |
| `src/wire.rs` | `kitx-account-sync/v1` JSON 编解码：`SyncRequest` / `SyncResponse` / `CloudChange` / `OperationReceipt` / `SnapshotRequired` |
| `src/snapshot.rs` | CAP snapshot JSON → `SnapshotResponse`/`AccountSnapshot` 映射；`account_snapshot_to_json/from_json` 本地快照往返格式 |
| `src/http.rs` | `HttpTransport` / `HttpRequest` / `HttpResponse`、`HttpAccountAuthority`（`POST /v1/sync`、`GET snapshot`）、`StdHttpTransport`（最小 HTTP/1.1 客户端，支持 https；明文 http 仅 loopback）、`parse_api_error` |
| `src/tls.rs` | `TlsClientConfig`：rustls 0.23（ring；TLS 1.3/1.2）客户端配置；CA PEM/文件、DER/root store 注入、webpki roots；证书链 + 主机名验证 |
| `tests/wire_http.rs` | sync JSON 往返/严格数字、CAP snapshot 映射、本地 snapshot 往返、mock HTTP 适配（含 403/503 错误映射）、HTTP 响应解析 |
| `tests/replica_sync.rs` | 重点验收：离线改名 → LAP 关闭 → 接替者恢复 → 重联网双向同步 → 重复同步幂等；并发改名冲突；吊销 actor；快照重取；LAP 交接 |
| `tests/domain_merge.rs` | 领域合并：Grant 撤销不复活、收藏并发、确定性改名全序与冲突历史、墓碑、幂等 |
| `tests/election.rs` | 选举提议：资格 > 偏好、quorum、投票约束、租约生命周期、分区双 LAP 正常现象 |
| `tests/operation.rs` | 签名载荷字节布局、域分离输入、指纹、JSON 字段顺序与 UInt64 字符串约束 |
| `examples/live_cap_e2e.rs` | Live CAP E2E（dev HMAC）：create account → challenge → register → sync → snapshot → 签名改名 → duplicate → unknown_cursor |
| `scripts/live-cap-e2e.ps1` | 可重复 live E2E 脚本（init/serve/跑 example/finally 清理） |
| `examples/live_cap_ed25519.rs` | 默认 Ed25519 identity CAP 的 live E2E：Ed25519 持有证明 → 证书 identity 验签 → 操作签名 → 吊销列表验签 |
| `scripts/live-cap-ed25519-e2e.ps1` | Ed25519 live E2E 可重复脚本（默认 identity signer，127.0.0.1:56897） |
| `tests/live_cap.rs` | `#[ignore]` + 环境门控的真实 CAP `sync` / `snapshot` 测试（缺 env 打印 SKIP） |

## 与 `kitx-account-sync/v1` 的对齐

`AccountAuthority`：

```rust
pub trait AccountAuthority {
    fn sync(&mut self, request: SyncRequest) -> Result<SyncResponse, AuthorityError>;
    fn fetch_snapshot(&mut self, request: SnapshotRequest) -> Result<SnapshotResponse, AuthorityError> { /* 默认 unsupported */ }
}
```

单一端点 `POST /v1/sync`（JSON camelCase）；`fetch_snapshot` 对应 `GET /v1/accounts/{accountId}/snapshot`。

### 字段映射（Rust ↔ JSON）

| Rust | JSON | 备注 |
| --- | --- | --- |
| `OperationEnvelope.operation_id / issuer_id / account_id / actor_node_id / kind / target / payload / signature` | `operationId / issuerId / accountId / actorNodeId / type / target / payload / signature` | 字段顺序固定；`type` 在 Rust 里叫 `kind`（避免关键字） |
| `OperationEnvelope.sequence`、`base_revision` | `sequence`、`baseRevision` | Rust `u64`；wire 为**十进制字符串**（`to_json_value` 写字符串，`from_json_value` 拒绝数字形态） |
| `SyncRequest.protocol_version` | `protocolVersion` | 恒为 `kitx-account-sync/v1` |
| `SyncRequest.cursor` | `cursor` | `None` ↔ 缺省 / null；**不透明**，本库不解析 CAP 游标（只有 `InMemoryCap` 作为服务端实现 `s1.<revision>`） |
| `SyncRequest.known_revision`、`limit` | `knownRevision`、`limit` | Cloud 为 `Option`；本库总是发具体值（`limit=200`）。CAP 把 `knownRevision` 仅作诊断 |
| `SyncResponse.revision` | `revision` | 服务端 head 修订；wire 十进制字符串 |
| `SyncResponse.server_time_ms` | `serverTimeMs` | i64 |
| `OperationReceipt { operation_id, status, revision, reason, details }` | `{ operationId, status, revision, reason, details }` | `status` ∈ accepted / duplicate / rejected / conflict；`details` 是 JSON 对象或 null（Cloud 的 `details` 是对象 `Vec<(String, JsonValue)>`） |
| `CloudChange { revision, domain, kind, target_id, actor_node_id, at_ms, payload }` | `{ revision, domain, kind, targetId, actorNodeId, atMs, payload }` | 按 revision 严格升序；**不含 operationId** |
| `SnapshotRequired { reason, snapshot_revision, snapshot_path }` | `snapshotRequired { reason, snapshotRevision, snapshotPath }` | `snapshotPath = /v1/accounts/{accountId}/snapshot` |
| `SnapshotResponse` | snapshot JSON 的副本侧裁剪视图 | Cloud 原文档还有 `protocolVersion/takenAtMs/account/certificates/revocations/auditTail`，由适配器映射到 `AccountSnapshot`（见下） |

### HTTP/JSON 适配层（m3-review P0-01）

`src/http.rs` 提供 `AccountAuthority` 的真实 HTTP 实现（传输可注入，无需真实 socket 测试）：

```rust
use kitx_account::{AccountAuthority, AccountScope, HttpAccountAuthority, StdHttpTransport, SyncRequest};

let scope = AccountScope::new("kitx.official", "acct_...");
let transport = StdHttpTransport::default(); // http:// 只允许 loopback；https 需 with_tls(...)
let mut authority = HttpAccountAuthority::new(
    transport,
    "http://127.0.0.1:56895", // base_url，可带路径前缀 / 结尾斜杠；https:// 见 TLS 章节
    scope.clone(),
    actor_node_id,             // 必须等于 SyncRequest.actor_node_id
    access_token,              // scope=sync 的 access token（只进 Authorization header）
);
let response = authority.sync(SyncRequest::new(
    &scope.issuer_id, &scope.account_id, &actor_node_id, None, 0,
))?;
let snapshot = authority.fetch_snapshot(kitx_account::SnapshotRequest {
    issuer_id: scope.issuer_id.clone(),
    account_id: scope.account_id.clone(),
    actor_node_id: actor_node_id.clone(),
    revision: None, // None=当前快照；Some(n)=?revision=n（CAP 当前忽略该参数，以返回 cursor 为准）
})?;
```

- `sync` → `POST {base_url}/v1/sync`；请求头 `Authorization: Bearer <token>`、`Accept: application/json`、`Content-Type: application/json`；body = `wire::sync_request_to_json(&request)`；`2xx` body 由 `wire::sync_response_from_json` 解析。
- `fetch_snapshot` → `GET {base_url}/v1/accounts/{accountId}/snapshot[?revision=N]`（accountId percent-encode）；`2xx` body 由 `snapshot::snapshot_response_from_cap_json` 映射。
- 非 2xx：`parse_api_error(status, body)` 把 CAP 错误对象 `{code, layer, retryable, message, details, retryAfterMs?}` 映射成 `AuthorityError { code, message, status, retryable, retry_after_ms, details_kind }`（`details_kind = details.kind`）；非 JSON 退化为 `http_<status>`。业务拒绝仍在 `SyncResponse.receipts`（HTTP 仍是 200）。
- 传输边界：`HttpTransport::send(HttpRequest) -> Result<HttpResponse, AuthorityError>`；测试用 mock transport，会话层可换成 m3-session 的加密通道。
- `StdHttpTransport`：最小同步 HTTP/1.1 客户端（`std::net::TcpStream` + rustls）：`https://`（需先配置 `TlsClientConfig`）或 loopback 的 `http://`；非 loopback 明文默认拒绝（`insecure_transport`）；请求 `Content-Length`；响应按 `Content-Length` 收全即停（无该头才等 EOF）；**不支持 `Transfer-Encoding: chunked`**（CAP 也不需要）；缺省超时 10s，响应上限 8 MiB；header 里的 CR/LF 会被拒绝。
- token 生命周期由调用方管理：登录 / refresh 后 `authority.set_access_token(new_token)`（或 builder `with_access_token`）；本库不自动重试 / 刷新，不把 token 写进 URL 或日志。
- `wire` 模块：`sync_request_to_json/from_json`、`sync_response_to_json/from_json`、`cloud_change_*`、`operation_receipt_*`、`snapshot_required_*`；`sync_request_from_json` 对 `protocolVersion`（缺省 v1）、`knownRevision`（缺省 0）、`limit`（缺省 200，必须 1..=500）宽容缺省，对 UInt64 字符串严格（数字形态拒绝）。
- `snapshot` 模块：`snapshot_response_from_cap_json(&doc, &scope)` 读 CAP snapshot（`protocolVersion/issuerId/accountId/revision/cursor/takenAtMs/account/devices/revocations`）→ `SnapshotResponse`；`account_snapshot_to_json/from_json` 是本库自定义的本地持久化格式（含 favorites/grants/conflicts，非 CAP wire）。
- **CAP snapshot 字段映射**（详见 `src/snapshot.rs` 顶部）：`devices[].nodeId/displayName/displayNameRevision/preferenceRevision/preferences[]` → `DeviceRecord`；`account.preferenceRevision/preferences[]` → `account_preference_revision/account_preferences`；`devices[].revokedAtMs != null` 或 `revocations.entries[].kind == "device"` → `revoked_devices` 墓碑；`certificates[]` / `auditTail[]` / 公钥不进入 `AccountSnapshot`；`favorites` / `grants` CAP v1 snapshot 没有 → 留空。
- 适配器用 `accountId` 构造 snapshot 路径（与 CAP `snapshotPath` 一致：`/v1/accounts/{accountId}/snapshot`）；不直接采用 `snapshotRequired.snapshotPath` 字符串。若 CAP 未来改路径需扩展 `SnapshotRequest`。
- 尚未做：mTLS / OCSP / CRL、自动 token refresh / 重试退避、把 `changes[].revision` 做成相对断言（联调用响应 revision，不硬编码）；真实 CAP 联调用例见 Live 章节。

### TLS 客户端（rustls；m3-review 第六轮）

`src/tls.rs` 的 `TlsClientConfig`（`rustls` 0.23.49，`default-features=false` + `ring` + `std` + `tls12`，不使用 aws-lc）为 `StdHttpTransport` 提供 `https://`：

```rust
use kitx_account::{TlsClientConfig, StdHttpTransport};

// CA PEM 注入（--tls-ca <pem> 的库侧对应）；PEM 可以有多张 CERTIFICATE。
let tls = TlsClientConfig::from_ca_pem_file("./dev-ca.pem")?;
let transport = StdHttpTransport::default().with_tls(tls);
// 或: StdHttpTransport::default().with_tls_ca_pem_file("./dev-ca.pem")?
// 或: StdHttpTransport::default().with_webpki_roots()?   // 编译内置 Mozilla CA bundle
let mut authority = HttpAccountAuthority::new(transport, "https://account.example:56897", scope, actor, token);
```

- `TlsClientConfig::{from_ca_pem, from_ca_pem_file, from_root_certificates, from_root_store, with_webpki_roots}`；`Clone` 共享同一个 `Arc<ClientConfig>`；
- 证书链与**主机名**验证由 rustls 的 WebPKI verifier 做（DNS 名 / IP `ServerName`），**没有关闭校验的开关**；
- **明文 HTTP 只允许 loopback**（127.0.0.0/8、::1、localhost）：非 loopback 的 `http://` 在连接前返回 `AuthorityError.code == "insecure_transport"`；只有显式 `StdHttpTransport::allow_plaintext_non_loopback(true)` 才能放行（仅供受控联调，不要用于生产）；
- `https://` 未配置 TLS 时返回 `tls_not_configured`；非法 URL → `invalid_url`；非法 CA PEM → `invalid_tls_ca`；TLS 握手/读取错误 → `tls_error` / `transport_error`；
- 仍不支持 chunked / keep-alive / 压缩 / 重定向；无客户端证书（mTLS）、无 OCSP / CRL。系统证书库（rustls-platform-verifier）暂未接入 → 用 CA 注入或 webpki roots；
- 现有 loopback HTTP live 行为不变（`StdHttpTransport::default()` 仍只对 loopback 放行）。
- **TLS live 已执行 PASS（第六轮，记录 §18）**：`scripts/live-cap-ed25519-e2e.ps1 -SelfSigned`（Cloud `init --self-signed` → `<data-dir>/tls-cert.pem` + `tls-key.pem`，SAN `localhost`/`127.0.0.1`）→ baseUrl `https://127.0.0.1:56897`、`serve --tls-cert --tls-key`、`KITX_ACCOUNT_E2E_TLS_CA=<cert>` → example `with_tls_ca_pem_file`。也可显式 `-TlsCert <cert.pem> -TlsKey <key.pem> [-TlsCa <ca.pem>]`。健康探测用 `curl --cacert`。

### 操作签名载荷（与 m3-account-service 约定一致）

`OperationEnvelope::signing_payload()`：

```text
u16be(1)
|| lp(operationId) || lp(issuerId) || lp(accountId) || lp(actorNodeId)
|| u64be(sequence) || lp(type) || lp(target) || u64be(baseRevision)
|| u32be(len) || UTF8(KCJ(payload))
lp(s) = u32be(len(UTF8(s))) || UTF8(s)
```

`OperationEnvelope::signing_input()` 再套 `b"kitx-signature-v1\0" || u16be(domain.len()) || domain || payload`，
`domain = kitx.account.operation.v1`，与 `kitx_identity::signing::verify_signature` 的输入一致。
签名/验签由 identity 与 CAP 负责；本库只给字节与 `fingerprint_hex()` = `SHA-256(signing_payload())`（不含 signature）。

### CAP v1 语义（`InMemoryCap` 对照实现）

- revision 为 `(issuerId, accountId)` 内 u64，从 1 开始、每应用一条 change +1；
- `Device.Rename` / `Device.Preference.Set` / `Account.Preference.Set` 是 v1 唯一接受的三类；其余 → `rejected/unsupported_type`；
- CAP 管理面还会在 `changes` 里发非操作变更 kind：`Device.Registered`、`Device.CertificateIssued`、`Device.Revoked`（`record_change`，不是可提交的 Operation.type）；副本按 `kind` 应用（`Device.Registered` 建/更新设备、`Device.Revoked` 写墓碑、`Device.CertificateIssued` 不改 `AccountSnapshot`）；
- **changes 一定包含本次 accepted 的变更**（m3-account-service 2026-12-18 确认，receipt 的 revision 与 changes 一一对应）——所以状态只由 changes 应用是安全的；
- `Device.Registered` **不推进** `displayNameRevision`：字段修订保持 `0` = 登记时的初始名字，只有 `Device.Rename` 才推进 `name_revision`；首次改名可用 `baseRevision=0`（CAP 2026-12-18 修正，docs/03 已写明；迟到 / 重复的 Registered 不覆盖 `name_revision>0` 的已改名设备）；
- 同 operationId 同内容 → `duplicate`（返首次生效 revision）；同 id 异内容 → `rejected/idempotency_conflict`（不覆盖）；
- `sequence` 必须严格大于该 actor 上次被接受的 sequence → 否则 `sequence_replayed`；
- 覆盖式字段用 `baseRevision` 乐观并发：`字段当前修订 > baseRevision` → `conflict/concurrent_update`（先应用者赢）；
- 冲突详情：rename 的 `details.current = {"name": "..."}`，另附 `baseRevision`、`currentRevision`；preference 只给 `baseRevision` / `currentRevision`；
- `conflict` / `rejected` 回执的 `revision` 为 null（副本的 `Conflict.authority_revision` 从 `details.currentRevision` 解析）；
- 吊销 actor → `rejected/actor_revoked`；吊销与 Grant 撤销不走 sync（快照的 `revocations` 或管理 API），因此副本从快照 / change 的吊销墓碑重验 pending；
- cursor 过旧 / 历史压缩 / 未知游标 → `snapshotRequired`，此时**不处理 pending**；取快照后从快照 cursor 续拉并重验 pending。

### 快照 JSON → 副本 `AccountSnapshot` 的映射（适配器职责，本库未实现）

| CAP snapshot JSON | `AccountSnapshot` |
| --- | --- |
| `devices[].nodeId` / `displayName` | `devices[nodeId].display_name` |
| `devices[].displayNameRevision`（u64） | `DeviceRecord.name_revision` |
| `devices[].preferenceRevision`（u64，设备级） | `DeviceRecord.preference_revision` |
| `devices[].preferences[] {key,value}` | `DeviceRecord.preferences[key]`（`revision` 用 `preferenceRevision`，`operation_id=None`） |
| `account.preferenceRevision` | `AccountSnapshot.account_preference_revision` |
| `account.preferences[] {key,value}` | `AccountSnapshot.account_preferences[key]` |
| `devices[].revokedAtMs != null` 或 `revocations.entries[] kind=device, subjectId` | `revoked_devices[nodeId]`（`revision` 用 `revocations.seq` 或 0） |
| `revision`、`cursor`、`takenAtMs` | `install_snapshot(snapshot, revision, Some(cursor))` 的位置；`taken_at_ms` 只展示 |
| `certificates[]` / `auditTail[]` | 不进入 `AccountSnapshot`（证书与审计由 identity / CAP 缓存维护） |

`InMemoryCap::admin_*`（`admin_revoke_device` / `admin_revoke_grant` / `admin_grant` / `admin_favorite_add`）用来模拟
CAP 管理 API 与快照里的吊销 / Grant；它们不作为 v1 sync 的 accepted 类型。额外领域（Favorites / Grant / Device.Revoked）
的合并规则已实现并测试，等 CAP 后续版本或由快照适配器带入。

## 副本模型

```text
AccountReplica {
  scope, node_id,
  confirmed: AccountSnapshot,           // 已并入的权威状态
  position: SyncPosition { revision, cursor },
  records: BTreeMap<operationId, OperationRecord>, // 去重账本 + pending outbox + 状态
  change_log: Vec<CloudChange>,          // 最近应用的增量（默认上限 4096 条，正确性不依赖它）
  notices: Vec<SyncNotice>,              // 可见的 rejected / conflict 原因
  local_sequence, next_log_seq,
}
projected_snapshot() = confirmed + pending 乐观叠加
```

`sync_with(authority, now_ms)` 的两段式单端点流程（`docs/03` §1 明确允许）：

1. **先拉**：`sync(pending=[])` 循环 `hasMore` 直到 head → 应用 changes（按 revision 去重）→ 这轮已能看到吊销 / 策略。
2. **重验 pending**：`revalidate_pending` 把 actor 已吊销的 pending 标为 `Rejected{reason: actor_revoked}` 并写入 `SyncNotice`；
   不再发送（07 §5.3「无法可靠证明在吊销前有效 → 保守拒绝」，不采信设备自报时间）。
3. **补交**：`sync(pending=全部 pending)`；`accepted` / `duplicate` 回执 → 记录 `Confirmed{revision}`；`rejected` / `conflict` → 记录状态 + `SyncNotice`，从 pending 视图移除。
   状态**只由 changes 应用**（receipt 只改记录状态，避免「回执应用一次 + change 应用一次」重复生效）；`hasMore` 时继续用 cursor 拉。
4. 再拉一次到 head，接收其它设备的新变更。

重复调用 `sync_with`（云端无新变更）：`changes_received=0`、`accepted=0`、`pushed_operations=0`、`revision_after == revision_before`。
`ingest_cloud_change(change.revision <= position.revision)` → `NoChange`；同 operationId 同内容 `ingest_pending` → `Duplicate`；同 ID 异内容 → `Err(OperationIdReuse)`。

`snapshotRequired` → `fetch_snapshot(SnapshotRequest{revision: snapshotRevision})` → `install_snapshot`（替换 confirmed、保留 records/pending、清空 change_log）
→ `revalidate_pending` → 用快照 cursor 继续拉；pending 不丢。

`submit_local(kind, target, payload, now_ms, sign)` 生成 `operationId = {nodeId}:{sequence}`（NodeId 全局唯一 + 本机 sequence 单调，`reconcile_local_sequence` 在交接后对账避免回绕）、
`base_revision = position.revision`、调用 `sign(&draft)` 填 signature；`OfflineClass::AuthorityOnly`（如 Grant.Create）→ `Err(RequiresAuthority)`，不进 pending、不当作已授权。

## 按领域合并

| 领域 / kind | 权威 change（`apply_change`） | 乐观 pending（`apply_optimistic`） |
| --- | --- | --- |
| `Device.Rename` | CAP 用 `baseRevision` 裁决；副本按 revision 顺序无条件应用（`change.revision <= name_revision` 幂等跳过） | `baseRevision < confirmed.name_revision` → `Stale` 并记 `rename_conflicts`；否则覆盖。同 base 的多个 pending 用 `(baseRevision, actorNodeId, sequence, operationId)` 的确定性全序（`pending_order_key`）选胜者，落选者入 `rename_conflicts`；不用墙钟 |
| `Device.Preference.Set` | `change.revision <= preference_revision` 跳过；更新 key 记录并推进设备级 `preference_revision`（与 CAP `Device.preferenceRevision` 对齐） | `baseRevision < confirmed.preference_revision` → `Stale`；同 op 幂等；否则写 key 并推进视图的设备级 revision |
| `Account.Preference.Set` | 同上，账户级 `account_preference_revision` | 同上 |
| `Favorite.Add` / `Remove` | `revision` 大者胜（同 revision 幂等） | 每 item 独立：`(baseRevision, remove-wins, operationId)` 比大小；**同 revision 删除优先于新增**；更高 revision 的 Add 可重新收藏；`baseRevision < confirmed.favorites[item].revision` → Stale |
| `Grant.Create` / `Grant.Revoke` | **撤销优先**：`Revoked` 是墓碑；迟到的 `Create` 返回 `IgnoredRevoked`，不能复活旧 grantId；重新授权必须新 grantId | 只允许乐观 `Grant.Revoke`（收紧）；`Grant.Create` 是 AuthorityOnly |
| `Device.Revoked`（CAP 变更 kind；本地乐观操作同 kind） | 写入 `revoked_devices` 墓碑，不因后续同步 / 快照合并删除；后续同 kind change 幂等 | 乐观吊销写入视图墓碑 |
| `Device.Registered` / `Device.CertificateIssued`（非操作变更） | Registered：建/更新设备记录，`display_name` 来自 payload `displayName`，**`name_revision` 保持 0**（= 登记时初始值；只有 Device.Rename 才推进；已改名 name_revision>0 的设备不被迟到 Registered 覆盖）；CertificateIssued：不进入 `AccountSnapshot`，仅推进 revision | 不可离线提交（`offline_class=None` → submit 拒绝） |

`AccountSnapshot` 字段：`devices`（`display_name/name_revision/name_actor_node_id/name_operation_id/rename_conflicts/preference_revision/preferences`）、
`account_preference_revision/account_preferences`、`favorites`、`grants`、`revoked_devices`。

## LAP 与选举（旧 coordination-only 提议，非安全共识；见下节认证协调器）

- `LapCache::new(scope, holder, term)` + `sync_with`（同副本）；`receive(&op, now)` → `LapReceipt{cached, duplicate}`，
  **只代表 LAP 已缓存，不代表云端确认**；设备在收到 CAP 回执前必须保留原始操作。
- `LapCache::recover_from(scope, holder, term, &[&replicas], now)`：取 confirmed revision 最新的副本快照 + 所有副本 pending 的并集（按 operationId 去重，异内容 `OperationIdReuse`），并 `reconcile_local_sequence`。
  无副本 → `NoRecoverySource`；跨 scope → `ScopeMismatch`。这是「离线改名后关闭 LAP，接替者恢复待同步操作」的接续点。
- `Election::new(scope, term, config, members)`：`members` 必须来自已验证的发现/认证流程；`nominate(CandidateProfile)`（不合格 → `IneligibleCandidate`）；
  `cast_vote(voter, candidate, now)` 每成员每 term 一票（重复投同一候选幂等，改投 `VoteAlreadyCast`）；`tally()`；`grant_lease(now)`。
- 排序（`rank_candidates`，越小越优先）：**资格**（非 Disabled、有持久存储、可后台）→ Preference Preferred > Auto → AC 供电 > 电池 → `load_percent` 低 → `replica_revision` 高 → NodeId 升序。
- quorum：`QuorumRule::Majority` = `n/2+1`（缺省），或 `All`；得票 ≥ 阈值且排序最高的候选当选，否则 `winner=None`（各设备按副本能力降级）。
- `LapLease{scope, holder, term, issued_at_ms, expires_at_ms}`；`LeaseMonitor::observe(now)` 过期 → `Expired` 并设置 `cooldown_until = now + cooldown_ms`；`may_start_election(now)` 仅在没有有效租约且冷却期结束时为 true；`heartbeat(holder, term, now)` 只有当前 holder + 当前 term + 租约有效才续。term 不能回退。

### 明确未做（旧 coordination-only 路径，不是安全选举）

> 本小节的「未做」只适用于旧 coordination-only 路径。方案 B 的 `securityModel=authenticated` 见下面「认证协调器」：它增加了证书成员、签名投票/租约、TermCertificate 与持久 high-water/replay 防护，但仍不是共识/BFT。

- 不验签、不防女巫 / 拜占庭、不防重放：投票与候选结构体未经签名，成员身份由 session/identity 层负责；
- **允许同时多个有效 LAP**（07 §3.3：网络分区 / 家庭与办公网长期并存正常）；租约是软状态，不是 fencing token，不保证唯一 Leader；
- 租约只影响协调者选择，**不延长证书、Grant 或数据访问期限**；
- 核心库本身不落盘、没有真实网络选举传输、可见范围裁剪、审计；WP4 的 state-dir 持久化/CLI 入口见下方「LAP 产品化（WP4）」。`recover_from` 只从副本状态恢复，持久化日志由存储适配器接续；
- 没有实现 07 §4 的限额 / 临时分享 / 额度消费等离线策略（只有 `OfflineClass` 分类 + 吊销重验）。

### LAP 产品化（WP4；Node/CLI state dir）

- `runtime/account/src/lap_state.rs`：`LapState { node_id, lap_id, cache, election, monitor, config, saved_at_ms, security_model, auth }`；
  `lap_state_to_json` / `lap_state_from_json`（schema `kitx.lap-state/1`）roundtrip 持久化（旧 JSON 无 `securityModel` 时按 coordination-only 读；authenticated 必须有 `auth`）
  `LapCache`（含 `AccountReplica` 的 confirmed snapshot / position / pending / `localSequence` / `nextLogSeq`）、
  `Election`（members / candidates / votes）、`LeaseMonitor`（lease / cooldownUntilMs / config）。
- `runtime/node/src/lap.rs`：`LapStore`（`<state-dir>/lap-state.json`，临时文件 + rename 原子写）。
  `init / load / save / status_json / install_election / observe_lease / heartbeat_lease / recover_from_sources / receive_operation / sync_with`。
  `AccountReplica` 重建只恢复 confirmed snapshot + position + pending（不恢复 change_log / notices / 已确认 records）；
  `restore_counters(localSequence, nextLogSeq)` 保证重启后 `submit_local` 不复用旧 `node:sequence` operationId。
- CLI：`kitx lap init|auth-vote|status|elect|lease|recover|submit|sync`；`kitx lap --help` 列出全部选项。
  典型本地 3 state dir 旧 coordination-only 流程（legacy/test-only；缺 `--coordination-only` 会 exit 2；认证流程见下节）：

```powershell
kitx lap init --state-dir state-a --issuer-id <issuer> --account-id <acct> --node-id node-a --from-account account-a.json
kitx lap elect --coordination-only --state-dir state-a --term 1 --members node-a,node-b,node-c `
  --vote node-a=node-a --vote node-b=node-a --vote node-c=node-a --grant-lease
kitx lap status --state-dir state-a              # JSON: term/lease/holder/role/pendingCount/pendingOperationIds/election.tally
kitx lap lease --state-dir state-a --heartbeat    # 当前 holder+term 且有效才续租；--observe 过期→冷却
kitx lap recover --coordination-only --state-dir state-b --from state-a --from state-c --term 2   # 接替：最新快照 + 全部 pending
kitx lap submit --state-dir state-b envelope.json  # 只缓存 pending（LapReceipt.cached ≠ CAP accepted）
kitx lap sync --state-dir state-b --url https://<cap> --token <t> --tls-ca <pem>
```

- **认证边界（硬约束）**：`Election` 的选票、`LapLease` 都没有签名 / MAC，也不防重放、女巫、拜占庭；
  `--members` / `--vote` 只能由已验证的发现 / session 成员（未来 LAN 传输）填入，不能把任意字符串当投票人。
  这里只是 07 §3.2 的协调提议，**不是安全选举或共识**；允许同时多个有效 LAP；`LapLease` 是软状态，**不是 fencing token**，
  不延长证书 / Grant / 数据访问期限。`recover_from` 信任本机可读的副本状态，但不验证其它 LAP 的选票。
  若需安全选举，须另加签名投票 / 证书绑定 / 防重放与 quorum 证明（本轮未做，不声称已做）。
- 初始写码轮只做 rustfmt（Lead 指示）；后续真实联调见下。

#### WP4 真实验收（coordination-only legacy；3 state dirs + 真实 CAP；2026-12-20）

- `clients/cli/scripts/lap-wp4-real-cap-e2e.ps1` + `clients/cli/tests/lap_wp4_real_cap_e2e.rs`：测试自己 init/spawn 真实 `KitX-Cloud kitx-account.exe`（`--signer identity --self-signed`，TLS，文件存储），创建账户并注册 3 个 Ed25519 设备 A/B/C；
  三个 state dirs 分别 `account init+sync` → A `account rename --identity-file` 离线签名为 pending → 各自 `lap init --from-account` → 3 次 `lap elect --term 1 --grant-lease`（winner A）→ A `lap lease --heartbeat` → 时间推进到租约过期后三节点 `--observe`（lease 清空/冷却）→ B `lap recover --from A --from C --term 2`（pending 仍在）→ B 在 term 2 当选 → B `lap sync` 真 CAP `accepted=1, pendingBefore=1, pendingAfter=0, revision 6→7` → 再 sync `accepted=0, changesReceived=0, revision 7` → C `account sync` 后 `account devices` 看到 A 的 `WP4 Device A (offline rename)`。
- 运行：`pwsh -NoProfile -File clients\cli\scripts\lap-wp4-real-cap-e2e.ps1`（BelowNormal / `cargo test -j 4 --locked ... --test-threads=1`）；工件/日志默认写 `.meta\crequency\kitx\relaunch\records\logs\m3-wp4\run-<time>`（`-ArtifactRoot` 可改；含测试密钥，禁止入库）。
- **边界仍成立**：3 个 state dir 在同一台机器 + loopback TLS CAP，不是 3 VM/LAN；没有真实网络选票/租约传输（`--vote` 显式注入）；“失效”是租约到期 + `observe` 清空，不是真正常驻进程被 kill；无签名/MAC/fencing，仍不是安全选举。

### 认证协调器（方案 B / securityModel=authenticated；2026-12-21 写码轮）

> 这一节是 R18P1-02 方案 B 的认证 LAP。旧 coordination-only 仍保留作 legacy/test-only（见上）；两者都不是共识/BFT。

- `runtime/account/src/lap_auth.rs`：
  - `LapMemberBook`（schema `kitx.lap.members/1`）：pinned `issuerRootPublicKey` + scope + membershipRevision + 成员 DeviceCertificate；`validate(now, revoked)` 验 issuer root / account / scope / nodeId / certId / 有效期（复用 `verify_device_certificate`）；revoked 来自 CAP confirmed snapshot 的 `revoked_devices` 墓碑。
  - `LapVote` / `SignedLapVote`：签名域 `kitx.lap.vote.v1`，payload 绑定 scope/electionId/term/voterNodeId/voterCertId/candidateNodeId/candidateRevision/membershipRevision/issuedAtMs/nonce；`verify_cryptographic` / `verify_fresh`（未来 >5s 或旧于 300s 拒绝；后者只在 receive 时）。
  - `AuthElection` + `LapTermCertificate`：memberCount/quorum 来自成员簿与配置；quorum 后 `compute_certificate` 得 winner/quorum/voters/votesDigest（全部已验签 vote JSON 的 SHA-256）；`ensure_term_certificate` 重算比较；cert 固化后 `cast_vote` 拒再追加票（保持 digest 一致）。
  - `SignedLapLease`（schema `kitx.lap.lease/1`，域 `kitx.lap.lease.v1`）：只能由 term certificate winner 的设备 key 签；绑定 leaseId/electionId/term/termCertificateDigest/holder/issuedAt/expiresAt/`fencingToken = "<term>:<leaseId>"`；`verify_against` 检查全部绑定与签名。
  - `LapAuthState`：持久 `lastSeenTerm` / `lastSeenElectionId` / `lastSeenLeaseId` / `seenElectionIds` / `seenLeaseIds` / `seenVoteNonces` / `highWaterFencingToken`；拒绝低 term、同 term 冲突 electionId、旧 electionId/leaseId、重复 voter/改票/nonce replay、过期或未来票、过期 lease；`install_lease` 要求 term ≥ high-water；同 electionId/term `begin_or_resume_election` 幂等；recover 时 `merge_recovery_highwater` 合并 seen 集合。
- `lap_state.rs`：`LapState.security_model` + `LapState.auth`；旧 JSON 无 `securityModel` 按 coordination-only 读；authenticated 缺 `auth` 在 `lap_state_from_json` 报错；旧 unsigned state 的 `require_authenticated()` 返回 `insecure_state`。
- Node `runtime/node/src/lap.rs`：`init_authenticated` / `LapStore::load` 全量验证 auth state；`authenticated_begin_or_resume_election` / `authenticated_nominate` / `authenticated_cast_vote` / `authenticated_ensure_term_certificate` / `authenticated_issue_lease` / `authenticated_install_signed_lease` / `authenticated_renew_lease` / `recover_from_lap_states`。认证态拒绝旧 `install_election` / `heartbeat_lease` / `recover_from_sources`（insecure_state 语义）；`observe_lease` 过期清 `auth.lease`；`recover_from_lap_states` 只接受 authenticated 来源、要求新 term > max(lastSeenTerm)（含来源合并），并 merge seen 集合；latest snapshot+pending 逻辑同旧。
  - status JSON：`securityModel`、`consensus:false`、`fencing`（`none` / `term+lease`）、`safeForAutomaticFailover:false`、`signedVotes`、`signedLeases`；auth 另有 `membershipRevision` / `lastSeenTerm` / `lastSeenElectionId` / `lastSeenLeaseId` / `highWaterFencingToken` / `termCertificateDigest` / `electionId` / `leaseId` / `fencingToken` / `fencingTokenTerm`。`role` 改 `coordinator` / `participant` / `candidate`（不再 leader/follower）。
- CLI `clients/cli/src/lap_cli.rs`：
  - `init` 新增 `--security-mode authenticated --members-file <kitx.lap.members/1>`（缺省仍 coordination-only）；新增 `auth-vote --state-dir --identity-file --election-id --term --candidate [--candidate-revision] [--out]`，用真实 identity key 签 `kitx.lap.vote/1`。
  - `elect` 在 authenticated state 需要 `--identity-file`，接受 `--election-id` / `--vote-for` / `--signed-vote`（可多次）/ `--preference` / `--candidate-revision`；本机 vote 不存在时自动签；`--grant-lease` 只 winner 成功（SignedLapLease），其他节点仍可拿 TermCertificate。
  - authenticated `lease --heartbeat` 必须 `--identity-file`，用新 leaseId 重签；`--observe` 清 auth.lease；`recover` 对 authenticated 来源用 `recover_from_lap_states`。
  - 旧 coordination-only 的 `elect` / `recover` 必须显式 `--coordination-only`（缺 → exit 2；错误消息带 insecure_state/not a secure election）。authenticated state 拒绝 `--coordination-only` 与 raw `--members/--vote`。
  - 任何成功的 `--grant-lease` 都在 stderr 打 `WARN [lap] ... 不是端到端 fencing token ...`（即使 `--json`）。
- 验收测试（写码轮未编译/未运行，只 rustfmt）：
  - `runtime/account/tests/lap_auth.rs`：签名绑定与篡改 candidate/term/voter/scope/membershipRevision、伪造签名、过期/未来、nonmember、证书过期/revoked/account mismatch、quorum/cert、重复/改票/nonce replay、cert 后拒加票、lease winner/绑定/旧 leaseId replay、term2 high-water/roundtrip、旧 lease/旧票/旧 electionId 拒、旧 unsigned state 的 `require_authenticated`。
  - `clients/cli/tests/lap_wp4_auth_e2e.rs` + `clients/cli/scripts/lap-wp4-auth-e2e.ps1`：同拓扑 3 state dirs + 真实 CAP + 3 张真实设备证书与 identity 签出的 3 张 term1 vote → quorum cert + signed lease A → signed heartbeat 换 leaseId → 过期 observe → B recover term2 → 3 张 term2 vote → B signed elect + lease → 真实 CAP `lap sync` accepted=1 → 重复 accepted=0 → C account sync 看到改名。CLI 负例：raw members/vote 拒绝、篡改 candidate/term/voter、伪造签名、nonmember、重复/改票、低 term、旧 unsigned state insecure_state。
  - `clients/cli/tests/lap_cli.rs` / `lap_wp4_real_cap_e2e.rs` / `lap-wp4-real-cap-e2e.ps1` 已改为旧 coordination-only legacy 回归（显式 `--coordination-only`、role coordinator/participant、security 字段），不作为认证验收主证据。
- 残余边界（必须保留）：不是共识/BFT，没有网络选票/租约传输；本地 high-water/fencing token 只由本机 LAP 检查，**不约束 CAP/Resource/其他消费方**，不提供排他写入或自动安全 failover；成员簿/证书由调用方 pin 提供，不联网刷新吊销（只读 snapshot 已合并的 revoked）、不解决 key compromise/女巫（认证只把信任收到 1 个 issuer root + 成员设备 key，被攻陷 key 可任意签）；同一 device key 的投票/租约需要持久 state；quorum 依赖 static member book + membershipRevision；测试 3 个 state-dir 在同一台机器 + loopback TLS CAP，不是 3 VM/LAN。方案 B 增加了签名/绑定/replay/high-water，但仍非共识安全。

## Live CAP E2E（真实联调；m3-review 第二轮）

- `examples/live_cap_e2e.rs`：对运行中的 **dev HMAC signer** CAP 做全链路 —— `GET /v1/issuer` → `POST /v1/accounts` → `POST /v1/devices/challenge` →（纯 Rust 算 NodeId + HMAC 持有证明）→ `POST /v1/devices/register` → `HttpAccountAuthority::sync`（看到 `Device.Registered` / `Device.CertificateIssued`）→ `fetch_snapshot`（设备在、初名 E2E Phone）→ 提交 HMAC 签名的 `Device.Rename`（accepted）→ 重放同 op（duplicate，取回首次 revision）→ `fetch_snapshot` 看到新名字 → cursor `s1.999999999` → `snapshotRequired/unknown_cursor` → 取快照。断言以响应 revision/changes 为准，不硬编码绝对 revision。
- `scripts/live-cap-e2e.ps1`：可重复脚本。自动 `kitx-account init --signer dev --allow-dev-signer` → 起 `serve`（127.0.0.1:56896，loopback）→ 设 `KITX_ACCOUNT_E2E_BASE_URL` → `cargo run -p kitx-account -j 4 --locked --example live_cap_e2e` → finally 停掉它启动的那个 PID 并清理 temp data dir（`-KeepData` 保留）。
  - 前置：先构建 KitX-Cloud（`cd KitX-Cloud; cargo build -j 4 --locked`；本机若 LNK1104 先在当前 shell 设 M0 §15.1 的 `$env:LIB`）。找不到 `kitx-account.exe` 时脚本 exit 2 并打印构建命令。
  - 用法：`pwsh -NoProfile -File runtime\account\scripts\live-cap-e2e.ps1`（可选 `-Exe <path>` / `-Port 56897` / `-KeepData`）。
- `tests/live_cap.rs`（`#[ignore]` + 环境门控）：`KITX_ACCOUNT_LIVE_URL / ISSUER_ID / ACCOUNT_ID / ACTOR_NODE_ID / TOKEN` → 真实 CAP 的 `sync` + `fetch_snapshot` + 从快照 cursor 续拉；缺任一 env 打印 SKIP 并返回（不失败）。运行：`cargo test -p kitx-account -j 4 --locked --test live_cap -- --ignored --test-threads=1 --nocapture`。
- **本轮未执行**（Lead 指示本轮不编译）：`live_cap_e2e` / 脚本 / `tests/live_cap.rs` 只过了 `rustfmt` 与 PowerShell parser（`PS_PARSE_OK`）；需要 Lead 构建 KitX-Cloud `kitx-account` 后按上面命令跑。未运行时 skip 理由：没有已构建/运行的 CAP；脚本在 exe 缺失时 exit 2 并给出 build 命令。
- 说明：example 的 HMAC 是 dev 占位（key=signingPublicKey，message=统一域前缀 + domain + payload，与 Cloud `DevHmacScheme` 一致）；`/v1/issuer` 的 `signatureAlgorithm != hmac-sha256-dev` 时 example 立即退出并说明。绝不用于真实 Ed25519 实例。`live_cap.rs` 只读，不需要 dev 签名器。

### Ed25519 live（默认 identity signer；m3-review 第五轮）

- `examples/live_cap_ed25519.rs`：对默认 **Ed25519 identity signer** CAP（`signatureAlgorithm=ed25519`）做真实联调：pin `/v1/issuer` 的 `issuerId` + `rootPublicKey` → create account → challenge → `kitx_identity::DeviceRegistrationProof::create`（Ed25519 持有证明）→ register → 用 `verify_device_certificate` 验证 CAP 签发的 DeviceCertificate → `HttpAccountAuthority::sync` → `fetch_snapshot` → 用 `DeviceSecretKeys::sign(DOMAIN_ACCOUNT_OPERATION, signing_payload)` 签 `Device.Rename` → accepted/duplicate/snapshot 新名 → unknown_cursor → `GET /v1/revocations?since=0` 用 identity `verify_signature` 验签 → `POST /v1/devices/{nodeId}/revoke` → 再验签（entries +1 且含本设备）。
- `scripts/live-cap-ed25519-e2e.ps1`：可重复脚本。`init --signer identity` → `serve --signer identity --bind 127.0.0.1:56897`（无 `--allow-dev-signer`）→ `KITX_ACCOUNT_E2E_BASE_URL` → `cargo run -p kitx-account -j 4 --locked --example live_cap_ed25519` → finally 停 PID + 清理 temp dir（`kitx-account-ed25519-e2e-*`）。
- **依赖注意**：`runtime/account/Cargo.toml` 为 example 加了 `[dev-dependencies] kitx-identity = { path = "../identity" }`（库本体仍不依赖）；根 `Cargo.lock` 已由集成 owner 在第六轮刷新，`--locked` 可用。
- 第六轮已执行通过：`pwsh -NoProfile -File runtime\account\scripts\live-cap-ed25519-e2e.ps1` → `live_cap_ed25519 PASS`（记录 §16）。首跑发现 `required_u64` 需接受 revocations 里 `seq`/`serial` 的 wire u64 字符串，已修并重跑通过。

## 待排期命令（本轮未执行）

```powershell
# 集成 owner 先把 runtime/account 加入根 Cargo.toml members（本轮不改根清单）
(Get-Process -Id $PID).PriorityClass = 'BelowNormal'
cargo test -j 4 -p kitx-account -- --test-threads=4
cargo check -j 4 -p kitx-account
```

已跑通：`tests/replica_sync.rs` 6 个、`tests/domain_merge.rs` 6 个、`tests/election.rs` 4 个、`tests/operation.rs` 4 个（共 20 个，见记录 §11）。**新增未编译**：`tests/wire_http.rs` 6 个 + `tests/live_cap.rs` 1 个（`#[ignore]`，需真实 CAP）→ 27 个（26 个默认跑 + 1 个 ignored）。

## 已知限制 / 后续

- `InMemoryCap` 不验签（只查 signature 非空；空 → `signature_invalid`），真实 CAP 的 Ed25519 验证由 m3-account-service 负责；
- `InMemoryCap` 的 `admin_*` 扩展领域（Favorites / Grant / Device.Revoked）不是 CAP v1 sync 的 accepted 类型，仅用于状态层验证；
- `OperationReceipt.details` 用 `Option<JsonValue>`（Cloud 是 `Vec<(String, JsonValue)>` 的 object），适配器可把 `{}` ↔ `None` 视作等价；
- `SyncRequest.known_revision/limit` 为具体值而非 `Option`（总是发送）；
- `wire` 已提供 `SyncRequest/SyncResponse/CloudChange/OperationReceipt/SnapshotRequired` 的 JSON 编解码；CAP snapshot 只做解码（→ `AccountSnapshot`），`account_snapshot_to_json` 是本地持久化格式（非 CAP wire）；
- `CloudChange.at_ms` 来自服务端；`InMemoryCap` 用 `server_time_ms`，不参与任何合并裁决。
