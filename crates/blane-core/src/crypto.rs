//! Session crypto for BLANE.
//!
//! Design (also documented in `docs/PROTOCOL.md`):
//!
//! 1. Both sides own a long-term **X25519** static key pair (the node identity).
//! 2. On connect they exchange public keys plus a 16-byte random nonce each.
//! 3. `HKDF-SHA256(shared_secret, salt = c_nonce || s_nonce)` derives two
//!    32-byte keys, one per direction, so client and server never reuse a key.
//! 4. Every frame is sealed with **ChaCha20-Poly1305** and a 96-bit nonce whose
//!    last 64 bits are a monotonically increasing counter.
//!
//! Room level end-to-end encryption is a second, independent layer: a
//! passphrase is stretched with **Argon2id** into a room key that only clients
//! know, so the relay cannot read room messages even though it terminates the
//! transport session.

use argon2::Argon2;
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use chacha20poly1305::aead::Aead;
use chacha20poly1305::{ChaCha20Poly1305, Key, KeyInit, Nonce};
use hkdf::Hkdf;
use rand::rngs::OsRng;
use rand::RngCore;
use sha2::{Digest, Sha256};
use x25519_dalek::{PublicKey, StaticSecret};

use crate::{Error, Result};

const SESSION_INFO: &[u8] = b"BLANE/v1/session";
const ROOM_SALT_PREFIX: &str = "BLANE/v1/room/";

/// A node identity: an X25519 static key pair.
#[derive(Clone)]
pub struct Identity {
    secret: StaticSecret,
}

impl Identity {
    /// Generate a fresh random identity.
    pub fn generate() -> Self {
        let mut bytes = [0u8; 32];
        OsRng.fill_bytes(&mut bytes);
        Self {
            secret: StaticSecret::from(bytes),
        }
    }

    /// Rebuild an identity from its base64 secret (e.g. a saved profile).
    pub fn from_secret_base64(secret: &str) -> Result<Self> {
        let raw = B64
            .decode(secret.trim())
            .map_err(|e| Error::Encoding(format!("identity secret: {e}")))?;
        if raw.len() != 32 {
            return Err(Error::Encoding("identity secret must be 32 bytes".into()));
        }
        let mut bytes = [0u8; 32];
        bytes.copy_from_slice(&raw);
        Ok(Self {
            secret: StaticSecret::from(bytes),
        })
    }

    pub fn secret_base64(&self) -> String {
        B64.encode(self.secret.to_bytes())
    }

    pub fn public(&self) -> PublicKey {
        PublicKey::from(&self.secret)
    }

    pub fn public_base64(&self) -> String {
        B64.encode(self.public().to_bytes())
    }

    /// Short human readable fingerprint, e.g. `3f8a-c17b`, used in logs.
    pub fn fingerprint(&self) -> String {
        fingerprint_of(self.public().as_bytes())
    }

    /// Crate-internal access to the raw secret for the handshake.
    pub(crate) fn secret_bytes(&self) -> [u8; 32] {
        self.secret.to_bytes()
    }
}

/// Short fingerprint of a raw public key.
pub fn fingerprint_of(public_key: &[u8]) -> String {
    let digest = Sha256::digest(public_key);
    format!(
        "{:02x}{:02x}-{:02x}{:02x}",
        digest[0], digest[1], digest[2], digest[3]
    )
}

/// Per-connection directional keys.
#[derive(Clone)]
pub struct SessionKeys {
    c2s: [u8; 32],
    s2c: [u8; 32],
}

