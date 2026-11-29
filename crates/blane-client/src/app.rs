//! Interactive client: one stdin loop, one reader thread.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, BufRead, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};

use blane_core::crypto::{self, Identity};
use blane_core::frame::{client_connect, FrameReader, FrameWriter};
use blane_core::protocol::{
    now_ts, sanitize_file_name, sanitize_name, sanitize_room, ClientMsg, RoomInfo, ServerMsg,
};
use blane_core::{Error, Result, MAX_FILE_SIZE};

use crate::ui;
use crate::with_default_port;

const CHUNK_RAW: usize = 48 * 1024;

pub struct Config {
    pub server: String,
    pub name: Option<String>,
    pub room: String,
    pub room_key: Option<String>,
    pub identity: Option<PathBuf>,
    pub downloads: PathBuf,
}

struct Incoming {
    name: String,
    path: PathBuf,
    file: File,
    received: u64,
    expected: u64,
}

struct Shared {
    room: String,
    me: String,
    keys: HashMap<String, [u8; 32]>,
    downloads: PathBuf,
    transfers: HashMap<String, Incoming>,
    alive: bool,
}

pub fn run(config: Config) {
    let identity = load_identity(config.identity.as_deref());
    let me = match config.name {
        Some(n) => match sanitize_name(&n) {
            Some(clean) => clean,
            None => {
                eprintln!(
                    "{} invalid nickname `{n}` (2-20 chars, no spaces)",
                    ui::paint("error:", ui::RED)
                );
                std::process::exit(2);
            }
        },
        None => default_name(),
    };
    let room = sanitize_room(&config.room).unwrap_or("lobby".to_string());
    let address = with_default_port(&config.server);

    let stream = match TcpStream::connect(&address) {
        Ok(s) => s,
        Err(e) => {
            eprintln!(
                "{} cannot reach relay at {address}: {e}",
                ui::paint("error:", ui::RED)
            );
            eprintln!(
                "{} start one with `blane-server`, or try `blane-client discover` to find a relay on this LAN.",
                ui::dim("hint:")
            );
            std::process::exit(1);
        }
    };

    let session = match client_connect(stream, &identity, &me, &room) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{} handshake failed: {e}", ui::paint("error:", ui::RED));
            std::process::exit(1);
        }
    };

    println!("{}", ui::paint(ui::BANNER, ui::CYAN));
    println!(
        "{} {}  {}  {}",
        ui::bold("BLANE"),
        env!("CARGO_PKG_VERSION"),
        ui::dim(&format!("relay {}", session.welcome.server_name)),
        ui::dim(&format!("fp {}", identity.fingerprint()))
    );
    if !session.welcome.motd.is_empty() {
        println!("{}", ui::paint(&session.welcome.motd, ui::YELLOW));
    }

    if let Err(e) = fs::create_dir_all(&config.downloads) {
        eprintln!(
            "{} cannot create download dir: {e}",
            ui::paint("warn:", ui::YELLOW)
        );
    }

    let mut keys = HashMap::new();
    if let Some(pass) = &config.room_key {
        match crypto::room_key(pass, &room) {
            Ok(key) => {
                keys.insert(room.clone(), key);
                println!(
                    "{} room #{} is end-to-end encrypted with this passphrase",
                    ui::paint("e2ee:", ui::GREEN),
                    room
                );
            }
            Err(e) => eprintln!("{} {e}", ui::paint("warn:", ui::YELLOW)),
        }
    }

    let shared = Arc::new(Mutex::new(Shared {
        room: room.clone(),
        me: me.clone(),
        keys,
        downloads: config.downloads.clone(),
        transfers: HashMap::new(),
        alive: true,
    }));

    spawn_reader(session.reader, Arc::clone(&shared));

    println!(
        "{} type a message and press Enter, {} for commands",
        ui::dim("•"),
        ui::paint("/help", ui::CYAN)
    );
    println!();

    let mut writer = session.writer;
    let stdin = io::stdin();
    loop {
        {
            let state = shared.lock().unwrap();
            if !state.alive {
                break;
            }
        }

        print!("{} ", ui::paint(">", ui::DIM));
        let _ = io::stdout().flush();

        let mut line = String::new();
        match stdin.lock().read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(_) => break,
        }
        let input = line.trim();
        if input.is_empty() {
            continue;
        }

        let outcome = if let Some(cmd) = input.strip_prefix('/') {
            handle_command(&mut writer, &shared, cmd)
        } else {
            send_room_text(&mut writer, &shared, input).map(|_| true)
        };

        match outcome {
            Ok(true) => {}
            Ok(false) => break,
            Err(e) => println!("{} {e}", ui::paint("error:", ui::RED)),
        }
    }

    let _ = writer.send(&ClientMsg::Part { room });
    println!("{}", ui::dim("bye."));
}

