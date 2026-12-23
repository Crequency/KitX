#!/usr/bin/env bash
# KitX WP2 Linux x86_64 FFI LAN harness 构建/运行脚本（需人工提供 identity bundle）。
#
# 不生成/不提交任何身份私钥；network.json 的 identityFile 必须指向 CAP 签发的 bundle。
# 用法：
#   ./harness/run_ffi_lan_harness.sh <create.json|-> <network.json> [seconds]
# 环境变量：
#   KITX_FEATURES  额外的 cargo features（默认空；ephemeral test config 才需要 test-support）
#   KITX_PROFILE   release（默认）或 debug
set -euo pipefail

if [[ $# -lt 2 ]]; then
  echo "usage: $0 <create.json|-> <network.json> [seconds]" >&2
  exit 2
fi

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROFILE="${KITX_PROFILE:-release}"
FEATURES="${KITX_FEATURES:-}"
SECONDS_TO_RUN="${3:-30}"

cd "$ROOT"
TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/target}"
if [[ "$PROFILE" == "release" ]]; then
  if [[ -n "$FEATURES" ]]; then
    cargo build -p kitx-node-ffi --release -j 4 --features "$FEATURES"
  else
    cargo build -p kitx-node-ffi --release -j 4
  fi
  LIB="$TARGET_DIR/release/libkitx_node_ffi.so"
else
  if [[ -n "$FEATURES" ]]; then
    cargo build -p kitx-node-ffi -j 4 --features "$FEATURES"
  else
    cargo build -p kitx-node-ffi -j 4
  fi
  LIB="$TARGET_DIR/debug/libkitx_node_ffi.so"
fi

HARNESS="$HERE/kitx-ffi-lan-node"
cc -O2 -Wall -Wextra -o "$HARNESS" "$HERE/kitx_ffi_lan_node.c" -ldl
exec "$HARNESS" "$LIB" "$1" "$2" "$SECONDS_TO_RUN"
