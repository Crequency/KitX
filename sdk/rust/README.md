# KitX Standard M1 · Rust 参考实现（`kitx_standard`）

> 状态：**47-case 版本（含 errata E6/E7）已复跑：release 构建 exit 0；conformance 47/47 pass（exit 0）；cargo test 10/10 pass（exit 0）；未 commit**（见仓库外 relaunch 记录 §11；首轮 40-case §9、E6/E7 改动 §10）。标准基线 `1.0.0-draft.1`。M1 写此时为 47 条 conformance 用例（21 valid / 22 invalid / 4 incompatible）；**M4 更新（2026-12-18）**：场景契约追加 4 条后为 **51 条（25 valid / 22 invalid / 4 incompatible）**，用预编译 Rust adapter 复跑 **51/51 pass、exit 0**（未重新 build；见仓库外 relaunch 记录）。
> 本目录是 `m1-rust-reference` 的指定写范围；未改 `standard/**`。

## 1. 内容

```text
Cargo.toml                  package kitx-standard；lib kitx_standard；bin kitx-adapter；零第三方依赖；独立 [workspace]
src/lib.rs                  模块导出 + STANDARD_VERSION
src/json.rs                 严格 JSON 解析/序列化（原始数字字面量、重复键检测、深度上限 32、代理项、BOM）
src/kcj.rs                  KCJ = RFC 8785 (JCS)：UTF-16 键排序、最短转义、ECMAScript 数字格式、document_digest
src/sha256.rs               零依赖 SHA-256（FIPS 180-4）
src/regex_lite.rs           KTM pattern 用极小正则引擎（^ $ . [] 转义 () | * + ? {m,n}）
src/datetime.rs             DateTime（RFC 3339 UTC Z）校验：not_utc / 范围 / 粒度
src/error.rs                KitxError + spec/07 错误码表 + 退出码 + declarableInContract
src/types.rs                KTM 类型表达式元校验 + 值校验（spec/02、03、11 §5）
src/contract.rs             Capability Contract 校验 + Standard 目录契约加载（三态）
src/manifest.rs             Provider Manifest 校验 + provides[].contractDigest 与本地契约比对
src/invocation.rs           invocation 请求（invoke/cancel/status/…）与 result 结果信封校验
src/error_object.rs         error 对象结构 + 码表 layer/retryable 一致性
src/resource_ref.rs         ResourceRef 校验 + 派生 URI（kitx-tmpfs://<account>/<device>/<fileId>@<revision>）
src/grant.rs                Grant 结构校验 + spec/09 §5 纯函数授权判定（1–5 步）+ 能力/资源模式匹配
src/adapter.rs              stdin NDJSON -> stdout NDJSON 的适配循环与 subject 路由
src/bin/kitx-adapter.rs     可执行入口：kitx-adapter [--standard <dir>]
```

## 2. adapter 协议（与 runner 对齐）

`kitx-adapter` 读 stdin 每行一个 JSON：

```json
{"caseId":"valid/contract/greet-document","subject":"contract","input":{"kind":"text","text":"…文件原文…"}}
{"caseId":"valid/encoding/plain-object","subject":"encoding","type":{…},"input":{"kind":"value","value":{…}}}
```

- `input.kind = "value"` 带 `value`；`input.kind = "text"` 带 `text`（runner 已把 `ref` 展开成 `text`）。
- `type` 只在用例给出时出现（值层 `encoding`/`digest` 用例有；帧层 encoding 可无）。
- 标准目录：CLI `--standard <dir>` > env `KITX_STANDARD` > env `KITX_STANDARD_DIR` > 相对 cwd 的 `standard`。
- 输出每行 `{"caseId","accepted"[,"code","reason"[,"canonical","digest"]]}`：`accepted=false` 必填 `code`（有 `details.reason` 则给 `reason`）；`subject ∈ {encoding,digest}` 且 accepted 时给 `canonical`（KCJ，无尾随换行）；`subject=digest` 给 `digest`。
- EOF 后退出 0；诊断只走 stderr。

## 3. 覆盖（当前 51 用例 = M1 errata E6/E7 的 47 条 + M4 场景 4 条）