fn spawn_reader(mut reader: FrameReader, shared: Arc<Mutex<Shared>>) {
    std::thread::Builder::new()
        .name("blane-recv".into())
        .spawn(move || loop {
            match reader.recv::<ServerMsg>() {
                Ok(msg) => {
                    let mut state = shared.lock().unwrap();
                    render(&mut state, msg);
                }
                Err(Error::Closed) | Err(Error::Io(_)) => {
                    println!("{}", ui::paint("• relay closed the connection", ui::YELLOW));
                    shared.lock().unwrap().alive = false;
                    break;
                }
                Err(e) => {
                    println!("{} receive failed: {e}", ui::paint("error:", ui::RED));
                    shared.lock().unwrap().alive = false;
                    break;
                }
            }
        })
        .ok();
}

fn render(state: &mut Shared, msg: ServerMsg) {
    match msg {
        ServerMsg::Text {
            room,
            from,
            text,
            enc,
            ts,
            direct,
            ..
        } => {
            let body = match (text, enc) {
                (Some(t), _) => t,
                (None, Some(blob)) => match state.keys.get(&room) {
                    Some(key) => match crypto::decrypt_room_message(key, &blob) {
                        Ok(plain) => format!("{} {}", plain, ui::dim("(e2ee)")),
                        Err(_) => ui::paint("[无法解密：口令不匹配]", ui::RED),
                    },
                    None => ui::paint("[加密消息，缺少该房间口令]", ui::YELLOW),
                },
                _ => return,
            };
            let tag = if direct {
                ui::paint("dm", ui::MAGENTA)
            } else {
                ui::paint(&format!("#{room}"), ui::BLUE)
            };
            println!(
                "{} {} {} {}",
                ui::dim(&format!("[{}]", ui::hms(ts))),
                tag,
                ui::paint(&from, ui::name_color(&from)),
                body
            );
        }

        ServerMsg::Notice { text } => {
            println!("{} {}", ui::dim("*"), ui::dim(&text));
            // Room joins also update our local notion of "where am I".
            let _ = text;
        }

        ServerMsg::Presence { room, name, event } => {
            let verb = if event == "join" { "加入" } else { "离开" };
            println!(
                "{} {} {} {}",
                ui::dim(&format!("[{}]", ui::hms(now_ts()))),
                ui::dim("*"),
                ui::paint(&name, ui::name_color(&name)),
                ui::dim(&format!("{verb} #{room}"))
            );
        }

        ServerMsg::Joined { room, members } => {
            println!(
                "{} {} ({})",
                ui::paint("joined", ui::GREEN),
                ui::paint(&format!("#{room}"), ui::BLUE),
                ui::dim(&format!("{} online", members.len()))
            );
        }

        ServerMsg::Parted { room } => {
            println!("{} #{}", ui::paint("left", ui::YELLOW), room);
        }

        ServerMsg::Members { room, members } => {
            println!(
                "{} #{} — {}",
                ui::bold("members of"),
                ui::paint(&room, ui::BLUE),
                members.len()
            );
            for m in members {
                println!(
                    "  {} {}",
                    ui::paint(&m.name, ui::name_color(&m.name)),
                    ui::dim(&format!("{}  {}", m.fingerprint, m.addr))
                );
            }
        }

        ServerMsg::Rooms { rooms } => print_rooms(&rooms),

        ServerMsg::Typing { room, from } => {
            print!(
                "\r{} {}\n",
                ui::dim("*"),
                ui::dim(&format!("{from} 正在 #{room} 输入…"))
            );
        }

        ServerMsg::Pong { ts, server_ts } => {
            let rtt = now_ts().saturating_sub(ts);
            println!(
                "{} pong — relay {}s, rtt {}ms",
                ui::paint("●", ui::GREEN),
                server_ts,
                rtt * 1000
            );
        }

        ServerMsg::Error { code, message } => {
            println!("{} [{code}] {message}", ui::paint("error:", ui::RED));
        }

        ServerMsg::FileOffer {
            id,
            name,
            size,
            sha256,
            from,
            room,
            direct,
        } => {
            let safe = sanitize_file_name(&name);
            if let Err(e) = fs::create_dir_all(&state.downloads) {
                println!("{} {e}", ui::paint("error:", ui::RED));
                return;
            }
            let short: String = id.chars().take(8).collect();
            let path = unique_path(&state.downloads, &format!("{short}_{safe}"));
            let handle = match File::create(&path) {
                Ok(f) => f,
                Err(e) => {
                    println!(
                        "{} cannot create {}: {e}",
                        ui::paint("error:", ui::RED),
                        path.display()
                    );
                    return;
                }
            };
            println!(
                "{} {} {} {} {}",
                ui::paint("file", ui::GREEN),
                ui::paint(&from, ui::name_color(&from)),
                safe,
                ui::dim(&format!("({})", ui::human_size(size))),
                ui::dim(&format!(
                    "{} sha {}…",
                    if direct {
                        "direct".to_string()
                    } else {
                        format!("#{}", room.clone().unwrap_or_default())
                    },
                    &sha256[..12.min(sha256.len())]
                ))
            );
            state.transfers.insert(
                id,
                Incoming {
                    name: safe,
                    path,
                    file: handle,
                    received: 0,
                    expected: size,
                },
            );
        }

        ServerMsg::FileChunk { id, data, .. } => {
            let Some(transfer) = state.transfers.get_mut(&id) else {
                return;
            };
            let bytes = match B64.decode(data.as_bytes()) {
                Ok(b) => b,
                Err(e) => {
                    println!("{} chunk decode failed: {e}", ui::paint("error:", ui::RED));
                    return;
                }
            };
            if transfer.file.write_all(&bytes).is_err() {
                println!(
                    "{} write failed for {}",
                    ui::paint("error:", ui::RED),
                    transfer.path.display()
                );
                state.transfers.remove(&id);
                return;
            }
            let before = transfer.received;
            transfer.received += bytes.len() as u64;
            let total = transfer.expected.max(1);
            let pct = (transfer.received * 100 / total) as u32;
            let prev_pct = (before * 100 / total) as u32;
            if pct / 10 != prev_pct / 10 {
                print!("\r{} {} {}%", ui::dim("receiving"), transfer.name, pct);
                let _ = io::stdout().flush();
            }
        }

        ServerMsg::FileEnd {
            id, sha256, from, ..
        } => {
            let Some(mut transfer) = state.transfers.remove(&id) else {
                return;
            };
            let _ = transfer.file.flush();
            drop(transfer.file);
            println!(
                "\r{} {} {} {}",
                ui::paint("✓ saved", ui::GREEN),
                ui::paint(&from, ui::name_color(&from)),
                transfer.name,
                ui::dim(&format!("→ {}", transfer.path.display()))
            );
            match verify_file(&transfer.path, &sha256) {
                Ok(()) => println!(
                    "  {} sha256 verified ({})",
                    ui::paint("✓", ui::GREEN),
                    &sha256[..12.min(sha256.len())]
                ),
                Err(e) => println!("  {} {e}", ui::paint("✗", ui::RED)),
            }
        }

        ServerMsg::FileCancel { id, from, .. } => {
            if let Some(t) = state.transfers.remove(&id) {
                let _ = fs::remove_file(&t.path);
            }
            println!(
                "{} {} cancelled transfer {}",
                ui::paint("!", ui::YELLOW),
                from,
                id
            );
        }

        ServerMsg::Welcome { .. } => {}
    }
}

