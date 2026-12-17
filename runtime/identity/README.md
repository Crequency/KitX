# kitx-identity（M3 · 设备身份与证书）

> 状态：**代码/接口/测试已落盘；本轮未下载依赖、未编译、未运行测试**（轻量设计写码阶段）。
> 根 `Cargo.toml` 未纳管本 crate（由 M3 集成 owner 统一加入 workspace），详见 `records/m3-identity.md`。

`kitx-identity` 是 KitX Network 身份层的最小参考实现，对应 `network.md` §2（身份与账户信任）、
§2.2（Node 身份）、§2.3（吊销与信任状态）、§4 的握手身份输入，以及 `07-distributed-account.md` 的
Account Replica / LAP 操作签名所需设备身份。

## 1. 文件

| 文件 | 职责 |
| --- | --- |
| `Cargo.toml` | crate `kitx-identity`；声明 ed25519-dalek / x25519-dalek / sha2 / base64 / serde_json / rand_core / zeroize |
| `src/node_id.rs` | `NodeId`：Ed25519 公钥指纹；严格 canonical 解析；与公钥的绑定校验 |
| `src/keys.rs` | Ed25519 / X25519 公钥与签名 newtype；`DeviceSecretKeys`、`DeviceKeyMaterial`、`SharedSecret`、DH |
| `src/signing.rs` | 域分离的 Ed25519 签名入口 `DeviceSecretKeys::sign` / `IssuerSigningKey::sign` / `verify_signature` |
| `src/encoding.rs` | base64url 严格编解码；`u32be` 长度前缀；统一签名输入 |
| `src/domain.rs` | 域名校验 + `DOMAIN_*` 常量 |
| `src/account.rs` | `IssuerId` / `AccountId` / `CertId`、`AccountScope`（issuer 限定账户）、`TrustedIssuer`、`IssuerSigningKey` |
| `src/certificate.rs` | `DeviceCertificateDraft` / `DeviceCertificate` / `VerifiedDevice`、签名与验证、JSON、吊销接口 |
| `src/registration.rs` | `DeviceRegistrationProof`：公钥持有证明（challenge 绑定） |
| `src/keystore.rs` | `DeviceKeyStore` / `KeyStoreError` / `load_or_create_device_keys`；`MemoryKeyStore`（`test-support`） |
| `src/wire.rs` | 私有 JSON 取值助手 |
| `src/error.rs` | `IdentityError` / `IdentityErrorKind`（稳定 `identity.*` 码） |
| `tests/identity_m3.rs` | 11 个集成测试（见 §6）；测试内自带 `TestKeyStore`，默认 feature 即可运行 |

## 2. Wire 契约（跨语言唯一依据）

### 2.1 NodeId

```text
NodeId = base64url_nopad(SHA-256(b"kitx-node-v1" || Ed25519_public_key_32bytes))   // 43 chars
```

- canonical：无 `=` 填充、只含 URL-safe 字母表、解码 32 字节并重编码必须等于原文；
- **NodeId 不是 MAC / IP / 设备名，也不能由对端自选**；证书内必须满足 `nodeId == fingerprint(signingPublicKey)`；
- 合法的 43 字符 NodeId 仍可能只是别的公钥的指纹，必须 `verify_public_key`（由 `verify_device_certificate` 自动执行）。

### 2.2 统一签名输入

```text
input = b"kitx-signature-v1\0" || u16be(domain_len) || domain || payload
```

- `domain`：ASCII 小写、点分、标签字符 `[a-z0-9-]`，以 `.v<digits>` 结尾，≤128；
- **域前缀由本 crate 的 `sign` / `verify_signature` 统一套**，调用方只传 payload，不要自己再拼；
- 常量：`DOMAIN_DEVICE_CERTIFICATE`、`DOMAIN_DEVICE_REGISTRATION`、`DOMAIN_NODE_ANNOUNCE`、`DOMAIN_SESSION_AUTH`、
  `DOMAIN_ACCOUNT_OPERATION`、`DOMAIN_RESOURCE_REF`（字符串见 `src/domain.rs`）。

### 2.3 DeviceCertificate v1

JSON（camelCase，**封闭 10 字段**，未知字段拒绝；`issuedAt`/`expiresAt` 为 i64 epoch 毫秒数字）：

