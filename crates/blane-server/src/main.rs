//! BLANE relay server.
//!
//! Terminates one encrypted session per client, keeps rooms, presence and a
//! bounded history, relays chat text and files (direct or room-wide), and
//! answers LAN discovery probes.

mod hub;
mod session;

#[cfg(test)]
mod tests;

use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use clap::Parser;

use blane_core::crypto::Identity;
use blane_core::discovery::{Announcement, DiscoveryState};
use blane_core::{DEFAULT_DISCOVERY_PORT, DEFAULT_PORT};
use hub::Hub;

#[derive(Parser, Debug)]
#[command(
    name = "blane-server",
    version,
    about = "BLANE relay: lightweight encrypted LAN chat for teams",
    long_about = None
)]
struct Args {
    /// Address to listen on, e.g. 0.0.0.0:14514
    #[arg(short, long, default_value = "0.0.0.0:14514")]
    bind: String,

    /// Name announced to clients and to LAN discovery
    #[arg(short, long, default_value = "BLANE Relay")]
    name: String,

    /// Message of the day shown to every joining client
    #[arg(long, default_value = "Welcome to BLANE — 局域网通信，端到端加密可选")]
    motd: String,

    /// Maximum number of simultaneous clients
    #[arg(long, default_value_t = 64)]
    max_clients: usize,

    /// How many text messages each room keeps for late joiners
    #[arg(long, default_value_t = 50)]
    history: usize,

    /// UDP port for LAN discovery (defaults to the TCP port + 1)
    #[arg(long)]
    discovery_port: Option<u16>,

    /// Disable the UDP discovery responder
    #[arg(long)]
    no_discovery: bool,

    /// Persist the relay identity in this file (created on first run)
    #[arg(long)]
    identity: Option<String>,

    /// Only print warnings and admin output
    #[arg(short, long)]
    quiet: bool,
}

fn main() {
    let args = Args::parse();
    let bind_addr = args.bind.clone();
    let port = if let Ok(addr) = bind_addr.parse::<std::net::SocketAddr>() {
        addr.port()
    } else {
        DEFAULT_PORT
    };

    let identity = load_identity(args.identity.as_deref());

    println!(
        r#"
 ____  _        _    _   _ _____
| __ )| |      / \  | \ | | ____|
|  _ \| |     / _ \ |  \| |  _|
| |_) | |___ / ___ \| |\  | |___
|____/|_____/_/   \_\_| \_|_____|

 BLANE relay v{}  ·  {}  ·  fp {}
"#,
        env!("CARGO_PKG_VERSION"),
        args.name,
        identity.fingerprint()
    );

    let listener = match TcpListener::bind(&bind_addr) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("[error] cannot bind {bind_addr}: {e}");
            std::process::exit(1);
        }
    };
    let local = listener
        .local_addr()
        .map(|a| a.to_string())
        .unwrap_or(bind_addr.clone());
    println!("[relay] listening on tcp://{local}");

    let stop = Arc::new(AtomicBool::new(false));
    let discovery_state = if args.no_discovery {
        None
    } else {
        let dport = args
            .discovery_port
            .unwrap_or_else(|| DEFAULT_DISCOVERY_PORT.max(port.saturating_add(1)));
        let state = DiscoveryState::new(Announcement::new(&args.name, port));
        match blane_core::discovery::spawn_responder(dport, Arc::clone(&state), Arc::clone(&stop)) {
            Ok(()) => {
                println!("[relay] discovery responder on udp://0.0.0.0:{dport}");
                Some(state)
            }
            Err(e) => {
                eprintln!("[warn] discovery disabled: {e}");
                None
            }
        }
    };

    let hub = Hub::new(
        &args.name,
        &args.motd,
        args.max_clients,
        args.history,
        discovery_state,
    );

    spawn_admin_console(Arc::clone(&hub));
    println!("[relay] admin console: /who  /rooms  /motd <text>  /kick <name>  /stop");
    println!("[relay] ready — waiting for clients\n");

    let quiet = args.quiet;
    let server_id = Arc::new(identity);
    for stream in listener.incoming() {
        match stream {
            Ok(stream) => {
                let peer = match stream.peer_addr() {
                    Ok(p) => p,
                    Err(_) => continue,
                };
                let hub = Arc::clone(&hub);
                let server_id = Arc::clone(&server_id);
                let quiet = quiet;
                std::thread::Builder::new()
                    .name(format!("blane-client-{}", peer))
                    .spawn(move || session::run(hub, server_id, stream, peer, quiet))
                    .ok();
            }
            Err(e) => {
                eprintln!("[warn] accept failed: {e}");
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
        }
    }

    stop.store(true, Ordering::Relaxed);
}

fn load_identity(path: Option<&str>) -> Identity {
    let Some(path) = path else {
        return Identity::generate();
    };
    if let Ok(secret) = std::fs::read_to_string(path) {
        if let Ok(id) = Identity::from_secret_base64(&secret) {
            println!("[relay] loaded identity from {path}");
            return id;
        }
        eprintln!("[warn] {path} is not a valid identity, generating a new one");
    }
    let id = Identity::generate();
    if let Err(e) = std::fs::write(path, id.secret_base64()) {
        eprintln!("[warn] cannot save identity to {path}: {e}");
    } else {
        println!("[relay] saved new identity to {path}");
    }
    id
}

fn spawn_admin_console(hub: Arc<Hub>) {
    std::thread::Builder::new()
        .name("blane-admin".into())
        .spawn(move || {
            use std::io::BufRead;
            let stdin = std::io::stdin();
            for line in stdin.lock().lines() {
                let Ok(line) = line else { break };
                let input = line.trim();
                if input.is_empty() {
                    continue;
                }
                let mut parts = input.splitn(2, ' ');
                let cmd = parts.next().unwrap_or("");
                let rest = parts.next().unwrap_or("").trim();

                match cmd {
                    "/who" => {
                        let (rooms, clients) = hub.counts();
                        println!("[admin] {clients} clients in {rooms} rooms");
                        for room in hub.room_list() {
                            let names = hub.room_names(&room.name);
                            println!("  #{} ({}): {}", room.name, room.members, names.join(", "));
                        }
                    }
                    "/rooms" => {
                        for room in hub.room_list() {
                            println!("  #{} — {} member(s)", room.name, room.members);
                        }
                    }
                    "/motd" => {
                        if rest.is_empty() {
                            println!("[admin] motd is: {}", hub.motd());
                        } else {
                            hub.set_motd(rest);
                            println!("[admin] motd updated");
                        }
                    }
                    "/kick" => {
                        if rest.is_empty() {
                            println!("[admin] usage: /kick <name>");
                        } else if hub.kick(rest) {
                            println!("[admin] kicked {rest}");
                        } else {
                            println!("[admin] no client named {rest}");
                        }
                    }
                    "/stop" => {
                        println!("[admin] shutting down");
                        std::process::exit(0);
                    }
                    "/help" => {
                        println!("[admin] /who /rooms /motd <text> /kick <name> /stop");
                    }
                    other => println!("[admin] unknown command {other}, try /help"),
                }
            }
        })
        .ok();
}
