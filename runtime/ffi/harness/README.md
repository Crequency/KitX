# WP2 FFI LAN harness（Linux x86_64）

这是 FFI Node 的**真实 `dlopen`** 启动器：C 进程 dlopen `libkitx_node.so`，经 C ABI `create/start`
后在 FFI 内嵌 Node 上启动 KSH-1 listener。它本身不实现客户端；客户端用 `examples/lan_probe.rs`
或任意带 `RemoteClient` 的进程从 LAN/另一 VM 调用。

## 前置

- Linux x86_64（VM/WSL 均可；跨主机需可达的网卡地址）。
- Rust 工具链与 `cc`；本仓库 `runtime/ffi` 已是 workspace member。
- `network.grants[]` 的 capabilities 必须是具体 `name@major`，resources 不得含 `*`/`?`；
  `constraints.maxCalls` 必填 >=1（R13P2/R14P1-01）。
- 一对 CAP 签发的 identity bundle（服务端 `network.identityFile`；客户端 probe 的 `--identity-file`），
  同一 issuer。**不要提交私钥**；bundle 放 `.meta/` 或临时目录。
- 可达的 CAP `/v1/revocations`（服务端 `network.revocationsUrl` + `tlsCa`/`tlsWebpkiRoots`；
  客户端 probe 对应 `--revocations-url`/`--tls-ca`）。**identityFile 不再接受 local-fresh**。
- 客户端 NodeId/account 已知，并写入服务端 `network.grants[]`。

## 构建 + 启动服务端

```bash
# 在仓库根目录；脚本内部 cargo -j 4
./runtime/ffi/harness/run_ffi_lan_harness.sh \
  <create.json|-> <network.json> 60
```

`create.json` 可为 `-`（空配置）或：

```json
{"instanceId":"node-ffi-lan","isolatedTestIdentity":false}
```

`network.json` 示例（生产身份 + 显式 Grant；把 `<...>` 换成真实值）：

```json
{
  "bind": "0.0.0.0:56895",
  "identityFile": "/path/to/server-identity.json",
  "revocationsUrl": "https://cap.example",
  "tlsCa": "/path/to/cap-ca.pem",
  "revocationsIntervalMs": 60000,
  "peerPolicy": "sameAccountOnly",
  "log": true,
  "grants": [{
    "grantId": "grant-wp2-lan-1",
    "subject": {
      "kind": "device",
      "id": "<clientNodeId>",
      "accountId": "<issuerId>/<accountId>",
      "deviceId": "<clientNodeId>"
    },
    "capabilities": ["kitx.system.info@1"],
    "resources": [],
    "constraints": { "maxCalls": 10 }
  }]
}
```

harness 会打印 `networkStatus: {...}`，其中 `localAddr`/`nodeId` 用于客户端连接。若 `bind` 是
`0.0.0.0`，`localAddr` 也会显示 `0.0.0.0:<port>`；客户端应改用服务端 LAN IP + 该 port。
服务端 stderr 会打印 `[kitx-ffi-net] listener ...`、`session=... peer=...`、
`invocation=... capability=... session=...`（nodeId/session/invocation 日志）。

## 客户端（PC/WSL）

```bash
cargo run -p kitx-node-ffi --example lan_probe -- \
  --identity-file /path/to/client-identity.json --addr <server-ip>:56895 \
  --revocations-url https://cap.example --tls-ca /path/to/cap-ca.pem
```

成功输出含 `status=succeeded result={"os":...}`。这是真 TCP + KSH-1 + 签名调用；不是 loopback
假 transport。若在 WSL/Hyper-V 上跨主机跑，请在证据里记录 IP、nodeId、session、invocation。

## test-only ephemeral（仅自动化/本机模拟）

`create.json` 加 `{"testSupport":true}`，`network.json` 使用 `"ephemeralLabel":"..."` 可避免
手工 identity bundle；但该模式需要 `KITX_FEATURES=test-support` 且**不可用于 release/发布**。
客户端需用相同 label 的确定性 issuer seed 生成自己的证书（`tests/network_listener.rs` 是示例）。

## 限制

- FFI identityFile 启动时会立即拉取 CAP `/v1/revocations` 并要求成功；后台按 interval 刷新，
  刷新失败/过期时 `IdentityAdapter` fail-closed。test-only ephemeral 未配 URL 才是 local-fresh
  （status 标 `revocations: local-fresh-test`）。
- 没有接 `ResourceBytes` 存储/传输；system.info 可用，camera 的 ResourceRef 下载留 WP3。
- 真机 Android/iOS 仍未构建；本 harness 只验证 Linux x86_64 的 FFI→network 平台路径。