```json
{
  "version": 1,
  "certId": "cert-001",
  "issuerId": "kitx.test.issuer",
  "accountId": "account-001",
  "nodeId": "Xfd_cHFgRPd_IXpUNVbcCHJ2rJ8aFDY5EnoFzhIzv8k",
  "signingPublicKey": "ebVWLo_mVPlAeLES6KmLp5AfhTrmlb7X4OORC60ElmQ",
  "keyAgreementPublicKey": "WGmv9FBUlzLLqu1eXfmzCm2jHLDldCutWtShp2jxpns",
  "issuedAt": 10000,
  "expiresAt": 20000,
  "signature": "AJVRQMauWUzB-_KMyRNVnRUl2puV1scB2-Ded8ZZX1YVePsJwpSEvxcFpRXZGPTWSDte_rrpziJf1n9snlmdCQ"
}
```

被签名的 `payload`（**不含** signature 字段）固定二进制布局：

```text
u16be(1) || lp(certId) || lp(issuerId) || lp(accountId) || lp(nodeId)
         || lp(signingPublicKey) || lp(keyAgreementPublicKey)
         || i64be(issuedAt) || i64be(expiresAt)
lp(x) = u32be(len(x)) || UTF-8(x)
```

- `nodeId` / 两个公钥字段的文本用 canonical 无填充 base64url 的 ASCII 字节；
- `signature = Ed25519_sign(issuer_root_private_key, input(domain=kitx.device-certificate.v1, payload))`；
- 验签由解码后的字段**重建** payload（不依赖 JSON 空白 / 键序）；JSON 只是 transport 外壳；
- `signature` 为 64 字节 base64url；`signingPublicKey` 32 字节；`keyAgreementPublicKey` 32 字节；
- `issuedAt < expiresAt` 必须成立；有效期判断为半开区间 `[issuedAt, expiresAt)`。

### 2.4 DeviceRegistrationProof v1（持有证明）

设备向账户服务提交公钥与持有证明；`domain = kitx.device-registration.v1`：

```text
payload = u16be(1) || lp(nodeId) || lp(signingPublicKey) || lp(keyAgreementPublicKey) || lp(challenge)
```

- `challenge` 是 issuer 提供的一次性随机字节（1..=256 B；建议 ≥16 B、5 分钟 TTL、绑定 accountId、用后作废）；
- JSON（封闭 6 字段）：`version, nodeId, signingPublicKey, keyAgreementPublicKey, challenge(base64url), signature`；
- `verify()` 同时核对 `nodeId == fingerprint(signingPublicKey)` 与签名；challenge 的 TTL / 重放 / account 绑定归账户服务。

## 3. 公开 API 速查（crate 根重导出）

```rust
use kitx_identity::*;

// 设备长期密钥（首次启动生成；平时应从 OS 安全存储加载）
let keys: DeviceSecretKeys = DeviceSecretKeys::generate()?;
let public: DevicePublicKeys = keys.public_keys();
let node_id: NodeId = keys.node_id();
let sig: Ed25519Signature = keys.sign(DOMAIN_SESSION_AUTH, payload)?;
verify_signature(&public.signing, DOMAIN_SESSION_AUTH, payload, &sig)?;

// 账户服务侧：构造并签发证书
let issuer_id = IssuerId::parse("kitx.test.issuer")?;
let issuer = IssuerSigningKey::from_seed(issuer_id.clone(), &seed);
let cert: DeviceCertificate = issue_device_certificate(
    &issuer, CertId::parse("cert-001")?, AccountId::parse("account-001")?,
    &public, issued_at_ms, expires_at_ms)?;

// 设备 / 会话 / 远程层：验证证书并得到最小视图
let trust: TrustedIssuer = issuer.trusted_issuer(); // 设备侧应在首次配置实例时 pin
let view: VerifiedDevice = verify_device_certificate(&cert, &trust, now_ms, clock_skew_ms)?;
assert_eq!(view.node_id(), &node_id);
assert!(view.is_same_account(&AccountScope::new(issuer_id.clone(), account_id.clone())));

// 吊销（可选；敏感操作要求新鲜度）
let oracle: &dyn RevocationOracle = &oracle_impl;
check_revocation(&cert, oracle, now_ms, max_revocation_age_ms)?;
```

主要类型/函数：

- `NodeId::{from_public_key, parse, verify_public_key, require_public_key, as_str}`、`node_id_for_public_key(&Ed25519PublicKey)`；
- `Ed25519PublicKey` / `Ed25519Signature` / `KeyAgreementPublicKey`（别名 `SigningPublicKey` / `X25519PublicKey`）
  `{from_bytes, from_slice, from_base64url, to_bytes, as_bytes, to_base64url}`；
