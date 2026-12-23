# kitx-remote · M3 远程调用、授权衰减与资源传输

> 责任人：`m3-remote-invocation`｜2026-12-18｜状态：**第一轮 + 第二轮 + 第三轮修复（P1-04 ticket / R2P1-01 / R2P1-02）代码/测试已落盘；本轮未编译、未运行测试**（轻量写码阶段约束）。
> 写范围：`runtime/remote/**`、本记录；未改 standard、其它模块、根 Cargo.toml 或 Cargo.lock。第二轮已接真实 `kitx-network` / `kitx-identity`（见 §7、§14）。
> 依据：`roadmap.md` M3 验收、`network.md` §2–§5、`07-distributed-account.md`、`fusion-filesystem.md`、`08-kernel-execution-roadmap.md` §5–§9、M2 kernel/governance 源码。

## 0. 一句话

`kitx-remote` 提供：能力目录/路由 → **签名调用信封**（session + transcript digest + nonce + deadline 绑定）→ 目标 Node `RemoteService` 验签/防重放/期限检查 → 以 `VerifiedPeer` 构造 `InvocationRequest.principal` → **目标 Node Kernel 的 governance Authorizer** 按 Grant 授权并执行 → 签名 `RemoteResult` 回传；拍照结果用 `ResourceRef`（digest/size）交接，接收方经**逐帧授权、分块读取**取回并**重算完整 SHA-256** 后保存。另有取消（Cancel → CancelAck）、结构化错误，以及一个不需要真机的双设备内存模拟场景「电脑调用手机拍照并保存」。

## 1. 代码地图

| 文件 | 内容 |
|---|---|
| `src/envelope.rs` | `RemoteBudget`、`RemoteCall`、`RemoteResult`、`RemoteCancel`、`RemoteCancelAck`、`RemoteFailure`、`RemoteFrame` 与 JSON codec；签名/验签辅助；`RemoteFrame::request_id()/is_response()`。 |
| `src/signing.rs` | `EnvelopeSigner` / `EnvelopeVerifier` trait（verify 显式接收会话已验证的 `signing_public_key: &[u8;32]`）；签名输入 `"kitx.remote.envelope.v1\n" + KCJ(unsigned)`。⚠️ `SimulatedSigner` 仅内存模拟/单测，不是密码学。 |
| `src/session.rs` | `VerifiedPeer`（只由 m3-session `SessionInfo` 填；含 `signing_public_key`）、`SessionView`；`governance_principal()`、`kernel_principal()`、issuer 限定 accountId。 |
| `src/service.rs` | `RemoteService::handle(frame, session, now_ms)`：入站校验（同一 governance Authorizer）→ `InvocationRequest` → Kernel → 签名结果；取消/资源读 inflight 所有权；`ReplayBook`；`DelegationLedger`。 |
| `src/client.rs` | `RemoteClient`（`new` 默认 OS CSPRNG nonce；`with_nonce_source` 注入）；`build_call`/`call`/`cancel`/`download_resource`；绑定校验。 |
| `src/directory.rs` | `RemoteDirectory`、`RouteQuery`/`Route`、确定性路由。 |
| `src/scope.rs` | `RemoteScope`（字段对齐 `ParentScope`）、`check_subset`/`attenuate`、`preview_delegation`、`capability_pattern_covers`（`scope_fingerprint` 已删除）。 |
| `src/delegation.rs` | **第三轮重写（P1-04）** `DelegationLedger`：目标端签发/保存不可变 delegation ticket（id 由 CSPRNG 生成、绑定 subject node）；信封必须带 `grantId=ticket id` 且不可变字段与记录一致；余额按 ticket id 跨 session 累计；无 ticket/改字段/新 session 不可重置。 |
| `src/replay.rs` | **改** `ReplayWindow`（满窗口拒绝、不驱逐）；`ReplayBook` 按 `(fromNode,sessionId)` 分桶；`nonce_for` 仅单测构造坏例。 |
| `src/nonce.rs` | **新增（P1-08）** `NonceSource` trait + `OsNonceSource`（SoftwareCrypto→getrandom，16 字节→32 hex）。 |
| `src/identity_bridge.rs` | **第三轮改** `IdentityAdapterEnvelopeSigner`（复用 network `IdentityAdapter::sign`）、`IdentityEnvelopeVerifier`、`SessionTrustCheck` trait + `IdentityAdapterTrustCheck`（每次 Call/Cancel/ResourceRead 前重验 blocked + 吊销；复用同一 IdentityAdapter/oracle）。旧 `IdentityBridge`/`IdentityEnvelopeSigner` 已删。 |
| `src/network_bridge.rs` | **新增（P0-01）** `NetworkTransport`（`ActiveSession` → `RemoteTransport`；FrameKind::Reserved(0x10)、stream≥1、pending map、入站 `RemoteService` 线程）、`session_view_from_info`、`map_network_error`。 |
| `src/resources.rs` | governance `ResourceRef` ↔ spec/08 JSON 适配；`ResourceBytes`；分块帧；`verify_resource_bytes`；验签辅助加会话公钥参数。 |
| `src/transport.rs` | `RemoteTransport` trait；`SimulatedLink`（内存模拟/单测）与 `simulated_session_pair`。 |
| `src/scenario.rs` | test-only 相机契约、`SimulatedCamera`、`PhotoWorld`、`run_photo_scenario(_repeated)`、`SavedPhoto`（内存模拟；真实 loopback 见 §7/§9）。 |
| `src/error.rs` | `RemoteError`（标准 ErrorCode/ErrorObject）与 governance/kernel/standard 映射。 |
| `src/util.rs` | JSON/hex/base64url/RFC3339/SHA-256 工具。 |
| `src/tests.rs` | **19 个** tests.rs 测试 + 2 个 util 测试（共 21；见 §9）。 |

