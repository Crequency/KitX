# runtime/network（kitx-network）· KitX Session

> M3 Network 第一阶段：签名发现、KSH-1 握手、认证加密会话与帧传输。
> 设计依据：pandecta/network.md §2–§5、08-kernel-execution-roadmap.md §9、fusion-filesystem.md。
> 验收记录（不随仓库分发）：relaunch 记录 m3-session.md。线格式细节：SESSION-PROTOCOL.md。

## 1. 职责与边界

负责「找到彼此 → 证明身份 → 建立加密通道 → 搬运不透明帧」。

| 做 | 不做 |
|---|---|
| 签名 Announce 的编解码、验签、防重放、TTL 发现表 | 判断对端值不值得信任（那是握手 + 证书 + Grant 的事） |
| KSH-1 握手（双向证书认证、X25519 ECDHE、HKDF、AEAD Finished） | 签发/解析证书、判断吊销（归 runtime/identity，经 IdentityProvider） |
| 会话帧加解密、计数器 nonce、防重放、单向 rekey、期限/空闲 | 能力 RPC 信封、请求/响应关联、取消语义（归 runtime/remote） |
| 帧分片读写接口（本轮 TCP/loopback） | NAT 穿透、中继、mDNS、WAN rendezvous、QUIC、防火墙策略 |
| NodeId 指纹公式与证书视图 | 设备私钥保管（必须落 OS 安全存储，由 IdentityProvider 签名） |

**发现 ≠ 信任。** 公告只是「某 NodeId 声称在这些地址」；账户归属、Verified、授权都只能来自
握手与证书验证（network.md §3、§9 的 Discovered / Reachable / Authenticated / Authorized 分层）。

## 2. 模块地图

```text
src/
  lib.rs              导出面与边界说明
  error.rs            稳定错误码（net.frame.* / net.handshake.* / net.session.* / net.discovery.*）
  identity.rs         NodeId、PeerIdentity、IdentityProvider 接缝、签名域、PeerPolicy
  identity_adapter.rs kitx-identity 的真实 IdentityProvider 实现（issuer pin / 吊销 / trust 推导）
  clock.rs            Clock trait、ManualClock、Deadline（统一 i64 Unix 毫秒）
  b64.rs              base64url 无填充（NodeId/公钥/签名/会话 ID 的文本形式）
  wire.rs             大端整数与长度前缀字节串；拒绝尾随字节
  crypto/
    mod.rs            CryptoSuite trait、SuiteId、KeyPair、nonce 布局
    hkdf.rs           HMAC-SHA256 / HKDF-SHA256（基于 kitx-standard 的零依赖 SHA-256）
    software.rs       真实后端：x25519-dalek / ed25519-dalek / chacha20poly1305 / getrandom
    test_support.rs   仅测试的不安全后端（哈希构造）与 TestIdentity
  handshake/
    mod.rs            KSH-1 客户端/服务端流程、配置、会话装配
    message.rs        ClientHello / ServerHello / ClientFinished 的线格式
    keys.rs           流量秘密派生、epoch 密钥链、rekey
  session/
    mod.rs            帧编解码、AEAD 通道、计数器/防重放、rekey、期限、拆分收发
  discovery/
    mod.rs            DiscoveryService（公告组装/处理/回调/tick）
    announce.rs       Announce 编解码、KCJ 签名、验签
    table.rs          按 NodeId 合并的发现表与 TTL
    socket.rs         DiscoverySocket trait + UDP 实现
    runner.rs         线程化驱动：真实 UDP socket + DiscoveryService 的广播/接收/tick 循环 + 可观察 Notice
  transport.rs        FrameReader/FrameWriter、Connection、TCP 实现
  test_support.rs     loopback 握手/连接辅助（feature test-support）
```

## 3. 与 runtime/identity 的接缝（真实 adapter 已实现，M3 评审 P1-02 / P1-06）

本 crate 依赖 `kitx-identity`（`Cargo.toml` 的 `kitx-identity = { workspace = true }`）。
**生产实现 = [`identity_adapter::IdentityAdapter`]**（over kitx-identity，使用真实 `SoftwareCrypto`）；
`crypto::test_support::TestIdentity` 仅用于协议逻辑测试，默认构建不启用 `test-support`。

