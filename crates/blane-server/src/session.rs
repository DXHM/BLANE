use std::net::{SocketAddr, TcpStream};
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::time::Instant;

use blane_core::crypto::{fingerprint_of, Identity};
use blane_core::frame::{server_accept, FrameWriter};
use blane_core::protocol::{ClientMsg, ServerMsg};
use blane_core::{Error, Result};

use crate::hub::{Hub, Outgoing};

/// Per-connection message budget, so one client cannot flood the relay.
struct Flood {
    window: Instant,
    count: u32,
}

impl Flood {
    fn new() -> Self {
        Self {
            window: Instant::now(),
            count: 0,
        }
    }

    fn allow(&mut self) -> bool {
        if self.window.elapsed().as_secs() >= 1 {
            self.window = Instant::now();
            self.count = 0;
        }
        self.count += 1;
        self.count <= 600
    }
}

pub fn run(
    hub: Arc<Hub>,
    identity: Arc<Identity>,
    stream: TcpStream,
    peer: SocketAddr,
    quiet: bool,
) {
    let ctrl = match stream.try_clone() {
        Ok(s) => Arc::new(s),
        Err(e) => {
            eprintln!("[warn] cannot clone socket for {peer}: {e}");
            return;
        }
    };

    let session = match server_accept(stream, &identity) {
        Ok(s) => s,
        Err(e) => {
            if !quiet {
                eprintln!("[warn] handshake failed from {peer}: {e}");
            }
            return;
        }
    };

    let fingerprint = fingerprint_of(session.client_key.as_bytes());
    let requested_room = session.hello.room.clone();
    let (id, rx, initial) = match hub.register(
        &session.hello.name,
        &fingerprint,
        &peer.to_string(),
        &requested_room,
        ctrl,
    ) {
        Ok(parts) => parts,
        Err(e) => {
            let mut writer = session.writer;
            let _ = writer.send(&ServerMsg::Error {
                code: "join_denied".into(),
                message: e.to_string(),
            });
            if !quiet {
                eprintln!("[warn] rejected {peer}: {e}");
            }
            return;
        }
    };

    let writer = spawn_writer(session.writer, rx, Arc::clone(&hub), id);
    let _ = writer;

    let name = hub
        .client_name(id)
        .unwrap_or_else(|| session.hello.name.clone());
    let room = session.hello.room.clone();
    for msg in initial {
        hub.send(id, msg);
    }
    hub.broadcast_room(
        &room.to_lowercase(),
        ServerMsg::Presence {
            room: room.to_lowercase(),
            name: name.clone(),
            event: "join".into(),
        },
        Some(id),
    );
    hub.push_members(&room.to_lowercase());
    if !quiet {
        println!(
            "[join] {name} ({peer}, fp {fingerprint}) -> #{} on {}",
            room.to_lowercase(),
            hub.name
        );
    }

    let mut reader = session.reader;
    let mut flood = Flood::new();
    loop {
        let incoming: ClientMsg = match reader.recv() {
            Ok(msg) => msg,
            Err(Error::Closed) | Err(Error::Io(_)) => break,
            Err(e) => {
                if !quiet {
                    eprintln!("[warn] {name} dropped: {e}");
                }
                break;
            }
        };

        if !flood.allow() {
            hub.send(
                id,
                ServerMsg::Error {
                    code: "rate_limited".into(),
                    message: "发送太快了，休息一下".into(),
                },
            );
            hub.close(id);
            break;
        }

        if let Err(e) = dispatch(&hub, id, &name, &room, incoming, quiet) {
            hub.send(
                id,
                ServerMsg::Error {
                    code: "bad_request".into(),
                    message: e.to_string(),
                },
            );
        }
    }

    hub.unregister(id);
    if !quiet {
        println!("[leave] {name} ({peer}) disconnected");
    }
}

fn spawn_writer(
    mut writer: FrameWriter,
    rx: Receiver<Outgoing>,
    _hub: Arc<Hub>,
    _id: u64,
) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name("blane-writer".into())
        .spawn(move || {
            for cmd in rx {
                match cmd {
                    Outgoing::Msg(msg) => {
                        if writer.send(&msg).is_err() {
                            break;
                        }
                    }
                    Outgoing::Close => break,
                }
            }
        })
        .expect("writer thread")
}