## 2. 主链路（一次远程调用）

```text
电脑 RemoteClient.call(CallRequest)
  ├─ Transport.session()  ── SessionView{local_node_id, peer: VerifiedPeer, session_expires_at_ms}
  ├─ build_call: requestId/invocationId/nonce/deadline=now+timeoutMs
  │    fromNode=session.local；toNode=session.peer.node_id；sessionId/transcriptDigest=session.peer
  └─ sign_call → RemoteFrame::Call（JSON）→ transport.exchange(...)
                          │
手机 RemoteService.handle(frame, session=server 视图, now)
  1. protocol 版本
  2. session 绑定：fromNode==peer.node_id、toNode==local、sessionId/transcriptDigest 相等、会话/证书有效
  3. verify_call_signature：signature.signer==fromNode，用已认证对端密钥验签（覆盖全部字段）
  4. 时间：deadline > now；issuedAt<=deadline；issuedAt <= now+30s 时钟偏差
  5. requestId 形态、invocationId 形状（inv_ + 26 Crockford）
  6. ReplayWindow.check_and_insert(nonce, now)
  7. kernel.contract(capability, major)；可选 contractDigest 钉死比对
  8. 可选 delegation：preview_delegation（governance preview + ParentScope 校验，只读不扣额）
  9. inflight.insert(invocationId → {session,caller,requestId})
 10. InvocationRequest{principal=session.peer.kernel_principal(), invocationId, deadline, budget}
     → Kernel::invoke → Kernel 内 GovernanceAuthorizer 真正 authorize/扣额 → Provider
 11. inflight.remove；RemoteResult{result: InvocationResult.to_wire_json()} → sign_result → 回传
电脑 verify_result_for_call：from/to、session/transcript、requestId/invocationId/requestNonce、签名
```

任何一步失败：`handle_call` 仍返回**已签名**的 `RemoteResult`，其中 `result` 为合成结果信封
`{protocol:1,id,invocationId,status,error:{code,layer,retryable,message,details?},replayed:false}`，
`status` 由 `status_for_error_code(code)` 决定（例：`permission.denied`→`failed`，`timed_out`→`timed_out`）。
取消/资源读失败走签名请求对应的 `RemoteFrame::Failure{requestId,error}`。

## 3. Wire 形状（camelCase）

`RemoteCall`（签名前去掉 `signature`）：

```json
{ "protocol": 1, "requestId": "rreq-…", "invocationId": "inv-…", "traceId?": "tr-…",
  "fromNode": "…", "toNode": "…", "sessionId": "…", "transcriptDigest": "sha256:…",
  "capability": "kitx.camera.capture", "major": 1, "contractDigest?": "sha256:…", "input": {},
  "issuedAtUnixMs": 0, "deadlineUnixMs": 0, "nonce": "<32 lowercase hex>",
  "budget": {"maxCalls":0,"maxDepth":1,"maxBytes":0,"costUnits":0},
  "delegation?": { "grantId?": "…", "allowedCapabilities": ["…"], "major": 1,
                    "resources": ["device:camera"], "expiresAtUnixMs?": 0,
                    "remainingCalls": 1, "remainingBytes": 0, "remainingCostUnits": 0 },
  "idempotencyKey?": "…", "signature": {"algorithm":"ed25519","signer":"<fromNode>","value":"<hex>"} }
```

- `RemoteResult.result` 就是 kitx-kernel `InvocationResult.to_wire_json()`（protocol/id/invocationId/status/output|error/binding/traceId/replayed/timing）。
- `RemoteCancel`：`{protocol,requestId,invocationId,fromNode,toNode,sessionId,transcriptDigest,issuedAtUnixMs,deadlineUnixMs,nonce,signature}`。
- `RemoteCancelAck`：`{…, requestNonce, cancelled, reason, status?, signature}`。
- `ResourceReadRequest`：`{protocol,requestId,fromNode,toNode,sessionId,transcriptDigest,resource:<ResourceRef>,offset,maxBytes,deadlineUnixMs,issuedAtUnixMs,nonce,signature}`。
- `ResourceReadResponse`：`{…, requestNonce, resource, offset, totalSize, data:<base64url 无填充>, done, signature}`。
- `RemoteFrame` JSON 在最外层加 `kind`: `call | result | cancel | cancelAck | resourceRead | resourceChunk | failure`；`RemoteFrame::to_json/from_json` 可逆。
- 未知字段被忽略（前向兼容）；类型/缺失字段 → `invalid_argument`。`protocol != 1` → `version_not_supported` / `remote_protocol_unsupported`。

### 3.1 签名输入

```text
message = b"kitx.remote.envelope.v1\n" + UTF8(KCJ(envelope 去掉 signature))
```

KCJ 复用 `kitx-standard::kcj::canonicalize`（= 文档摘要同一规范化）。`EnvelopeSignature.value` 是签名原始字节的小写 hex；`algorithm` 生产为 `ed25519`（由 m3-identity 密钥），`signer` 必须等于信封 `fromNode`（再由第 2 步等于会话 peer.node_id）。伪造 `signer` 字段或改任一签名字段都会失败（`envelope_signer_mismatch` / `envelope_signature_invalid`）。

## 4. 授权与衰减（对接 governance）