```rust
// 生产路径
pub struct IdentityAdapter { /* DeviceSecretKeys + 本机 DeviceCertificate + TrustedIssuer + RevocationOracle */ }
impl IdentityAdapter {
    pub fn new(keys: DeviceSecretKeys, certificate: DeviceCertificate,
               config: IdentityAdapterConfig { trusted_issuer, clock_skew_ms, max_revocation_age_ms },
               revocation: Arc<dyn RevocationOracle + Send + Sync>, now_unix_ms: i64) -> Result<Self>;
    pub fn block_node(&self, node_id: NodeId);   pub fn unblock_node(&self, node_id: NodeId) -> bool;
    pub fn share_account(&self, account: AccountKey);   // 显式共享 => trust = Shared
}
impl IdentityProvider for IdentityAdapter {
    // 验证书 = verify_device_certificate(issuer pin / 根签名 / NodeId 绑定 / 有效期 + skew)
    //          + check_revocation(oracle, max_revocation_age_ms)
    // trust 推导（不由未实现 provider 随便填）：
    //   blocked 名单命中            -> Blocked
    //   吊销 oracle = Revoked       -> Revoked
    //   吊销 oracle = Unknown / 观察过期 -> Err（拒绝握手）
    //   通过 + 账户在共享名单        -> Shared
    //   通过                        -> Verified
}

pub trait IdentityProvider: Send + Sync {   // 接缝本身不变
    fn local_identity(&self) -> Result<LocalIdentity>;
    fn sign(&self, domain: &str, payload: &[u8]) -> Result<Vec<u8>>;
    fn verify_peer_certificate(&self, cert: &[u8], now_unix_ms: i64) -> Result<PeerIdentity>;
}
```

对齐点（已与 m3-identity 逐条确认）：

- `NodeId = base64url_nopad(SHA-256("kitx-node-v1" || Ed25519 32B 公钥))`，43 字符；本 crate 在握手与公告里
  强制 `nodeId == fingerprint(signingPublicKey)`，绝不采信对端自称的裸 ID。
- 统一签名域：`Ed25519 输入 = "kitx-signature-v1\\0" || u16be(len) || domain || payload`；
  **domain 前缀由 IdentityProvider 的 sign 内部拼接**，本 crate 用 [identity::signature_input] 构造验签侧同样字节。
  使用 `kitx.session.auth.v1`（握手）与 `kitx.node-announce.v1`（公告）。
- 证书当 opaque 字节处理，只进 transcript 哈希；字段视图由验证器返回（camelCase 封闭 JSON 的映射在 adapter 里）。
- 时间统一 i64 Unix 毫秒，证书有效期半开区间 `[issuedAt, expiresAt)`。`PeerIdentity.clock_skew_ms` 与
  identity 同口径：`now + clock_skew >= issuedAt` 容忍时钟稍慢，到期严格 `now < expiresAt`（skew 不延长到期）；
  `PeerIdentity::is_valid_at` 与 identity 的 `verify_device_certificate` 使用同一公式（此前只做 `now >= issuedAt` 会误拒）。
- 吊销：adapter 用 `check_revocation`（identity 的 oracle + max_age 新鲜度）决定 trust；`PeerPolicy` 拒绝
  Blocked/Revoked；发现表 `mark_session_verified` 对 Blocked/Revoked 返回错误且不改状态（信任单调）。

## 4. 安全属性（KSH-1）

| 属性 | 机制 |
|---|---|
| 双向认证 | 双方交换 issuer 签发的设备证书 + 用证书内 Ed25519 公钥对 transcript 签名（`kitx.session.auth.v1`） |
| 前向保密 | 会话密钥只来自本次握手的临时 X25519；`KeyPair` 在握手结束即 Drop 清零字节 |
| 抗 MITM / 降级 | transcript 覆盖版本、套件、双方 nonce、临时公钥、NodeId、完整证书字节与 Finished；双方签名各自对 th1/th2 验签（**签名原文不进 transcript**，见协议文档 §4 精确范围） |
| 防重放（握手） | 双方各 32 字节随机 nonce 进入 transcript；`seq`/`timestamp` 只用于公告 |
| 防重放（会话） | `nonce = epoch u32be || counter u64be`，接收方只接受严格递增的 counter |
| 机密性/完整性 | ChaCha20-Poly1305；AAD 绑定 epoch/counter/密文长度/明文长度 |
| 密钥更新 | 单向 rekey：旧密钥发控制帧通告新 epoch，立即切新密钥；秘密链 `HKDF-Expand` 前进一格 |
| 生命周期 | 会话期限 = min(双方证书到期, 握手时刻 + session_ttl)，可选 idle 超时；每次收发前自检，
并把剩余预算落成 transport 的读写**硬超时**（accept_tcp 默认 10s 读超时；handshake 用 handshake_timeout_ms；
recv 用 min(到期, idle 截止)）；阻塞读超时映射为 net.deadline.exceeded / net.session.expired / net.session.closed |
| 算法敏捷 | 套件号进 wire、进 transcript、进 HKDF info；生产只接受 0x0001，`INSECURE_TEST` 需显式开关 |