fn print_rooms(rooms: &[RoomInfo]) {
    if rooms.is_empty() {
        return;
    }
    let list = rooms
        .iter()
        .map(|r| format!("#{}", r.name))
        .collect::<Vec<_>>()
        .join("  ");
    println!("{} {}", ui::dim("rooms:"), ui::dim(&list));
}

fn handle_command(
    writer: &mut FrameWriter,
    shared: &Arc<Mutex<Shared>>,
    cmd: &str,
) -> Result<bool> {
    let mut parts = cmd.splitn(2, ' ');
    let verb = parts.next().unwrap_or("").to_lowercase();
    let rest = parts.next().unwrap_or("").trim();

    match verb.as_str() {
        "help" | "?" => println!("{}", ui::help_text()),

        "quit" | "exit" => return Ok(false),

        "who" => {
            let room = shared.lock().unwrap().room.clone();
            writer.send(&ClientMsg::Who { room: Some(room) })?;
        }

        "rooms" => writer.send(&ClientMsg::Rooms)?,

        "join" => {
            if rest.is_empty() {
                println!("usage: /join #room");
            } else if let Some(room) = sanitize_room(rest) {
                writer.send(&ClientMsg::Join { room: room.clone() })?;
                shared.lock().unwrap().room = room;
            } else {
                println!("{} invalid room name", ui::paint("error:", ui::RED));
            }
        }

        "part" => {
            let room = shared.lock().unwrap().room.clone();
            writer.send(&ClientMsg::Part { room })?;
        }

        "nick" => {
            if let Some(name) = sanitize_name(rest) {
                writer.send(&ClientMsg::Nick { name: name.clone() })?;
                shared.lock().unwrap().me = name;
            } else {
                println!("usage: /nick <name> (2-20 chars)");
            }
        }

        "msg" | "dm" => {
            let mut words = rest.splitn(2, ' ');
            let target = words.next().unwrap_or("").trim_start_matches('@');
            let body = words.next().unwrap_or("").trim();
            if target.is_empty() || body.is_empty() {
                println!("usage: /msg @name message");
            } else {
                send_direct(writer, shared, target, body)?;
            }
        }

        "file" => {
            if rest.is_empty() {
                println!("usage: /file <path>");
            } else {
                send_file(writer, shared, Path::new(rest))?;
            }
        }

        "key" => {
            let room = shared.lock().unwrap().room.clone();
            if rest.is_empty() {
                let has = shared.lock().unwrap().keys.contains_key(&room);
                println!(
                    "room #{room}: {}",
                    if has {
                        "e2ee enabled 已启用端到端加密"
                    } else {
                        "plaintext 明文"
                    }
                );
            } else {
                let key = crypto::room_key(rest, &room)?;
                shared.lock().unwrap().keys.insert(room.clone(), key);
                println!(
                    "{} room #{} switched to end-to-end encryption",
                    ui::paint("e2ee:", ui::GREEN),
                    room
                );
            }
        }

        "me" => {
            if rest.is_empty() {
                println!("usage: /me <action>");
            } else {
                let me = shared.lock().unwrap().me.clone();
                send_room_text(writer, shared, &format!("* {me} {rest}"))?;
            }
        }

        "ping" => writer.send(&ClientMsg::Ping { ts: now_ts() })?,

        "clear" => {
            print!("\x1b[2J\x1b[H");
            let _ = io::stdout().flush();
        }

        other => println!(
            "{} unknown command `/{other}`, try /help",
            ui::paint("error:", ui::RED)
        ),
    }

    Ok(true)
}

