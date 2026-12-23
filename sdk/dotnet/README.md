# KitX Standard · C# 绑定与一致性适配器（M1）

> 面向 `standard/`（`1.0.0-draft.1`，M1 errata E1–E7 后 47 条；**2026-12-18 M4 场景契约后 51 条** conformance case：25 valid / 22 invalid / 4 incompatible）的最小 C# 实现。
> 实测记录：2026-12-18 首次构建第 2 次 **exit 0**（0 警告 / 0 错误）；Rust `kitx-conformance` 在**旧 40 例基线**上 **40/40 pass**（0 fail / 0 skip）。随后 standard 扩为 47 例（errata E6/E7：result 信封错误映射 + pre-binding 表示），本实现已同步；**2026-12-18 03:11 的 47 例复跑：build exit 0（0 警告 / 0 错误，3.76s）、Rust runner exit 0、47/47 pass（0 fail / 0 skip，0.34s）**。报告与日志在仓库外 relaunch 记录目录（不随仓库分发）。

> **M4 更新（2026-12-18）**：standard 新增 3 份场景契约 + 1 份 testOnly 模拟 provider manifest 后，用例 47 → **51**（valid 25 / invalid 22 / incompatible 4）；用预编译的 .NET adapter 复跑全量 **51/51 pass、exit 0**（未重新 build，报告与场景契约记录见仓库外 relaunch 记录，不随仓库分发）。下文 47 例 / 40 例的实测记录保留为当时的 M1 历史。

## 1. 目录

```text
sdk/dotnet/
  Directory.Build.props                      net10.0 / nullable / implicit usings / 无 NuGet 包
  KitX.Standard/
    Json/      严格 JSON 解析器、KCJ(JCS) 规范化、SHA-256 摘要（JsonValue/JsonParser/JsonCanonicalizer/KitxDigest）
    Errors/    错误码表、KitxException、错误对象校验（spec/07）
    Types/     KTM 类型模型/解析器/校验器、16 种基本类型、DateTime/Duration/Decimal 规则、core 类型表
    Contracts/ Capability Contract 解析与契约仓库（samples/contracts 索引）
    Manifests/ Provider Manifest 校验 + contractDigest 比对
    Invocations/ 请求信封与结果信封校验（别名归一、status/error 一致性）
    Resources/ ResourceRef 校验 + 派生 URI
    Security/  Principal/Grant 模型 + spec/09 §5 判定算法
    Conformance/ 九个 subject 的路由与 Verdict（runner-contract 行格式）
    IO/        NDJSON 帧读写（4 MiB 上限、严格 UTF-8、\r\n 容忍）
  KitX.Conformance.Adapter/                 console：stdin NDJSON → stdout NDJSON
```

只依赖共享框架（`System.Text.Json` 所在框架），**没有 PackageReference**；JSON 解析与 JCS 是本仓库自带实现，
因为 `System.Text.Json` 不保留数字字面量、也无法可靠检测重复键。

## 2. 已实现的范围（M1）

| subject | 实现 |
| --- | --- |
| `encoding` | 严格 JSON 解码（重复键/孤立代理项/嵌套深度/字符串上限）→ KTM 校验 → KCJ；无 `type` 时做帧级对象根 + `protocol` 检查 |
| `digest` | 同上 + `sha256:` 摘要（去掉顶层 `digest`，JCS 字节） |
| `contract` | 契约文档校验：字段/类型表达式/命名类型与 `kitx.core.*` 解析、悬空 ref、Json 位置、errors、semantics、examples、permissions/resources、digest 形态；保留类型 → `version_not_supported` |
| `manifest` | manifest 校验 + 每个 `provides[].contractDigest` 与本地契约摘要比对 |
| `invocation` | 请求信封、协议版本、别名归一（`params.params` → `input`、`capability@major`）、期限/预算/binding/幂等规则、契约解析与载荷校验 |
| `result` | 结果信封、五终态、**status↔error 唯一映射（E6）**：`cancelled`/`timed_out`/`outcome_unknown` 对应 `cancelled`/`timed_out`/`unknown`；`failed` 的 layer 仅 `contract`/`permission`/`resource`（`protocol`/`transport`/`lifecycle` 不得进结果）、不得携带取消/超时/未知码；binding 校验、契约解析（顶层 `capability`/`major` 优先，回落 `binding.*`）、**pre-binding（E7）**：`kitx.host.unbound` + `NO_CONTRACT`、digest 比对、output 按契约校验 |
| `error` | 错误对象校验：code/layer/retryable 与冻结码表一致、message 单行、details 开放 |
| `resourceRef` | spec/08 结构校验（含 revision ≥ 1、expiresAt ≥ uploadedAt、mediaType、派生 `kitx-tmpfs://` URI） |
| `grant` | spec/09 §5 第 1–6 步纯函数判定（能力/资源模式、约束、审批），不访问文件系统 |