- `DeviceSecretKeys::{generate, from_key_material, to_key_material, public_keys, node_id, sign, diffie_hellman}`；
- `Ed25519PublicKey::verify(domain, payload, &sig)`；`verify_signature(&pk, domain, payload, &sig)`；
- `DeviceCertificateDraft::{new, validate, signing_payload, signature_input, sign}`；
- `DeviceCertificate::{scope, belongs_to_scope, validate_node_id, validate_times, verify_signature, verify, signature_input,
  signing_payload, to_json, from_json, from_json_slice, to_json_bytes, revocation_key}`；
- `verify_device_certificate(&cert, &TrustedIssuer, now_ms, clock_skew_ms) -> Result<VerifiedDevice, IdentityError>`；
- `verify_device_certificate_with_revocation(cert, trust, now_ms, clock_skew_ms, &dyn RevocationOracle, max_age_ms)`；
- `VerifiedDevice::{cert_id, scope, issuer_id, account_id, node_id, signing_public_key, key_agreement_public_key,
  public_keys, issued_at_ms, expires_at_ms, verified_at_ms, is_same_account, is_expired_at}`；
- `TrustedIssuer { issuer_id, root_public_key }`；`AccountScope { issuer_id, account_id }`；
- `RevocationOracle::status(&RevocationKey) -> RevocationStatus::{NotRevoked{checked_at_ms}, Revoked{revoked_at_ms, reason}, Unknown{reason}}`；
- `DeviceRegistrationProof::{create, verify, signing_payload, signature_input, to_json, from_json, from_json_slice}`；
- `DeviceKeyStore::{load, store, delete}`；`load_or_create_device_keys(&dyn DeviceKeyStore)`；
- `IdentityError { kind(), code(), message() }`；`IdentityErrorKind`（`identity.invalid_signature` 等）。

## 4. 验证语义

`verify_device_certificate` 顺序：`clock_skew_ms >= 0` → `cert.issuer_id == trusted.issuer_id` →
`nodeId == fingerprint(signingPublicKey)` → `issuedAt < expiresAt` → issuer 根签名 → 有效期。

- **有效期**：`[issuedAt, expiresAt)`；允许 `now_ms + clock_skew_ms >= issuedAt`（忽略起始点的小幅钟差）；
  到期严格 `now_ms < expiresAt`，**clock_skew 不延长到期**。所有运算用 i128，不会在 i64 边界溢出；
- **不包含吊销**（纯根签名 + 结构 + 有效期）；需要时用 `check_revocation` 或 `verify_device_certificate_with_revocation`；
- `check_revocation`：`NotRevoked{checked_at}` 必须 `checked_at <= now` 且 `now - checked_at <= max_age_ms`，否则
  `RevocationStale`；`Revoked` 一律 `CertificateRevoked`（即使观察时间旧）；`Unknown` → `RevocationUnknown`；
- `max_revocation_age_ms < 0` / `clock_skew_ms < 0` → `InvalidField`；
- 已知撤销必须一直生效，重新选举 LAP 或重连不能「刷新」信任；离线普通操作可以只用有效证书（见 07 §4）。

## 5. 安全与边界

- **不伪造 NodeId**：NodeId 只能由 `Ed25519PublicKey` 计算；`verify_device_certificate` 强制核对指纹与公钥一致；
- **不伪造证书**：证书由 pin 的 issuer 根 Ed25519 公钥验签；证书里的 issuerId 只是声明，必须先与 pin 的 issuerId 比；
- **私钥不落明文配置**：`DeviceSecretKeys` / `DeviceKeyMaterial` 不实现 `Serialize`，`Debug` 脱敏，Drop 时 zeroize；
  只有 `to_key_material()` 的 64 字节可供 OS 安全存储适配器使用；本 crate 不写任何密钥文件；
- `DeviceSecretKeys::generate()` 用 `OsRng`（OS CSPRNG，失败返回 `RandomnessUnavailable`）；Ed25519 与 X25519 分开随机生成；
- Ed25519 公钥解析拒绝无效曲线点和小阶公钥；签名验证用 `verify_strict`；
- X25519 协商结果 `SharedSecret` 不 `Clone`、脱敏（redacted）、Drop zeroize；非 contributory（全零）输出返回错误；
  它**不是**会话密钥：`runtime/network` 必须把它当 IKM 交给标准 KDF 并绑定 transcript；
- 域分离避免把公告签名拿来当握手认证 / 证书签名；payload 布局由各 domain 负责；
- 本 crate **不做** TLS/Noise 握手、不派生会话密钥、不实现 challenge 存储、不做账户权限 Grant、不做 OS keystore 实现；
- 信任根轮换、issuer 根密钥恢复、证书 serial 定序（CAP 侧附加字段）不在本 crate；需要扩展请开 ADR/新 domain 版本。