fn send_room_text(writer: &mut FrameWriter, shared: &Arc<Mutex<Shared>>, text: &str) -> Result<()> {
    let (room, key, me) = {
        let state = shared.lock().unwrap();
        (
            state.room.clone(),
            state.keys.get(&state.room).copied(),
            state.me.clone(),
        )
    };

    let ts = now_ts();
    let msg = match key {
        Some(key) => ClientMsg::Text {
            room: Some(room.clone()),
            to: None,
            text: None,
            enc: Some(crypto::encrypt_room_message(&key, text)?),
            ts,
            mid: new_mid(),
        },
        None => ClientMsg::Text {
            room: Some(room.clone()),
            to: None,
            text: Some(text.to_string()),
            enc: None,
            ts,
            mid: new_mid(),
        },
    };
    writer.send(&msg)?;
    println!(
        "{} {} {} {}",
        ui::dim(&format!("[{}]", ui::hms(now_ts()))),
        ui::paint(&format!("#{room}"), ui::BLUE),
        ui::paint(&me, ui::name_color(&me)),
        text
    );
    Ok(())
}

fn send_direct(
    writer: &mut FrameWriter,
    shared: &Arc<Mutex<Shared>>,
    target: &str,
    text: &str,
) -> Result<()> {
    let (room, me) = {
        let state = shared.lock().unwrap();
        (state.room.clone(), state.me.clone())
    };
    writer.send(&ClientMsg::Text {
        room: Some(room),
        to: Some(target.to_string()),
        text: Some(text.to_string()),
        enc: None,
        ts: now_ts(),
        mid: new_mid(),
    })?;
    println!(
        "{} {} {} → {}",
        ui::dim(&format!("[{}]", ui::hms(now_ts()))),
        ui::paint("dm", ui::MAGENTA),
        ui::paint(&me, ui::name_color(&me)),
        ui::paint(target, ui::name_color(target))
    );
    println!("   {}", text);
    Ok(())
}