检查顺序按 `spec/03 §7` 固定：

- 帧/信封层（7.1）：坏 JSON/UTF-8 → 根非对象 → 重复键 → `protocol` 版本 → 帧超限 → 别名冲突（`protocol.error`）→ `timeoutMs`/`deadline` 冲突 → 契约三态 → 期望摘要不符。
- 类型层（7.2）：保留类型 → 未知 `kind`（`unknown_type_kind`）→ 类型表达式元 schema/悬空 ref → `null`（`null_not_allowed`）→ 形态（`type_mismatch`）→ `Int64` 字符串（`int64_must_be_string`）→ 规范形式（含 `negative_zero`/`not_utc`/`duration_sign_mismatch`）→ 记录结构（必填 `missing` 先于未知 `unknown_field`）→ 枚举/联合（`unknown_enum_value`/`union_tag_invalid`）→ 范围（`out_of_range`，含 `revision < 1`）→ 约束（`constraint_violation`）→ 上限（`limit_exceeded`）。
- 契约文档（7.3）：保留类型预扫 → schema（含 examples 条数、errors 两码）→ 摘要（调用方给了期望摘要时）→ 语义（types 引用完整性等）。

各语言映射要点（spec/02）：

- `Int64`/`UInt64`/`Decimal` 线上是字符串；`Int32`/`UInt32` 必须是纯整数；`-0` 一律 `negative_zero`。
- `DateTime` 只接受 `Z`；带偏移报 `not_utc`；解码不强制“规范小数位”，但不得超过 `constraints.granularity`（默认 `ms`）。
- **结果信封错误（spec/07 §7，errata E6）**：`error.layer` 与 `error.code` 同源；进结果信封的 layer 只有 `contract`/`permission`/`resource`。`failed` 可携带任何 contract 层码（除 `cancelled`/`timed_out`/`outcome_unknown`）以及 `permission.*` / `resource.*`；`cancelled`/`timed_out`/`unknown` 的码分别固定为 `cancelled`/`timed_out`/`outcome_unknown`。
- **pre-binding（spec/06 §4.2，errata E7）**：`binding.providerId == kitx.host.unbound` 表示尚未绑定实现（真实 Provider 不得使用该 id；manifest 校验亦拒绝）；`providerVersion` 为宿主 Node 版本。`binding.contractDigest == sha256:` + 64 个 `0`（`NO_CONTRACT`）只允许 `providerId == kitx.host.unbound` 且 `status=failed`、`error.code ∈ {capability_unavailable, version_not_supported} ∪ permission.*` 同时出现，此时不比对本地契约摘要；`unbound` 不得 `succeeded`；`unbound` 且 digest 非 `NO_CONTRACT` 时仍须与本地契约摘要逐字一致；非 `unbound` 的 digest 必须等于本地契约摘要（包括给了 `NO_CONTRACT` → `contract_mismatch`）。同 capability 其它 major / 完全未知 capability 的 result 只接受对应的 pre-binding 失败（`failed + version_not_supported` / `failed + capability_unavailable` + `unbound` + `NO_CONTRACT`）。
- `Duration`：`seconds` 是 Int64 字符串；`nanos` 是**有符号 Int32 JSON 整数**，`|nanos| < 1e9`，且 `nanos == 0 || sign(nanos) == sign(seconds)`（`seconds=0` 时任意符号）；违反报 `duration_sign_mismatch`。
- `Decimal` 走 `DecimalValue`（BigInteger 缩放比较），不使用 `System.Decimal`，避免精度/尺度丢失。

## 3. 构建与运行（2026-12-18 已实测）

```powershell
# 以下命令均从仓库根（KitX/，cwd）执行。
# 已在 pwsh 7 / .NET SDK 10 上实测通过的命令形态（pwsh 7 的 Start-Process 无 PriorityClass 参数）：
$env:DOTNET_CLI_TELEMETRY_OPTOUT = '1'
(Get-Process -Id $PID).PriorityClass = 'BelowNormal'
$p = Start-Process -FilePath 'dotnet' -ArgumentList @('build','sdk\dotnet\KitX.Conformance.Adapter\KitX.Conformance.Adapter.csproj','-c','Release','-m:4','-p:UseSharedCompilation=false') -NoNewWindow -PassThru -RedirectStandardOutput <log> -RedirectStandardError <errlog>
$p.PriorityClass = 'BelowNormal'
$p.WaitForExit()

# Rust runner 对拍（旧 40 例基线实测：exit 0，40/40 pass，约 0.34s；E6/E7 后 47 例复跑：exit 0，47/47 pass，约 0.34s）
# 报告输出到仓库外的自定义输出目录（不随仓库分发）：<output-dir>\m1-csharp-conformance-report.json
tools\kitx-conformance\target\release\kitx-conformance.exe run --standard standard `
  --adapter "sdk\dotnet\KitX.Conformance.Adapter\bin\Release\net10.0\KitX.Conformance.Adapter.exe" `
  --out "<output-dir>\m1-csharp-conformance-report.json"

# 手工冒烟（stdin 每行一个 NDJSON）
'{"caseId":"smoke/1","subject":"encoding","type":{"kind":"record","closed":true,"fields":[{"name":"a","required":true,"type":{"kind":"primitive","name":"Int32"}}]},"input":{"kind":"value","value":{"a":1}}}' |
  .\sdk\dotnet\KitX.Conformance.Adapter\bin\Release\net10.0\KitX.Conformance.Adapter.exe --standard standard
```

