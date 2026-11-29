//! Wire protocol definitions.
//!
//! The handshake is plain JSON (it must be readable before any key exists);
//! everything afterwards is JSON sealed inside the encrypted frame layer.
//! Field names are short but stable: they are the actual on-the-wire contract,
//! see `docs/PROTOCOL.md`.

use serde::{Deserialize, Serialize};

/// Plaintext greeting sent by the client right after TCP connect.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireHello {
    pub t: String,
    pub version: u32,
    pub name: String,
    pub room: String,
    /// Client X25519 public key, base64.
    pub pk: String,
    /// Client nonce, base64 (16 bytes).
    pub nonce: String,
}

impl WireHello {
    pub const TAG: &'static str = "hello";
}

/// Plaintext answer from the server, carrying the server key material.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireWelcome {
    pub t: String,
    pub version: u32,
    pub pk: String,
    pub nonce: String,
    pub server_name: String,
    pub motd: String,
    pub ts: u64,
}

impl WireWelcome {
    pub const TAG: &'static str = "welcome";
}

/// Messages a client may send inside the encrypted channel.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ClientMsg {
    /// Send to the current room, or a direct message when `to` is set.
    Text {
        room: Option<String>,
        to: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        /// End-to-end encrypted body (base64) when the room has a passphrase.
        #[serde(skip_serializing_if = "Option::is_none")]
        enc: Option<String>,
        ts: u64,
        mid: String,
    },
    Join {
        room: String,
    },
    Part {
        room: String,
    },
    Who {
        room: Option<String>,
    },
    Rooms,
    Nick {
        name: String,
    },
    Typing {
        room: Option<String>,
    },
    Ping {
        ts: u64,
    },
    FileOffer {
        id: String,
        name: String,
        size: u64,
        sha256: String,
        room: Option<String>,
        to: Option<String>,
    },
    FileChunk {
        id: String,
        seq: u32,
        /// base64 encoded raw bytes.
        data: String,
    },
    FileEnd {
        id: String,
    },
    FileCancel {
        id: String,
    },
}

/// Messages the server pushes to clients.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ServerMsg {
    Welcome {
        name: String,
        fingerprint: String,
        room: String,
        motd: String,
        room_list: Vec<RoomInfo>,
    },
    Text {
        room: String,
        from: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        enc: Option<String>,
        ts: u64,
        mid: String,
        direct: bool,
    },
    Joined {
        room: String,
        members: Vec<String>,
    },
    Parted {
        room: String,
    },
    Members {
        room: String,
        members: Vec<Member>,
    },
    Rooms {
        rooms: Vec<RoomInfo>,
    },
    Presence {
        room: String,
        name: String,
        /// `join` or `leave`
        event: String,
    },
    Typing {
        room: String,
        from: String,
    },
    Pong {
        ts: u64,
        server_ts: u64,
    },
    Notice {
        text: String,
    },
    Error {
        code: String,
        message: String,
    },
    FileOffer {
        id: String,
        name: String,
        size: u64,
        sha256: String,
        from: String,
        room: Option<String>,
        direct: bool,
    },
    FileChunk {
        id: String,
        seq: u32,
        data: String,
        from: String,
        room: Option<String>,
    },
    FileEnd {
        id: String,
        sha256: String,
        from: String,
        room: Option<String>,
    },
    FileCancel {
        id: String,
        from: String,
        room: Option<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RoomInfo {
    pub name: String,
    pub members: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Member {
    pub name: String,
    pub fingerprint: String,
    #[serde(default)]
    pub addr: String,
    pub joined_at: u64,
}

pub fn now_ts() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Accept only sane display names: 2..=20 chars, no control characters,
/// no whitespace, no `@`/`#`/`:` so commands stay unambiguous.
pub fn sanitize_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_start_matches('@');
    if trimmed.chars().count() < 2 || trimmed.chars().count() > 20 {
        return None;
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '@' | '#' | ':' | '/' | '\\'))
    {
        return None;
    }
    Some(trimmed.to_string())
}

/// Room names: `#` is stripped, ASCII letters/digits/`_`/`-`/CJK are allowed.
pub fn sanitize_room(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_start_matches('#');
    if trimmed.is_empty() || trimmed.chars().count() > 24 {
        return None;
    }
    if !trimmed
        .chars()
        .all(|c| c.is_alphanumeric() || c == '_' || c == '-' || c == ':')
    {
        return None;
    }
    Some(trimmed.to_lowercase())
}

/// File names are reduced to a safe basename.
pub fn sanitize_file_name(raw: &str) -> String {
    let base = raw
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("file")
        .trim()
        .trim_matches('.');
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .collect();
    if cleaned.is_empty() {
        "file".to_string()
    } else {
        cleaned.chars().take(120).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_message_roundtrip() {
        let msg = ClientMsg::Text {
            room: Some("lobby".into()),
            to: None,
            text: Some("你好 BLANE".into()),
            enc: None,
            ts: 1700000000,
            mid: "abc".into(),
        };
        let json = serde_json::to_string(&msg).unwrap();
        let back: ClientMsg = serde_json::from_str(&json).unwrap();
        match back {
            ClientMsg::Text { text, .. } => assert_eq!(text.as_deref(), Some("你好 BLANE")),
            _ => panic!("wrong variant"),
        }
        assert!(json.contains("\"t\":\"text\""));
    }

    #[test]
    fn encrypted_text_omits_plain_field() {
        let msg = ClientMsg::Text {
            room: None,
            to: Some("bob".into()),
            text: None,
            enc: Some("BASE64".into()),
            ts: 1,
            mid: "m".into(),
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(!json.contains("\"text\":"));
        assert!(json.contains("\"enc\""));
    }

    #[test]
    fn names_and_rooms_are_sanitized() {
        assert_eq!(sanitize_name("  Alice ").as_deref(), Some("Alice"));
        assert_eq!(sanitize_name("a"), None);
        assert_eq!(sanitize_name("bad name"), None);
        assert_eq!(sanitize_name("sys:admin"), None);
        assert_eq!(sanitize_room("#Team-A").as_deref(), Some("team-a"));
        assert_eq!(sanitize_room("../etc").as_deref(), None);
        assert_eq!(sanitize_room("中文房间").as_deref(), Some("中文房间"));
        assert_eq!(sanitize_file_name("../../etc/passwd"), "passwd");
    }
}
