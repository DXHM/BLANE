# Building BLANE

Requirements in every case: a Rust toolchain (stable, 1.80+). No C compiler,
OpenSSL or GTK is needed — the crypto is pure Rust.

```bash
cargo build --release            # debug-free binaries in target/release/
cargo test                       # 13 tests
```

Artifacts:

| file | what |
|---|---|
| `target/release/blane-server` | relay |
| `target/release/blane-client` | terminal client |
| `target/*/release/libblane_mobile.so` | Android core |

---

## Linux

```bash
sudo apt install build-essential    # only needed for the default linker
cargo build --release
./target/release/blane-server --bind 0.0.0.0:14514
```

Static-ish binary: `RUSTFLAGS="-C target-feature=+crt-static" cargo build --release --target x86_64-unknown-linux-musl`
produces a fully static binary (needs `rustup target add x86_64-unknown-linux-musl`).

## Windows

**Option A — build on Windows (recommended)**

```powershell
rustup default stable-msvc
cargo build --release
```

**Option B — cross-compile from Linux**

```bash
rustup target add x86_64-pc-windows-gnu
# a mingw linker is required, e.g. llvm-mingw:
#   https://github.com/mstorsjo/llvm-mingw/releases
export PATH=/opt/llvm-mingw/bin:$PATH
cargo build --release --target x86_64-pc-windows-gnu
```

If you want a self-contained `.exe` without the mingw runtime DLLs:

```bash
RUSTFLAGS="-C target-feature=+crt-static" \
  cargo build --release --target x86_64-pc-windows-gnu
```

The terminal client uses ANSI colours only when it detects a capable terminal
(Windows Terminal, ANSICON, `TERM_PROGRAM`), so `cmd.exe` output stays readable.

## Android

```bash
# 1. NDK (r27 or newer)
export ANDROID_NDK_HOME=$HOME/android-ndk-r27c

# 2. targets
rustup target add aarch64-linux-android armv7-linux-androideabi x86_64-linux-android

# 3. helper (installs cargo-ndk on first use)
./scripts/build-android.sh
```

Output is copied to `android/app/src/main/jniLibs/{arm64-v8a,armeabi-v7a,x86_64}/libblane_mobile.so`.

Without `cargo-ndk`, the same thing by hand:

```bash
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER=$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/linux-x86_64/bin/aarch64-linux-android24-clang
cargo build --release --target aarch64-linux-android --features jni -p blane-mobile
```

Two build modes:

- `cargo build -p blane-mobile` — plain C ABI (`blane_start`, `blane_poll`, ...),
  usable from C, C++, Swift, Unity, or Python `ctypes`.
- `cargo build -p blane-mobile --features jni` — adds the JNI entry points
  `Java_com_dxhm_blane_Native_*` used by [`android/`](../android/README.md).

## Everything at once

```bash
./scripts/build-all.sh          # linux (native) + windows (mingw, if present) + android (if NDK set)
```

The script is tolerant: missing toolchains are reported and skipped, produced
files are collected in `dist/`.

## CI

`.github/workflows/ci.yml` runs on every push/PR:

- Linux: `cargo fmt --check`, `cargo clippy`, `cargo test`, release build.
- Windows: native MSVC release build.
- Android: three `libblane_mobile.so` targets via NDK.

`.github/workflows/release.yml` runs on tags (`v*`) and attaches the binaries
(`blane-server`, `blane-client`, `.exe` variants, `.so` files) to a GitHub
Release together with the source archive.
