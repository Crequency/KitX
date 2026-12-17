# kitx.example.hello-kitx · 0.2.0-m2

这是 KXP v2 示例包 `hello-kitx-0.2.0-m2.kxp` 的 Provider 组件说明。

- Provider: `kitx.example.hello-kitx` @ `0.2.0-m2`
- Capability: `kitx.example.greet@1`
- Contract digest: `sha256:9ce5af44123010a52228c7ec0d94ec74e918ebaea501be4a930d8eec2cce8f81`
- Runtime: `rust-native`，entry `hello_kitx_provider`，adapterVersion `1`
- Trust: `isolated`（声明值；M2 的进程内示例实现由宿主编译期绑定）

## 与 Node 的绑定

M2 的 KXP 安装器只做校验与落地，不做动态库加载。`runtime.kind=rust-native` 的
`entry=hello_kitx_provider` 指向宿主已编译的 hello-kitx Provider 实现
（仓库 `examples/hello-kitx/provider`，契约在
`standard/samples/contracts/kitx.example.greet@1.contract.json`）。
宿主读取本 manifest 后，把声明的 `kitx.example.greet@1` 绑定到该实现即可。

## 摘要

包根 `manifest.json` 不在本包的文件表 files[] 内：它由包清单顶层 `digest` 绑定。
本文件与 `provider-manifest.json` 的 SHA-256 和大小见包根 manifest.json 的 files[]。
该示例包未带发布者签名（signature.status=absent，verified=false）。