## 5. 公开接口速查

```rust
// 握手（阻塞；调用方持有线程）
let outcome = kitx_network::handshake_as_client(
    connection, &identity, crypto.clone(), clock.clone(), &config)?;
let session = outcome.session;            // ActiveSession

// 会话元数据（远程调用层唯一可信的身份来源）
let info = session.info();
info.session_id.to_string();              // 22 字符 base64url
info.peer.node_id.to_string();             // 43 字符
info.transcript_digest_text();             // "sha256:<hex>"

// 发送/接收（应用帧：stream_id >= 1）
session.send(OutFrame::new(1, FrameKind::Request, payload))?;
let frame = session.recv()?;               // None = 对端干净关闭

// 全双工：拆成两个可跨线程移动的半边
let (mut sender, mut receiver) = session.into_split();
sender.send(...)?;                         // rekey / close 只影响本方向
receiver.recv()?;

// trait 对象形态（供 runtime/remote 统一持有）
let boxed: Box<dyn SessionTransport> = Box::new(session);

// 发现
let mut discovery = DiscoveryService::new(7_000, crypto, identity)?;
let datagram = discovery.build_announce(vec![local_addr], now_ms)?;
discovery.handle_datagram(&datagram, source, now_ms)?;
discovery.mark_session_verified(&session.info().peer, now_ms)?;          // 握手后回调

// 发现（线程化驱动，CLI `kitx node --listen ... --discover` 用的就是这个）
let runner = spawn_discovery_runner(
    DiscoveryRunnerConfig { bind_addr: udp_bind, advertised_endpoints: vec![listener_local_addr],
                            bootstrap_peers: vec![peer_udp], ..Default::default() },
    crypto, identity, clock,
    Box::new(|notice| eprintln!("{}", notice.to_line())),
)?;
// ... 运行结束后 runner.stop()（Drop 也会 stop+join）

// 发现结果查询（拨号方用；snapshot 的 endpoints 只是线索，必须真握手 + 证书验证）
let peer = runner.peer(&server_node_id)?;          // PeerSnapshot { node_id, endpoints, trust, seq,
                                                  //   last_announced_unix_ms, expires_at_unix_ms, ... }
assert_eq!(peer.trust, DeviceTrustState::Discovered);   // 握手前仍是 Discovered
if peer.is_dialable() { let endpoint = peer.endpoints[0]; /* TcpFrameParts::connect -> handshake_as_client -> RemoteClient */ }
runner.mark_session_verified(&session.info().peer, now_ms)?;  // 握手成功后由拨号方显式调用
```

`DiscoveryRunner` 查询/更新 API：`snapshot() -> Vec<PeerSnapshot>`、`peer(&NodeId) -> Option<PeerSnapshot>`、
`table_ttl_ms()`、`local_node_id()`、`view() -> DiscoveryView`、`mark_session_verified(&PeerIdentity, now) -> Result<()>`（**循环不会自动调用**）、
`mark_revoked(NodeId) -> bool`。`DiscoveryRunnerConfig.advertised_endpoints` 允许为空 = **被动模式**
（只收公告/验签/tick，不发 Announce；客户端测试进程用它发现服务器）。

