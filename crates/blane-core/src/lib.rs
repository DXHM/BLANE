//! BLANE core: wire protocol, session crypto and LAN discovery.
//!
//! This crate contains everything that must behave identically on desktop,
//! server and mobile builds, and it deliberately avoids OS-specific APIs so it
//! cross-compiles to Windows, Linux and Android without extra glue.

pub mod crypto;
pub mod discovery;
pub mod frame;
pub mod protocol;

mod error;

pub use error::{Error, Result};

/// Protocol version spoken in the handshake and in every hello frame.
pub const PROTOCOL_VERSION: u32 = 1;

/// Default TCP port of the relay server.
pub const DEFAULT_PORT: u16 = 14514;

/// Default UDP port used for LAN discovery.
pub const DEFAULT_DISCOVERY_PORT: u16 = 14515;

/// Default room every client joins after the handshake.
pub const DEFAULT_ROOM: &str = "lobby";

/// Upper bound for a single encrypted frame (bytes on the wire, before base64).
pub const MAX_FRAME: usize = 96 * 1024;

/// Upper bound for a relayed file (bytes).
pub const MAX_FILE_SIZE: u64 = 64 * 1024 * 1024;
