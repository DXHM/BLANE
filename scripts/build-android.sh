#!/usr/bin/env bash
# Cross-compile libblane_mobile.so for every Android ABI.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

if [[ -z "${ANDROID_NDK_HOME:-}" ]]; then
  echo "ANDROID_NDK_HOME is not set (e.g. \$HOME/android-ndk-r27c)" >&2
  exit 1
fi

JNI_DIR="$ROOT/android/app/src/main/jniLibs"
mkdir -p "$JNI_DIR"

if ! command -v cargo-ndk >/dev/null 2>&1; then
  echo "installing cargo-ndk ..."
  cargo install cargo-ndk --locked
fi

cargo ndk -t arm64-v8a -t armeabi-v7a -t x86_64 \
  -o "$JNI_DIR" \
  build --release -p blane-mobile --features jni

echo
echo "built:"
find "$JNI_DIR" -name 'libblane_mobile.so' -exec ls -lh {} \;
echo
echo "next: open android/ in Android Studio, or ./gradlew :app:assembleDebug"
