# BLANE — Encrypted LAN Chat in Pure Rust

**English** | [中文](/README_CN.md)

[![License: GPL v3+](https://img.shields.io/badge/license-GPL--3.0--or--later-blue.svg)](/LICENSE.txt)
[![Rust](https://img.shields.io/badge/rust-1.80%2B-orange.svg)](https://www.rust-lang.org)
[![Platforms](https://img.shields.io/badge/platforms-Linux%20%7C%20Windows%20%7C%20Android-green.svg)](#platforms)
[![CI](https://github.com/DXHM/BLANE/actions/workflows/ci.yml/badge.svg)](https://github.com/DXHM/BLANE/actions/workflows/ci.yml)
[![Tests](https://img.shields.io/badge/tests-13%20passing-brightgreen.svg)](#testing)

A tiny relay + terminal client for chatting, direct messaging and sharing files
inside a LAN — with **X25519 handshakes**, **ChaCha20-Poly1305 transport
encryption** and **optional end-to-end encrypted rooms**. No OpenSSL, no GTK,
no system dependencies: one binary per platform.

![BLANE demo](docs/images/blane-demo.gif)

*Two clients on one relay: E2EE room messages, a 280 KB file transfer with
SHA-256 verification, room switching and pings — rendered from a real recorded
session (`docs/images/demo-chat.png`, `docs/images/demo-server.png`).*

---

## Why this exists

This project started right after a CTF offline competition (🚄⛰💧☔). The venue
had no internet, the schedule was tight, and a team spread across a hall had no
sane way to exchange hints, payloads and files: USB sticks, shouting and ad-hoc
hotspots. BLANE is the answer we wanted that day — bring up one relay, everyone
joins from the terminal, everything on the wire is encrypted.

The first version (v0.1) was a half-working experiment: RSA via OpenSSL, UDP
plaintext broadcast, a GTK stub that never compiled, and a protocol that only
carried raw strings. **v0.2 is a full rewrite** — described below.

## Features

| | |
|---|---|
| **Transport security** | X25519 ECDH handshake, HKDF-SHA256 key schedule, ChaCha20-Poly1305 AEAD frames, per-direction keys, monotonic nonce counters, replay-safe |
| **Rooms** | `#lobby` by default, join/part any room, member list, per-room message history replayed on join |
| **End-to-end encryption** | `--key <passphrase>` derives a room key with Argon2id; the relay only ever sees `[encrypted]` blobs |
| **Direct messages** | `/msg @name text`, routed by the relay, works across rooms |
| **File transfer** | `/file <path>` with chunked relay, 64 MB cap, SHA-256 verification on both ends, progress output |
| **Discovery** | UDP broadcast probe (`blane-client discover`) so you don't have to remember IPs |
| **Identity** | X25519 keypair persisted locally, short fingerprint (`9e48-0857`) shown next to every nickname |
| **Hardening** | nickname/room/filename sanitising, 600 frames/s flood limit, 96 KB frame cap, 8 KB handshake line cap, bounded history |
| **Mobile core** | `blane-mobile` exposes a C ABI **and** a JNI bridge (`libblane_mobile.so`) ready for an Android app |
| **Cross-platform** | Linux, Windows and Android builds from one workspace, no C toolchain needed for the crypto |

## Architecture

```
┌────────────┐   TCP 14514 (AEAD frames)   ┌────────────┐
│ blane-     │◄───────────────────────────►│ blane-     │
│ client     │                             │ server     │
└────────────┘                             └────────────┘
      ▲                                      ▲      ▲
      │ UDP 14515 discovery probe            │      │
      └──────────────────────────────────────┘      │
                                                    │
┌────────────┐   C ABI / JNI                       │
│ Android    │◄─────────────────────────────────────┘
│ (Kotlin)   │        libblane_mobile.so
└────────────┘
```

- `blane-core` — protocol types, crypto, framing, discovery. No OS-specific code.
- `blane-server` — the relay: rooms, presence, history, file forwarding, admin console.
- `blane-client` — the interactive terminal client (`chat`, `discover`, `keygen`).
- `blane-mobile` — the same client core as a shared library for Android.

Details: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) · Wire format:
[docs/PROTOCOL.md](docs/PROTOCOL.md) · Build recipes: [docs/BUILD.md](docs/BUILD.md).

## Quick start

```bash
git clone https://github.com/DXHM/BLANE.git
cd BLANE
cargo build --release
```

Start a relay (on the machine that will host the LAN party):

```bash
./target/release/blane-server --bind 0.0.0.0:14514 --name "BLANE Relay" \
    --motd "CTF 现场专用 · 端到端加密房间" --history 50
```

Join from any machine in the same LAN:

```bash
./target/release/blane-client --server 192.168.1.10:14514 --name alice --room lobby
```

Want the room to be end-to-end encrypted? Give everyone the same passphrase:

```bash
./target/release/blane-client --server 192.168.1.10:14514 --name alice --key 'flag{lan_party}'
```

The relay's console then shows `[chat] #lobby alice: [encrypted]` — it cannot read
the message, the passphrase never leaves the clients.

Can't remember the relay IP?

```bash
./target/release/blane-client discover --timeout 2
```

## Client commands

```
/help                 show help
/who                  members of the current room
/rooms                rooms available on the relay
/join #room           join another room
/part                 leave the current room
/msg @name text       direct message to one peer
/file <path>          send a file to the current room
/nick <name>          change nickname
/key <pass>           set room passphrase (E2EE)
/me <action>          emote
/ping                 round-trip check to the relay
/clear                clear the screen
/quit                 leave the relay
```

Files land in `--downloads` (default `blane_downloads/`), prefixed with the
sender's short id and verified against the SHA-256 the sender announced; a
mismatch is reported instead of silently accepting a corrupted file.

## Server console

```
/who              connected clients
/rooms            rooms and their member counts
/motd <text>      change the message of the day
/kick <name>      disconnect a client
/stop             shut the relay down
```

Useful flags: `--bind <addr>`, `--max-clients <n>`, `--history <n>`,
`--discovery-port <n>`, `--no-discovery`, `--identity <path>`, `--quiet`.

## Security model

- **Handshake** — plaintext `BLNE-HELLO` line carrying the client's X25519 public key
  and a random nonce; the relay answers with `BLNE-WELCOME` plus its own key and nonce.
- **Session keys** — `HKDF-SHA256(X25519(shared), salt = client_nonce ‖ server_nonce,
  info = "BLANE/v1/session")`, split into independent send/receive keys.
- **Frames** — `[magic "BLNE"][u32 BE length][AEAD ciphertext]`, 12-byte nonce with a
  monotonic counter, so replayed or reordered frames fail to decrypt.
- **Room E2EE** — Argon2id(passphrase, salt = SHA-256("BLANE/v1/room/<name>")) →
  ChaCha20-Poly1305 key; message bodies are `base64(nonce ‖ ciphertext)` and the
  relay only forwards the blob.
- **Identities** — X25519 keys are persisted on disk and advertised as a 4-byte
  fingerprint so peers can spot a swapped key.

What this is **not**: BLANE is not a Tor replacement, there is no forward secrecy
across restarts, no key transparency, and a malicious relay can still drop or
reorder traffic (it just cannot read E2EE rooms). Treat the passphrase as a shared
secret and rotate it per event.

## Platforms

| Target | Artifact | How |
|---|---|---|
| Linux x86_64 | `blane-server`, `blane-client` (ELF) | `cargo build --release` |
| Windows x86_64 | `blane-server.exe`, `blane-client.exe` | `rustup target add x86_64-pc-windows-gnu` + llvm-mingw, or native MSVC |
| Android arm64 / armv7 / x86_64 | `libblane_mobile.so` | Android NDK + `cargo-ndk` |
| Any | library | `blane-mobile` C ABI / JNI |

Prebuilt binaries for every tag live in the
[Releases](https://github.com/DXHM/BLANE/releases) page —
[v0.2.0](https://github.com/DXHM/BLANE/releases/tag/v0.2.0) ships Linux, Windows
and Android artifacts. CI
(`.github/workflows/ci.yml`) cross-checks Linux, Windows and Android on every
push; `release.yml` attaches the artifacts to a GitHub Release.

## Testing

```bash
cargo test          # 11 unit tests (core) + 2 end-to-end relay tests
```

The end-to-end tests spin up a real relay on `127.0.0.1`, connect two encrypted
clients and assert: welcome/join ordering, room broadcast, E2EE decryption,
direct messages, a 50 KB file in three chunks with SHA-256 verification, and that
a duplicate nickname is refused with `join_denied`.

## Android

`crates/blane-mobile` builds a `cdylib` with a plain C ABI
(`blane_start`, `blane_poll`, `blane_send`, `blane_command`, `blane_stop`, ...)
and, with `--features jni`, the `Java_com_dxhm_blane_Native_*` bridge used by the
sample app in [`android/`](android/README.md). Events arrive as JSON strings:

```json
[{"type":"message","room":"lobby","from":"alice","text":"hi","ts":1764...}]
```

## Project layout

```
crates/blane-core      protocol · crypto · framing · discovery  (11 tests)
crates/blane-server    relay, rooms, history, admin console     (2 e2e tests)
crates/blane-client    terminal client (chat / discover / keygen)
crates/blane-mobile    C ABI + JNI bridge for Android
android/               sample Kotlin app (Gradle + jniLibs)
docs/                  protocol, architecture, build docs, screenshots
scripts/               build helpers (all targets / android)
```

## Contributing

Issues and PRs are welcome — especially protocol reviews, Android UI work and
fuzzing of the frame layer. Please run `cargo fmt`, `cargo clippy` and
`cargo test` before opening a PR.

[<img alt="DXHM" src="https://avatars.githubusercontent.com/u/69539047?v=4" width="90">](https://github.com/dxhm)

## License

[![GPLv3+](https://www.gnu.org/graphics/gplv3-or-later.png)](https://www.gnu.org/licenses/gpl-3.0.txt)

GPL-3.0-or-later. See [LICENSE.txt](/LICENSE.txt).

## Buy me a coffee ☕

<img src="https://raw.githubusercontent.com/DXHM/DXHM/main/tipcode.jpg" title="tipcode" height="50%" width="50%">

## Star History

[![Star History Chart](https://api.star-history.com/svg?repos=DXHM/BLANE&type=Date)](https://star-history.com/#DXHM/BLANE&Date)
