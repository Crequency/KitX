# KSH-1 会话协议（KitX Session Handshake v1）

> 状态：M3 设计 + 参考实现（runtime/network）。本轮未编译、未跑测试；数值型测试向量在首次可运行后回填。
> 目标：在不自造密码学的前提下，用设备证书 + 临时 ECDHE + HKDF + AEAD 组合出
> 双向认证、前向保密、抗重放、可 rekey 的会话通道。

## 1. 总览

```text
TCP/UDP 通道（长度前缀帧）
  ├─ 握手阶段（明文帧，MAGIC + 消息类型）
  │    C -> S  ClientHello
  │    S -> C  ServerHello（含服务端 Finished）
  │    C -> S  ClientFinished
  └─ 会话阶段（AEAD 密文帧，无外层类型字节）
       nonce = epoch u32be || counter u64be
       每个方向独立密钥、独立计数器、独立 rekey
```

角色由谁发起决定：拨号方恒为 client，监听方恒为 server。协议**不使用**"双方同时发起"模式。

## 2. 传输分帧

握手与会话共用同一条字节流。每帧：`u32be length || payload`。

- length = payload 字节数，不含自身 4 字节；为 0 视为协议错误；
- 上限 `max_frame_len`（默认 1 MiB）；握手阶段临时放宽到 `MAX_CERTIFICATE_LEN + 1024`；
- 读端在「还没读到长度前缀就 EOF」时视为干净关闭（返回 None），读到半个前缀/半个 body 则报错。

## 3. 握手消息

公共头（每个握手帧）：

| 偏移 | 长度 | 字段 |
|---|---|---|
| 0 | 4 | MAGIC = `KXH1` |
| 4 | 1 | msgType：0x01 ClientHello / 0x02 ServerHello / 0x03 ClientFinished |
| 5 | … | body |

所有整数大端；`sized(x)` = `u32be(len) || x`。

### 3.1 ClientHello（C→S，msgType 0x01）

| 序 | 字段 | 编码 |
|---|---|---|
| 1 | version | u16 = 1 |
| 2 | suiteCount | u8，1..=8 |
| 3 | suite[] | u16 × suiteCount |
| 4 | clientNonce | 32 字节随机 |
| 5 | clientEphemeralPublic | 32 字节 X25519 |
| 6 | clientNodeId | 32 字节原始指纹（wire 上不带文本） |
| 7 | certificate | sized，本机 DeviceCertificate 的 canonical 字节 |
| 8 | clientSignature | sized，64 字节 Ed25519 |

### 3.2 ServerHello（S→C，msgType 0x02）

| 序 | 字段 | 编码 |
|---|---|---|
| 1 | version | u16 = 1 |
| 2 | suite | u16，必须出现在 client 的列表里 |
| 3 | serverNonce | 32 字节随机 |
| 4 | serverEphemeralPublic | 32 字节 X25519 |
| 5 | serverNodeId | 32 字节 |
| 6 | certificate | sized |
| 7 | serverSignature | sized，64 字节 |
| 8 | serverFinished | sized，AEAD 输出（标记 25 字节 + 16 字节 tag = 41 字节） |

### 3.3 ClientFinished（C→S，msgType 0x03）

| 序 | 字段 | 编码 |
|---|---|---|
| 1 | clientFinished | sized，AEAD 输出（41 字节） |

解码器必须**拒绝尾随字节**；0x0A 之类未定义 msgType 立即断开。

## 4. transcript 与签名

`prefix` ≡ 类型字节之后、签名字段之前的全部 body 字节（解码器按字段顺序定位）。

```text
th1 = SHA-256("kitx/ksh1/client-hello" || prefix1)
sig1 = Ed25519_sign(deviceKey, domain(kitx.session.auth.v1) || th1)

th2 = SHA-256("kitx/ksh1/server-hello" || th1 || prefix2)
sig2 = Ed25519_sign(deviceKey, domain(kitx.session.auth.v1) || th2)

th3 = SHA-256("kitx/ksh1/client-finished" || th2 || serverFinished)
transcriptDigest = SHA-256("kitx/session/v1/transcript" || th3 || clientFinished)
sessionId = first16(SHA-256("kitx/session/v1/id" || transcriptDigest))
```

其中 `domain(d)` = `"kitx-signature-v1\0" || u16be(len(d)) || d`（与 kitx-identity 一致）。

- 签名覆盖本端身份与临时公钥：签名对应证书内 signingPublicKey，接收方用**证书验证得到的**公钥验签；
  sig1 的签名输入是 th1（ClientHello prefix 的哈希 + 标签），sig2 的输入是 th2。签名**不进入** transcript/密钥派生：
  已核对实现，th1 只覆盖 ClientHello prefix（不含 sig1），th2 = H(标签||th1||ServerHello prefix)（不含 sig2 与 finished），
  th3 = H(标签||th2||serverFinished)，transcriptDigest 再覆盖 th3 + clientFinished。签名的真实性由「对 th 验签」保证；
  若要把签名原文纳入 channel binding，需要升级协议版本（评审 P2-01，本轮仅修正文档口径）。