- **唯一真正授权点**：目标 Node Kernel 内安装的 `kitx_governance::kernel_adapter::GovernanceAuthorizer`（同一个 `Arc<kitx_governance::Authorizer>` 也被 `RemoteService` 持有，用于只读 preview 与资源读）。
- 远程 principal = `VerifiedPeer::kernel_principal()`：`Principal::device(node_id).with_account_id(issuer_id/account_id).with_device_id(node_id)`（issuer 限定 account 防止跨信任域同名混淆）。远端**不能**在信封里自带 principal/Grant/额度；这些字段根本不存在。
- Grant 在目标端 `GrantStore`：`subject=该电脑设备主体`、`capabilities`、`resources`（契约 permission 的 `device:camera` 等）、`constraints.expiresAt/maxCalls/...`。Kernel 的 GovernanceAuthorizer 以 `permission_resources(contract)` 生成 `AuthorizeRequest.resources`，逐条按 governance 七步判定；合约 `effects`/`requiresApproval` 同 M2 路径。
- **衰减**：`RemoteCall.delegation: Option<RemoteScope>`（字段对齐 `ParentScope`）。`RemoteScope::check_subset` 要求 child ⊆ parent：能力模式逐条被覆盖（`capability_pattern_covers`）、资源模式被 `ResourcePattern::covers` 覆盖、到期 ≤ 父、remainingCalls/Bytes/CostUnits ≤ 父；任一放宽 → `permission.scope_exceeded`（`scope_*_widening` reason）。目标端在 invoke 前调用 `preview_delegation`：governance `preview(&AuthorizeRequest{parent: delegation.to_parent_scope(), …}, now)`（只读、含 `validate_parent_scope`），不通过则不进入 Kernel。真正扣额仍由 Kernel 的 `authorize` 做（只计一次）。
- **delegation 是不可自报的不可变 ticket（P1-04 第三轮）**：只有目标端 `RemoteService::issue_delegation_ticket(subject_node, scope, now_ms)`（受信控制面/已授权父调用上下文调用，不是远程能力）生成的 ticket 才被接受；ticket id CSPRNG，记录不可变（allowedCapabilities/major/resources/expiresAt）并绑定 subject node，初始余额按目标端记录、不是信封声明。`RemoteCall.delegation.grantId` 即 ticket id；不符/未知/改字段 → `permission.scope_exceeded`（`delegation_unknown`/`delegation_scope_mismatch`/`delegation_subject_mismatch`）。账本按 ticket id（与 session 无关）累计扣 `remaining_calls/bytes/cost_units` → 新 session 同一票不重置。**没有 delegation 时只按目标 Grant 的 governance authorize**，不接受任何自报 remaining。M3 审批 broker 未做（`permission.approval_denied`）；预览与 authorize 之间仍有 TOCTOU，但真正授权以目标 Grant 为准。
- 子调用（Provider 内 `invoke_child`）继续走 Kernel 自己的 `parent_authorization`（M2 语义：budget/deadline 收窄）；跨设备的更深层委托未做（M3 范围）。

## 5. 资源传输（ResourceRef / photo / digest）

- `ResourceRef` 直接使用 `kitx_governance::ResourceRef`；`resources::resource_ref_to_json/from_json` 按 spec/08 适配（camelCase；`revision`/`size` 为 UInt64 十进制字符串；`uploadedAt`/`expiresAt` 为 RFC3339 UTC；省略的 `immutable` 视作 true；`storage` 可选、仅提示）。`owner.account` 形如 `acct-…`、`owner.device` 形如 `dev-…`（standard 校验正则）。
- 手机拍照 provider 的响应 `{ "photo": <ResourceRef> }`，owner=手机资源库，`mediaType: image/png`，不可变，`digest` 为**实际合成字节**的 SHA-256，带 `size` 与 `expiresAt`（TTL 600000ms）。
- 电脑拿到引用后 `RemoteClient::download_resource(reference, now, timeout_ms, chunk_size)`：
  - `offset` 从 0 开始，每帧 `maxBytes=chunk_size`、独立 nonce/deadline/签名；目标端每帧都经 `governance.authorize`（`kitx.tmpfs.read@1`，资源模式 `ResourceKind::Resource`=`owner.account`，`bytes=chunk_len` 计入 Grant.maxBytes；每帧也消耗一次 maxCalls）→ `resolve` 失败一律 `resource.*`/`permission.*`；`governance.complete` 终态释放并发槽。
  - 客户端强校验：响应 from/to/session/transcript、requestId/requestNonce、签名、**同一 ResourceRef**（revision/digest/size）、offset 连续、长度 ≤ maxBytes、totalSize==reference.size；`done` 且 offset==size 才结束；不完整/空块无 done → `protocol.error`。
  - 完成后 `verify_resource_bytes`：`len == size` 且 `sha256(bytes) == digest`，不符 → `resource.digest_mismatch`（`ErrorCode::RESOURCE_DIGEST_MISMATCH`）；不返回截断内容。
- 传输授权**每帧独立**：撤销/过期/额度耗尽后下一帧就得到 `permission.revoked` / `resource.expired` / `permission.denied`；已取回的字节不会被“撤销”。
- 服务端 `ResourceBytes` 在读取前 `ResourceStore.read_check`（存在/撤销/过期/租约）并 `verify_bytes` 完整摘要；发布用 `ResourceRef::new` + `publish`（原子、重复 key 拒绝）。

## 6. 「电脑调用手机拍照并保存」内存场景（`scenario.rs`）

