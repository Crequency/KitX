# KitX Standard · Dart SDK（M1 最小实现）

> 标准版本：`1.0.0-draft.1` · 状态：M1 最小实现已可运行（2026-12-18）· 零外部依赖
> 写范围：`KitX/sdk/dart/**`；设计记录见仓库外 relaunch 记录（不随仓库分发）

本目录是 KitX Standard 的 Dart 侧最小实现：KTM 类型表达式解析与值校验、严格 JSON 解析、
KCJ（RFC 8785 JCS）与 SHA-256 摘要、Capability Contract / Provider Manifest / Invocation / Result /
Error / ResourceRef / Principal+Grant 校验，以及 `conformance/runner-contract.md` 的 console 适配器。

## 验证结果（2026-12-18，经 Lead 授权的 Dart 首次重任务）

| 命令 | 退出码 | 结果 |
| --- | --- | --- |
| `dart --version` | 0 | Dart SDK 3.13.5 (stable) windows_x64 |
| `dart pub get` | 0 | 零外部依赖；仅生成本地 package_config / pubspec.lock |
| `dart analyze` | 0 | No issues found |
| `dart run tool/self_check.dart --standard <standard>` | 0 | self-check OK |
| `dart run tool/generate_bindings.dart --standard <standard>` | 0 | 2 份契约绑定生成；二次生成文件哈希不变（幂等） |
| Rust runner（AOT 适配器，默认 2s 超时，errata E6/E7 后） | 0 | **total 47 / passed 47 / failed 0 / skipped 0** |
| Rust runner（**预编译** AOT 适配器，M4 场景契约后 2026-12-18） | 0 | **total 51 / passed 51 / failed 0 / skipped 0** |

最终报告保存在仓库外 relaunch 记录目录（不随仓库分发）。
（adapter = `sdk/dart/build/kitx_conformance_adapter.exe`，standardVersion = `1.0.0-draft.1`）。

**M4 更新（2026-12-18）**：新增 3 条 contract + 1 条 manifest 的 valid 用例后共 **51 条**（25 valid / 22 invalid / 4 incompatible）；用预编译 AOT adapter 复跑 **51/51 pass、exit 0**，报告保存在仓库外 relaunch 记录目录（不随仓库分发）。历史 47 例报告仍保留。

## 目录

```text
pubspec.yaml / pubspec.lock        包清单；dependencies 为空（零 pub 依赖）
analysis_options.yaml              静态分析配置
.gitignore                         忽略 .dart_tool/ 与 build/
lib/kitx_standard.dart              库入口（导出运行库 + 生成绑定）
lib/src/
  errors.dart                     错误码表（11 契约层 + 20 分层）、KitxException、reason 助手
  limits.dart                     spec/03 §8 的硬上限
  json.dart                       严格 JSON AST/解析器、KCJ 规范化、SHA-256、文档摘要、base64
  scalars.dart                    Int64/UInt64→BigInt、KitxDateTime（纳秒原文 + 微秒 DateTime）、KitxDuration
  resource_ref.dart               ResourceRef 校验与 kitx-tmpfs:// 派生 URI
  ktm.dart                        KTM 类型表达式解析、核心类型表、值校验（spec/03 §7.2 顺序）
  contract.dart                   Capability Contract 校验 + 本地契约仓库（三态解析）
  manifest.dart                   Provider Manifest 校验 + contractDigest 比对
  error_object.dart               错误对象校验（码表/layer/retryable）
  invocation.dart                 Invocation 请求信封（8 种 method）与 Result 信封校验
  grant.dart                      Principal/Grant 校验 + spec/09 §5 纯函数授权判定
  adapter.dart                    subject 路由与 Verdict（不读取 expect）
  generated/                      生成的数据绑定（greet / resize）与聚合登记 kitx_generated.dart
  bin/ 不在此目录（root .gitignore 的 [Bb]in/ 会忽略它）；适配器入口在 tool/
bin 已移到 tool/：
  tool/kitx_conformance_adapter.dart  console 适配器入口（AOT 编译源）
  tool/generate_bindings.dart         最小绑定生成器（确定性/幂等/失败即失败）
  tool/self_check.dart                轻量自检：摘要、UInt64、DateTime、Duration、生成绑定往返
```

