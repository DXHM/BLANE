//! Connection framing: JSON handshake, then length-prefixed encrypted frames.

use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::net::TcpStream;

use serde::de::DeserializeOwned;
use serde::Serialize;
use x25519_dalek::PublicKey;

use crate::crypto::{self, Identity, SessionKeys};
use crate::protocol::{now_ts, WireHello, WireWelcome};
use crate::{Error, Result, MAX_FRAME, PROTOCOL_VERSION};

/// Frame header magic.
pub const FRAME_MAGIC: [u8; 4] = *b"BLNE";

const HELLO_PREFIX: &str = "BLNE-HELLO ";
const WELCOME_PREFIX: &str = "BLNE-WELCOME ";
const ERROR_PREFIX: &str = "BLNE-ERROR ";
const MAX_HANDSHAKE_LINE: usize = 8 * 1024;

/// Writes encrypted frames on a TCP stream.
pub struct FrameWriter {
    out: BufWriter<TcpStream>,
    key: [u8; 32],
    counter: u64,
}

impl FrameWriter {
    pub fn send_bytes(&mut self, body: &[u8]) -> Result<()> {
        if body.len() + 16 > MAX_FRAME {
            return Err(Error::FrameTooLarge(body.len()));
        }
        let sealed = crypto::seal(&self.key, self.counter, body)?;
        self.counter = self.counter.wrapping_add(1);

        self.out.write_all(&FRAME_MAGIC)?;
        self.out.write_all(&(sealed.len() as u32).to_be_bytes())?;
        self.out.write_all(&sealed)?;
        self.out.flush()?;
        Ok(())
    }

    pub fn send<M: Serialize>(&mut self, msg: &M) -> Result<()> {
        let json = serde_json::to_vec(msg)?;
        self.send_bytes(&json)
    }

    pub fn frames_sent(&self) -> u64 {
        self.counter
    }
}

/// Reads encrypted frames from a TCP stream.
pub struct FrameReader {
    input: BufReader<TcpStream>,
    key: [u8; 32],
    counter: u64,
}

impl FrameReader {
    pub fn recv_bytes(&mut self) -> Result<Vec<u8>> {
        let mut header = [0u8; 8];
        self.input
            .read_exact(&mut header)
            .map_err(|e| match e.kind() {
                std::io::ErrorKind::UnexpectedEof => Error::Closed,
                _ => Error::Io(e),
            })?;
        if header[..4] != FRAME_MAGIC {
            return Err(Error::protocol("bad frame magic (protocol mismatch?)"));
        }
        let len = u32::from_be_bytes([header[4], header[5], header[6], header[7]]) as usize;
        if !(16..=MAX_FRAME).contains(&len) {
            return Err(Error::protocol(format!("bad frame length {len}")));
        }
        let mut body = vec![0u8; len];
        self.input.read_exact(&mut body)?;

        let plain = crypto::open(&self.key, self.counter, &body)?;
        self.counter = self.counter.wrapping_add(1);
        Ok(plain)
    }