1. `PhotoWorld::new()`：
   - `Kernel::new("dev-phone-sim")` 注册 test-only 契约 `kitx.camera.capture@1`（`camera_contract_document()` 运行时用 `kcj::document_digest` 注入 digest；合法契约、带成功/失败样例）。
   - 注册 `SimulatedCamera`（provider id `kitx.sim.camera`，`test_only=true`，实现 `Provider`）：每次 `invoke` 生成不同的确定性合成字节（不是可解码图片，仅协议测试）→ `ResourceBytes::publish_bytes` → 返回 `{photo: ResourceRef}`。
   - 手机 governance `GrantStore` 放入：`grant-camera-sim`（`kitx.camera.capture@1`，`device:camera`，expiresAt=now+30min，maxCalls=4）、`grant-tmpfs-read-sim`（`kitx.tmpfs.read@1`，`resource:acct-photo`，maxCalls=200，maxBytes=4_000_000）。`GovernanceAuthorizer` 同时装进 Kernel 并由 `RemoteService` 持有（同一 Audit/用量）。
   - 两条互补 `SessionView` + 模拟身份（`dev-phone-sim` ↔ `dev-computer-sim`，issuer `issuer-kitx-sim`，account `acct-photo`）；`SimulatedLink` 把客户端帧送到手机 `RemoteService::handle`（入站用镜像视图）。签名用 `SimulatedSigner`（两个不同密钥）。
   - 发现：`directory.upsert_catalogue(phone_node, &phone_kernel.catalogue(), now)`。
2. `client.call(CallRequest{ target_node=route.node_id, capability, major, input:{}, timeout_ms:5000, contract_digest })` → 拍照。
3. `PhotoWorld::photo_from_result(&result)` → `ResourceRef`；`world.save_photo(&photo, now)` → `download_resource` → `SavedPhoto{path,reference,bytes}`；`saved.verify_digest()==true`、`saved.digest_hex()==photo.digest`。
4. `run_photo_scenario()` 做一次；`run_photo_scenario_repeated(n)` 在同一有效授权内做 n 次（测试 n=4 全部成功且四个 digest 各不相同；第 5 次 `permission.denied/quota_exceeded`）。

时间说明：`PhotoWorld::new()` 取 `kitx_governance::now_unix_ms()`（因为现有 Kernel GovernanceAuthorizer 内部用系统时钟）；之后每个调用显式传同一 `now_ms`。未引入睡眠等待（除取消测试里 provider 轮询）。

## 7. 真实接线：m3-session / m3-identity（第二轮 P0-01 已落盘，未编译）

### 7.1 kitx-network → RemoteTransport（`src/network_bridge.rs`）

- `session_view_from_info(&SessionInfo) -> SessionView`：**唯一**入口；`VerifiedPeer` 的 `session_id/node_id/issuer_id/account_id/cert_id/signing_public_key/expires_at_ms/transcript_digest` 全部来自握手 + 证书验证结果（`transcript_digest_text()`）。`signing_public_key` 用于真实 Ed25519 验签。
- `NetworkTransport::start(session: ActiveSession, inbound: Option<Arc<RemoteService>>, clock: Arc<dyn Clock>) -> Arc<NetworkTransport>`（实现 `RemoteTransport`）：
  - 应用帧 `FrameKind::Reserved(0x10)`（`REMOTE_APPLICATION_FRAME_KIND=0x10`；0x10..=0x7F 为 remote 预留区），`payload = RemoteFrame::to_json()` 的 UTF-8 JSON；`stream_id` 从 1 自增（0 归网络控制帧）。
  - 每条会话一个 reader 线程：应答帧（Result/CancelAck/ResourceChunk/Failure）按 `requestId` 派发给 `exchange` 的 pending waiter；入站请求帧（Call/Cancel/ResourceRead）每帧一个线程交给 `RemoteService::handle(frame, &view, clock.now_unix_ms())`，回写沿用请求的 `stream_id`。
  - `exchange(frame, now_ms)`：检查 `view.is_valid_at(now_ms)` → 按 requestId 登记 pending（重复 requestId 拒绝）→ 分配 stream_id → encode（`REMOTE_APPLICATION_FRAME_LIMIT = DEFAULT_FRAME_LIMIT - 4096`）→ `SessionSender::send` → 等 `mpsc` 应答；连接断开/pending 清除 → `transport.closed`。
  - 网络错误经 `map_network_error` 映射为标准 `transport.closed/unreachable/timeout` 或 `protocol.*`；原 `net.*` 只放 `details.networkCode`（诊断，不作为业务错误码）。`close()` 尽力发 `CloseReason::Normal` 并清 pending。
- 限制：`exchange` 等应答没有独立 recv 超时（依赖会话期限/连接关闭/调用方 deadline）；发送前未自动调用 `rekey_if_due`。

### 7.2 信封签名/验签 + 会话期信任重验（`src/identity_bridge.rs`）