说明：`<output-dir>` 为仓库外的报告输出目录（不随仓库分发），其余路径均相对仓库根 `KitX/`。

标准目录解析优先级：`--standard` > `KITX_STANDARD` > `KITX_STANDARD_DIR` > 从程序目录/cwd 向上探测 `standard/VERSION.json`。
找不到标准目录时，契约相关 subject 会返回 `internal`（stderr 有告警），编码/摘要/错误/资源/授权仍可工作。

## 4. 判定口径与已知取舍

1. **不读 expect**：适配器只消费 runner 给的 `{caseId,subject,type?,input}`，stdout 只输出协议允许的字段。
2. **契约解析三态**：精确存在 → 解析校验；同 capability 其它 major → `version_not_supported` + `major_not_supported`；完全未知 capability → `capability_unavailable`。`invocation` 与 `result` 使用同一三态（`result` 先看顶层 `capability`/`major`，缺失回落 `binding.*`）。
3. **契约 errors**：按 Lead 裁决只允许 `invalid_argument`、`execution_failed`；声明其它码判 `invalid_argument`。
4. **resourceRef revision**：schema 只校十进制形态，范围由 `kitx.core.ResourceRef.revision` 的 `minimum:1` 负责；本实现的 ResourceRef 校验器直接判 `"0"` → `out_of_range`。
5. **摘要不重算契约自身 digest**：`CapabilityContract.Parse` 只校验 `digest` 形态；manifest 比对使用契约文档里的 `digest` 字段。`KitxDigest.ComputeForDocument` 已可重算，M2 可加发布期校验。
6. **`kitx.core.ResourceRef` 的 core 定义**沿用 `definitions/kitx-types.json`（不含可选 `storage`）；独立的 ResourceRef 校验器按 `spec/08` 接受 `storage`。
7. **Float32/64**：编码侧按 ECMAScript Number::toString 近似实现；KitX 契约/摘要文档不应出现浮点（spec/03 §4），M2 生成器接管后可移除该兜底。
8. **DateTime 解码**不拒绝 `...T00:00:00.000Z`（规范形式是对编码侧的要求）；这一点与 `result.succeeded` 的 `timing` 样例一致。

## 5. 验证状态（轻量检查 + 首次实测）

- **实测（旧 40 例基线）**：`dotnet build` 第 1 次 exit 1（2 处编译错误：`KitxErrorCodes.All` 返回类型 CS0266、`ProviderManifest` 局部变量 `entry` 冲突 CS0136）；修复后第 2 次 exit 0（0 警告 / 0 错误，耗时 3.12s）。Rust runner 对拍 exit 0，summary `total=40, passed=40, failed=0, skipped=0`（0.34s）。E6/E7 errata 后 47 例的构建/复跑（2026-12-18 03:11）：build exit 0（0 警告 / 0 错误，3.76s，MSBuild 计 00:00:03.34），runner exit 0，summary `total=47, passed=47, failed=0, skipped=0`（0.34s；valid 21 / invalid 22 / incompatible 4；无失败详情）。
- 31 个 `.cs` 文件括号配平（自写词法扫描，忽略字符串/注释）：全部通过。
- 按更新后的 **47 条**用例逐条复核判定路径（含 errata E6/E7 新增的 7 条 result 用例：`valid/result/failed-permission-denied`、`valid/result/failed-resource-expired`、`valid/result/unbound-unknown-capability`、`valid/result/unbound-unsupported-major`、`invalid/result/failed-with-cancelled-code`、`invalid/result/failed-with-transport-layer`、`invalid/result/unbound-zero-digest-bound-provider`）；47 例复跑已执行并通过（47/47 pass，见上）；复跑期间未并行其它重任务。
- 用独立 Node 脚本按 JCS 重算：`{"message":"Hello, Dynesshely!"}` → `2b58efe8…`；greet 契约 → `9ce5af44…`；resize 契约（errata 后）→ `0cb4ee54…`；`{"uploadedAt":"2026-12-18T00:00:00Z"}` → `455f5342…`，与用例/样例一致。
- 未执行 xunit 单测（未引入测试包）；未 commit。日志/报告保存在仓库外 relaunch 记录目录（不随仓库分发）。