impl SessionKeys {
    /// Run the ECDH + HKDF step. Both peers call this with the same nonces, so
    /// the resulting key material is byte-identical on both sides.
    pub fn derive(
        local_secret: &StaticSecret,
        peer_public: &PublicKey,
        client_nonce: &[u8; 16],
        server_nonce: &[u8; 16],
    ) -> Result<Self> {
        let shared = local_secret.diffie_hellman(peer_public);
        if !shared.was_contributory() {
            return Err(Error::crypto("peer sent a low-order public key"));
        }

        let mut salt = [0u8; 32];
        salt[..16].copy_from_slice(client_nonce);
        salt[16..].copy_from_slice(server_nonce);

        let hk = Hkdf::<Sha256>::new(Some(&salt), shared.as_bytes());
        let mut okm = [0u8; 64];
        hk.expand(SESSION_INFO, &mut okm)
            .map_err(|_| Error::crypto("hkdf expand failed"))?;

        let mut c2s = [0u8; 32];
        let mut s2c = [0u8; 32];
        c2s.copy_from_slice(&okm[..32]);
        s2c.copy_from_slice(&okm[32..]);
        Ok(Self { c2s, s2c })
    }

    /// Key this side uses to encrypt, based on its role.
    pub fn send_key(&self, is_client: bool) -> [u8; 32] {
        if is_client {
            self.c2s
        } else {
            self.s2c
        }
    }

    /// Key this side uses to decrypt.
    pub fn recv_key(&self, is_client: bool) -> [u8; 32] {
        if is_client {
            self.s2c
        } else {
            self.c2s
        }
    }
}

fn nonce_from(counter: u64) -> Nonce {
    let mut bytes = [0u8; 12];
    bytes[4..].copy_from_slice(&counter.to_be_bytes());
    Nonce::from(bytes)
}

fn cipher(key: &[u8; 32]) -> Result<ChaCha20Poly1305> {
    let key = Key::from_slice(key);
    ChaCha20Poly1305::new_from_slice(key.as_slice())
        .map_err(|_| Error::crypto("invalid session key"))
}

/// Encrypt one frame body.
pub fn seal(key: &[u8; 32], counter: u64, plaintext: &[u8]) -> Result<Vec<u8>> {
    cipher(key)?
        .encrypt(&nonce_from(counter), plaintext)
        .map_err(|_| Error::crypto("frame encryption failed"))
}

/// Decrypt one frame body. Fails on tampering (Poly1305 tag mismatch).
pub fn open(key: &[u8; 32], counter: u64, ciphertext: &[u8]) -> Result<Vec<u8>> {
    cipher(key)?
        .decrypt(&nonce_from(counter), ciphertext)
        .map_err(|_| Error::crypto("frame authentication failed"))
}

/// Stretch a room passphrase into a 32-byte room key (Argon2id).
pub fn room_key(passphrase: &str, room: &str) -> Result<[u8; 32]> {
    let mut salt = [0u8; 16];
    let digest = Sha256::digest(format!("{ROOM_SALT_PREFIX}{room}").as_bytes());
    salt.copy_from_slice(&digest[..16]);

    let mut key = [0u8; 32];
    Argon2::default()
        .hash_password_into(passphrase.as_bytes(), &salt, &mut key)
        .map_err(|e| Error::crypto(format!("room key derivation failed: {e}")))?;
    Ok(key)
}