- **不再有第二份 IdentityProvider adapter**（第三轮 R2P1-02）：证书验证/issuer pin/skew/吊销/blocked/shared 策略只由 `kitx_network::IdentityAdapter` 负责；remote 已删除旧的 `IdentityBridge` 与 `IdentityEnvelopeSigner`。网络层握手仍是 `handshake_as_server/client(..., &adapter, ...)`。
- `IdentityAdapterEnvelopeSigner::new(Arc<IdentityAdapter>) -> Result<Self, RemoteError>` 实现 `EnvelopeSigner`：`algorithm="ed25519"`，`sign(message)` = `adapter.sign("kitx.remote.envelope.v1", message)`（同一设备密钥/同一 kitx-identity 域分离）。
- `IdentityEnvelopeVerifier` 实现 `EnvelopeVerifier`（trait 显式接收 `signing_public_key: &[u8;32]`，来自 `SessionView.peer.signing_public_key`，**不是信封字段**）：算法必须 ed25519、公钥必须是 signerNodeId 的指纹、64 字节签名、`Ed25519PublicKey::verify`。
- `SessionTrustCheck` trait：`check_session_peer(&VerifiedPeer, now_ms) -> Result<(), RemoteError>`；`RemoteService` 每次 Call/Cancel/ResourceRead 前调用（在 `check_session_binding` 之后、验签之前）→ 已建会话被吊销/blocked 会立刻在下一次请求被拒（R2P1-01）。
- `IdentityAdapterTrustCheck::new(adapter: Arc<IdentityAdapter>, oracle: Arc<dyn RevocationOracle + Send + Sync>, max_revocation_age_ms: i64)`：复用 `adapter.is_blocked(NodeId)`；用**同一个 oracle** 查 `RevocationKey{issuerId, certId}`：
  - `NotRevoked{checked_at_ms}` 且 `checked_at_ms <= now` 且 `now - checked_at_ms <= max_age` → 通过；
  - `Revoked` → `permission.revoked`（reason `peer_revoked`）；
  - `Unknown` / stale / future timestamp → `permission.denied`（`peer_revocation_unknown` / `peer_revocation_stale`）；
  - `adapter.is_blocked` → `permission.denied`（`peer_blocked`）；issuer 不符 → `peer_issuer_mismatch`。
  - ⚠️ `oracle` 必须是构造 `IdentityAdapter` 时同一个 `Arc`，`max_revocation_age_ms` 与 `IdentityAdapterConfig.max_revocation_age_ms` 一致（network 的 SessionInfo 不公开对端证书字节，故会话期只能以 (issuerId, certId) 查同一 oracle + adapter blocked 名单）。
- 真实 loopback 测试改为 `IdentityAdapter::new(...)`（真实 `DeviceSecretKeys`/证书/`IdentityAdapterConfig`/共享 oracle）→ `IdentityAdapterEnvelopeSigner`/`IdentityAdapterTrustCheck`；握手后先 `block_node` 断言下一次 call 被拒（`permission.denied`），解 block 后把 oracle 置 `Revoked` 断言下一次 call 被拒（`permission.revoked`）且 resource 下载 Err。

## 8. 错误码与稳定 `details.reason`

| 场景 | code | reason |
|---|---|---|
| 信封非签/签名不匹配/验签失败 | `permission.denied` | `envelope_signature_missing` / `envelope_signature_invalid` / `envelope_signer_mismatch` / `unknown_signer` / `unsupported_signature_algorithm` |
| 信封 from 与会话 peer 不同 | `permission.denied` | `peer_identity_mismatch` |
| toNode 不是本机 | `invalid_argument` | `wrong_target_node` |
| sessionId/transcriptDigest 不匹配 | `permission.denied` | `session_binding_mismatch` |
| 会话/证书过期 | `permission.denied` | `session_expired` |
| nonce 非法 / 重放 / 窗口满 | `protocol.error` | `invalid_nonce` / `replay_detected` / `replay_window_full` |
| 入站 deadline 已过 | `timed_out` | `deadline_exceeded` |
| issuedAt 超前 >30s | `permission.denied` | `clock_skew_exceeded` |
| 协议版本不符 | `version_not_supported` | `remote_protocol_unsupported` |
| 契约摘要与 pin 不符 | `contract_mismatch` | — |
| 目录无候选/候选不可用 | `capability_unavailable` | `no_remote_candidate` / `remote_unavailable` |
| 父范围不覆盖子 | `permission.scope_exceeded` | governance 原因 + `scope_*`（本地 check_subset） |
| 撤销 / 额度 / 审批 | governance 原样透传 | `permission.revoked` / `permission.denied` / `permission.approval_denied` |
| 资源摘要/大小不符 | `resource.digest_mismatch` | — |
| 分块关联/偏移/大小错误 | `protocol.error` | `resource_*` / `chunk_*` / `unexpected_frame` |
| 帧处理异常 | `protocol.error` | `unexpected_frame` |

错误对象始终是标准 `ErrorObject` 形状（`code,layer,retryable,message,details?,retryAfterMs?`）。`details.reason` 是稳定字符串但不是新错误码；不改变 spec/07 的码表。

## 9. 测试（`src/tests.rs` 21 个 + `util.rs` 2 个，共 23 个；已写、**未运行**）

- 第一轮 12 个：photo roundtrip、grant quota、envelope roundtrip、tamper、replay、deadline、self-claimed-peer、attenuated delegation、revoked read、cancel、digest mismatch、contract digest。
- 第二轮 7 个：`delegation_remaining_calls_are_consumed_across_calls`、`delegation_remaining_bytes_are_consumed_across_calls`、`rebuilt_clients_with_csprng_nonces_do_not_replay`、`nonce_source_is_injectable_for_deterministic_tests`、`replay_window_refuses_when_full_instead_of_evicting`、`replay_book_buckets_by_sender_and_session`、`real_software_crypto_loopback_handshake_and_remote_photo_call`（第三轮更新，见下）。
- **第三轮新增/改写**（delegation 全部改 ticket）：
  - 新 `self_declared_delegation_without_target_ticket_is_rejected` — 自报模板（无 ticket）→ `permission.scope_exceeded`，provider 未执行。
  - 新 `exhausted_delegation_cannot_be_reset_by_new_session_or_changed_fields` — ticket 2 次后耗尽；改 grantId→unknown；改 allowedCapabilities→scope mismatch；**新 session（新 sessionId/transcriptDigest）同一 ticket 仍 exhausted；新 session 自报模板亦拒**；provider 只执行 2 次。
  - `delegation_remaining_calls...` / `delegation_remaining_bytes...` 改为先 `phone_service.issue_delegation_ticket(...)` 再 with_delegation；重复声明更大 remaining 仍拒。
  - `attenuated_delegation...` 的合法/错误 capability 两票都经 `issue_delegation_ticket`。
  - `real_software_crypto_loopback...`：IdentityAdapter + IdentityAdapterTrustCheck；握手后 `block_node` → `permission.denied`，oracle 置 Revoked → `permission.revoked`（Call 签名失败结果），download Err `permission.revoked`。
