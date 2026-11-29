//! BLANE terminal client: interactive chat, direct messages, file transfer,
//! optional end-to-end encrypted rooms and LAN discovery.

mod app;
mod ui;

use std::path::PathBuf;
use std::time::Duration;

use clap::{Parser, Subcommand};

use blane_core::crypto::Identity;
use blane_core::discovery;
use blane_core::{DEFAULT_DISCOVERY_PORT, DEFAULT_PORT, DEFAULT_ROOM};

#[derive(Parser, Debug)]
#[command(
    name = "blane-client",
    version,
    about = "BLANE client — encrypted LAN chat from the terminal",
    long_about = None
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,

    /// Relay address, e.g. 192.168.1.10:14514
    #[arg(short, long, default_value = "127.0.0.1:14514")]
    server: String,

    /// Your nickname (2-20 chars)
    #[arg(short, long)]
    name: Option<String>,

    /// Room to join first
    #[arg(short, long, default_value = DEFAULT_ROOM)]
    room: String,

    /// Room passphrase: enables end-to-end encryption for that room
    #[arg(short, long)]
    key: Option<String>,

    /// Identity file (created on first run, reused afterwards)
    #[arg(long)]
    identity: Option<PathBuf>,

    /// Where received files are stored
    #[arg(long, default_value = "blane_downloads")]
    downloads: PathBuf,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Connect to a relay and start chatting (same as running without a command)
    Chat {
        #[arg(short, long, default_value = "127.0.0.1:14514")]
        server: String,
        #[arg(short, long)]
        name: Option<String>,
        #[arg(short, long, default_value = DEFAULT_ROOM)]
        room: String,
        #[arg(short, long)]
        key: Option<String>,
        #[arg(long)]
        identity: Option<PathBuf>,
        #[arg(long, default_value = "blane_downloads")]
        downloads: PathBuf,
    },
    /// Broadcast-probe the LAN for relays
    Discover {
        #[arg(long, default_value_t = DEFAULT_DISCOVERY_PORT)]
        port: u16,
        #[arg(long, default_value_t = 2)]
        timeout: u64,
    },
    /// Print a fresh node identity (base64 secret + fingerprint)
    Keygen,
}

fn main() {
    let cli = Cli::parse();

    match cli.command {
        Some(Command::Discover { port, timeout }) => {
            println!("Scanning UDP {port} for BLANE relays ({timeout}s)...");
            let found = discovery::scan(port, Duration::from_secs(timeout)).unwrap_or_default();
            if found.is_empty() {
                println!("No relay answered. Check that the server is running, discovery is enabled, and the LAN allows broadcast.");
            } else {
                println!("{:<16} {:<20} {:>6} {:>7}", "IP", "RELAY", "PORTS", "PEERS");
                for f in found {
                    println!(
                        "{:<16} {:<20} {:>6} {:>7}",
                        f.ip.to_string(),
                        f.announcement.name,
                        f.announcement.port,
                        f.announcement.clients
                    );
                }
            }
        }
        Some(Command::Keygen) => {
            let id = Identity::generate();
            println!("secret: {}", id.secret_base64());
            println!("public: {}", id.public_base64());
            println!("fingerprint: {}", id.fingerprint());
        }
        Some(Command::Chat {
            server,
            name,
            room,
            key,
            identity,
            downloads,
        }) => {
            app::run(app::Config {
                server,
                name,
                room,
                room_key: key,
                identity,
                downloads,
            });
        }
        None => {
            app::run(app::Config {
                server: cli.server,
                name: cli.name,
                room: cli.room,
                room_key: cli.key,
                identity: cli.identity,
                downloads: cli.downloads,
            });
        }
    }
}

/// Default port helper re-exported for the `--server host` shorthand.
pub fn with_default_port(host: &str) -> String {
    if host.contains(':') {
        host.to_string()
    } else {
        format!("{host}:{DEFAULT_PORT}")
    }
}
