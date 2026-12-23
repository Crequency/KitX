#!/usr/bin/env python3
"""生成 KitX M2 的 hello-kitx KXP v2 示例包（确定性，单文件脚本）。

输出：
  runtime/packages/examples/hello-kitx-0.2.0-m2/       解包后的可读镜像（与归档逐字节一致）
  runtime/packages/examples/hello-kitx-0.2.0-m2.kxp   确定性 POSIX ustar 归档

这是构建脚本（轻量纯文本计算），不是测试；只使用标准库 json/hashlib/tarfile/io。
摘要公式（M2 临时解释，见 runtime/packages/README.md）：
  packageDigest = sha256(KCJ({schema, format, package, compatibility}))
  digest        = sha256(KCJ(manifest 去掉顶层 digest))
KCJ = RFC 8785 (JCS)：Python 的 json.dumps(sort_keys=True, separators=(",", ":"), ensure_ascii=False)
在本示例（键全为 ASCII、无浮点、无控制字符）上与 sdk/rust 的 kcj 输出一致。
"""

from __future__ import annotations

import hashlib
import io
import json
import tarfile
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
OUT_DIR = REPO / "runtime" / "packages" / "examples" / "hello-kitx-0.2.0-m2"
OUT_ARCHIVE = REPO / "runtime" / "packages" / "examples" / "hello-kitx-0.2.0-m2.kxp"

GREET_CONTRACT_DIGEST = "sha256:9ce5af44123010a52228c7ec0d94ec74e918ebaea501be4a930d8eec2cce8f81"
PACKAGE_ID = "kitx.example.hello-kitx"
PROVIDER_ID = "kitx.example.hello-kitx"
PROVIDER_VERSION = "0.2.0-m2"
PACKAGE_VERSION = "0.2.0-m2"
PROVIDER_MANIFEST_PATH = f"providers/{PROVIDER_ID}/{PROVIDER_VERSION}/provider-manifest.json"
PROVIDER_README_PATH = f"providers/{PROVIDER_ID}/{PROVIDER_VERSION}/README.md"

PROVIDER_README = """# kitx.example.hello-kitx · 0.2.0-m2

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
"""

def kcj(value) -> str:
    return json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":"))

def digest_of(value) -> str:
    return "sha256:" + hashlib.sha256(kcj(value).encode("utf-8")).hexdigest()

def document_digest(value) -> str:
    stripped = dict(value)
    stripped.pop("digest", None)
    return digest_of(stripped)

def identity_digest(value) -> str:
    projection = {key: value[key] for key in ("schema", "format", "package", "compatibility")}
    return digest_of(projection)

def pretty(value) -> bytes:
    return (json.dumps(value, ensure_ascii=False, indent=2) + "\n").encode("utf-8")

def provider_manifest(package_digest: str) -> dict:
    return {
        "schema": "kitx.provider-manifest/1",
        "provider": {
            "id": PROVIDER_ID,
            "version": PROVIDER_VERSION,
            "publisher": {"kind": "repository", "id": "crequency/kitx"},
            "distribution": {"kind": "kxp", "packageDigest": package_digest},
        },
        "provides": [
            {
                "capability": "kitx.example.greet",
                "major": 1,
                "minor": 0,
                "contractDigest": GREET_CONTRACT_DIGEST,
            }
        ],
        "requires": {"capabilities": [], "permissions": []},
        "runtime": {
            "kind": "rust-native",
            "entry": "hello_kitx_provider",
            "adapterVersion": "1",
        },
        "platform": {
            "os": ["windows", "linux", "macos"],
            "arch": ["x86_64", "aarch64"],
        },
        "trust": {
            "level": "isolated",
            "justification": "纯计算，不接触宿主文件与网络；进程隔离用于错误隔离与取消",
        },
        "limits": {"maxConcurrency": 4, "memoryMiB": 128},
        "lifecycle": {
            "startMode": "in_process",
            "readyTimeoutMs": 5000,
            "stopTimeoutMs": 2000,
        },
        "flags": {"testOnly": False, "deprecated": False, "experimental": False},
    }