- 另有 `util.rs` 的 hex/base64url 与 RFC3339 2 个测试。

## 10. 已实现 / 未实现 / 风险（第二轮更新）

**第二轮新增（已落盘，未编译）**
- P0-01 真实接线：`network_bridge::NetworkTransport`（ActiveSession/FrameKind 0x10/stream≥1/pending requestId/入站 service 线程/网络错误映射）与 `identity_bridge::{IdentityAdapterEnvelopeSigner, IdentityEnvelopeVerifier, IdentityAdapterTrustCheck}`（第三轮统一复用 `kitx_network::IdentityAdapter`；见 §16）。真实 `SoftwareCrypto` loopback 握手 + 远程拍照/资源下载测试已写。
- P1-04（第二轮版本已被 §16 取代）：`delegation::DelegationLedger` 曾在目标端按 `(fromNode, sessionId, scope_fingerprint)` 累计；第三轮改为目标端签发的不可变 ticket（见 §16）。
- P1-08：`nonce::NonceSource` 注入接口 + `OsNonceSource`（CSPRNG `/getrandom` via SoftwareCrypto）；`RemoteClient::new` 默认 OS 随机源，`with_nonce_source` 供测试；删除 seed=nodeId+sessionId+counter 路径；重建 client 不会重放。
- P1-08/P2-03 顺带：`ReplayBook` 按 `(fromNode, sessionId)` 分桶；`ReplayWindow` 满容量拒绝（`replay_window_full`）而不是驱逐旧 nonce。
- `Cargo.toml` 新增 `kitx-identity` 与 `kitx-network`（default features 的 `software-crypto`）；无新增第三方 crate 版本（Lock 中已有相关 package）。

**仍未实现 / 边界**
- 本轮轻量写码：**未编译、未运行测试**；`Cargo.lock` 的 `kitx-remote` 依赖数组仍是旧的三个（我没有改 lock，属集成 owner）；`cargo check -p kitx-remote` 会要求刷新 lock 后（非 --locked）或用集成 owner 更新。
- 未改 `runtime/node`（无 Node accept 线程 / Account Resolver 接线）：Lead 本轮指定先做好 remote↔session↔identity；`NetworkTransport::start(..., Some(service), clock)` 已可被 Node 将来的 accept 线程直接使用。
- 审批 broker 未做；delegation 账本仅在内存、不跨重启，也不对 ticket 做独立签名（真正权限始终由目标端 Grant 决定）。
- 跨设备多跳委托/持久重试去重/流式并发用例没做；`exchange` 没有独立 recv 超时；`rekey_if_due` 未自动调用（P2-02 仍可后续接线）。
- 真实 loopback 测试只覆盖 loopback TCP + 同账户；两机 LAN、Wi-Fi、移动端真机未跑。

## 11. 验收映射（roadmap M3）

| 验收点 | 落点 |
|---|---|
| 电脑调用手机拍照并保存 | 内存模拟：`scenario::run_photo_scenario`；真实通道协议验证：`real_software_crypto_loopback_handshake_and_remote_photo_call`（loopback TCP + SoftwareCrypto 握手 + NetworkTransport + Ed25519 信封 + 拍照/资源读取/摘要） |
| 校验内容摘要 | `ResourceRef.digest/size` 随拍照返回；`download_resource` 末尾 `verify_resource_bytes`；`SavedPhoto::verify_digest` 再校验 |
| 只断外网、保留局域网，在有效授权内重复调用 | 本模块只有 loopback 模拟（无外网）；`run_photo_scenario_repeated(4)` 成功，第 5 次配额耗尽；真实两机/断外网验收仍未做（需 Node accept/LAN 环境） |
| 离线改名/LAP 选举/双向同步 | **不在本模块**（m3-replica-lap） |

## 12. 集成与排期命令（本轮未执行；重任务必须限流）

根 `Cargo.toml` 已含 `runtime/remote`（m3-integration 已加）。`runtime/remote/Cargo.toml` 依赖：`kitx-kernel`、`kitx-governance`(features=["kernel-adapter"])、`kitx-standard`、`kitx-identity`、`kitx-network`（default=software-crypto）。**`Cargo.lock` 需要集成 owner 刷新**（`kitx-remote` 条目的 dependencies 要加入 identity/network）。

```powershell
(Get-Process -Id $PID).PriorityClass = 'BelowNormal'
cargo check -j 4 -p kitx-remote   # 会刷新 Cargo.lock（非 --locked）
cargo test -j 4 -p kitx-remote -- --test-threads=4
# 若集成轮要 --locked：先让集成 owner 更新 lock，再 cargo check -j 4 --workspace --locked
rustfmt --edition 2021 --check runtime/remote/src/lib.rs
```

真实 loopback 测试会绑定 127.0.0.1 的临时 TCP 端口并起 2-3 个线程，无外网依赖；测试体保持轻量。

## 13. 需要 Lead 协调 / 接口依赖