fn send_file(writer: &mut FrameWriter, shared: &Arc<Mutex<Shared>>, path: &Path) -> Result<()> {
    let meta = match fs::metadata(path) {
        Ok(m) => m,
        Err(e) => {
            println!("{} {e}", ui::paint("error:", ui::RED));
            return Ok(());
        }
    };
    if !meta.is_file() {
        println!("{} not a regular file", ui::paint("error:", ui::RED));
        return Ok(());
    }
    if meta.len() > MAX_FILE_SIZE {
        println!(
            "{} file exceeds the {} relay limit",
            ui::paint("error:", ui::RED),
            ui::paint(&ui::human_size(MAX_FILE_SIZE), ui::BOLD)
        );
        return Ok(());
    }

    let mut bytes = Vec::new();
    File::open(path)?.read_to_end(&mut bytes)?;
    let sha = crypto::sha256_hex(&bytes);
    let id = new_mid();
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "file".into());
    let size = bytes.len() as u64;

    let room = shared.lock().unwrap().room.clone();
    writer.send(&ClientMsg::FileOffer {
        id: id.clone(),
        name: file_name.clone(),
        size,
        sha256: sha.clone(),
        room: Some(room.clone()),
        to: None,
    })?;
    println!(
        "{} {} → #{} ({})",
        ui::paint("⬆ sending", ui::CYAN),
        file_name,
        room,
        ui::human_size(size)
    );

    let mut sent = 0u64;
    let mut seq = 0u32;
    let total = bytes.len();
    for chunk in bytes.chunks(CHUNK_RAW) {
        writer.send(&ClientMsg::FileChunk {
            id: id.clone(),
            seq,
            data: B64.encode(chunk),
        })?;
        sent += chunk.len() as u64;
        seq += 1;

        let pct = if total == 0 {
            100
        } else {
            (sent * 100 / total as u64) as u32
        };
        if pct.is_multiple_of(25) && pct != 0 && (seq.is_multiple_of(8) || sent == total as u64) {
            print!("\r{} {}%", ui::dim("progress"), pct);
            let _ = io::stdout().flush();
        }
        if seq.is_multiple_of(40) {
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
    }
    println!("\r{} 100% ({})", ui::dim("progress"), ui::human_size(sent));

    writer.send(&ClientMsg::FileEnd { id })?;
    Ok(())
}

fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let mut candidate = dir.join(name);
    if !candidate.exists() {
        return candidate;
    }
    let stem = Path::new(name)
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "file".into());
    let ext = Path::new(name)
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    for n in 1..1000 {
        candidate = dir.join(format!("{stem}-{n}{ext}"));
        if !candidate.exists() {
            break;
        }
    }
    candidate
}

fn verify_file(path: &Path, expected: &str) -> Result<()> {
    let mut bytes = Vec::new();
    File::open(path)?.read_to_end(&mut bytes)?;
    let actual = crypto::sha256_hex(&bytes);
    if actual == expected {
        Ok(())
    } else {
        Err(Error::protocol(format!(
            "sha256 mismatch for {} (got {})",
            path.display(),
            &actual[..12]
        )))
    }
}

fn new_mid() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let hash = crypto::sha256_hex(&nanos.to_le_bytes());
    hash.chars().take(16).collect()
}

fn load_identity(path: Option<&Path>) -> Identity {
    let Some(path) = path else {
        return Identity::generate();
    };
    if let Ok(secret) = fs::read_to_string(path) {
        if let Ok(id) = Identity::from_secret_base64(&secret) {
            return id;
        }
    }
    let id = Identity::generate();
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = fs::create_dir_all(parent);
        }
    }
    if let Err(e) = fs::write(path, id.secret_base64()) {
        eprintln!(
            "{} cannot save identity: {e}",
            ui::paint("warn:", ui::YELLOW)
        );
    } else {
        println!(
            "{} new identity saved to {} (fp {})",
            ui::dim("•"),
            path.display(),
            id.fingerprint()
        );
    }
    id
}

fn default_name() -> String {
    let raw = std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .unwrap_or_else(|_| "anon".to_string());
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    match sanitize_name(&cleaned) {
        Some(n) => n,
        None => format!("anon{}{}", now_ts() % 100, "x"),
    }
}
