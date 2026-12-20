# runtime/packages · KXP v2 安装（M2）

> 状态：**M2 轻量实现阶段已写码，尚未编译/测试**（本轮禁编译；命令列在 §13）。Wave9（2026-12-20）已实现真实 Ed25519 包签名验证（见 §6），Wave10 已加显式 operator 吊销快照（见 §6.5），Wave13 已加读盘重验 `reverify_installed`（见 §6.6，R14-P2-1），Wave14 让 receipt_consistent 同时比较 providers（R17-P2-1），仍未编译/测试。
> 责任人：`m2-kxp-install`。记录：仓库外 relaunch 记录 `m2-kxp-install.md`（不随仓库分发）。
> standard 未改；本文的全部 KXP v2 容器 / 包 manifest / 错误码是 M2 的**最小实现草案**，需后续纳入 standard。

## 1. 范围

本目录提供一个 Rust 库与 CLI：只依赖仓内 `kitx-standard`（`sdk/rust`）与 `kitx-identity`（`runtime/identity`，Wave9 验签原语）。

| 路径 | 内容 |
| --- | --- |
| `kitx-packages/` | library `kitx_packages` + binary `kitx-pack`（根 Cargo workspace 成员；m2-kernel-core 集成） |
| `examples/hello-kitx-0.2.0-m2.kxp` | 可直接安装的示例 KXP v2 包（确定性 ustar，10 240 B） |
| `examples/hello-kitx-0.2.0-m2/` | 该归档解包后的可读镜像（与归档逐字节一致） |
| `../../tools/kitx-pack/build_example_package.py` | 重新生成示例包 / 重算摘要的轻量脚本（Python 标准库） |
| `../../tools/kitx-pack/README.md` | 生成脚本与 CLI 的速查 |

做：容器读取、包 manifest 校验、文件摘要校验、包内 Provider manifest 校验、Ed25519 签名验证（Wave9）、
安全解包、安装到指定目录、列已安装、移除；**不**执行包内任何脚本，**不**动态加载 Provider 代码。

```text
runtime/packages/
  README.md
  kitx-packages/
    Cargo.toml                     根 workspace 成员（无 [workspace]）；依赖 kitx-standard = path("../../../sdk/rust")
    src/lib.rs error.rs jsonutil.rs digest.rs semver.rs archive.rs manifest.rs signature.rs store.rs
    src/bin/kitx-pack.rs           CLI: install / verify / list / remove
    tests/kxp_install.rs           集成测试（下轮运行）
  examples/
    hello-kitx-0.2.0-m2.kxp
    hello-kitx-0.2.0-m2/
      manifest.json
      providers/kitx.example.hello-kitx/0.2.0-m2/provider-manifest.json
      providers/kitx.example.hello-kitx/0.2.0-m2/README.md
```

## 2. KXP v2 最小容器（M2 草案）

- 一个 `.kxp` 文件 = **确定性 POSIX ustar tar**，**不压缩**。不存在压缩层炸弹；总大小按 tar 头声明在读取前检查。
- 只允许**普通文件**条目（typeflag `b'0'` 或 NUL）。目录条目、symlink/hardlink、设备、FIFO、PAX/GNU 扩展一律拒绝
  （`lifecycle.package_invalid` / `details.reason="archive_entry_type"` 或 `archive_format`）。
- 头必须是 POSIX ustar（`magic="ustar"`）；校验 tar 头 checksum、八进制字段、大小与 512 对齐；结束后剩余字节必须全 0。
- `manifest.json` 必须在归档根，且是首个概念上的包清单；`files[]` 必须**恰好**列出归档里除 `manifest.json` 以外的全部文件
  （缺一个、多一个、重复（大小写不敏感）都拒绝）。
- 包内 Provider manifest 路径固定为 `providers/<provider-id>/<provider-version>/provider-manifest.json`。
- 其他文件可位于任意安全相对路径（如 `providers/.../`、`schemas/`、`assets/`、`signatures/`），均需列入 `files[]`。
- tar 条目的 mode/uid/gid/mtime 不参与信任：安装写盘时只按 `files[]` 的路径与字节；不保留可执行位。
- 生成器侧固定 `mtime=0, uid=gid=0, mode=0644, uname=gname=""`；归档 10 240 B（tar 记录填充）。

### 路径安全（`archive::validate_relative_path`）

对归档条目名与 `files[]/providers[].manifest/signatures[].path` 都校验，不满足即拒绝，不做“清洗后接受”：

- 非空、≤240 字节、≤16 段、每段 ≤100 字节；只允许 `/` 分隔；不允许开头/结尾 `/`、`//`、`.`、`..` 段。
- 不允许反斜杠 `\`、盘符/ADS 的 `:`、`< > " | ? *`、任何控制字符（含 NUL、DEL）。
- 段不得以 `.` 或空格结尾（Windows 别名）；拒绝 Windows 保留设备名 CON/PRN/AUX/NUL/COM0–9/LPT0–9（大小写不敏感，含扩展名）。
- `files[]` 另做小写化后的重名检查（防大小写不敏感文件系统覆盖）。

### 上限（`ArchiveLimits::default()`）

| 项 | 默认上限 |
| --- | --- |
| 归档总字节 | 32 MiB（`max_archive_bytes`） |
| 条目数 | 2048（`max_entries`） |
| 单文件字节 | 8 MiB（`max_file_bytes`） |
| 解包总字节（tar 声明） | 32 MiB（`max_total_bytes`） |
| `files[]` 条数 | 4096 |
| manifest 声明的文件总大小硬上限 | 64 MiB |
| `providers[]` 条数 / `signatures[]` 条数 | 64 / 16 |

超限返回 `lifecycle.package_invalid`，`details.reason="limit_exceeded"`。可用 `PackageStore::with_limits` 收紧；`files[]` 硬上限不受其影响。

## 3. 包 manifest（M2 新拟 `kitx.kxp-manifest/2`）

顶层为 open 对象（未知字段忽略，符合 standard/spec/03 “信封开”）。已定义字段：