- th2 进入密钥派生（作为 HKDF salt）与 Finished 的 AAD，因此任何对 ServerHello prefix 的改写都会同时破坏
  签名、Finished 与密钥；对 sig 字段的改写则由验签单独拒绝；
- clientFinished 不进密钥派生，只进最终 transcriptDigest（会话绑定与审计用）。

## 5. 密钥派生

```text
ee  = X25519(clientEphemeralSecret, serverEphemeralPublic)     // 双方一致
prk = HKDF-Extract(salt = th2, ikm = ee)                        // HMAC-SHA256
infoC2S = "kitx/session/v1/traffic/c2s" || u16be(suite)
infoS2C = "kitx/session/v1/traffic/s2c" || u16be(suite)
trafficC2S = HKDF-Expand(prk, infoC2S, 32)
trafficS2C = HKDF-Expand(prk, infoS2C, 32)

epochKey(secret, n) = HKDF-Expand(secret, "kitx/session/v1/keys" || u32be(n), 32)
nextSecret(secret)  = HKDF-Expand(secret, "kitx/session/v1/rekey", 32)
```

角色映射：client 的发=trafficC2S、收=trafficS2C；server 相反。

与 network.md §4.1 的对应关系：`info` 由「kitx/session/v1 + role」细化为按方向区分的标签
（避免双方各自拼 role 造成不一致），NodeId 与套件则通过 transcript 与 info 绑定。

## 6. Finished

```text
serverFinished = AEAD-Seal(key = epochKey(trafficS2C, 0), nonce = (epoch 0, counter 0),
                           aad = th2, plaintext = "kitx/ksh1/finished/server")
clientFinished = AEAD-Seal(key = epochKey(trafficC2S, 0), nonce = (epoch 0, counter 0),
                           aad = th3, plaintext = "kitx/ksh1/finished/client")
```

- Finished 的 counter 恒为 0；**数据帧从 counter 1 开始**；
- 客户端先验证 serverFinished，再发 clientFinished；服务端只在 clientFinished 校验通过后才返回会话；
- 明文标记值固定，校验失败一律按 `net.handshake.finished` 处理，不区分「AAD 错」与「密钥不同步」。

## 7. 会话帧

明文布局（先 AEAD 加密，再交传输层加分帧前缀）：

| 字段 | 编码 |
|---|---|
| streamId | u32be（0 = 网络层控制，>= 1 = 上层） |
| kind | u8（见 README 的 FrameKind 表） |
| flags | u8（v1 必须 0，否则拒绝） |
| payload | 剩余全部字节 |

```text
nonce = u32be(epoch) || u64be(counter)                      // 12 字节
aad   = u32be(ciphertextLen) || u32be(epoch) || u64be(counter) || u32be(plaintextLen)
wire  = AEAD-Seal(epochKey(dirSecret, epoch), nonce, aad, plaintext)   // ct || 16B tag
```

- AAD 绑定长度与计数器，截断/重排/拼接都会认证失败；
- 接收方要求 `counter == expected`（有序可靠流），任何不匹配都按 `net.session.replay` 拒绝并断开；
- 单帧上限（密文）默认 1 MiB；超过直接 `net.frame.too_large`，不尝试拆包。

## 8. 控制帧（streamId = 0，kind = 0x00）

| op | 含义 | 负载 |
|---|---|---|
| 1 | REKEY | u32be newEpoch |
| 2 | CLOSE | u8 reason（0 normal / 1 idle / 2 peer / 3 protocol / 4 local） |

- REKEY 用**旧密钥**在当前 counter 上发送；发送成功后发送方立刻切到 `nextSecret` 并令 counter = 0；
- 接收方处理 REKEY 时要求 `newEpoch == epoch + 1`，随后同样前进一格并重置 counter；
- 因此 rekey 是**单向**的（只影响该方向），两端互不阻塞；有序流保证「rekey 帧先到」；
- 应用层不允许发 Control（会得到 `net.unsupported`），CLOSE 由 `session.close(reason)` 产生；
- 收到 CLOSE 表示对端干净关闭：`recv()` 返回 `Ok(None)`，之后所有收发都失败。

## 9. 计数器、期限与限额

