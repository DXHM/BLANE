//! End-to-end tests: a real relay over loopback TCP, two real encrypted
//! clients, chat + rooms + direct messages + file relay.

use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::time::Duration;

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use blane_core::crypto::{self, Identity};
use blane_core::frame::{client_connect, ClientSession, FrameReader};
use blane_core::protocol::{ClientMsg, ServerMsg};

use crate::hub::Hub;
use crate::session;

fn start_relay() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let hub = Hub::new("test-relay", "welcome", 8, 20, None);
    let identity = Arc::new(Identity::generate());

    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { break };
            let peer = match stream.peer_addr() {
                Ok(p) => p,
                Err(_) => continue,
            };
            let hub = Arc::clone(&hub);
            let identity = Arc::clone(&identity);
            std::thread::spawn(move || session::run(hub, identity, stream, peer, true));
        }
    });

    port
}

fn connect(port: u16, name: &str, room: &str) -> ClientSession {
    let stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(6)))
        .unwrap();
    let identity = Identity::generate();
    client_connect(stream, &identity, name, room).unwrap()
}

fn wait_for<F>(reader: &mut FrameReader, label: &str, mut pred: F) -> ServerMsg
where
    F: FnMut(&ServerMsg) -> bool,
{
    for _ in 0..40 {
        let msg: ServerMsg = reader.recv().expect("relay stopped answering");
        if pred(&msg) {
            return msg;
        }
    }
    panic!("did not see {label} within 40 events");
}