## 6. 测试计划（均已写为可执行测试；本轮未运行）

`tests/identity_m3.rs`（11 个）：

1. `node_id_is_the_sha256_fingerprint_of_the_ed25519_key` — 独立复算指纹；坏格式拒绝；
2. `signatures_are_domain_separated_and_tamper_evident` — 换域 / 改 payload / 换 key / 改签名均失败；
3. `issued_certificate_verifies_and_roundtrips_through_json` — 签发→验证→视图字段→JSON 往返→10 字段；
4. `verification_rejects_tampering_wrong_keys_and_wrong_node_id` — 改 account/协商 key/nodeId、错 root、错 issuer、错签发者；
5. `validity_is_a_half_open_interval_and_clock_skew_does_not_extend_expiry` — 起止边界、skew、i64 边界、负 skew、倒置窗口；
6. `account_scope_is_issuer_qualified` — 同 account 不同 issuer 不相等；
7. `revocation_oracle_reports_stale_revoked_and_unknown` — 新鲜、过期观察、future、revoked、unknown、issuer 键；
8. `registration_proof_binds_node_id_keys_and_challenge` — 注册证明签名/篡改/challenge/换 key；
9. `json_decoder_rejects_unknown_fields_bad_version_and_noncanonical_signature` — 未知字段、version、padding、缺字段、浮点时间；
10. `memory_key_store_reuses_the_persisted_identity` — load_or_create 持久化后 NodeId 不变；
11. `cross_language_reference_vector_matches_an_independent_ed25519_implementation` — Python cryptography 独立参考向量（见下）；

另有 `src/**` 内嵌单测 17 个：encoding 2 / domain 2 / error 1 / node_id 2 / keys 4 / account 3 / certificate 1 / registration 1 / keystore 1。
合计 28 个 `#[test]`（本轮未运行）。

### 独立参考向量（Python 3.14 + cryptography 50.0.2 生成；用于防止「自洽但不互通」）

- 设备 `DeviceKeyMaterial` bytes：`byte[i] = (1 + i) & 0xff`（i = 0..63）；
- `signingPublicKey` = `ebVWLo_mVPlAeLES6KmLp5AfhTrmlb7X4OORC60ElmQ`；
- `keyAgreementPublicKey` = `WGmv9FBUlzLLqu1eXfmzCm2jHLDldCutWtShp2jxpns`；
- `nodeId` = `Xfd_cHFgRPd_IXpUNVbcCHJ2rJ8aFDY5EnoFzhIzv8k`；
- issuer seed = 32 × `0x44` → root public = `11l5O7wTooGagnx2rbb7qKSa7gB_SfLQmS2ZuCWtLEg`；
- cert：certId=`cert-001`, issuerId=`kitx.test.issuer`, accountId=`account-001`, issuedAt=10000, expiresAt=20000；
- `signature` = `AJVRQMauWUzB-_KMyRNVnRUl2puV1scB2-Ded8ZZX1YVePsJwpSEvxcFpRXZGPTWSDte_rrpziJf1n9snlmdCQ`；
- 完整签名输入长度 252，SHA-256(base64url) = `DGQaLfRsxJSAnfcZP80jKHxrnf7D6HHTOQImKeViElU`；
- 注册证明：device material `byte[i]=(3+i)&0xff`, challenge=`issuer-challenge-0123456789`，nodeId=`qh4tzBz4It4mCqlolbVghj02xEZNq54NHglihBOfagw`，
  signature = `lXyMEH_4FLpG_hLXZHzDxW9sXvVcoeb54sNgC1hT5DV1bY1LjfRu1tEjUk2YjvGHQigb6SC4V_voOG2Lmj4vCg`。

## 7. 集成状态 / 待办

- 根 `Cargo.toml` 加入 `members = [..., "runtime/identity"]` 与 `workspace.dependencies.kitx-identity = { path = "runtime/identity" }`；
- `cargo fetch` / `cargo check` / `cargo test -j 4 -- --test-threads=4` 由后续集成轮执行（本轮禁止）；
- OS keystore 适配器（Windows DPAPI/CNG、macOS Keychain、Android Keystore、iOS Keychain）由平台层实现 `DeviceKeyStore`；
- `m3-session` 的 `IdentityProvider`、`m3-account-service` 的 C# 签名器、`m3-remote-invocation` 的 `VerifiedPeer`
  均为外部层 adapter，不依赖本 crate 的内部实现；wire 契约以本 README §2 与 `records/m3-identity.md` 为准。