## 运行适配器

在仓库的 `sdk/dart` 目录下运行（下文用相对仓库的路径与 `dart` 命令）：

```powershell
# JIT（首次启动较慢，给 runner 至少 --timeout-ms 30000；否则先编译 AOT）
dart run tool/kitx_conformance_adapter.dart --standard ../../standard

# AOT（推荐；runner 默认 2s 超时可稳定通过）
dart compile exe tool/kitx_conformance_adapter.dart -o build/kitx_conformance_adapter.exe
```

在仓库 `KitX` 根目录运行一致性套件（`--out` 指向自定义的报告输出目录）：

```powershell
tools\kitx-conformance\target\release\kitx-conformance.exe run `
  --standard standard `
  --adapter "sdk\dart\build\kitx_conformance_adapter.exe" `
  --out "<output-dir>\m1-dart-conformance-report.json"
```

适配器协议：stdin 每行一个 NDJSON（`caseId`/`subject`/`input`/可选 `type`）；`input.kind` 只接受 `value` 与 `text`
（`ref` 由 runner 展开为 `text`）；stdout 每行一个判定，字段仅限 `caseId`/`accepted`/`code`/`reason`/`canonical`/`digest`；
诊断只写 stderr；EOF 后退出 0。标准目录解析顺序：`--standard` → 环境变量 `KITX_STANDARD` → `KITX_STANDARD_DIR`
→ 若 cwd 自含 `samples/contracts` 则使用 cwd。契约文件固定为 `<standard>/samples/contracts/<capability>@<major>.contract.json`；
Windows 的 `\\?\` 扩展路径前缀会先剥离再拼接/枚举（runner 传参带此前缀）。

## 已实现（按 subject）

- `encoding` / `digest`：严格 JSON 解析（重复键 `protocol.duplicate_key`、坏 JSON `protocol.error`、根非对象 `protocol.error`、BOM/非法 UTF-8/孤立代理拒绝）；
  帧层 `protocol != 1` → `protocol.version_unsupported`；值层按 KTM 校验并输出 KCJ canonical，digest 额外输出 `sha256:`。
- `contract`：`spec/03 §7.3` 顺序——保留类型扫描（`stream/handle/result` → `version_not_supported` + `*_not_supported`）→ schema（errors 只许 `invalid_argument`/`execution_failed`、examples ≥2 且成功/失败各≥1 等）→ 重算 digest 比对（不符 `contract_mismatch`）→ 语义检查（ref 完整性、union 标签/变体 record、Json 位置、非 optional 循环引用）。`subject=contract` 只校验输入文档，不做外部文件解析。
- `manifest`：`kitx.provider-manifest/1` 全字段 schema（provider/publisher/distribution/provides/requires/runtime/platform/trust/limits/lifecycle/flags），`provides[].contractDigest` 必须与本地契约一致；未知 runtime.kind → `lifecycle.unsupported_operation`。
- `invocation` / `result`：protocol 先行；三态契约解析（精确 → 校验；同 capability 其它 major → `version_not_supported(major_not_supported)`；完全没有 → `capability_unavailable`）；
  `input`/`params` 别名冲突 `protocol.error`；`timeoutMs` 与 `deadline` 同时出现 `invalid_argument`；内联 `@major` 与 `major` 冲突 `protocol.error`；
  `expectedContractDigest` 不符 `contract_mismatch`；result 的契约从顶层 `capability`+`major` 优先、缺失回落 `binding.*`，并逐字比对 `binding.contractDigest`。
- `error`：码表（11 契约层 + 20 分层含 `permission.approval_denied`）、`code`/`layer` 一致、`retryable` 与表一致（nullable 项留给契约幂等性）、单行 message 等。
- `resourceRef`：schema 结构 + `kitx.core.ResourceRef` 语义；`revision >= 1`（`"0"` → `invalid_argument/out_of_range`，`size=0` 合法）；mediaType/immutable/digestRequired 约束；派生 `kitx-tmpfs://<account>/<device>/<fileId>@<revision>`。
- `grant`：Grant/GrantRequest 形状校验 + `spec/09 §5` 纯函数算法：subject/onBehalfOf、撤销/过期、能力模式（段通配/整段 `*`/缺省 `@*`）、资源覆盖（display/device/resource/media/path/network）、用量配额与时间窗；`requireApproval` 不视为拒绝。
- 跨语言细节：UInt64 用 `BigInt`；Int64 用 Dart int（VM int64）；DateTime 原文纳秒 + Dart `DateTime` 仅微秒；Duration 为有符号 Int32 nanos（严格符号规则）；KCJ 键按 UTF-16 码元序；SHA-256 用纯 Dart 实现（零依赖）。