fn dispatch(
    hub: &Hub,
    id: u64,
    name: &str,
    default_room: &str,
    msg: ClientMsg,
    quiet: bool,
) -> Result<()> {
    let room_of = |r: Option<String>| r.unwrap_or_else(|| default_room.to_lowercase());

    match msg {
        ClientMsg::Text {
            room,
            to,
            text,
            enc,
            ts,
            mid,
        } => {
            if text.as_deref().unwrap_or("").chars().count() > 4096 {
                return Err(Error::protocol("message too long (max 4096 chars)"));
            }
            if text.as_deref().unwrap_or("").is_empty() && enc.is_none() {
                return Err(Error::protocol("empty message"));
            }
            match to {
                Some(target) => {
                    let direct = ServerMsg::Text {
                        room: room_of(room),
                        from: name.to_string(),
                        text,
                        enc,
                        ts,
                        mid,
                        direct: true,
                    };
                    if !hub.send_direct(&target, direct) {
                        return Err(Error::protocol(format!("no client named `{target}`")));
                    }
                    if !quiet {
                        println!("[dm] {name} -> {target}");
                    }
                }
                None => {
                    let room = room_of(room);
                    let direct = ServerMsg::Text {
                        room: room.clone(),
                        from: name.to_string(),
                        text: text.clone(),
                        enc: enc.clone(),
                        ts,
                        mid: mid.clone(),
                        direct: false,
                    };
                    hub.remember(&room, name, text.clone(), enc.clone(), ts, &mid);
                    hub.broadcast_room(&room, direct, Some(id));
                    if !quiet {
                        let preview = text.unwrap_or_else(|| "[encrypted]".into());
                        println!("[chat] #{room} {name}: {}", truncate(&preview, 90));
                    }
                }
            }
        }

        ClientMsg::Join { room } => {
            let joined = hub.join_room(id, &room)?;
            if !quiet {
                println!("[join] {name} -> #{joined}");
            }
        }

        ClientMsg::Part { room } => {
            hub.part_room(id, &room)?;
            if !quiet {
                println!("[part] {name} left #{room}");
            }
        }

        ClientMsg::Who { room } => {
            let room = room_of(room);
            let members = hub.members(&room);
            hub.send(id, ServerMsg::Members { room, members });
        }

        ClientMsg::Rooms => {
            hub.send(
                id,
                ServerMsg::Rooms {
                    rooms: hub.room_list(),
                },
            );
        }

        ClientMsg::Nick { name: new_name } => {
            hub.rename(id, &new_name)?;
            if !quiet {
                println!("[nick] {name} -> {new_name}");
            }
        }

        ClientMsg::Typing { room } => {
            let room = room_of(room);
            hub.broadcast_room(
                &room,
                ServerMsg::Typing {
                    room: room.clone(),
                    from: name.to_string(),
                },
                Some(id),
            );
        }

        ClientMsg::Ping { ts } => {
            hub.send(
                id,
                ServerMsg::Pong {
                    ts,
                    server_ts: blane_core::protocol::now_ts(),
                },
            );
        }

        ClientMsg::FileOffer {
            id: fid,
            name: fname,
            size,
            sha256,
            room,
            to,
        } => {
            hub.start_transfer(&fid, id, &fname, size, &sha256, room.clone(), to.clone())?;
            let resolved_room = room_of(room.clone());
            let display_name = hub.transfer_name(&fid).unwrap_or(fname);
            let offer = ServerMsg::FileOffer {
                id: fid.clone(),
                name: display_name.clone(),
                size,
                sha256,
                from: name.to_string(),
                room: Some(resolved_room.clone()),
                direct: to.is_some(),
            };
            match to {
                Some(target) => {
                    if !hub.send_direct(&target, offer) {
                        return Err(Error::protocol(format!("no client named `{target}`")));
                    }
                }
                None => hub.broadcast_room(&resolved_room, offer, Some(id)),
            }
            if !quiet {
                println!(
                    "[file] {name} -> #{} : {} ({})",
                    resolved_room,
                    display_name,
                    human_size(size)
                );
            }
        }

        ClientMsg::FileChunk { id: fid, seq, data } => {
            use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
            let bytes = B64
                .decode(data.as_bytes())
                .map_err(|e| Error::protocol(format!("chunk is not base64: {e}")))?;
            if bytes.len() > 96 * 1024 {
                return Err(Error::protocol("chunk too large"));
            }
            let (room, to) = hub.accept_chunk(&fid, id, bytes.len())?;
            let chunk = ServerMsg::FileChunk {
                id: fid,
                seq,
                data,
                from: name.to_string(),
                room: room.clone(),
            };
            match to {
                Some(target) => {
                    hub.send_direct(&target, chunk);
                }
                None => {
                    if let Some(room) = room {
                        hub.broadcast_room(&room, chunk, Some(id));
                    }
                }
            }
        }

        ClientMsg::FileEnd { id: fid } => {
            let sha = hub.transfer_sha256(&fid).unwrap_or_default();
            let (room, to) = hub.finish_transfer(&fid, id)?;
            let end = ServerMsg::FileEnd {
                id: fid.clone(),
                sha256: sha,
                from: name.to_string(),
                room: room.clone(),
            };
            match to {
                Some(target) => {
                    hub.send_direct(&target, end);
                }
                None => {
                    if let Some(room) = room {
                        hub.broadcast_room(&room, end, Some(id));
                    }
                }
            }
            if !quiet {
                println!("[file] transfer {fid} completed by {name}");
            }
        }

        ClientMsg::FileCancel { id: fid } => {
            let (room, to) = hub.cancel_transfer(&fid, id)?;
            let cancel = ServerMsg::FileCancel {
                id: fid,
                from: name.to_string(),
                room: room.clone(),
            };
            match to {
                Some(target) => {
                    hub.send_direct(&target, cancel);
                }
                None => {
                    if let Some(room) = room {
                        hub.broadcast_room(&room, cancel, Some(id));
                    }
                }
            }
        }
    }

    Ok(())
}

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let cut: String = text.chars().take(max).collect();
    format!("{cut}…")
}

fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}