```jsonc
{
  "schema": "kitx.kxp-manifest/2",
  "format": "kitx.package/v2",
  "package": {
    "id": "kitx.example.hello-kitx",            // ^kitx(\.[a-z]([a-z0-9-]*[a-z0-9])?)+$
    "version": "0.2.0-m2",                      // SemVer 2.0.0
    "publisher": { "kind": "repository", "id": "crequency/kitx" },
    "releasedAt": "2026-12-18",                 // YYYY-MM-DD
    "changelog": "..."                          // 可选，≤4000 字符
  },
  "compatibility": {
    "standardVersion": "1.0.0-draft.1",        // 最低标准版本；host 必须同 major 且 >= 它
    "protocol": 1,                              // 必须等于宿主 VERSION.json 的 protocol.wire
    "nodeVersion": ">=0.1.0"                    // 可选，M2 仅保存并校验 ≤64 字符，不求值
  },
  "providers": [                               // 1..=64；包的 Provider 组件摘要（详情以各 provider manifest 为准）
    {
      "id": "kitx.example.hello-kitx",
      "version": "0.2.0-m2",
      "manifest": "providers/kitx.example.hello-kitx/0.2.0-m2/provider-manifest.json",
      "runtime": "rust-native",                // 与 provider manifest runtime.kind 一致
      "platform": { "os": ["windows"], "arch": ["x86_64"] },
      "provides": [ { "capability": "kitx.example.greet", "major": 1, "contractDigest": "sha256:..." } ]
    }
  ],
  "permissions": [],                           // 可选：包级权限摘要（形状校验，不参与授权）
  "files": [                                   // 除 manifest.json 外全部归档文件；path 唯一（大小写不敏感）、sha256/size 必填
    { "path": "providers/.../provider-manifest.json", "sha256": "sha256:...", "size": 1295 }
  ],
  "signatures": [],                            // 可选数组（≤16）：{algorithm,keyId,path} detached 签名引用（见 §6）
  "packageDigest": "sha256:...",               // identity digest（见 §4）
  "digest": "sha256:..."                       // manifestDigest（见 §4）
}
```

包内每个 Provider 仍用 standard 的 `kitx.provider-manifest/1`（不新造 Provider 字段）：
`sdk/rust::manifest::validate_manifest(doc, &Standard)` 负责 schema/枚举/必填/contractDigest 与本地契约库比对；
本库另核对：`provider.id/version`、`runtime.kind`、`platform.os/arch`、`provides`（capability,major,contractDigest）与包 manifest 摘要一致，
以及 `provider.distribution.kind=="kxp"`、`provider.distribution.packageDigest == packageDigest`。

## 4. 摘要（M2 临时解释，待标准后续修订）

算法统一复用 `sdk/rust` 的 `kcj::document_digest`：`sha256:` + 小写 hex(SHA-256(UTF-8(KCJ(文档去掉顶层 digest))))。

| 名字 | 输入（字节域） | 写入位置 |
| --- | --- | --- |
| **packageDigest** | identity 投影 = 仅取 `{schema, format, package, compatibility}` 四个顶层字段（原值，不做其他裁剪）组成的对象 | 包 manifest 顶层 `packageDigest`；同时每个 provider manifest 的 `provider.distribution.packageDigest` 必须逐字相等 |
| **manifestDigest** | 完整包 manifest（即 `manifest.json` 解析后的对象）去掉其顶层 `digest` 字段 | 包 manifest 顶层 `digest` |
| **文件摘要** | 每个归档条目的**原始字节** | `files[].sha256` + `files[].size` |

为什么两个摘要：standard/spec/05 要求 `distribution.kind=kxp` 的 provider manifest 必填 `packageDigest`，
而 spec/03 的文档摘要会覆盖整个 manifest（包括 `files[]` 中 provider manifest 的哈希）——若 packageDigest 也覆盖这些，
就出现 `provider manifest 含 packageDigest` ↔ `packageDigest 含 provider manifest 哈希` 的无解自指。
M2 的裁决（Lead 已认可）：`packageDigest` 只覆盖 identity 投影（不含 files / providers / 两个摘要字段），
`digest`（manifestDigest）覆盖完整 manifest（含 files 与 providers）。安装器**同时**校验两者与所有文件摘要。
**这是 M2 的临时解释；standard 的“包摘要”字节域尚未定义，交 Lead 后续纳入规范。**

摘要自洽顺序（`manifest.rs`）：先校验结构，再 `document_digest(doc)` 对比 `digest`，再 `package_identity_digest(doc)` 对比 `packageDigest`。
签名绑定（Wave9）在 `verify_package_signatures` 里：签名 artifact 的 `signedDigest` 必须等于 `manifestDigest`（见 §6；`signedDigest` 不再放 manifest 内，签名 artifact 不进 `files[]`）。

## 5. 校验顺序（`PackageStore::verify_inner`）

1. `read_tar`：结构/路径/上限/去重/checksum。
2. 取根 `manifest.json`（UTF-8、严格 JSON；重复键/ BOM 由 sdk `parse_json` 拒绝）；`validate_package_manifest`：
   schema/format、字段形状、provider 摘要、files 形状、semver、两摘要自洽、签名引用形状。
3. 标准兼容：`host_satisfies_standard(compatibility.standardVersion, host)`（同 major 且 host ≥ 声明；宿主版本读 `standard/VERSION.json`）；
   不满足 → `lifecycle.package_unsupported_version`（reason `standard_version_not_supported`）；`protocol` 不等 → 同码 reason `protocol_not_supported`。
4. **全量文件校验** `verify_file_set`：归档条目数 == `files.len()+1+signatures.len()`；每个 `files[]` 文件 size、sha256 逐字核对；`signatures[].path` 必须存在（detached，不哈希）；不允许未声明文件；
   失败 `lifecycle.package_digest_mismatch`（reason `file_size` / `file_digest`）或 `file_table`。
5. 每个 provider manifest：解析 → `check_provider_summary` → sdk `validate_manifest`（contractDigest 必须与 `standard/samples/contracts/` 的契约一致；
   契约缺失/主版本缺失 → `lifecycle.package_invalid` reason `contract_unavailable`；摘要不符 → `lifecycle.package_digest_mismatch` reason `contract_digest_mismatch`）。
6. **Ed25519 签名验证** `verify_package_signatures(manifest, entries, trusted_keys)` → `SignatureReport`；再按 `SignaturePolicy` 决定接受/拒装（见 §6）。任何拒绝都发生在写盘之前。

## 6. 签名 / Ed25519 验签（Wave9 / M4 已实现）

**状态：已实现真实 Ed25519 验证**（复用 `runtime/identity` 的 `kitx-identity`：`ed25519-dalek` 的 `verify_strict` + 统一域分离前缀）。
`signature::ed25519_verification_implemented()` 返回 `true`。信任根只来自调用方显式传入的 `TrustedKeySet`；默认空集，不存在“默认信任所有 key”。

### 6.1 detached 签名模型（Wave9 对 M2 结构草案的修正）

