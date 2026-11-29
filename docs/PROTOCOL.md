# BLANE wire protocol (v1)

Everything BLANE puts on the wire is JSON — first a plaintext handshake, then
JSON sealed inside authenticated-encryption frames. One TCP connection carries
one client. The protocol version is `1` (`PROTOCOL_VERSION` in `blane-core`).

Default ports: **TCP 14514** for the relay, **UDP 14515** for discovery.

---

## 1. TCP handshake

### Client → relay

```
BLNE-HELLO {"t":"hello","version":1,"name":"alice","room":"lobby","pk":"<b64 32B X25519 pub>","nonce":"<b64 16B>"}\n
```

`BLNE-HELLO ` must be the very first bytes. The line is capped at **8 KB**.

### Relay → client (accept)

```
BLNE-WELCOME {"t":"welcome","version":1,"pk":"<b64>","nonce":"<b64>","server_name":"BLANE Relay","motd":"...","ts":1764400000}\n
```

### Relay → client (reject)

```
BLNE-ERROR join_denied: nickname `alice` is taken\n
```

The relay closes the socket right after writing the error. Typical reasons:
nickname already in use, invalid nickname, relay full, version mismatch.

### Key schedule

```
shared   = X25519(client_secret, server_public)
salt     = client_nonce (16B) || server_nonce (16B)
prk      = HKDF-SHA256(salt = salt, ikm = shared, info = "BLANE/v1/session", 64 bytes)
client→server key = prk[0..32]      (client sends with it, relay receives)
server→client key = prk[32..64]     (relay sends with it, client receives)
```

### Frame layer (everything after the handshake)

```
+--------+-------------------+---------------------------+
| "BLNE" | length (u32 BE)   | ChaCha20-Poly1305 cipher  |
| 4 B    | ciphertext length | length = plaintext + 16   |
+--------+-------------------+---------------------------+
```

* Nonce = `12 bytes`, of which the **last 8 bytes are a big-endian frame
  counter** starting at 0 and increasing by one per frame in each direction.
* Both directions keep their own counter, so a reflected frame fails to decrypt.
* `MAX_FRAME = 96 KB`. A frame with `length < 16` or `> MAX_FRAME` is a protocol
  error and the connection is dropped.
* Plaintext is UTF-8 JSON — one message per frame.

---

## 2. Messages (inside frames)

All messages have a `t` tag. Field names below are exactly what is serialised
(`#[serde(tag = "t", rename_all = "snake_case")]`).

### 2.1 Client → relay (`ClientMsg`)

| `t` | fields | notes |
|---|---|---|
| `text` | `room?`, `to?`, `text?`, `enc?`, `ts`, `mid` | Room message (`room` set) or DM (`to` set). `text` and `enc` are mutually exclusive: E2EE rooms send only `enc`. |
| `join` | `room` | Join or create a room |
| `part` | `room` | Leave a room |
| `who` | `room?` | Member list for one room (or all rooms) |
| `rooms` | – | Room list with member counts |
| `nick` | `name` | Rename (2–20 chars, no whitespace/@/#/:/) |
| `typing` | `room?` | Typing hint, throttled client-side |
| `ping` | `ts` | Round-trip probe, echoed back in `pong` |
| `file_offer` | `id`, `name`, `size`, `sha256`, `room?`, `to?` | Announce a file (`size ≤ 64 MB`) |
| `file_chunk` | `id`, `seq`, `data` | base64 raw bytes, ≤ 48 KB raw per chunk |
| `file_end` | `id` | Sender finished; relay verifies the size it counted |
| `file_cancel` | `id` | Abort a transfer |

Example (encrypted room message):

```json
{"t":"text","room":"lobby","enc":"<b64 nonce||ciphertext>","ts":1764400001,"mid":"a1b2c3"}
```

### 2.2 Relay → client (`ServerMsg`)

| `t` | fields | notes |
|---|---|---|
| `welcome` | `name`, `fingerprint`, `room`, `motd`, `room_list` | First frame after the handshake |
| `text` | `room`, `from`, `text?`, `enc?`, `ts`, `mid`, `direct` | Broadcast (`direct = false`) or DM |
| `joined` | `room`, `members` | You joined a room |
| `parted` | `room` | You left a room |
| `members` | `room`, `members[]` | Each member: `name`, `fingerprint`, `addr`, `joined_at` |
| `rooms` | `rooms[]` | Each room: `name`, `members`, optional `topic` |
| `presence` | `room`, `name`, `event` | `event` is `join` or `leave` |
| `typing` | `room`, `from` | |
| `pong` | `ts`, `server_ts` | Echoes the client `ts` |
| `notice` | `text` | Server-side announcement (motd change, etc.) |
| `error` | `code`, `message` | e.g. `join_denied`, `bad_request` |
| `file_offer` | `id`, `name`, `size`, `sha256`, `from`, `room?`, `direct` | |
| `file_chunk` | `id`, `seq`, `data`, `from`, `room?` | Relay forwards chunks untouched |
| `file_end` | `id`, `sha256`, `from`, `room?` | Announces the digest for verification |
| `file_cancel` | `id`, `from`, `room?` | |

Ordering guarantee: the relay sends `welcome` **before** any `presence`/`members`
frame, so a client always knows who it is before seeing who else is around.

---

## 3. Room end-to-end encryption (optional, second layer)

Both the transcript session and the room layer are independent; E2EE protects the
message *content* from the relay itself.

```
salt       = SHA-256("BLANE/v1/room/" || room_name)[0..16]
room_key   = Argon2id(passphrase, salt, 32 bytes)
nonce      = 12 random bytes (fresh per message)
ciphertext = ChaCha20-Poly1305(room_key, nonce, plaintext JSON body)
enc field  = base64(nonce || ciphertext)
```

The `enc` blob travels inside the normal AEAD frame, so a room message is
double-encrypted on the wire. A client without the passphrase shows
`[encrypted message, passphrase missing]`; a wrong passphrase shows
`[cannot decrypt: passphrase mismatch]`.

---

## 4. Discovery (UDP 14515)

Probe (client → broadcast):

```
BLANE?
```

Answer (relay → unicast reply):

```json
{"t":"announce","name":"BLANE Relay","port":14514,"rooms":["lobby","team"],"clients":3}
```

The relay binds `0.0.0.0:14515`, has a 500 ms read timeout, and answers every
probe with a fresh snapshot (`DiscoveryState`). The client sends three probes
over `--timeout` seconds, deduplicates by IP and sorts the results.

`blane-client discover --port 14515 --timeout 2` prints them as a table.

---

## 5. Error handling

- Bad magic, bad length, tag mismatch, or invalid base64 → the connection is
  closed; the client prints a one-line error and exits.
- Flood control: **600 frames/second** per connection; beyond that the relay
  drops the client with `join_denied`/`flood`.
- File transfers are per-sender: the relay counts decoded bytes and refuses
  chunks that would exceed the announced `size` (`transfer exceeded declared size`).

## 6. Compatibility

`PROTOCOL_VERSION = 1`. A client and relay must agree on it; the relay rejects
other versions in the `BLNE-ERROR` line. Adding optional JSON fields is safe
(`#[serde(default)]`), adding new `t` tags is safe (unknown tags are ignored by
older peers — forward compatibility is not enforced beyond that).