1. **Cargo.lock**：`kitx-remote` 的 lock 依赖数组必须加入 `kitx-identity`/`kitx-network`（我给 Cargo.toml 增加了依赖；lock 在根，不属我写范围）。请集成 owner 跑一次 `cargo check -j4 -p kitx-remote` 刷新并复查。
2. **m3-session**：真实适配已在本 crate `network_bridge` 实现；仅剩 Node accept/会话线程接线、`set_read_timeout`（P1-03 属 session）与跨进程验收。若需要可把 `NetworkTransport::start` 挂到 Node 的 listener 循环。
3. **m3-identity**：第三轮起不再有 remote 的 IdentityProvider adapter；统一 `kitx_network::IdentityAdapter`（`IdentityAdapterConfig` + 必填 `Arc<dyn RevocationOracle+Send+Sync>`）。`identity_bridge` 只留 adapter 的 Ed25519 信封 signer/verifier + `IdentityAdapterTrustCheck`（与 adapter 用同一 oracle）。M3 尚无真实吊销同步来源。
4. **Node accept / Account Resolver**：本轮未做（Lead 指示先完成 remote↔session↔identity）；`RemoteService` 用 `Arc<Kernel>` 直接 invoke，`NetworkTransport` 的 inbound 参数即可接 Node 会话线程；`runtime/node` 未改。
5. **m3-mobile-node / account-service**：`kitx.camera.capture@1` test-only 契约（见 §13.4 上一轮）：`{facing?: back|front}` 的 optional 修正与 KCJ 摘要 `sha256:3fcaa1e0fffa6185ef7f986d5719377a699c03e3e075e1d7edeac8b221941532`。真实手机 camera provider 仍不是本模块交付。
6. **standard 缺口**：`kitx.tmpfs.read@1` 无正式契约；`ResourceRef.owner.device` 需 `dev-…` 正则（真实 loopback 用 `dev-<NodeId>` 派生，不是 NodeId 本身），需 standard/集成确认长期映射。

## 14. 第二轮修复细节与证据（2026-12-18）

- **P0-01**：read 评审 P0-01 后新增 `runtime/remote/src/{identity_bridge,network_bridge}.rs`，删除生产路径对 Simulated 的依赖；Cargo.toml 加真实依赖；测试 `real_software_crypto_loopback_handshake_and_remote_photo_call` 用真实 `SoftwareCrypto`/Ed25519 证书/握手/加密会话/NETWORK 0x10 帧。
- **P1-04**：`runtime/remote/src/delegation.rs`；`service.rs` 在 preview 后用 `DelegationLedger::consume` 扣减；`scope_fingerprint` 忽略 remaining 使重复声明无法刷新；测试见 §9.13/14。
- **P1-08**：`runtime/remote/src/nonce.rs`；`RemoteClient` 去掉了 `nonce_seed`/`counter` 派生；`with_nonce_source`；`replay.rs` 满窗口不驱逐 + `ReplayBook` 分桶；测试 §9.15–18。
- 静态验证：`rustfmt --edition 2021 --check runtime/remote/src/lib.rs` exit 0；未运行 cargo（遵约束）。
- 兼容性：`EnvelopeVerifier::verify` 与全部 `verify_*_signature` / `verify_unsigned` 增加 `signing_public_key` 参数；`VerifiedPeer` 增加 `signing_public_key: [u8;32]`；`SimulatedIdentity` 的 simulated pair 用 `simulated_signing_public_key(node_id)` 占位（SimulatedVerifier 忽略）。

## 15. 剩余风险 / 后续（未在本轮修）

- 编译风险仍最高（未编译）。特别留意：kitx-identity/network feature 组合、`kitx_network::clock::Clock` 被 re-export 的路径、`FrameKind::Reserved` 的匹配、`IdentityProvider` trait 的 `Result` 别名、以及 `Arc<dyn Trait>` 隐式 coercion。
- `check_envelope_times` 仍只有 `issuedAt <= deadline` 与 `issuedAt <= now+30s` 上界，未加 issuedAt 下界（P2-03 遗留）：长 deadline 的旧信封在 replay TTL 之后仍可能被接受；后续可加 max age。
- `download_resource` 固定逐 chunk 的 `now_ms` 由调用方传入；真实适配每次发送应取当前时间（现有 API 由调用方按需传）。
- `NetworkTransport::exchange` 阻塞等 mpsc，没 recv timeout；依赖调用方不能无界阻塞（会话期限/网络层 idle）。
- 连接/线程生命周期：`NetworkTransport` reader 线程由 `into_split` 的 receiver 驱动，`close()` 尽力关闭；tests 结束时 close。未做 reconnect/rekey 自动策略。

## 16. 第三轮修复（2026-12-18，R2P1-01 / R2P1-02 / P1-04 收口）

### 16.1 P1-04：目标端签发不可变 delegation ticket（不能自报重置）
- 新增 `RemoteService::issue_delegation_ticket(subject_node, scope, now_ms) -> Result<RemoteScope, RemoteError>`（**受信本地控制面 API**，不是远程能力；应在已授权父调用/管理上下文中调用）。
  - 要求 `scope.grant_id == None`；`scope.validate()`；ticket_id = `dlg-` + `OsNonceSource` 32 hex（CSPRNG，16 bytes）；`DelegationLedger::issue` 保存不可变记录（subject_node、allowedCapabilities/major/resources 排序去重、expiresAt、初始 remaining_calls/bytes/cost_units）；返回带 `grantId = ticket_id` 的 scope 副本。
