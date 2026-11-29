# Changelog

## v0.2.0 — 2026-11

Full rewrite. The v0.1 experiment (RSA/OpenSSL + UDP plaintext broadcast +
GTK stub) is gone: it never built without system crypto libraries and could not
run on Android.

### Added

- **Cargo workspace**: `blane-core`, `blane-server`, `blane-client`, `blane-mobile`.
- **Transport encryption**: X25519 handshake, HKDF-SHA256 key schedule,
  ChaCha20-Poly1305 AEAD frames with monotonic nonce counters.
- **Rooms** with membership lists, presence events and per-room history replay.
- **End-to-end encrypted rooms** (`--key`): Argon2id → room key, the relay only
  sees ciphertext.
- **Direct messages** (`/msg @name`).
- **File transfer** with chunked relay, 64 MB cap, SHA-256 verification, progress.
- **LAN discovery** (UDP 14515 probe/answer) and `blane-client discover`.
- **Persistent identities** with short fingerprints shown next to nicknames.
- **Hardening**: name/room/filename sanitising, 600 frames/s flood limit,
  96 KB frame cap, 8 KB handshake line cap, bounded history.
- **Android core** (`blane-mobile`): C ABI + JNI bridge, sample Kotlin app.
- **Docs**: `docs/PROTOCOL.md`, `docs/ARCHITECTURE.md`, `docs/BUILD.md`,
  bilingual READMEs with a recorded demo GIF.
- **CI/CD**: Linux/Windows/Android build matrix, tag-driven GitHub Releases.

### Fixed (found while rebuilding)

- The handshake used to rebuild its `BufReader` after the greeting line, silently
  dropping frames that arrived in the same TCP segment (intermittent
  "client never receives welcome").
- Welcome/member ordering: the presence broadcast could overtake the first frame.
- File size accounting used an approximate base64 length, rejecting the final
  chunk of valid transfers.
- Duplicate nicknames produced a bare disconnect instead of a readable
  `join_denied` error.

### Removed

- GTK GUI stub, `glib-sys`, `gtk`, `rust-crypto`, `ring`, OpenSSL linkage, the
  UDP plaintext chat protocol, and the duplicate `fn main` in `encryption.rs`.