/// SHA-256 rendered as lowercase hex, used for file integrity checks.
pub fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut out = String::with_capacity(64);
    for byte in digest.iter() {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// Encrypt a room message with the room key.
///
/// The 96-bit nonce is generated per message and prepended to the ciphertext,
/// so the blob on the wire is `base64(nonce || ciphertext || tag)`.
pub fn encrypt_room_message(room_key: &[u8; 32], plaintext: &str) -> Result<String> {
    let mut nonce_bytes = [0u8; 12];
    OsRng.fill_bytes(&mut nonce_bytes);
    let nonce = Nonce::from(nonce_bytes);
    let ciphertext = cipher(room_key)?
        .encrypt(&nonce, plaintext.as_bytes())
        .map_err(|_| Error::crypto("room encryption failed"))?;

    let mut wire = Vec::with_capacity(12 + ciphertext.len());
    wire.extend_from_slice(&nonce_bytes);
    wire.extend_from_slice(&ciphertext);
    Ok(B64.encode(wire))
}

/// Decrypt a room message blob produced by [`encrypt_room_message`].
pub fn decrypt_room_message(room_key: &[u8; 32], blob: &str) -> Result<String> {
    let raw = B64
        .decode(blob.trim())
        .map_err(|e| Error::Encoding(format!("room blob: {e}")))?;
    if raw.len() < 12 + 16 {
        return Err(Error::Encoding("room blob is truncated".into()));
    }
    let (nonce_bytes, ciphertext) = raw.split_at(12);
    let mut nonce_arr = [0u8; 12];
    nonce_arr.copy_from_slice(nonce_bytes);

    let plaintext = cipher(room_key)?
        .decrypt(&Nonce::from(nonce_arr), ciphertext)
        .map_err(|_| Error::crypto("room message authentication failed"))?;
    String::from_utf8(plaintext).map_err(|e| Error::Encoding(format!("room text: {e}")))
}

fn random_bytes_16() -> [u8; 16] {
    let mut bytes = [0u8; 16];
    OsRng.fill_bytes(&mut bytes);
    bytes
}

/// Random 16-byte nonce, base64 encoded, as used in the handshake.
pub fn random_nonce_base64() -> String {
    B64.encode(random_bytes_16())
}

/// Decode a 16-byte handshake nonce.
pub fn decode_nonce_base64(value: &str) -> Result<[u8; 16]> {
    let raw = B64
        .decode(value.trim())
        .map_err(|e| Error::Encoding(format!("nonce: {e}")))?;
    if raw.len() != 16 {
        return Err(Error::Encoding("nonce must be 16 bytes".into()));
    }
    let mut out = [0u8; 16];
    out.copy_from_slice(&raw);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handshake_both_sides_agree() {
        let a = Identity::generate();
        let b = Identity::generate();
        let cn = random_nonce_base64();
        let sn = random_nonce_base64();
        let keys_client = SessionKeys::derive(
            &a.secret,
            &b.public(),
            &decode_nonce_base64(&cn).unwrap(),
            &decode_nonce_base64(&sn).unwrap(),
        )
        .unwrap();
        let keys_server = SessionKeys::derive(
            &b.secret,
            &a.public(),
            &decode_nonce_base64(&cn).unwrap(),
            &decode_nonce_base64(&sn).unwrap(),
        )
        .unwrap();

        assert_eq!(keys_client.send_key(true), keys_server.recv_key(false));
        assert_eq!(keys_client.recv_key(true), keys_server.send_key(false));
        assert_ne!(keys_client.send_key(true), keys_client.recv_key(true));
    }

    #[test]
    fn frame_roundtrip_and_tamper_detection() {
        let key = [7u8; 32];
        let sealed = seal(&key, 42, b"hello lan").unwrap();
        assert_eq!(open(&key, 42, &sealed).unwrap(), b"hello lan");
        // wrong counter
        assert!(open(&key, 43, &sealed).is_err());
        // tampered ciphertext
        let mut bad = sealed.clone();
        bad[0] ^= 0xff;
        assert!(open(&key, 42, &bad).is_err());
    }

    #[test]
    fn room_key_is_stable_and_secret_sensitive() {
        let k1 = room_key("ctf-2024", "team-a").unwrap();
        let k2 = room_key("ctf-2024", "team-a").unwrap();
        let k3 = room_key("ctf-2025", "team-a").unwrap();
        assert_eq!(k1, k2);
        assert_ne!(k1, k3);

        let blob = encrypt_room_message(&k1, "flag{lan_is_fun}").unwrap();
        assert_eq!(
            decrypt_room_message(&k1, &blob).unwrap(),
            "flag{lan_is_fun}"
        );
        assert!(decrypt_room_message(&k3, &blob).is_err());
    }

    #[test]
    fn identity_roundtrip_from_base64() {
        let id = Identity::generate();
        let restored = Identity::from_secret_base64(&id.secret_base64()).unwrap();
        assert_eq!(id.public_base64(), restored.public_base64());
        assert_eq!(id.fingerprint().len(), 9);
    }
}
