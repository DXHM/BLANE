# Architecture

BLANE is a Cargo workspace with four crates. The split exists so that the
protocol/crypto can be tested in isolation, the relay never has to care about
UI, and the same client core can be shipped as a `.so` to Android.

```
crates/blane-core      no OS dependencies     protocol · crypto · frame · discovery
crates/blane-server    relay binary           hub · session · admin console
crates/blane-client    terminal binary        app · ui
crates/blane-mobile    cdylib + rlib          C ABI · JNI bridge
```

## Threading model

**Relay (`blane-server`)**

```
main thread ── accept loop
   │
   ├─ Spawned per connection: session::run
   │     ├─ server_accept()          handshake, derive session keys
   │     ├─ Hub::register()          nickname/room validation, returns rx
   │     ├─ thread: spawn_writer     drains mpsc::Receiver<Outgoing> → FrameWriter
   │     └─ read loop                FrameReader → dispatch() → Hub
   │
   ├─ thread: discovery responder    UDP 14515, answers "BLANE?"
   └─ thread: admin console          stdin: /who /rooms /motd /kick /stop
```

The hub is a single `Mutex<State>` — deliberately coarse. Every message is a
`ServerMsg` pushed into a per-client `mpsc::Sender<Outgoing>`; the writer thread
is the only thing that touches the socket after the handshake, so a slow client
can never block the relay's broadcast path (its queue grows instead).

**Client (`blane-client`)**

```
main thread        stdin REPL → handle_command / send_room_text
reader thread      FrameReader → render() → prints to stdout
```

`Shared` state (`room`, `me`, room keys, transfers) is behind a `Mutex`; the
reader thread owns the writer lock only while sending.

**Mobile (`blane-mobile`)** — an `Arc<Engine>` (raw pointer passed across the C
boundary), a writer mutex, an event queue (`VecDeque<String>` of JSON arrays) and
a reader thread holding an `Arc` clone, so `blane_stop()` can shut the socket
down and join without use-after-free.

## Data structures (relay)

`Hub` holds `State { clients, rooms, transfers }`:

- `ClientHandle` — id, name, fingerprint, addr, joined_at, `tx` (mpsc sender),
  `ctrl: Arc<TcpStream>` (used to shut the socket down on kick).
- `Room` — `members: HashSet<u64>`, `topic`, `history: VecDeque<HistoryItem>`
  (bounded by `--history`, default 50; replayed on join).
- `Transfer` — owner, size, bytes received, name, sha256, room/target.

Room membership is a set of client ids, not names, so a rename does not break
routing. History is per room and survives the members that created it, until the
room empties and the room entry is dropped.

## Crypto layering

| Layer | Primitive | Key source | Visible to relay |
|---|---|---|---|
| Transport | ChaCha20-Poly1305, 12-byte nonce | HKDF(X25519 shared, both nonces) | ✗ (it terminates it) |
| Room E2EE | ChaCha20-Poly1305 | Argon2id(passphrase, salt from room name) | ✗ |
| Identity | X25519 static key | Random / persisted file | public key + fingerprint |
| Integrity | SHA-256 | per file | digest only |

The relay authenticates the *connection* (each peer holds a key) but not the
*nickname*: names are unique per relay at join time, and the fingerprint next to
each name is what clients should compare out of band.

## Failure modes we handle

- Handshake line missing `BLNE-HELLO ` → `BLNE-ERROR` and close (this is also
  why pointing a browser at the relay produces a clean error, not a hang).
- Duplicate nickname → `join_denied` **after** the handshake, so the client can
  show the reason instead of a bare disconnect.
- Frame counter mismatch / tampered frame → `open()` fails, connection drops.
- File chunk larger than declared size → transfer aborted with a protocol error.
- Client that stops reading → its queue grows, other clients are unaffected,
  and the writer thread exits when the socket dies.
- Flood → per-connection token window, 600 frames/s.

## Testing strategy

- `blane-core` unit tests: key agreement symmetry, room key determinism,
  E2EE round-trip + tamper detection, fingerprint stability, JSON shape of
  messages, frame round-trip over a loopback socket, discovery probe/answer.
- `blane-server` integration tests: spawn a real relay on an ephemeral port and
  drive two real encrypted clients through the public API — chat, E2EE, DM,
  file transfer, room switching, duplicate nickname rejection.

There is no mock socket layer: the tests exercise the same code paths as
production, which is how the buffered-handshake bug (`BufReader` dropped
post-handshake frames) was caught.