- 单 epoch counter 上限 `u32::MAX`（nonce 永不复用）；达到即 `net.session.counter_exhausted`；
- 默认 rekey 阈值：每方向 1<<20 帧或 1 GiB，先到者触发；`rekey_if_due()` 由写循环周期调用；
- 会话绝对期限 = min(双方证书 `expiresAt`, 握手时刻 + `session_ttl_ms`)；每次 send/recv 前自检；
- 可选 idle 超时：超过 `idle_timeout_ms` 无成功收发 → `net.session.closed`；
- **硬超时（P1-03）**：
  - 握手：`handshake_timeout_ms` 在每条消息前落成 socket 读/写超时（`Connection::set_read_timeout / set_write_timeout`）；
    `accept_tcp` 默认设置 10s 读超时（`accept_tcp_with_timeout` 可覆盖），防半开连接占住线程；
  - 会话读：每次 `recv` 把预算 `min(到期剩余, idle 截止剩余)` 落成读超时；超时后按当时时钟判定：
    `now >= expiresAt` → `net.session.expired`，否则 → `net.session.closed`（idle）；两端本端标记 closed；
  - 会话写：`send` 把「到期剩余」落成写超时，超时 → `net.session.expired`；
  - 超时可能截断半帧：超时后该端**不可继续使用**，调用方必须关闭连接；
  - 非 TCP 传输必须实现这两个 trait 方法，否则握手/会话直接报错（不支持无超时的传输）。
- kitx-identity 有效期口径：半开区间 `[issuedAt, expiresAt)`，`now + clock_skew >= issuedAt`（容忍时钟稍慢），
  到期严格 `now < expiresAt`（skew 不延长到期）。`PeerIdentity.clock_skew_ms` 带同一数值，`is_valid_at` 同公式。
- trust 由 `IdentityAdapter` 推导：blocked 名单 → Blocked；吊销 oracle Revoked → Revoked（PeerPolicy 拒绝）；
  Unknown / 观察过期 → 报错；通过 → Verified（账户在共享名单则 Shared）。发现表的
  `mark_session_verified` 对 Blocked/Revoked 返回错误且不改状态。
- 会话摘要 `transcriptDigest` 与 `sessionId` 双方一致，可写日志、审计、远程调用信封做 channel binding。

## 10. 错误码（稳定字符串）

| code | 触发 |
|---|---|
| net.frame.malformed / net.frame.too_large | 分帧或字段非法 / 超限 |
| net.transport.io / net.transport.closed | 套接字错误 / 对端关闭（含半包） |
| net.deadline.exceeded | 握手总时限已过 / 读写阻塞超时（硬超时，socket 超时触发） |
| net.discovery.malformed / .signature / .stale / .replay | 公告解析 / 验签 / 时间窗 / 序号重放 |
| net.handshake.version / .suite / .certificate / .signature / .finished / .state / .peer_policy / .expired / .self_connect | 握手各阶段拒绝原因 |
| net.session.expired / .closed / .replay / .counter_exhausted / .rekey_required | 会话层面拒绝 |
| net.crypto.failure / net.key.unavailable / net.unsupported | 后端失败 / 私钥不可用 / 不支持的操作 |

安全相关 code（`is_security_relevant`）应进审计：公告验签/重放、证书/签名/Finished/套件/版本、帧认证失败。

## 11. 为什么这样取舍

1. **不自造密码学**：X25519 / HKDF-SHA256 / ChaCha20-Poly1305 / Ed25519 都是标准原语与标准组合
   （与 Noise XX 的消息数、transcript 绑定与 Finished 结构同构），只把「身份」换成 KitX 账户签发的证书。
2. **不用 X.509 / mTLS**：DeviceCertificate 是账户实例自签的 JSON（10 字段封闭对象），转 X.509 需要额外
   CA 语义与编码负担；本轮先把「证书 + 持有证明 + ECDHE」跑通，保留 `software.rs` 作为唯一替换点。
3. **每个方向独立 rekey**：拆成 sender/receiver 后无需共享状态即可全双工；代价是 epoch 不同步，
   由「控制帧先于新 epoch 数据帧」的有序流假设兜底。
4. **证书里的 keyAgreementPublicKey 本轮不参与**：v1 只用临时密钥（更强 PFS，也不依赖设备长期 X25519 的
   保管质量）；字段保留在证书与 transcript 里，供后续 static-static / Noise IK 形态使用。
5. **发现只做线索**：公告可被任何人伪造（自选新密钥），所以它只能用于「找地址」；
   协议强制 `nodeId == fingerprint(pubkey)` 只是为了拒绝无意义的伪造与重放，不构成信任。

## 12. 测试向量计划（首次可运行后回填）

- `ws-hkdf-*：RFC 5869 TC1/TC2（已在代码里作为断言，非自定义向量）；
- `ws-handshake-1`：固定两把测试身份 + 固定 nonce/临时密钥（test 后端提供注入点后）→ prefix1/th1/prefix2/th2/th3/
  transcriptDigest/sessionId 的十六进制值；
- `ws-frame-1`：固定密钥/epoch=0/counter=1/固定明文 → 密文与 tag 的十六进制值；
- 跨语言（C#/Dart）复算上述向量是 M3+ 的验收前置，缺失时不得声称「协议已互操作」。
