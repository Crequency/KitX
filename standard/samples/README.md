# standard/samples 样例索引

> 2026-12-18。这里是**合法样例**（会被 schema 与一致性套件引用）；规范正文在 [`../spec/`](../spec/)，用例在 [`../conformance/`](../conformance/)。
> 样例文件不是第二份规范：契约、错误码与语义以 `standard/schemas` + `standard/spec` 为准。

## 1. 目录

| 目录 | 内容 | 索引 |
| --- | --- | --- |
| `contracts/` | 6 份 Capability Contract（见下表） | 本文件 §2 |
| `providers/` | 3 份 Provider Manifest | 本文件 §3 |
| `invocations/` | 请求/结果/取消/事件信封样例 | [`invocations/README.md`](invocations/README.md) |
| `resources/` | ResourceRef 与租约样例 | 直接读 JSON |
| `security/` | Principal 与 Grant 样例 | 直接读 JSON |
| `scenarios/` | **M4 验收场景正式契约的命名/形状映射与模拟 Provider 说明** | [`scenarios/README.md`](scenarios/README.md) |

## 2. Capability Contracts（6 份）

| capability@major | digest | 一句话 |
| --- | --- | --- |
| `kitx.example.greet@1` | `sha256:9ce5af44123010a52228c7ec0d94ec74e918ebaea501be4a930d8eec2cce8f81` | M0/M1 问候示例 |
| `kitx.image.resize@1` | `sha256:0cb4ee54a5c2d3ef3131fcce270183b2da4eeaee74536c315ffe4f00c6f2bc19` | 图像缩放（ResourceRef + 命名类型 ref） |
| `kitx.system.info@1` | `sha256:1702028c709dace452aeaa853c20a514f384916717c016d064721ae7a5a3eff1` | 本机系统信息（M2 内建） |
| `kitx.gallery.latest-image@1` | `sha256:b52f0a9203f37963db47c7e2f1c1fbc67d9ab3c13c02c7acd2a256cf7d824dbf` | M4 验收场景：设备相册最新照片引用（**新**） |
| `kitx.image.style-transfer@1` | `sha256:19f368782aebdae856e855ed98ee8c5fd8c46583775abc2592d269a6ee974605` | M4 验收场景：图像风格迁移（**新**） |
| `kitx.desktop.set-wallpaper@1` | `sha256:e4bc903c4554dd489b9a4c54d5a25330f777ca2b391c34bf5aedb8f7f0944913` | M4 验收场景：设置桌面壁纸（**新**） |

M4 三份新契约的正式能力名与旧 harness / workflow 假名之间的映射、语义取舍（为何 `effects` 变为标准五值、为何输出 pin 是 `image` 而非 `photo`）见 [`scenarios/README.md`](scenarios/README.md)。**本轮不改** harness/workflow 的旧名，由 Lead 后续集成。

## 3. Provider Manifests（3 份）

| manifest | provider @ version | 说明 |
| --- | --- | --- |
| `providers/kitx.example.hello-kitx.provider.json` | `kitx.example.hello-kitx` `0.1.0-m1` | greet 示例（in_repo） |
| `providers/kitx.contrib.image.provider.json` | `kitx.contrib.image` `2.1.0` | resize 的异 runtime 示例（kxp） |
| `providers/kitx.scenario.simulated.provider.json` | `kitx.scenario.simulated` `0.1.0-m4` | M4 场景的 **testOnly 确定性模拟** Provider；`flags.testOnly=true`，不读真实相册、不跑真实模型、不改真实桌面（**新**） |

`kitx.scenario.simulated` 的 Provides 与三份新契约的 `contractDigest` 逐字一致；manifest 由 `kitx-scenario-providers` crate 编译期 `include_str!` 使用（单一事实源）。

## 4. 一致性用例与证据

- 新增 3 条 `valid/contract/*`（三份新契约文档）+ 1 条 `valid/manifest/scenario-simulated`，既有 47 例**未改**。
- 用例总数 **51**（valid 25 / invalid 22 / incompatible 4）；`contract` 5 valid / 1 invalid / 1 incompatible，`manifest` 3 valid / 1 invalid。
- 2026-12-18 用**预编译** Rust / .NET / Dart 三个 adapter 各跑全量：**51/51 pass、0 fail、0 skip、exit 0**。报告与场景契约记录见仓库外 relaunch 记录（不随仓库分发）。
- 本轮未运行 cargo / dotnet / flutter 编译测试（只读现有二进制）；新 crate `runtime/scenario-providers` 的编译测试需 Lead 把它加入根 workspace 后执行。