M2 草案曾把 `signedDigest` 放进 `manifest.signatures[]` 并让 `files[]` 收录签名文件。真实验签时这两个都会造成 hash 自指：
`digest` 覆盖 `signedDigest`（嵌套字段不会被 `document_digest` 去掉）；`digest` 覆盖签名 artifact 的哈希、而 artifact 又包含对 `digest` 的签名。
Wave9 改为 **detached signature**：

- `manifest.signatures[]` 每项只有 `{ "algorithm": "ed25519", "keyId": "<1..=128 chars>", "path": "signatures/..." }`；**不再允许** `signedDigest` 字段（出现即 `lifecycle.package_invalid`）。
- 签名 artifact **不列入 `files[]`**；`files[]` 也不得出现 `signatures/` 前缀路径。归档条目集合恰好是：
  `manifest.json` ∪ `files[]` ∪ `signatures[].path`。
- `manifestDigest` 仍 = `document_digest(完整 manifest 去顶层 digest)`：覆盖签名元数据（keyId/path/algorithm）与全部 `files[]` 摘要，但**不覆盖**签名 artifact 字节（否则自指）。
- 被签 payload = `manifestDigest` 的 ASCII 文本字节（`sha256:<64 hex>`）。`kitx-identity` 的 `signature_input` 套前缀：
  `b"kitx-signature-v1\0" || u16be(domain.len()) || domain || payload`，`domain = "kitx.package-manifest.v1"`（`KXP_SIGNATURE_DOMAIN`）。
- artifact 的 `signedDigest` 必须等于 `manifestDigest`（同时也必须等于 manifest 的顶层 `digest`）。

### 6.2 签名 artifact 结构（`schema = "kitx.package-signature/1"`）

`signatures/ed25519.json`（示例名）：
```json
{
  "schema": "kitx.package-signature/1",
  "algorithm": "ed25519",
  "keyId": "kitx.example.release-2026",
  "signedDigest": "sha256:...",
  "signature": "<unpadded base64url, 64-byte Ed25519 signature>"
}
```
- `algorithm` 必须 `ed25519`；`keyId` 1..=128 字符；`signature` 用 `kitx-identity::Ed25519Signature::from_base64url` 严格解析（无填充、canonical base64url、64 字节）。
- artifact 的 `algorithm/keyId/signedDigest` 必须与 manifest 对应 `signatures[]` 条目及 `manifestDigest` 一致，否则 `invalid`（reason `artifact_metadata_mismatch`）。
- artifact 是 JSON（UTF-8）；未知字段忽略（open）。

### 6.3 显式信任根（`TrustedKeySet`）

- 只能显式传：`PackageStore::with_trusted_keys(TrustedKeySet)`，或 CLI `--trusted-keys <file>`；**默认 `TrustedKeySet::new()` 为空集**。
- 构造：`TrustedKeySet::new().with_key(key_id, Ed25519PublicKey)?`、`insert(...)`；`Ed25519PublicKey` 来自 `kitx_identity`（`from_base64url` 严格解码并拒绝弱公钥）。
- JSON 文件格式（`kitx.trusted-keys/1`）：
```json
{
  "schema": "kitx.trusted-keys/1",
  "keys": [
    { "keyId": "kitx.example.release-2026", "algorithm": "ed25519", "publicKey": "<unpadded base64url 32B>" }
  ]
}
```
  `TrustedKeySet::from_file(path)` / `from_json_str` / `from_json_value`；重复 keyId / 非法公钥 → `lifecycle.package_invalid`（reason `trusted_keys_invalid` / `trusted_key_duplicate`）。
- 包内**不携带**可信公钥；不会从包里的任何字段自动加信任。密钥轮换 = trusted set 里同时放新旧 keyId；移除旧 key 后旧签名为 unknown（`present-unverified`）。

### 6.4 判定（`SignatureReport`）

字段：`status`, `verified`, `artifacts`, `key_id`(JSON `keyId`), `evidence`, `reason`。
`evidence[]` = `{ keyId, artifact, outcome: "verified" | "invalid" | "unknown-key", reason? }`。

| status | verified | 含义 |
| --- | --- | --- |
| `absent` | false | 无 `manifest.signatures[]`（未签名） |
| `verified` | **true** | 至少一条签名由 trusted key 验证通过，且没有 invalid 签名；`keyId` = 首个通过的 trusted keyId |
| `invalid` | false | artifact 缺失/结构错/元数据不符，或匹配到 trusted key 但 `verify_strict` 失败；`reason` 给首个 invalid reason（`signature_invalid` / `artifact_*` / `artifact_metadata_mismatch`） |
| `present-unverified` | false | 有签名但无法确认：无 trusted keys（reason `no_trusted_keys`）或所有 keyId 不在 trusted set（reason `unknown_key`） |

- 多条签名：任何一条 invalid → 整体 `invalid`（严格）；至少一条 verified 且无 invalid → `verified`；只有 unknown key → `present-unverified`。
- 签名验证在 `verify_file_set` 之后、任何写盘之前。`SignatureReport` 保存在 `InstallResult.signature`、`VerifiedPackage.signature` 与安装回执；`list()` 读回的 `InstalledPackage.signature` 保留 `status/verified/keyId/evidence/reason`（`verified` 由 receipt 的 status 推导）。
- `SignaturePolicy::AllowUnsigned`（默认）：以上任何状态都允许安装，但如实报告（warnings 也说明）。
- `SignaturePolicy::RequireSignature`（CLI `--require-signature`）：只有 `verified == true` 才接受；否则 `lifecycle.package_signature_required`：
  - `status=invalid` → reason `signature_invalid`
  - `absent` / `present-unverified` → reason `signature_unverified`
- 未实现：公钥发现、密钥历史、签名时间戳、在线权威吊销源；吊销仅支持显式 operator 本地快照（见 §6.5）。

### 6.5 吊销：显式 operator 本地快照（Wave10）