`DiscoveryView`（`DiscoveryRunner::view()` 返回，Clone + Send + Sync）是发现表的**只读句柄**：只暴露
`snapshot()` / `peer()` / `local_node_id()` / `table_ttl_ms()`，没有 stop / mark_* 写操作；与 runner 共享同一张表，
runner stop/drop 后仍可读取最后快照。CLI 把 `runner.view()` 注入 Node 的 `discovery.list`，同时继续持有 runner 负责停止。
`PeerSnapshot.expires_at_unix_ms = last_announced_unix_ms + table_ttl_ms`，`is_fresh(now)` / `is_dialable()`。

CLI 用法（自发现，需同时 `--listen`）：

```text
kitx node --listen 127.0.0.1:56895 --state-dir <dir> \
  --discover --discover-bind 127.0.0.1:24041 --discover-peer 127.0.0.1:24042 --discover-interval-ms 250
```

stderr 事件行（stdout 的 NDJSON 协议不变）：`[discovery] started ...`、
`[discovery] peer <nodeId> discovered endpoints=<tcp> source=<udp> seq=<n> trust=discovered`、
`updated`、`expired`、`rejected code=...`、`[discovery] stopped`。

**`--discover-bind` 缺省不再无条件绑 0.0.0.0**（R10P2-03）：未显式给出时跟随 `--listen` 的 IP ——
loopback 监听 → `127.0.0.1:0`；非 loopback → `0.0.0.0:0` 并在 stderr 打 `[discovery] warning: ... not loopback ...`。
显式给非 loopback 地址同样会 warning（公告只含 nodeId + listener endpoint，不含账户信息）。

双进程 live 测试：`clients/cli/tests/m3_discovery_live.rs`；脚本：`clients/cli/scripts/m3-discovery-live.ps1`。
「发现 → 拨号 → system.info」集成 live：`clients/cli/tests/m3_discovery_remote_live.rs`（m3-remote 写；client 用 `runner.snapshot()` 的 endpoint 拨号）。

**并发契约**：一条会话是有序可靠字节流。单线程用 `ActiveSession`；全双工用 `into_split()`，
写端可用 `Arc<Mutex<SessionSender>>` 串行化。网络层保证同方向不重排、不重放，但**不提供请求/响应关联**——
那属于 runtime/remote 的多路复用层。

**stream_id 约定**：0 保留给网络层控制帧（rekey/close，应用不可伪造），>= 1 归上层。
**FrameKind**：0x00 Control（保留）、0x01 Request、0x02 Response、0x03 Progress、0x04 Cancel、
0x05 ResourceChunk、0x06 Ack、0x10..=0x7F 供 kitx-remote 使用、0x80..=0xFF 扩展区；0x07..=0x0F 未定义即拒绝。

## 6. 密码学后端

- 默认 feature `software-crypto`：x25519-dalek 2 / ed25519-dalek 2 / chacha20poly1305 0.10 / getrandom 0.2
  （变体只允许在这一个文件里替换，例如改 ring/rustls 或加后量子混合）。
- 生产/真实路径：`SoftwareCrypto` + `IdentityAdapter`（kitx-identity 真实 Ed25519 证书）。`identity_adapter`
  的 `real_software_crypto_handshake_over_loopback_tcp` 测试把两者拼起来跑完整握手 + AEAD 帧 + rekey。
- `test-support`（或 `cfg(test)`）：哈希构造的不安全后端 + TestIdentity，**只**用于协议逻辑测试。
  生产构建必须关闭；`HandshakeConfig::allow_insecure_suite` 默认 false，测试套件在默认配置下会被拒绝。
- `kitx-identity` 已是本 crate 的硬依赖（`workspace = true`）；密码学依赖版本由 M3 集成 owner 冻结。

## 7. 本轮未实现的（重要）

1. **NAT 穿透 / 中继 / WAN rendezvous / mDNS**：发现只有「签名 Announce + UDP 组播/单播 + TTL 表」，
   连接只有直连 TCP。真实打洞与中继留给后续阶段（协议留了 endpoints 列表与 DiscoverySocket 接缝）。
2. **mTLS / TLS 1.3 通道**：本轮选 KSH-1（Noise-XX 形态 + 证书认证），因为 DeviceCertificate 不是 X.509。
   若后续把设备证书转成 X.509，可换 `HandshakeDriver` 为 rustls；会话帧格式可保持不变。
3. **每主机半开连接上限 / accept 节流**：已有 accept 读超时（默认 10s）+ 握手硬超时 + 会话 idle 硬超时；
   但还没有「每主机最多 N 个未完成握手」的计数/拒绝（P1-03 建议里的后半截），留给 Node 监听层。