#[test]
fn two_clients_chat_rooms_and_files() {
    let port = start_relay();

    let mut alice = connect(port, "alice", "lobby");
    let welcome: ServerMsg = alice.reader.recv().unwrap();
    match &welcome {
        ServerMsg::Welcome { name, room, .. } => {
            assert_eq!(name, "alice");
            assert_eq!(room, "lobby");
        }
        other => panic!("expected welcome, got {other:?}"),
    }
    let joined: ServerMsg = alice.reader.recv().unwrap();
    assert!(matches!(joined, ServerMsg::Joined { .. }));

    let mut bob = connect(port, "bob", "lobby");
    let bob_welcome: ServerMsg = bob.reader.recv().unwrap();
    assert!(matches!(bob_welcome, ServerMsg::Welcome { .. }));
    let bob_joined: ServerMsg = bob.reader.recv().unwrap();
    assert!(matches!(bob_joined, ServerMsg::Joined { .. }));

    let presence = wait_for(
        &mut alice.reader,
        "bob join",
        |m| matches!(m, ServerMsg::Presence { event, .. } if event == "join"),
    );
    assert!(matches!(presence, ServerMsg::Presence { .. }));

    // Room chat
    alice
        .writer
        .send(&ClientMsg::Text {
            room: Some("lobby".into()),
            to: None,
            text: Some("大家好，我是 Alice".into()),
            enc: None,
            ts: 1,
            mid: "a1".into(),
        })
        .unwrap();
    let received = wait_for(&mut bob.reader, "alice text", |m| {
        matches!(m, ServerMsg::Text { .. })
    });
    match received {
        ServerMsg::Text {
            from, text, direct, ..
        } => {
            assert_eq!(from, "alice");
            assert_eq!(text.as_deref(), Some("大家好，我是 Alice"));
            assert!(!direct);
        }
        other => panic!("unexpected {other:?}"),
    }

    // End-to-end encrypted room message: the relay only sees a blob.
    let room_key = crypto::room_key("flag{hunter2}", "lobby").unwrap();
    let blob = crypto::encrypt_room_message(&room_key, "ctf secret").unwrap();
    alice
        .writer
        .send(&ClientMsg::Text {
            room: Some("lobby".into()),
            to: None,
            text: None,
            enc: Some(blob.clone()),
            ts: 2,
            mid: "a2".into(),
        })
        .unwrap();
    let enc_msg = wait_for(&mut bob.reader, "encrypted text", |m| {
        matches!(m, ServerMsg::Text { .. })
    });
    match enc_msg {
        ServerMsg::Text { enc, text, .. } => {
            assert!(text.is_none());
            let got = crypto::decrypt_room_message(&room_key, &enc.unwrap()).unwrap();
            assert_eq!(got, "ctf secret");
        }
        other => panic!("unexpected {other:?}"),
    }

    // Direct message
    bob.writer
        .send(&ClientMsg::Text {
            room: None,
            to: Some("alice".into()),
            text: Some("psst".into()),
            enc: None,
            ts: 3,
            mid: "b1".into(),
        })
        .unwrap();
    let dm = wait_for(&mut alice.reader, "direct message", |m| {
        matches!(m, ServerMsg::Text { direct: true, .. })
    });
    assert!(matches!(dm, ServerMsg::Text { .. }));

    // File transfer: offer, two chunks, end -> verify sha256 on the receiver.
    let payload = b"BLANE end-to-end file relay test payload".repeat(1200); // ~50 KiB
    let sha = crypto::sha256_hex(&payload);
    let fid = "file-001";
    alice
        .writer
        .send(&ClientMsg::FileOffer {
            id: fid.into(),
            name: "report.bin".into(),
            size: payload.len() as u64,
            sha256: sha.clone(),
            room: Some("lobby".into()),
            to: None,
        })
        .unwrap();

    let offer = wait_for(&mut bob.reader, "file offer", |m| {
        matches!(m, ServerMsg::FileOffer { .. })
    });
    match offer {
        ServerMsg::FileOffer { name, size, .. } => {
            assert_eq!(name, "report.bin");
            assert_eq!(size, payload.len() as u64);
        }
        other => panic!("unexpected {other:?}"),
    }

    let mut assembled = Vec::new();
    for (seq, chunk) in payload.chunks(16 * 1024).enumerate() {
        alice
            .writer
            .send(&ClientMsg::FileChunk {
                id: fid.into(),
                seq: seq as u32,
                data: B64.encode(chunk),
            })
            .unwrap();
        let got = wait_for(&mut bob.reader, "file chunk", |m| {
            matches!(m, ServerMsg::FileChunk { .. })
        });
        if let ServerMsg::FileChunk { data, .. } = got {
            assembled.extend(B64.decode(data).unwrap());
        }
    }
    alice
        .writer
        .send(&ClientMsg::FileEnd { id: fid.into() })
        .unwrap();
    let end = wait_for(&mut bob.reader, "file end", |m| {
        matches!(m, ServerMsg::FileEnd { .. })
    });
    match end {
        ServerMsg::FileEnd { sha256, .. } => assert_eq!(sha256, sha),
        other => panic!("unexpected {other:?}"),
    }
    assert_eq!(crypto::sha256_hex(&assembled), sha);

    // Room hopping and member list
    bob.writer
        .send(&ClientMsg::Join {
            room: "team".into(),
        })
        .unwrap();
    let joined_team = wait_for(
        &mut bob.reader,
        "joined team",
        |m| matches!(m, ServerMsg::Joined { room, .. } if room == "team"),
    );
    assert!(matches!(joined_team, ServerMsg::Joined { .. }));

    bob.writer.send(&ClientMsg::Rooms).unwrap();
    let rooms = wait_for(&mut bob.reader, "room list", |m| {
        matches!(m, ServerMsg::Rooms { .. })
    });
    match rooms {
        ServerMsg::Rooms { rooms } => {
            assert!(rooms.iter().any(|r| r.name == "team"));
            assert!(rooms.iter().any(|r| r.name == "lobby"));
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn rejects_bad_names_and_duplicates() {
    let port = start_relay();

    let mut first = connect(port, "dup", "lobby");
    let welcome: ServerMsg = first.reader.recv().unwrap();
    assert!(matches!(welcome, ServerMsg::Welcome { .. }));

    // Same nickname over the same relay must be refused.
    let stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(6)))
        .unwrap();
    let identity = Identity::generate();
    let mut second = client_connect(stream, &identity, "dup", "lobby").unwrap();
    let refusal: ServerMsg = second.reader.recv().unwrap();
    match refusal {
        ServerMsg::Error { code, .. } => assert_eq!(code, "join_denied"),
        other => panic!("expected join_denied, got {other:?}"),
    }
}