- 只有调用方**显式传入** `RevocationList`（`PackageStore::with_revocation_list` / CLI `--revocation-list <file>`）时才有 `revoked` / `not-revoked` 报告；缺省 → `not-checked`（reason `no_revocation_list`）→ Baseline `NoRevocationSource` → Unknown。**没有 waiver，也不把 not-checked 说成 NotRevoked。**
- `not-revoked` 的精确含义只是“**未命中该 operator 快照**”（按 keyId / packageDigest / manifestDigest），**不是全球权威吊销注册表**，不保证未来不吊销，会过期；`source` 带 listId/listDigest/issuedAt，可审计。
- 快照是 operator 本地配置（与 trusted keys 同一信任边界），**本身不签名、不联网刷新**；operator 须自行分发/更新。安装阶段**不因 revoked 硬拒**（revocation 报告仍返回；由 Baseline 的 Revoked→Fail 判定）。
- JSON `kitx.revocation-list/1`：
```json
{
  "schema": "kitx.revocation-list/1",
  "listId": "operator-stage-2026-12-20",
  "issuedAt": "2026-12-20T14:30:00Z",
  "notes": "optional",
  "entries": [
    { "kind": "keyId", "keyId": "kitx.example.release-2026", "reason": "key compromised" },
    { "kind": "packageDigest", "packageDigest": "sha256:<64hex>", "reason": "bad build" },
    { "kind": "manifestDigest", "manifestDigest": "sha256:<64hex>" }
  ]
}
```
  `entries` 可空；`listId` 1..=128 字符；`issuedAt`/`notes` 可选；digest 必须 `sha256:<64 小写 hex>`；格式/字段错 → `lifecycle.package_invalid` reason `revocation_list_invalid`；`listDigest` = `document_digest(列表文档)`（KCJ，排版无关，稳定）。
- `RevocationReport` 字段（JSON 同名 camelCase）：`status: "revoked" | "not-revoked" | "not-checked"`, `source?: String`, `listId?`, `listDigest?`, `issuedAt?`, `matches: [{kind, value, reason?}]`, `detail?`, `reason?`。
  - `source = "operator-revocation-list:v1 listId=<id> listDigest=<sha256:...> issuedAt=<...|unspecified> entries=<N>"`。
  - `matches[].kind` = `keyId` / `packageDigest` / `manifestDigest`；`detail` = 首个命中摘要。
  - `not-checked`：无 source，`reason="no_revocation_list"`。
- `VerifiedPackage` / `InstallResult` / `InstalledPackage` 均新增 `revocation: RevocationReport`（JSON `revocation`）。`list()` 用**当前** store 的 list 即时评估（不把 `not-revoked` 写死进回执；旧回执无 revocation 字段 → 重新评估，缺 list → not-checked）。安装回执本身不含 revocation 字段。
- `RevocationList::evaluate(package_digest, key_ids, manifest_digest?)`；`signature_key_ids(&SignatureReport)` 取签名报告里全部声明 keyId（evidence 的 keyId ∪ key_id）；store 自动对 `package_digest` / `manifest_digest` / 全部 keyId 匹配。
- 给 BaselineFacts：`revoked` → `RevocationFacts::Revoked{source, detail}` → Fail；`not-revoked` → `NotRevoked{source: report.source}` → Pass（仅 operator 快照未命中）；`not-checked`/无报告 → `NoRevocationSource{reason: report.reason or "no_revocation_list"}` → Unknown。绝不把 not-checked / waiver 映射为 NotRevoked。

### 6.6 回执不是信任源：Wave13 `reverify_installed`

- 背景（R14-P2-1）：`list()` 只读 `.kitx/install-receipt.json`，`InstalledPackage.signature.verified` 由 receipt `status` 推导；同用户可写 store → 伪造 receipt `verified`、同 keyId 轮换公钥仍会被当作 verified。`list()` 的显示语义保留，但**不可**作 baseline 事实源。
- 新 API（`impl PackageStore`）：
  - `pub fn reverify_installed(&self, package: &InstalledPackage) -> Result<ReverifiedInstalledPackage, PackageError>` — 只用 `package.install_dir` 定位目录，不把它的 signature/package_digest 等声明当信任。
  - `pub fn reverify_install_dir(&self, install_dir: &Path) -> Result<ReverifiedInstalledPackage, PackageError>`
- 读盘内容：`<install_dir>/manifest.json` + `files[]` 文件 + `signatures[].path`（跳过 `.kitx/` 回执目录）；严格重算 manifestDigest / packageDigest、逐文件 size+sha256，重跑 standard/provider manifest 校验与 Ed25519 `verify_package_signatures`（**当前** store.trusted_keys）。`revocation` 用**当前** store.revocation_list evaluate（未配置 → not-checked）。
- 返回 `ReverifiedInstalledPackage { package_id, version, manifest_digest, package_digest, install_dir, providers, signature, revocation, warnings, receipt_consistent, receipt_issues }`；JSON 另有 `receiptConsistent` / `receiptIssues`。
- `receipt_consistent` 仅在 receipt 可读且 packageId / version / manifestDigest / packageDigest、完整 `SignatureReport` **以及 `providers: Vec<InstalledProvider>`** 都和重验结果相等时为 true。`providers` 逐字段（id/version/manifest_path/manifest_sha256/capabilities 的 capability/major/contract_digest）+ **顺序**比较（Vec `==`；顺序即 `manifest.providers` 的顺序，不排序）。false 包括：receipt 缺/坏、伪造 verified、同 keyId 换公钥、当前 trusted keys 不同导致 signature 报告不同、receipt providers 的 manifestPath/manifestSha256/capabilities 被改等。
- 消费契约（baseline / CLI）：
  - `Err`（缺文件 / 篡改 / 摘要不符 / 缺 manifest 等）→ 该 package 的 SignatureFacts 与 RevocationFacts 均用 **Unknown**（不得回退 receipt，也不得猜 Verified）。
  - `Ok(rv)`：以 `rv.package_digest` 为 map key（不要用 list 的 `package.package_digest`）；先看 `rv.receipt_consistent`；`false` → Unknown（不得 Verified）；`true` 时才把 `rv.signature` / `rv.revocation` 走 `signature_facts_from_report` / `revocation_facts_from_report`。
  - 伪造 receipt verified 的无签名包：重验 `signature.status=="absent"` 且 `receipt_consistent=false` → 消费方 map Unknown（忽略 consistent 会是 Absent→Fail）；同 keyId 换公钥：重验 `invalid` 且 false → Unknown；真签名安装同 trust 重验 → verified + true → Verified。
  - 若 store 设了 `SignaturePolicy::RequireSignature`，reverify 会 `Err`（沿用 verify_entries policy）；baseline store 用默认 AllowUnsigned 取报告。
  - `list()` 仍按 receipt 显示（既有语义）；其 `signature/revocation` **和 `providers`** 不得作为 baseline/启动重放事实。**启动重放必须遍历 `rv.providers`**（来自读盘重验），不可信 receipt 的 `InstalledPackage.providers`。
  - `rv.read_provider_manifest(index) -> Result<Vec<u8>, PackageError>`：按 `rv.providers[index].manifest_sha256` 二次核对从 `rv.install_dir` 读到的 provider manifest 字节（重验之后文件又被改 → `file_digest` Err）。

