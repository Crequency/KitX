# tools/kitx-pack · M2 KXP v2 示例打包与 CLI 入口

这个目录不是新的 Rust crate：`kitx-pack` 二进制住在 `runtime/packages/kitx-packages`（`src/bin/kitx-pack.rs`，
根 workspace 的 `cargo build -p kitx-packages` 后得到根 `target/debug/kitx-pack(.exe)`）。
本目录只放示例包生成脚本与速查。

| 文件 | 作用 |
| --- | --- |
| `build_example_package.py` | 用 Python 标准库生成 `runtime/packages/examples/hello-kitx-0.2.0-m2/` 与 `.kxp` 归档，重算摘要 |
| `README.md` | 本文件 |

## 重新生成示例包

```powershell
python tools/kitx-pack/build_example_package.py
```

脚本输出 `packageDigest` / `digest` / 每个文件的 sha256 与 size，并把归档写成确定性 POSIX ustar（固定 mtime=0、uid/gid=0、mode=0644、按路径稳定排序）。
这是纯文本计算（hashlib/json/tarfile），不是测试/编译。

## 安装 / 验证 / 列表 / 移除（构建后）

```powershell
cargo build -p kitx-packages -j 4
$exe = "target/debug/kitx-pack.exe"
& $exe verify  runtime/packages/examples/hello-kitx-0.2.0-m2.kxp --standard standard --json
& $exe install runtime/packages/examples/hello-kitx-0.2.0-m2.kxp --store "$env:TEMP\kitx-kxp-store" --standard standard --json
& $exe list    --store "$env:TEMP\kitx-kxp-store" --json
& $exe remove  kitx.example.hello-kitx 0.2.0-m2 --store "$env:TEMP\kitx-kxp-store" --json
# 显式 operator 吊销快照（kitx.revocation-list/1；缺省 not-checked，不是 not-revoked）
& $exe verify signed.kxp --standard standard --trusted-keys trusted-keys.json --revocation-list revocation-list.json --json
```

CLI 选项、JSON 形状、错误码与安全边界见 `runtime/packages/README.md`。
与 Node/CLI 的 `package.install` / `package.list` / `package.remove` 对接形状见同一 README §11。

## 注意

- Wave9（M4）起真实 Ed25519 验签已实现（复用 `kitx-identity` / `ed25519-dalek` `verify_strict`）。示例包未签名 → `signature.status="absent"`、`verified=false`。
- 验签必须显式给信任根：`--trusted-keys <file>`（schema `kitx.trusted-keys/1`，publicKey 为无填充 base64url）；不给则带签包为 `present-unverified`，不会默认信任。
- `--require-signature` 仅当 `signature.verified == true` 接受；否则 exit 8（invalid → reason `signature_invalid`；absent/present-unverified → `signature_unverified`）。
- Wave9 签名模型（detached artifact 不进 `files[]`、signedDigest 只在 artifact、domain `kitx.package-manifest.v1`）见 `runtime/packages/README.md` §6。
- Wave10 吊销：只有显式 `--revocation-list <file>`（`kitx.revocation-list/1`；entries kind = `keyId` / `packageDigest` / `manifestDigest`）才有 `revoked`/`not-revoked`；缺省 → `not-checked`。`not-revoked` 只是“未命中该 operator 快照”，不是全球权威；安装阶段不因 revoked 硬拒（baseline 判 Fail）。见 README §6.5。
- 不要用通用 tar 工具重新打包（目录条目、PAX 头、非确定性元数据都会被安装器拒绝或改变摘要）。请用 `build_example_package.py` 或同 profile 的生成器。