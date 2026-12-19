#!/usr/bin/env bash
# Build KitX from a WSL-native source copy with a WSL-native target directory.
#
# Do not run cargo directly against /mnt/* (Windows drive); copy the checkout
# to a Linux-native path with tar first, then build there.
set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)"
REPO_ROOT="$(cd -- "$SCRIPT_DIR/../.." && pwd -P)"
TARGET_TRIPLE=""

usage() {
  cat <<'EOF'
Usage: engineering/ci/wsl-local-build.sh [options]

Copy the KitX checkout to a WSL-native directory and build kitx-cli there.

Options:
  --musl            Build for x86_64-unknown-linux-musl.
  --target <triple> Build for an explicit Rust target triple.
  -h, --help        Show this help.

Environment:
  KITX_SRC              Source checkout (default: repository root).
  KITX_WSL_SRC          WSL-native copy (default: $HOME/kitx-wsl-src).
  KITX_WSL_TARGET_DIR   WSL-native Cargo target directory.
                        Default: $HOME/.cache/kitx-linux-target[-<triple>].
  CARGO_TARGET_DIR      Fallback target dir when KITX_WSL_TARGET_DIR is unset.

For --musl, install the Rust target once first:
  rustup target add x86_64-unknown-linux-musl
EOF
}

while (($# > 0)); do
  case "$1" in
    --musl)
      if [[ -n "$TARGET_TRIPLE" && "$TARGET_TRIPLE" != "x86_64-unknown-linux-musl" ]]; then
        echo "wsl-local-build: --musl conflicts with --target $TARGET_TRIPLE" >&2
        exit 2
      fi
      TARGET_TRIPLE="x86_64-unknown-linux-musl"
      shift
      ;;
    --target)
      if (($# < 2)) || [[ -z "${2:-}" ]]; then
        echo "wsl-local-build: --target requires a Rust target triple" >&2
        exit 2
      fi
      if [[ -n "$TARGET_TRIPLE" && "$TARGET_TRIPLE" != "$2" ]]; then
        echo "wsl-local-build: conflicting target triples: $TARGET_TRIPLE and $2" >&2
        exit 2
      fi
      TARGET_TRIPLE="$2"
      shift 2
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "wsl-local-build: unknown argument: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

SRC="${KITX_SRC:-$REPO_ROOT}"
DST="${KITX_WSL_SRC:-$HOME/kitx-wsl-src}"

if [[ ! -d "$SRC" || ! -f "$SRC/Cargo.toml" ]]; then
  echo "wsl-local-build: source is not a KitX checkout (missing Cargo.toml): $SRC" >&2
  exit 2
fi

mkdir -p -- "$DST"
SRC_REAL="$(cd -- "$SRC" && pwd -P)"
DST_REAL="$(cd -- "$DST" && pwd -P)"
if [[ "$SRC_REAL" == "$DST_REAL" ]]; then
  echo "wsl-local-build: KITX_SRC and KITX_WSL_SRC must be different directories" >&2
  exit 2
fi
case "$DST_REAL/" in
  "$SRC_REAL/"*)
    echo "wsl-local-build: KITX_WSL_SRC must not be inside the source checkout: $DST_REAL" >&2
    exit 2
    ;;
esac

if [[ -n "${KITX_WSL_TARGET_DIR:-}" ]]; then
  TARGET_DIR="$KITX_WSL_TARGET_DIR"
elif [[ -n "${CARGO_TARGET_DIR:-}" ]]; then
  TARGET_DIR="$CARGO_TARGET_DIR"
elif [[ -n "$TARGET_TRIPLE" ]]; then
  TARGET_DIR="$HOME/.cache/kitx-linux-target-${TARGET_TRIPLE}"
else
  TARGET_DIR="$HOME/.cache/kitx-linux-target"
fi
export CARGO_TARGET_DIR="$TARGET_DIR"
export PATH="$HOME/.cargo/bin:$PATH"
mkdir -p -- "$CARGO_TARGET_DIR"

echo "[wsl-local-build] source: $SRC"
echo "[wsl-local-build] WSL-native copy: $DST"
echo "[wsl-local-build] CARGO_TARGET_DIR: $CARGO_TARGET_DIR"
tar -C "$SRC" --exclude=.git --exclude=target --exclude=.cheese -cf - . | tar -C "$DST" -xf -

cd "$DST"
BUILD_ARGS=(build --locked -p kitx-cli --bin kitx -j4)
if [[ -n "$TARGET_TRIPLE" ]]; then
  BUILD_ARGS+=(--target "$TARGET_TRIPLE")
fi
echo "[wsl-local-build] cargo ${BUILD_ARGS[*]}"
nice -n 10 cargo "${BUILD_ARGS[@]}"

if [[ -n "$TARGET_TRIPLE" ]]; then
  BIN="$CARGO_TARGET_DIR/$TARGET_TRIPLE/debug/kitx"
else
  BIN="$CARGO_TARGET_DIR/debug/kitx"
fi
ls -l -- "$BIN"
if command -v file >/dev/null 2>&1; then
  file -- "$BIN"
fi
echo "[wsl-local-build] done: $BIN"