## 7. 安装存储布局与原子性

```text
<store_root>/
  packages/
    <packageId>/
      <64hex manifestDigest>/
        manifest.json                   # 归档原字节
        providers/...                   # files[] 的原始字节（已全量校验）
        .kitx/install-receipt.json      # schema=kitx.install-receipt/1
  .staging/
    <pid>-<nanos>.partial/              # 写盘中的临时目录（失败会清理）
```

- 目录主键：`packageId` + `manifestDigest` 的 64 位 hex；同 id 不同版本/不同摘要可并存（旧版本不覆盖）。
- 安装：所有校验通过 → 写 staging → 写 receipt → `fs::rename(staging, final)` 原子改名到内容寻址目录。
- 幂等：目标目录已存在就读取 receipt 并返回 `alreadyInstalled:true`（不覆盖）；Win rename 竞态下同样按已安装处理。
- `list()` 只扫描 `packages/<id>/<hex>/.kitx/install-receipt.json`；`list()` 不要求 standard root。
- `remove()` 支持 `manifestDigest=None` 时按 version 找唯一一份；多份摘要同 version → `lifecycle.package_conflict`（reason `ambiguous_version`）；找不到 → `lifecycle.package_not_found`。
- `remove` 只删本次 store 的目录与空 id 目录；不检查是否有 Node 正在使用该 Provider（调用方协调）。
- **限制**：没有跨进程 store 锁（staging 名含 pid+nanos，rename 原子；同一包并发安装会落到同一个最终目录并按幂等处理）；`list()` 若遇到损坏的 receipt 会报错（`receipt_invalid`/`receipt_missing`）。

安装回执 `install-receipt.json`：
```json
{ "schema": "kitx.install-receipt/1", "packageId": "...", "version": "...", "manifestDigest": "sha256:...", "packageDigest": "sha256:...",
  "installedAt": 1766070000, "providers": [ { "id": "...", "version": "...", "manifestPath": "providers/.../provider-manifest.json",
  "manifestSha256": "sha256:...", "capabilities": [ { "id": "kitx.example.greet@1", "capability": "kitx.example.greet", "major": 1, "contractDigest": "sha256:..." } ] } ],
  "signature": { "status": "absent", "verified": false, "artifacts": [] } }
```
回执不单独签名/认证；它是安装器自己写的内容（内部不含授权信息）。list 信任 store 目录，不重新做全量校验。

## 8. 错误（`PackageError`）

`PackageError { code: &'static str, reason: &'static str, message: String }`；`layer()` 固定 `"lifecycle"`，`retryable()` 恒 false。
`to_json_value()` → standard/spec/07 错误对象：`{code, layer:"lifecycle", retryable:false, message, details:{reason}}`；`to_json_string()` 同理。
message 是英文单行稳定短语，不含路径/主机名/凭据；细分原因在 `details.reason`。

| code（M2 新拟宿主层码） | 触发 | 常见 reason |
| --- | --- | --- |
| `lifecycle.package_invalid` | 容器/路径/上限/包 manifest/provider manifest 形状/契约缺失 | `archive_format` `archive_entry_type` `archive_checksum` `archive_truncated` `archive_duplicate_path` `unsafe_path` `limit_exceeded` `manifest_schema` `manifest_missing` `file_table` `provider_manifest_invalid` `contract_unavailable` `standard_unavailable` `invalid_argument` `signature_digest` 等 |
| `lifecycle.package_digest_mismatch` | 摘要/大小/契约摘要不符 | `manifest_digest` `package_digest` `file_size` `file_digest` `contract_digest_mismatch` |
| `lifecycle.package_unsupported_version` | format/标准/protocol/runtime 不兼容 | `format_not_supported` `standard_version_not_supported` `protocol_not_supported` `runtime_unsupported` |
| `lifecycle.package_signature_required` | RequireSignature 策略未通过验签 | `signature_unverified`（absent/present-unverified）、`signature_invalid`（invalid） |
| `lifecycle.package_not_found` | remove 找不到目标 | `install_not_found` |
| `lifecycle.package_conflict` | version 多摘要未指定 digest | `ambiguous_version` |
| `lifecycle.package_io_error` | 文件系统 I/O | `io_error` |

这些是 M2 新拟的宿主层码（standard §7 允许新增宿主层码，但 `layer` 枚举里还没有 package 层）；需 Lead/standard 后续确认。

## 9. Rust API（`kitx_packages`）

```rust
use kitx_packages::{PackageStore, SignaturePolicy, ArchiveLimits, TrustedKeySet};

let store = PackageStore::open(store_root, standard_root)?;      // Result<PackageStore, PackageError>
let store = store.with_signature_policy(SignaturePolicy::RequireSignature); // 可选 builder
let store = store.with_limits(ArchiveLimits::default());         // 可选 builder
let store = store.with_trusted_keys(trusted_keys);               // 显式信任根（默认空集！）
let store = store.with_revocation_list(revocation_list);         // 显式 operator 吊销快照（缺省 not-checked）
let store = PackageStore::open_store(store_root);                // 仅 list/remove；不需要 standard
let store = store.with_standard(standard_root)?;                 // 之后可 install/verify

let trusted: TrustedKeySet = TrustedKeySet::from_file(Path::new("trusted-keys.json"))?;
let revocation_list: RevocationList = RevocationList::from_file(Path::new("revocation-list.json"))?;
let verified: VerifiedPackage = store.verify_bytes(&archive_bytes)?; // 只校验，不写盘
let result: InstallResult = store.install_bytes(&archive_bytes)?;
let result: InstallResult = store.install_path(Path::new("x.kxp"))?;
let all: Vec<InstalledPackage> = store.list()?;                  // 显示用（receipt），不是 baseline 信任源
let reverified: ReverifiedInstalledPackage = store.reverify_installed(&all[0])?; // Wave13：读盘重验
let removed: RemoveResult = store.remove("kitx.example.hello-kitx", "0.2.0-m2", None)?;
let dir: PathBuf = store.package_dir("kitx.example.hello-kitx", "sha256:<64hex>")?;
```

所有结果类型都有 `to_json_value()`；`InstallResult` 另有 `to_json_string()`。`PackageError` 字段 pub（`code`/`reason`/`message`），并有 `layer()`、`retryable()`、`to_json_value()`。

