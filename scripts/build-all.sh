#!/usr/bin/env bash
# Build every platform we can on this machine and collect artifacts in dist/.
set -uo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
DIST="$ROOT/dist"
mkdir -p "$DIST"

VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
echo "BLANE $VERSION — building all targets"
echo

have() { command -v "$1" >/dev/null 2>&1; }

# ---------------------------------------------------------------- linux
echo "== linux x86_64"
if cargo build --release; then
  cp target/release/blane-server "$DIST/blane-server-linux-x86_64"
  cp target/release/blane-client "$DIST/blane-client-linux-x86_64"
  echo "  ok"
else
  echo "  failed"
fi
echo

# --------------------------------------------------------------- windows
echo "== windows x86_64 (gnu)"
if rustup target list --installed | grep -q x86_64-pc-windows-gnu; then
  RUSTFLAGS="-C target-feature=+crt-static" \
    cargo build --release --target x86_64-pc-windows-gnu && {
    cp target/x86_64-pc-windows-gnu/release/blane-server.exe "$DIST/blane-server-windows-x86_64.exe"
    cp target/x86_64-pc-windows-gnu/release/blane-client.exe "$DIST/blane-client-windows-x86_64.exe"
    echo "  ok"
  } || echo "  failed (a mingw linker must be on PATH)"
else
  echo "  skipped (rustup target add x86_64-pc-windows-gnu)"
fi
echo

# --------------------------------------------------------------- android
echo "== android"
if [[ -n "${ANDROID_NDK_HOME:-}" ]] && rustup target list --installed | grep -q aarch64-linux-android; then
  ./scripts/build-android.sh || echo "  failed"
  for abi in arm64-v8a armeabi-v7a x86_64; do
    src="android/app/src/main/jniLibs/$abi/libblane_mobile.so"
    [[ -f "$src" ]] && cp "$src" "$DIST/libblane_mobile-$abi.so"
  done
else
  echo "  skipped (set ANDROID_NDK_HOME and rustup target add aarch64-linux-android ...)"
fi
echo

echo "artifacts:"
ls -lh "$DIST" | tail -n +2