| subject | 用例数（当前 51 条） | 实现入口 |
| --- | --- | --- |
| encoding | 14（5 valid / 9 invalid） | `adapter::encode_subject` + `types::validate_value` + `kcj::canonicalize` |
| digest | 2 valid | `adapter::digest_subject` + `kcj::digest_canonical` |
| contract | 7（5 valid / 1 invalid / 1 incompatible） | `contract::validate_contract_document` |
| manifest | 4（3 valid / 1 invalid） | `manifest::validate_manifest` |
| invocation | 9（1 valid / 5 invalid / 3 incompatible） | `invocation::validate_invocation_request` |
| result | 8（5 valid / 3 invalid） | `invocation::validate_invocation_result` |
| error | 3（2 valid / 1 invalid） | `error_object::validate_error_object` |
| resourceRef | 2（1 valid / 1 invalid） | `resource_ref::validate_resource_ref` |
| grant | 2（1 valid / 1 invalid） | `grant::evaluate_grant_subject` |

> 计数以磁盘上的 `standard/conformance/cases/*.json`（当前 51 条）为准：valid 25 / invalid 22 / incompatible 4。M4 新增：3 条 contract + 1 条 manifest 的 valid 用例；既有 47 条未改。

## 4. 校验顺序与口径（按 errata 后的 `spec/03 §7`）

1. JSON 解析阶段：非法 JSON → `protocol.error`；重复键（所有文档/帧）→ `protocol.duplicate_key`；深度 >32 → `invalid_argument/limit_exceeded`。文本 >4 MiB → `protocol.frame_too_large`（适配器在解析前判）。
2. 根非对象（帧层 encoding、运行期帧）→ `protocol.error`。`protocol != 1` → `protocol.version_unsupported`（invocation/result 最先判）。
3. 别名冲突：`params.input` 与 `params.params` 同时出现、或内联 `@major` 与独立 `major` 不一致 → `protocol.error`；`timeoutMs` 与 `deadline` 同给 → `invalid_argument`。
4. 契约三态（只对 `subject ∈ {invocation,result}`；`contract` 直接校验文档，不外部解析）：精确 `<cap>@<major>.contract.json` 存在 → 解析校验；否则同 capability 其它 major 存在 → `version_not_supported` + `reason="major_not_supported"`；完全不存在 → `capability_unavailable`。
5. `result` 的契约来源：顶层 `capability`+`major` 优先，缺失回落 `binding.capability`/`binding.major`。**errata E6**：`status`↔`error.code` 一一映射（`cancelled→cancelled`、`timed_out→timed_out`、`outcome_unknown→unknown`；其余 contract 层码与 `permission.*`/`resource.*`→`failed`）；`protocol.*`/`transport.*`/`lifecycle.*` 不得进入结果信封 → `invalid_argument`。**errata E7**：`binding.providerId=="kitx.host.unbound"` 为 pre-binding；`contractDigest=="sha256:"+64×"0"`（NO_CONTRACT）时不比对本地摘要，且要求 `unbound` + `status=failed` + `error.code∈{capability_unavailable,version_not_supported}∪permission.*`；unbound 不得 `succeeded`；已绑定 provider 必须摘要一致（零摘要 → `contract_mismatch`）；精确契约缺失时只接受对应三态码的 pre-binding 失败形状（`version_not_supported` / `capability_unavailable`），否则以三态码拒绝。
6. 类型层：**保留类型**（stream/handle/result）先于 schema/digest（`version_not_supported` + `stream_not_supported`/`handle_not_supported`/`result_not_supported`）；`null` 在值校验最前 → `invalid_argument/null_not_allowed`；记录先查必填（`missing`）再查未知字段（`unknown_field`），最后才校验字段值（枚举/范围/约束）。
7. reason 采用 spec/07 §6.1 errata 词表：`unknown_type_kind`、`unknown_enum_value`、`union_tag_invalid`、`constraint_violation`、`negative_zero`、`major_not_supported` 等。
8. `contract.errors` 只允许 `invalid_argument` / `execution_failed`（Lead 裁决）；`ResourceRef.revision` 从 1 起（`"0"` → `out_of_range`）；`Duration.nanos` 有符号 Int32，`nanos == 0 || sign(nanos) == sign(seconds)`（不符 → `duration_sign_mismatch`）。
9. `manifest`：`provider.id == kitx.host.unbound` 为宿主保留身份（spec/05 §2），真实 Provider 必须拒绝 → `invalid_argument`。
10. 常量与规则来源：`definitions/kitx-types.json` 的 `binding.unboundProviderId` / `binding.noContractDigest`，对应 `invocation::KITX_HOST_UNBOUND` / `invocation::KITX_NO_CONTRACT_DIGEST`。