按 packageDigest 查已安装包：`store.list_by_package_digest(&package_digest) -> Result<Vec<InstalledPackage>, PackageError>`（identity digest 匹配；可同时取 `signature`、`revocation` 与 `manifest_digest`）——注意这是 receipt 显示语义。

**Wave13 baseline 用**：`store.reverify_installed(&package) -> Result<ReverifiedInstalledPackage, PackageError>` 或 `store.reverify_install_dir(&Path) -> ...`：从安装目录读 `manifest.json` + `files[]` + `signatures[]` 重算全部摘要并用当前 trusted_keys/revocation_list 重验；不信任 receipt。详见 §6.6。

`RevocationList`（`kitx_packages::revocation` / 根 re-export）：`from_file` / `from_json_str` / `from_json_value`、`evaluate(package_digest, key_ids, manifest_digest?) -> RevocationReport`、`source_description() -> String`、`list_id/issued_at/digest/entries` 字段；`signature_key_ids(&SignatureReport) -> Vec<String>`。

`TrustedKeySet`（`kitx_packages::signature` / 根 re-export）：`new()`、`with_key(key_id, Ed25519PublicKey) -> Result<Self, PackageError>`、
`insert(...)`、`get(key_id)`、`len()`、`is_empty()`、`keys()`、`from_json_str(text)`、`from_json_value(&JsonValue)`、`from_file(path)`。
`Ed25519PublicKey` 来自 `kitx_identity`（`from_base64url` / `from_bytes`）；`kitx-packages` 已增加 `kitx-identity` 依赖。

主要类型字段（camelCase 为 JSON 名）：

- `InstallResult { package_id, version, manifest_digest, package_digest, install_dir, already_installed, providers: Vec<InstalledProvider>, signature: SignatureReport, revocation: RevocationReport, warnings: Vec<String> }`
- `InstalledProvider { id, version, manifest_path, manifest_sha256, capabilities: Vec<CapabilityRef> }`；`CapabilityRef { capability, major, contract_digest }` + `id() -> "cap@major"`
- `InstalledPackage { package_id, version, manifest_digest, package_digest, install_dir, installed_at, providers, signature, revocation }`
- `VerifiedPackage { package_id, version, manifest_digest, package_digest, providers, signature, revocation, warnings }`
- `ReverifiedInstalledPackage { package_id, version, manifest_digest, package_digest, install_dir, providers, signature, revocation, warnings, receipt_consistent, receipt_issues }` + 方法 `read_provider_manifest(index)`；JSON 另含 `receiptConsistent` / `receiptIssues`（§6.6）
- `RemoveResult { removed, package_id, version, manifest_digest }`
- `SignatureReport { status: "absent" | "verified" | "invalid" | "present-unverified", verified: bool, artifacts: Vec<String>, key_id: Option<String>, evidence: Vec<SignatureEvidence>, reason: Option<String> }`
- `SignatureEvidence { key_id, artifact, outcome: SignatureOutcome, reason: Option<String> }`；`SignatureOutcome::{Verified, Invalid, UnknownKey}` → JSON `"verified" | "invalid" | "unknown-key"`
- `SignatureReport::to_json_value()`：`{status, verified, artifacts, evidence[], keyId?, reason?}`；`verified == true` 只在 `status == "verified"` 时出现。
- 常量：`KXP_SIGNATURE_DOMAIN = "kitx.package-manifest.v1"`、`SIGNATURE_ARTIFACT_SCHEMA = "kitx.package-signature/1"`、`TRUSTED_KEYS_SCHEMA = "kitx.trusted-keys/1"`、`KXP_REVOCATION_LIST_SCHEMA = "kitx.revocation-list/1"`、`REVOCATION_STATUS_{REVOKED,NOT_REVOKED,NOT_CHECKED}`；函数 `verify_package_signatures(manifest, entries, trusted_keys) -> SignatureReport`、`signing_payload(manifest_digest) -> &[u8]`。
- `RevocationReport { status: "revoked" | "not-revoked" | "not-checked", source: Option<String>, list_id, list_digest, issued_at, matches: Vec<RevocationMatch>, detail, reason }`；`RevocationMatch { kind, value, reason }`；JSON 字段 `status, matches[], source?, listId?, listDigest?, issuedAt?, detail?, reason?`。

## 10. `kitx-pack` CLI

```powershell
cargo build -p kitx-packages -j 4
# 产物（根 workspace）：target/debug/kitx-pack.exe

kitx-pack verify  runtime/packages/examples/hello-kitx-0.2.0-m2.kxp --standard standard --json
kitx-pack install runtime/packages/examples/hello-kitx-0.2.0-m2.kxp --store .kitx-store --standard standard --json
kitx-pack list    --store .kitx-store --json
kitx-pack remove  kitx.example.hello-kitx 0.2.0-m2 --store .kitx-store --json
# 验签：显式信任根（schema kitx.trusted-keys/1；不提供则带签包为 present-unverified）
kitx-pack verify  signed.kxp --standard standard --trusted-keys trusted-keys.json --json
kitx-pack install signed.kxp --store .kitx-store --standard standard --trusted-keys trusted-keys.json --require-signature --json
# 吊销：显式 operator 本地快照（kitx.revocation-list/1；不给 → not-checked，不是 not-revoked）
kitx-pack verify  signed.kxp --standard standard --trusted-keys trusted-keys.json --revocation-list revocation-list.json --json
# 示例包未签名：即使提供 --trusted-keys 仍是 absent；--require-signature 拒装 exit 8
```

`--standard` 缺省取 `KITX_STANDARD` 环境变量，否则 `./standard`。`--json` 成功时 stdout 输出结果 JSON；失败时 stdout 输出 `{ok:false,error:<PackageError JSON>}`。
退出码：0 成功；2 用法 / `lifecycle.package_invalid`；4 unsupported version；5 digest mismatch 或 conflict；8 signature required；9 not found；70 I/O。

JSON 成功形状（与 IPC 复用）：
- install → `InstallResult` 对象（`packageId, version, manifestDigest, packageDigest, installDir, alreadyInstalled, providers[], signature{...}, revocation{status,source?,matches[],...}, warnings[]`）
- verify → `VerifiedPackage` 对象（无 installDir/alreadyInstalled）
- list → `{ "packages": [InstalledPackage...] }`（每项含 `revocation`，由 list() 按当前 store 的 revocation list 即时评估）
- remove → `{ "removed": true, "packageId", "version", "manifestDigest" }`

## 11. 与 Node / CLI 的 install 入口对接（已与 m2-ipc-cli 对齐）

建议本地 IPC / CLI 增加三个方法（m2-ipc-cli 写入 `runtime/node/PROTOCOL.md`）：