- `RemoteCall.delegation` 语义改为「引用 ticket」：
  - `DelegationLedger::prepare(from_node, declared, now_ms)`：`grantId` 必填；未知 → `permission.scope_exceeded / delegation_unknown`；subject 不符 → `permission.denied / delegation_subject_mismatch`；allowedCapabilities（排序去重后）/major/resources/expiresAt 与记录不符 → `permission.scope_exceeded / delegation_scope_mismatch`；**不使用信封的 remaining_***，返回以记录为准的 effective scope；不初始化新余额。
  - preview 通过后 `consume(ticket_id, budget)` 按 ticket id 扣（与 session 无关）；余额不足 → `delegation_calls_exhausted`。`prepare` 返回后 service 用 `effective.grant_id` 取得 ticket id。
  - 账本 key = ticket id → **新 session/改 grantId/改 capabilities 都无法恢复已耗尽额度**（测试见 §9）。`prune_expired` 清理到期记录。
- 没有 delegation（None）→ 完全按目标 Grant 的 governance authorize（GrantStore 用量跨 session 权威累计），不接受自报 remaining。
- 删除了 `scope::scope_fingerprint` 与按指纹/session 的旧账本键。`RemoteService` 加 `delegation_len` / `delegation_remaining_calls` / `delegation_remaining_bytes` 诊断访问器。
- ⚠️ M3 未实现「远程请求签发 delegation」的协议（issue 是本地受信控制面 API）；远程调用方不能自己造 ticket，只能引用目标端发过的 ticket。

### 16.2 R2P1-01：会话期吊销/blocked 重验
- 新增 `identity_bridge::SessionTrustCheck` trait（`check_session_peer(&VerifiedPeer, now_ms)`）与 `IdentityAdapterTrustCheck`（见 §7.2）。
- `RemoteService::new(...)` 新增第 7 个参数 `trust_check: Arc<dyn SessionTrustCheck>`（必填；`scenario::PhotoWorld` 的模拟服务用私有 `SimulatedTrustCheck` 仅作内存模拟，真实测试用 `IdentityAdapterTrustCheck`）。
- 三条入站路径在 `check_session_binding` 之后、验签之前：`self.trust_check.check_session_peer(&session.peer, now_ms)?`（Call 的错误被签成失败 `RemoteResult`；Cancel/ResourceRead 走 Failure）。
- 检查项：`adapter.is_blocked(NodeId)` → `permission.denied / peer_blocked`；issuer 必须等于 pinned issuer；`RevocationKey{IssuerId::parse(peer.issuer_id), CertId::parse(peer.cert_id)}` 查 oracle：Revoked → `permission.revoked`；Unknown → `permission.denied / peer_revocation_unknown`；NotRevoked checkedAt 未来或超过 max_age → `permission.denied / peer_revocation_stale`。
- oracle 必须与 IdentityAdapter 用的是同一个 Arc（调用方/集成方保证）；类型注释/manual 已写明。
- 测试：真实 loopback 握手成功 → capture/download 成功 → `adapter.block_node(computer)` → 下一次 call 失败 `permission.denied` 且 provider 不执行 → unblock → 设 oracle Revoked → 下一次 call `permission.revoked` 且 download Err `permission.revoked`。

### 16.3 R2P1-02：统一到 network IdentityAdapter
- 删除 `kitx_remote::IdentityBridge`（第二份 IdentityProvider 实现）与 `IdentityEnvelopeSigner`（keys 版）；不再保留 deprecated shim（Lead 同意，已通知 CLI owner 更新 clients/cli）。
- 新增 `IdentityAdapterEnvelopeSigner::new(Arc<IdentityAdapter>)`（`EnvelopeSigner`；`adapter.sign("kitx.remote.envelope.v1", message)`）。
- 真实 loopback 测试用 `kitx_network::IdentityAdapter::new(keys, cert, IdentityAdapterConfig{...}, oracle, now)`（生产套件；有 blocked/shared 策略）与 `IdentityAdapterTrustCheck`。
- 无法在不改 network 的情况下让会话期调用 `verify_peer_certificate`（SessionInfo 不含对端证书字节）；故会话期用同一 oracle + adapter.is_blocked 复查（见 §7.2），不是第二份证书验证 adapter。

### 16.4 第三轮 API 变更（需要集成方同步）
- `RemoteService::new` 从 6 参变 **7 参**，末尾新增 `Arc<dyn SessionTrustCheck>`。
- 删除：`IdentityBridge`、`IdentityEnvelopeSigner`；新增：`IdentityAdapterEnvelopeSigner`、`IdentityAdapterTrustCheck`、`SessionTrustCheck`。
- `kitx_remote::RemoteService` 新增 `issue_delegation_ticket`/`delegation_len`/`delegation_remaining_calls`/`delegation_remaining_bytes`。
- `RemoteScope` 的 `grant_id` 现表示「目标端签发的 delegation ticket id」（不再是任意 Grant id）；`scope_fingerprint` 删除。
- 受影响调用点（属集成 owner/CLI）：`clients/cli/src/identity.rs`（`IdentityBridge` → `kitx_network::IdentityAdapter`，需提供 `IdentityAdapterConfig` + oracle），`clients/cli/src/cli.rs`（`IdentityEnvelopeSigner` → `IdentityAdapterEnvelopeSigner`；`RemoteService::new` 第 7 参）。已通过 Lead 转给 m2-ipc-cli。
- 本轮仍未编译/未运行测试；`rustfmt --edition 2021 --check runtime/remote/src/lib.rs` exit 0。`Cargo.lock` 仍需集成 owner 刷新。

### 16.5 验证/记录
- 未改 network/identity/CLI；只改 `runtime/remote/**` + 本记录。
- 测试数：`tests.rs` 21 + util 2 = 23。
- 想验时：`cargo check -j 4 -p kitx-remote`（刷新 lock）后 `cargo test -j 4 -p kitx-remote -- --test-threads=4`。