def build_manifest(package_digest: str, files: list[dict]) -> dict:
    manifest = {
        "schema": "kitx.kxp-manifest/2",
        "format": "kitx.package/v2",
        "package": {
            "id": PACKAGE_ID,
            "version": PACKAGE_VERSION,
            "publisher": {"kind": "repository", "id": "crequency/kitx"},
            "releasedAt": "2026-12-18",
            "changelog": "M2 KXP v2 示例包：hello-kitx Provider（kitx.example.greet@1）。",
        },
        "compatibility": {
            "standardVersion": "1.0.0-draft.1",
            "protocol": 1,
            "nodeVersion": ">=0.1.0",
        },
        "providers": [
            {
                "id": PROVIDER_ID,
                "version": PROVIDER_VERSION,
                "manifest": PROVIDER_MANIFEST_PATH,
                "runtime": "rust-native",
                "platform": {
                    "os": ["windows", "linux", "macos"],
                    "arch": ["x86_64", "aarch64"],
                },
                "provides": [
                    {
                        "capability": "kitx.example.greet",
                        "major": 1,
                        "contractDigest": GREET_CONTRACT_DIGEST,
                    }
                ],
            }
        ],
        "permissions": [],
        "files": sorted(files, key=lambda item: item["path"]),
        "signatures": [],
        "packageDigest": package_digest,
    }
    manifest["digest"] = document_digest(manifest)
    return manifest

def file_entry(path: str, data: bytes) -> dict:
    return {
        "path": path,
        "sha256": "sha256:" + hashlib.sha256(data).hexdigest(),
        "size": len(data),
    }

def build_tar(entries: list[tuple[str, bytes]]) -> bytes:
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w", format=tarfile.USTAR_FORMAT) as archive:
        for name, data in entries:
            info = tarfile.TarInfo(name=name)
            info.size = len(data)
            info.mtime = 0
            info.mode = 0o644
            info.type = tarfile.REGTYPE
            info.uid = 0
            info.gid = 0
            info.uname = ""
            info.gname = ""
            archive.addfile(info, io.BytesIO(data))
    return buffer.getvalue()

def main() -> None:
    # 1) identity 投影先算 packageDigest（不含 files/providers/digest），供 provider manifest 引用。
    skeleton = build_manifest("sha256:" + "0" * 64, [])
    package_digest = identity_digest(skeleton)

    # 2) provider manifest（内含 packageDigest）与 README 的字节。
    provider_bytes = pretty(provider_manifest(package_digest))
    readme_bytes = PROVIDER_README.encode("utf-8")
    files = [
        file_entry(PROVIDER_MANIFEST_PATH, provider_bytes),
        file_entry(PROVIDER_README_PATH, readme_bytes),
    ]

    # 3) 完整包 manifest：files 的 sha256/size 已定，digest 覆盖全部字段（除自身）。
    manifest = build_manifest(package_digest, files)
    assert manifest["packageDigest"] == identity_digest(manifest)
    assert manifest["digest"] == document_digest(manifest)
    manifest_bytes = pretty(manifest)

    entries: list[tuple[str, bytes]] = [("manifest.json", manifest_bytes)]
    entries.append((PROVIDER_README_PATH, readme_bytes))
    entries.append((PROVIDER_MANIFEST_PATH, provider_bytes))
    entries.sort(key=lambda item: item[0])
    entries.sort(key=lambda item: 0 if item[0] == "manifest.json" else 1)

    # 4) 落盘解包镜像与确定性 ustar 归档（manifest.json 第一项，其余按路径排序）。
    OUT_DIR.mkdir(parents=True, exist_ok=True)
    for name, data in entries:
        target = OUT_DIR.joinpath(*name.split("/"))
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(data)
    archive_bytes = build_tar(entries)
    OUT_ARCHIVE.write_bytes(archive_bytes)

    print(f"packageId:      {PACKAGE_ID}")
    print(f"version:        {PACKAGE_VERSION}")
    print(f"packageDigest:  {package_digest}")
    print(f"digest:         {manifest['digest']}")
    print(f"archive:        {OUT_ARCHIVE.relative_to(REPO)} ({len(archive_bytes)} bytes)")
    for entry in manifest["files"]:
        print(f"  {entry['path']}  {entry['size']} B  {entry['sha256']}")

if __name__ == "__main__":
    main()