## 5. 已知边界 / 未实现（诚实清单）

- **不是通用 JSON Schema 2020-12 引擎**：没有读取 `schemas/*.json` 做 `$ref`/`oneOf` 求值；各 artifact 的校验是照 schema/spec 手写的 Rust 规则（覆盖 M1 的 40 用例与 2 份样例契约/2 份 manifest 所需字段）。`oneOf` 语义用代码分支表达。
- KTM 约束：实现了 `minimum/maximum/multipleOf`（整数）、String 的 `minLength/maxLength/pattern`、Bytes 的 `minSize/maxSize`、Decimal 的 `scale/precision/minimum/maximum`；**Decimal `multipleOf` 未实现**，`precision` 计数为简化（去前导零后的位数）。
- `Url` 只做 scheme（默认 https）+ 绝对形式的基本检查，**未做规范化**；`FsPath` 只做 `kitx-fs://` / host 绝对 `/` 检查。
- `Float32` 往返检查为「按 binary32 舍入 → 最短表示 → 再解析回 binary32 位型一致」；极端指数/次正规数未专门覆盖。
- `union` 校验实现了 tag、变体字段归属与 closed 检查；「union 标签与整份契约任意字段重名」的全局唯一性检查未做。
- `Json` 逃逸舱的位置约束（只允许 `ext`/metadata/details）未做全局位置检查，类型层按接受任意 JSON 处理。
- `Bytes` 校验 base64 形态并按长度估算解码字节数；未真正解码内容。
- `grant`：只跑 §5 的纯函数 1–5 步；没有用量输入，`maxCalls/maxConcurrency/maxBytes/costUnits` 不判超限；`timeWindow` 仅在未指定时区或 `UTC/Etc/UTC` 时用 UTC 当前分钟判断（其它时区跳过，需 tzdata 引擎）；`expiresAt` 用系统时钟比较（过期 → `permission.denied`）；`revokedAt` → `permission.revoked`。
- `contract` 文档自带 `digest` 重算不符 → `contract_mismatch`；`manifest.provides[].contractDigest` 与本地契约不符 → `contract_mismatch`；`manifest` 引用未知契约则透传加载错误（`capability_unavailable`）。这些失败的码在 spec 里未逐字冻结，已在记录中列为待 Lead 确认点。
- 规范未定义、未做：`examples` 的「失败样例 request 是否应校验」只校验成功样例；`permissions/resource kinds` 的完整词表。

## 6. 构建与运行命令（已按 Lead 授权执行；本机首次链接需临时 LIB，见记录 §9.1）

```powershell
# 编译（限流：-j 4；按本机规则用 BelowNormal 可选）
cargo build --manifest-path sdk/rust/Cargo.toml --lib --bins -j 4 --release
cargo build --manifest-path tools/kitx-conformance/Cargo.toml -j 4 --release

# 用 runner 跑 Rust adapter（cwd = 仓库根）
./tools/kitx-conformance/target/release/kitx-conformance.exe run `
  --standard ./standard `
  --adapter "./sdk/rust/target/release/kitx-adapter.exe" `
  --out "<output-dir>/conformance-report.rust.json"
```

注：`sdk/rust` 与 `tools/kitx-conformance` 各自是独立 workspace（根 `Cargo.toml` 未改）；`kitx-conformance` 通过 path 依赖复用 `kitx_standard::json`，不依赖第三方 crate。