4. **证书续期 / 吊销在线刷新**（oracle 由 Node 注入，本 crate 只按 max_age 校验新鲜度）、
   **会话恢复/0-RTT**、**多播密钥管理**、**速率限制**、**审计落盘**、**last_seq 持久化**（现有的是 TTL 同生命周期）。
5. 未实现任务书里的「资源传输」本体：本 crate 只提供 `ResourceChunk` 帧类别与 1 MiB 上限的分块通道，
   实际流控/摘要校验由 runtime/remote 与资源层实现。

## 8. 测试计划（待排期执行）

限流要求：`cargo test -j 4 -p kitx-network -- --test-threads=4`，BelowNormal，串行，不与其他重任务并行。

| 层 | 用例（已写入代码） |
|---|---|
| 基础 | base64url RFC4648 向量与严格解码；wire 截断/尾随拒绝；Deadline 注入时钟 |
| HKDF | RFC 4231 HMAC 向量（TC1/TC6）、RFC 5869 HKDF 向量（TC1/TC2）、info 前缀一致性 |
| 软件后端 | ECDHE 双方一致、小阶点拒绝、AEAD 往返/篡改/AAD/换 nonce、Ed25519 垃圾签名 |
| 握手 | loopback 完整握手一致（session id / transcript / 期限 / 角色）、跨账户策略拒绝、证书过期拒绝、篡改 ServerHello 拒绝、控制帧不可伪造 |
| 会话 | 帧往返、rekey 后继续通信（跨 epoch）、close → 对端干净 EOF、过期与 idle 拒绝 |
| 发现 | 公告往返验签、KCJ 字节稳定、篡改拒绝、NodeId 与公钥不一致拒绝、seq 重放忽略、时间窗拒绝、自己的公告忽略、TTL 驱逐；**Blocked/Revoked 不可被 mark_session_verified 升回**；**TTL 驱逐后 last_seq 随之清除、重启对端 seq=1 可重新发现** |
| identity adapter | 真实证书 → PeerIdentity 映射、skew 与 identity 同口径（`is_valid_at` 接受未来签发 + skew）、Revoked → trust=Revoked + PeerPolicy 拒绝、Unknown / 陈旧观察 → 拒绝、blocked → Blocked、共享名单 → Shared、adapter 签名可被 `kitx_identity::verify_signature` 反查 |
| 硬超时 | `accept_tcp` 读超时；只发 3 字节后挂起的对端在 `handshake_timeout_ms` 内被 `net.deadline.exceeded` 打断；idle 超时打断阻塞 recv（`net.session.closed`）；会话到期打断阻塞 recv（`net.session.expired`） |
| 真实后端端到端 | `SoftwareCrypto` + 真实 kitx-identity 证书 + `IdentityAdapter` 走 loopback TCP 握手，比对 session id/transcript，发送 AEAD 帧并 rekey 后继续通信 |

后续需补：跨机器/跨平台互连、乱序/截断/半包等 TCP 边界（部分已有）、`DiscoverySocket` 组播在容器与多网卡环境的行为、
模糊测试（消息解码）、真实 OS keystore 后端（identity 范围内）。

## 9. 集成清单（交给 M3 集成 owner）

1. 根 `Cargo.toml` 已由集成 owner 纳入 `runtime/network`、`kitx-identity`（`workspace.dependencies` 亦有 `kitx-network`）。
2. 冻结密码学依赖版本（上面的 optional 依赖），确认 vendor/offline 策略。
3. ~~写 adapter~~ 已写：`identity_adapter::IdentityAdapter`（含 8 个单测，含真实 SoftwareCrypto loopback 握手）。
   集成时传真实 `RevocationOracle`（来自账户服务的吊销缓存）与 `TrustedIssuer` pin。
4. Node 侧：`accept_tcp` 已自动设 10s 读超时（`accept_tcp_with_timeout` 可覆盖）；每会话一个读线程；
   还缺：每主机半开连接上限、把 `SessionInfo` 写进审计/远程调用上下文。
5. runtime/remote：用 `SessionTransport` 承载 RPC 帧，信封里带 `session.transcript_digest_text()` 做 channel binding。