## 依赖

- 运行库与适配器：**无第三方 pub 依赖**（`dependencies` 为空）；只用 `dart:io` / `dart:convert` / `dart:typed_data`。
- 无需下载工具链或 pub 包；本轮只执行了 Lead 授权的 Dart 命令，进程优先级 `BelowNormal`、串行。

## 最小生成绑定

`tool/generate_bindings.dart` 读取 `standard/samples/contracts/*.contract.json`，生成：
- `lib/src/generated/kitx_example_greet_v1.g.dart`：`GreetRequest` / `GreetResponse`
- `lib/src/generated/kitx_image_resize_v1.g.dart`：`ResizeSize` / `ResizeRequest` / `ResizeResponse`
- `lib/src/generated/kitx_generated.dart`：导出聚合 + `kitxGeneratedContracts` 登记（capability/major/digest/source/类型名）

生成物头注释含 `standard: 1.0.0-draft.1` 与 `source: samples/contracts/... @ sha256:...`（源契约 digest）；二次生成哈希一致。
当前生成器只覆盖当前样例用到的子集（String/Bool/Int32/Int64/UInt32/UInt64/Float、enum→String、命名 record ref、resourceRef→`Map<String,Object?>`、optional）；
其余类型（Date/Time 语义包装、list/map/union/内联 record 等）会**失败并指出契约**，不会静默降级。生成类的 `fromJson` 是薄投影，完整校验仍应由 KTM 校验器/宿主完成。

## 已知限制（M1 最小实现；留 M2/后续）

- Float32 仅做有限性/范围与 binary32 舍入，未实现完整的最短往返字符串比较（一致套件当前不覆盖）。
- Url/FsPath 只做基本绝对性/方案/分隔符检查；未实现完整 RFC 3986 归一化或跨 OS 路径大小写策略。
- DateTime 接受在声明粒度内的 1–9 位小数秒（编码器规范形 0/3/6/9 位未强制输出）；不做时区转换。
- Contract 载荷类型中出现 `Json` 一律 `json_not_allowed`（未实现 open 对象 `ext` 的显式豁免）。
- Grant 的 IANA 时区：Dart 核心库无时区数据库；`timeZone` 仅支持 UTC/本地，其它名称退化为宿主本地时区；过期/时间窗用当前时间（GrantRequest 支持可选 `now`/`usage`/`principal` 覆盖）。
- 仅实现了校验/判定；未实现完整的调用状态机、幂等去重表、取消调度、预算执行（M2 Kernel）。
- 生成器是最小实现：不生成 AI Tool Schema / 文档 / fixtures，不覆盖全部 KTM 构造；全量生成器按 spec/11 留 M2。
- `subject=encoding` 值层按当前一致套件只覆盖 record 根的 KTM 校验；非对象根在帧层先拒（`protocol.error`）。

## 自检

```powershell
# 在仓库的 sdk/dart 目录下
# （dart run 首次启动较慢，给 runner 至少 --timeout-ms 30000；AOT exe 默认超时可稳定通过）
dart run tool/self_check.dart --standard ../../standard
dart analyze
```

自检覆盖：已知 KCJ/SHA-256 答案、UInt64 BigInt、DateTime 微秒字段（毫秒+微秒）、Duration 符号拒绝、两份契约 digest、生成类 fromJson/toJson 往返、生成登记长度。