| method | params | result |
| --- | --- | --- |
| `package.install` | `{ "path": "<本地 .kxp 路径>", "requireSignature"?: false }`（可选 `bytesBase64`，Node 若能解码可走 `install_bytes`；二选一） | `InstallResult` JSON |
| `package.list` | 无 / `{}` | `{ "packages": [InstalledPackage...] }` |
| `package.remove` | `{ "packageId": "...", "version": "...", "manifestDigest"?: "sha256:..." }` | `RemoveResult` JSON |

- 失败时把 `PackageError::to_json_value()` 原样作为 ErrorFrame 的 `error`（`code` 为 `lifecycle.package_*`，`details.reason`）。
- `requireSignature:true` ⇒ `SignaturePolicy::RequireSignature`：只有 `signature.verified == true`（存在由 trusted key 验证通过的签名且无 invalid）才接受；否则 `lifecycle.package_signature_required`（invalid → reason `signature_invalid`；absent/present-unverified → `signature_unverified`）。默认 false/省略 = AllowUnsigned。
- **信任根必须由组合根显式配置**：`PackageStore::with_trusted_keys(TrustedKeySet)`（可从 `kitx.trusted-keys/1` JSON 文件加载）。不配置 → `TrustedKeySet` 为空 → 任何带签包都 `present-unverified`、`verified=false`。`clients/cli` 现有 `StorePackageHost` 还没有接 trusted keys（Wave9 前）；m4-node-link/组合根需用 `with_trusted_keys` 注入显式信任根后验签才会通过。
- **供 BaselineFacts.signature 使用**：`InstallResult.signature` / `VerifiedPackage.signature` / `InstalledPackage.signature`（`list()`）都是同一个 `SignatureReport`。映射建议：`verified` → `SignatureFacts::Verified { key_id }`；`invalid` → `Invalid { reason }`；`absent` → `Absent`；`present-unverified` → `PresentUnverified { artifacts, reason }`。不要用 `status != invalid` 当已验证。
- **Wave13（R14-P2-1）起 baseline 事实源必须是读盘重验**：不要用 `list()` 的 `package.signature`/`package.revocation`。改 `let rv = store.reverify_installed(&package)?;`（见 §6.6）：`Err` → Unknown；`rv.receipt_consistent == false` → Unknown；`true` 时才把 `rv.signature` / `rv.revocation` 按上述映射。map key 用 `rv.package_digest`（不要用 list 的 package.package_digest）。
- **供 BaselineFacts.revocation 使用（Wave10）**：`InstallResult.revocation` / `VerifiedPackage.revocation` / `InstalledPackage.revocation` 是 `RevocationReport`。必须先 `PackageStore::with_revocation_list(RevocationList::from_file(...))` 才有 not-revoked/revoked；缺省 → `not-checked`（reason `no_revocation_list`）。映射：`status=="not-revoked"` → `RevocationFacts::NotRevoked { source: report.source }`；`"revoked"` → `RevocationFacts::Revoked { source: report.source.unwrap_or(...), detail: report.detail }`；`"not-checked"` / 无报告 → `RevocationFacts::NoRevocationSource { reason: report.reason.unwrap_or("no_revocation_list".to_string()) }`（→ Unknown）。**绝不可把 not-checked 或任何 waiver 映射为 NotRevoked**。`not-revoked` 只代表“未命中该 operator 快照”，source 自带 listId/listDigest/issuedAt。
- Node 侧 store 目录自行配置（测试建议隔离在临时目录：`--store <temp>/kxp-store`）；Node 需要提供 `--standard` 所指标准目录（含 VERSION.json 与 samples/contracts）。
- **发现/注册**：安装后 `InstallResult.providers[]` 给 `id/version/manifestPath/manifestSha256/capabilities[]`；`installDir.join(manifestPath)` 即 standard provider manifest 文件。
  由 provider-runtime / Node 决定如何把它注册进能力目录（本库不依赖 kernel/node）。Node 重启后可 `PackageStore::list()` 重新得到全部 installDir + providers。
  M2 示例的 `runtime.kind=rust-native, entry=hello_kitx_provider` 指宿主已编译的 hello-kitx 实现，**不做动态 .so/.dll 加载**；Provider Runtime 需按 provider id / entry 做绑定。
- `PackageStore` 不依赖 Node 的管理目录；所有路径由调用方显式传 store_root / standard_root。

## 12. 示例包 `hello-kitx-0.2.0-m2.kxp`

| 字段 | 值 |
| --- | --- |
| packageId / version | `kitx.example.hello-kitx` / `0.2.0-m2` |
| provider | `kitx.example.hello-kitx` `0.2.0-m2`（runtime rust-native，entry hello_kitx_provider，trust isolated） |
| capability | `kitx.example.greet@1`，contractDigest `sha256:9ce5af44123010a52228c7ec0d94ec74e918ebaea501be4a930d8eec2cce8f81` |
| packageDigest（identity） | `sha256:f86a70fa835644d227287a29dd117848c3c037cfbde38246cae7779bde9ee1eb` |
| digest（manifestDigest） | `sha256:c01fbadcfb7c4c0ee3411cc7551aba2b1c0e30a7acd002ca3282298df1e7781e` |
| 归档 | `hello-kitx-0.2.0-m2.kxp`，10 240 B |
| 签名 | 无（`signatures: []`，`signature.status="absent"`，`verified=false`） |

归档内文件（`files[]` 顺序）：

| path | size | sha256 |
| --- | --- | --- |
| `providers/kitx.example.hello-kitx/0.2.0-m2/README.md` | 1182 | `sha256:9631415c244c287864d67d6ee6d285c12aa78d74092ce72cfa6bd939797b908a` |
| `providers/kitx.example.hello-kitx/0.2.0-m2/provider-manifest.json` | 1295 | `sha256:62a180f065638f70ed2aeceb783984ed776643ac4f51a61b74507f234fdfe16b` |

`manifest.json` 自身 1731 B（摘要见上）；tar 顺序：manifest.json → README.md → provider-manifest.json。
重新生成：`python tools/kitx-pack/build_example_package.py`（脚本会重写 examples 下镜像与归档并打印摘要）。

## 13. 待验证 / 排期命令（本轮未运行）