    pub fn recv<M: DeserializeOwned>(&mut self) -> Result<M> {
        let bytes = self.recv_bytes()?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    /// Give the reader back its socket, used when a session ends.
    pub fn into_stream(self) -> TcpStream {
        self.input.into_inner()
    }
}

/// An established client-side session.
pub struct ClientSession {
    pub writer: FrameWriter,
    pub reader: FrameReader,
    pub welcome: WireWelcome,
    pub server_key: PublicKey,
}

/// Run the client half of the handshake and return a ready-to-use session.
pub fn client_connect(
    mut stream: TcpStream,
    identity: &Identity,
    name: &str,
    room: &str,
) -> Result<ClientSession> {
    stream.set_nodelay(true).ok();

    let client_nonce = crypto::random_nonce_base64();
    let hello = WireHello {
        t: WireHello::TAG.to_string(),
        version: PROTOCOL_VERSION,
        name: name.to_string(),
        room: room.to_string(),
        pk: identity.public_base64(),
        nonce: client_nonce.clone(),
    };
    let line = format!("{HELLO_PREFIX}{}\n", serde_json::to_string(&hello)?);
    stream.write_all(line.as_bytes())?;
    stream.flush()?;

    let mut input = BufReader::new(stream.try_clone()?);
    let mut buf = Vec::new();
    read_line_bounded(&mut input, &mut buf)?;
    let text = String::from_utf8(buf).map_err(|e| Error::Encoding(e.to_string()))?;

    if let Some(rest) = text.strip_prefix(ERROR_PREFIX) {
        return Err(Error::protocol(format!("server refused: {}", rest.trim())));
    }
    let rest = text
        .strip_prefix(WELCOME_PREFIX)
        .ok_or_else(|| Error::protocol("malformed welcome from server"))?;

    let welcome: WireWelcome = serde_json::from_str(rest.trim())?;
    if welcome.version != PROTOCOL_VERSION {
        return Err(Error::protocol(format!(
            "version mismatch: server speaks {}, we speak {}",
            welcome.version, PROTOCOL_VERSION
        )));
    }

    let server_pub = decode_public_key(&welcome.pk)?;
    let keys = SessionKeys::derive(
        &identity_secret(identity),
        &server_pub,
        &crypto::decode_nonce_base64(&client_nonce)?,
        &crypto::decode_nonce_base64(&welcome.nonce)?,
    )?;

    Ok(ClientSession {
        writer: FrameWriter {
            out: BufWriter::new(stream),
            key: keys.send_key(true),
            counter: 0,
        },
        reader: FrameReader {
            input,
            key: keys.recv_key(true),
            counter: 0,
        },
        welcome,
        server_key: server_pub,
    })
}

/// An accepted server-side connection, already encrypted.
pub struct AcceptedSession {
    pub writer: FrameWriter,
    pub reader: FrameReader,
    pub hello: WireHello,
    pub client_key: PublicKey,
}

/// Run the server half of the handshake.
pub fn server_accept(mut stream: TcpStream, identity: &Identity) -> Result<AcceptedSession> {
    stream.set_nodelay(true).ok();

    let mut input = BufReader::new(stream.try_clone()?);
    let mut buf = Vec::new();
    read_line_bounded(&mut input, &mut buf)?;

    let text = String::from_utf8(buf).map_err(|e| Error::Encoding(e.to_string()))?;
    let rest = text
        .strip_prefix(HELLO_PREFIX)
        .ok_or_else(|| Error::protocol("client did not speak BLANE"))?;
    let hello: WireHello = serde_json::from_str(rest.trim())?;

    let refusal = if hello.t != WireHello::TAG {
        Some("unknown handshake tag")
    } else if hello.version != PROTOCOL_VERSION {
        Some("unexpected protocol version")
    } else {
        None
    };
    if let Some(reason) = refusal {
        reject(&mut stream, reason)?;
        return Err(Error::protocol(reason));
    }

    let client_pub = match decode_public_key(&hello.pk) {
        Ok(k) => k,
        Err(_) => {
            reject(&mut stream, "invalid client key")?;
            return Err(Error::protocol("invalid client key"));
        }
    };

    let server_nonce = crypto::random_nonce_base64();
    let client_nonce = crypto::decode_nonce_base64(&hello.nonce)?;
    let keys = SessionKeys::derive(
        &identity_secret(identity),
        &client_pub,
        &client_nonce,
        &crypto::decode_nonce_base64(&server_nonce)?,
    )?;

    let welcome = WireWelcome {
        t: WireWelcome::TAG.to_string(),
        version: PROTOCOL_VERSION,
        pk: identity.public_base64(),
        nonce: server_nonce,
        server_name: identity.fingerprint(),
        motd: String::new(),
        ts: now_ts(),
    };
    let line = format!("{WELCOME_PREFIX}{}\n", serde_json::to_string(&welcome)?);
    stream.write_all(line.as_bytes())?;
    stream.flush()?;

    Ok(AcceptedSession {
        writer: FrameWriter {
            out: BufWriter::new(stream),
            key: keys.send_key(false),
            counter: 0,
        },
        reader: FrameReader {
            input,
            key: keys.recv_key(false),
            counter: 0,
        },
        hello,
        client_key: client_pub,
    })
}

fn reject(stream: &mut TcpStream, reason: &str) -> Result<()> {
    let line = format!("{ERROR_PREFIX}{reason}\n");
    stream.write_all(line.as_bytes())?;
    stream.flush()?;
    Ok(())
}

fn decode_public_key(b64: &str) -> Result<PublicKey> {
    use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
    let raw = B64
        .decode(b64.trim())
        .map_err(|e| Error::Encoding(format!("public key: {e}")))?;
    if raw.len() != 32 {
        return Err(Error::Encoding("public key must be 32 bytes".into()));
    }
    let mut bytes = [0u8; 32];
    bytes.copy_from_slice(&raw);
    Ok(PublicKey::from(bytes))
}

fn identity_secret(identity: &Identity) -> x25519_dalek::StaticSecret {
    // StaticSecret is not Clone; derive needs an owned reference so we clone the
    // 32 raw bytes and rebuild it (cheap, and keeps the field private).
    x25519_dalek::StaticSecret::from(identity.secret_bytes())
}

fn read_line_bounded<R: BufRead>(reader: &mut R, out: &mut Vec<u8>) -> Result<()> {
    let mut line = String::new();
    let read = reader.read_line(&mut line)?;
    if read == 0 {
        return Err(Error::Closed);
    }
    if line.len() > MAX_HANDSHAKE_LINE {
        return Err(Error::protocol("handshake line too long"));
    }
    out.extend_from_slice(line.as_bytes());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{ClientMsg, ServerMsg};
    use std::net::{TcpListener, TcpStream};
    use std::thread;

    #[test]
    fn encrypted_session_over_loopback() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server_id = Identity::generate();

        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut session = server_accept(stream, &server_id).unwrap();
            let got: ClientMsg = session.reader.recv().unwrap();
            match got {
                ClientMsg::Text { text, .. } => assert_eq!(text.as_deref(), Some("ping")),
                _ => panic!("unexpected"),
            }
            session
                .writer
                .send(&ServerMsg::Pong {
                    ts: 1,
                    server_ts: 2,
                })
                .unwrap();
            session
                .writer
                .send(&ServerMsg::Notice { text: "ok".into() })
                .unwrap();
        });

        let client_id = Identity::generate();
        let stream = TcpStream::connect(addr).unwrap();
        let mut session = client_connect(stream, &client_id, "tester", "lobby").unwrap();
        session
            .writer
            .send(&ClientMsg::Text {
                room: Some("lobby".into()),
                to: None,
                text: Some("ping".into()),
                enc: None,
                ts: 1,
                mid: "m1".into(),
            })
            .unwrap();
        let pong: ServerMsg = session.reader.recv().unwrap();
        assert!(matches!(pong, ServerMsg::Pong { .. }));
        let notice: ServerMsg = session.reader.recv().unwrap();
        assert!(matches!(notice, ServerMsg::Notice { .. }));

        server.join().unwrap();
    }

    #[test]
    fn plaintext_client_is_rejected() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server_id = Identity::generate();

        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            assert!(server_accept(stream, &server_id).is_err());
        });

        let mut stream = TcpStream::connect(addr).unwrap();
        stream.write_all(b"GET / HTTP/1.0\r\n\r\n").unwrap();
        let _ = stream.read(&mut [0u8; 4096]);
        server.join().unwrap();
    }
}