```powershell
# 轻量（先跑）：库单元+集成测试，限流 4 线程、BelowNormal
(Get-Process -Id $PID).PriorityClass = 'BelowNormal'
cargo test -p kitx-packages -j 4 -- --test-threads=4

# CLI 验收（构建后）：
cargo build -p kitx-packages -j 4
$exe = 'target/debug/kitx-pack.exe'
& $exe verify  runtime/packages/examples/hello-kitx-0.2.0-m2.kxp --standard standard --json
& $exe install runtime/packages/examples/hello-kitx-0.2.0-m2.kxp --store "$env:TEMP\kitx-kxp-store" --standard standard --json
& $exe list    --store "$env:TEMP\kitx-kxp-store" --json
& $exe install runtime/packages/examples/hello-kitx-0.2.0-m2.kxp --store "$env:TEMP\kitx-kxp-store2" --standard standard --require-signature --json   # 未签名 → 期望 exit 8（reason signature_unverified）
& $exe remove  kitx.example.hello-kitx 0.2.0-m2 --store "$env:TEMP\kitx-kxp-store" --json

# Wave9 验签测试（kitx-packages/tests/kxp_install.rs）：DeviceSecretKeys::generate() 真实 key → 签 manifestDigest → 验证。
# 覆盖：verified（显式 trusted key）、RequireSignature 接受 verified、无 trusted keys → present-unverified、未知 keyId → present-unverified、
# 同 keyId 错公钥 → invalid、篡改签名 → invalid、签名后改 manifest → invalid（artifact_metadata_mismatch）、trusted-keys JSON 解析。

# Wave10 吊销测试：6 条——keyId/packageDigest/manifestDigest 匹配、not-revoked/revoked/not-checked、
# digest 排版稳定、解析错误、无 list/旧回执 → not-checked、signed fixture + operator 快照 → not-revoked / revoked。
# CLI 吊销：kitx-pack verify signed.kxp --trusted-keys trusted-keys.json --revocation-list revocation-list.json --json

# Wave13 reverify 测试（5 条，总 23 条）：伪造 receipt status=verified 的未签名包 → 重验 absent + receipt_consistent=false；
# 同 keyId 换公钥 → 重验 invalid + false；无 trusted keys → present-unverified；篡改安装目录 provider 文件 → Err file_digest；
# 真签名安装后重验 → verified + receipt_consistent=true（+ revoked list 当前评估）；缺 receipt → false。

# Wave14（R17-P2-1）1 条新测试（总 24）：只改 receipt providers 的 manifestPath / manifestSha256 / capabilities → 重验签名仍 verified、
# providers 仍来自磁盘原值，但 receipt_consistent=false 且 receipt_issues 含 providers；真认证 providers 完全一致 → true。
```

## 14. 已知缺口 / 交 Lead

1. **standard 未定义 KXP v2 容器 / 包 manifest / 包摘要字节域**：本文 §2–§4 为 M2 临时草案；`packageDigest` 双摘要解释待标准后续修订（Lead 已认可 M2 临时解释）。
2. **Ed25519 验签已在 Wave9 实现**（`kitx-identity` / `ed25519-dalek` `verify_strict`）：状态 `absent`/`verified`/`invalid`/`present-unverified`，`verified` 仅在真实验签通过时为 true；`--require-signature` 只在 `verified==true` 时接受。**仍未做**：发布者公钥注册表/默认信任根、密钥过期/时间戳/密钥历史、签名 artifact 之外的信任策略；trusted keys 必须调用方显式提供（空集不信任）。
2b. **Wave10 吊销**：只支持显式 operator 本地吊销快照（`RevocationList` / `--revocation-list`）→ `revoked`/`not-revoked`；缺省/未检查 = `not-checked` → Baseline `NoRevocationSource`→Unknown。快照不签名、不联网刷新、会过期、不是全球权威；无 waiver 映射（绝不把未知说成 NotRevoked）。Node/CLI `StorePackageHost` 尚未接 `with_revocation_list`；`RevocationFacts` 仍要 m4-node-link 映射才会变化。
3. **未支持包自带自定义契约**：`provides[].contractDigest` 必须能在 `standard_root/samples/contracts/` 找到并吻合；包内 `contracts/` 或 `schemas/` 只作为文件摘要校验的普通文件，不会注册为契约。`schemas/` 的自定义契约解析留 M3。
4. **不做 Provider 动态加载/注册/授权**：安装只落地与校验；Provider Runtime 负责把 manifest 变成可调用实现。示例的 rust-native 需宿主编译期绑定（hello-kitx 目前是 M0/M1 示例实现）。
5. **不执行任何安装脚本**：归档里没有脚本执行入口；未来也不得自动执行未声明的安装脚本。
6. `compatibility.nodeVersion` 只做形状校验不求值；`standardVersion` 是“最低版本 + 同 major”口径。`cross-platform` 平台/arch 是否匹配当前 Node 不在安装阶段拒绝（由 Provider Runtime 加载时判断），仅校验摘要一致。
7. 无跨进程 store 锁、无回执认证、无垃圾回收（孤儿 staging 目录需手工清理）；`list` 遇到损坏回执会报错。**Wave13**：新增 `reverify_installed`/`reverify_install_dir`（§6.6）供 baseline 读盘重验，修复 R14-P2-1 的 kitx-packages API 侧；`list()` 仍以 receipt 为显示语义、不可作 baseline 事实。m4-node-link 已按其 `clients/cli` 工作树接线（`store.reverify_installed` → Ok+receipt_consistent=true 才用 rv；false/Err → Unknown）。**Wave14**：`receipt_consistent` 同时比较 `providers`（全字段+顺序，§6.6）；m4-node-link 已按 API 将启动重放改走 `reverify_installed` → `rv.providers`（仅 `receipt_consistent` 且 `package.providers == rv.providers` 才注册；用 `rv.read_provider_manifest(index)` 读并校验），remove 注销集合同用重验 id（其 `clients/cli` 工作树，未编译）。
8. `providers[].provides[].minor`（provider manifest 可选的契约次版本）未进入摘要比对；比对的是 capability/major/contractDigest。
9. M2 新拟宿主层错误码 `lifecycle.package_*` 与 `details.reason` 词汇未进 standard；交 Lead 决定是否纳入（否则只作本地约定）。
10. 未在真实 Windows/Linux 上跑过（Wave9/Wave10/Wave13 仍禁编译/测试）；新增 Ed25519 + revocation + reverify 测试与 CLI 命令已列 §13 待排期。
11. **Wave13 剩余（m4-node-link 接线）**：CLI `package_baseline_facts_for_agent` 需改 `reverify_installed` 并处理 `Err`/`receipt_consistent=false`→Unknown；用 `rv.package_digest` 作 map key。`list()` 旧 API 未移除。