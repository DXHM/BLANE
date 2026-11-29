//! Tiny ANSI helper. We avoid pulling a full TUI stack: the goal is a readable
//! chat log that also works when stdout is piped into a file.

use std::sync::OnceLock;

use chrono::{Local, TimeZone};

const RESET: &str = "\x1b[0m";
pub const DIM: &str = "\x1b[2m";
pub const BOLD: &str = "\x1b[1m";
pub const RED: &str = "\x1b[31m";
pub const GREEN: &str = "\x1b[32m";
pub const YELLOW: &str = "\x1b[33m";
pub const BLUE: &str = "\x1b[34m";
pub const MAGENTA: &str = "\x1b[35m";
pub const CYAN: &str = "\x1b[36m";

pub fn color_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        if std::env::var_os("NO_COLOR").is_some() {
            return false;
        }
        #[cfg(windows)]
        {
            // Modern Windows Terminal / VS Code terminal understand ANSI;
            // legacy conhost without VT enabled does not, so stay plain there.
            std::env::var_os("WT_SESSION").is_some()
                || std::env::var_os("TERM_PROGRAM").is_some()
                || std::env::var_os("ANSICON").is_some()
        }
        #[cfg(not(windows))]
        {
            true
        }
    })
}

pub fn paint(text: &str, style: &str) -> String {
    if color_enabled() {
        format!("{style}{text}{RESET}")
    } else {
        text.to_string()
    }
}

pub fn dim(text: &str) -> String {
    paint(text, DIM)
}

pub fn bold(text: &str) -> String {
    paint(text, BOLD)
}

/// Deterministic colour per nickname so people stay recognisable.
pub fn name_color(name: &str) -> &'static str {
    let palette = [CYAN, GREEN, YELLOW, MAGENTA, BLUE];
    let mut hash: u32 = 2166136261;
    for byte in name.as_bytes() {
        hash ^= *byte as u32;
        hash = hash.wrapping_mul(16777619);
    }
    palette[(hash as usize) % palette.len()]
}

pub fn hms(ts: u64) -> String {
    match Local.timestamp_opt(ts as i64, 0).single() {
        Some(dt) => dt.format("%H:%M:%S").to_string(),
        None => "--:--:--".to_string(),
    }
}

pub fn human_size(bytes: u64) -> String {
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

pub const BANNER: &str = r#"
 ____  _        _    _   _ _____
| __ )| |      / \  | \ | | ____|
|  _ \| |     / _ \ |  \| |  _|
| |_) | |___ / ___ \| |\  | |___
|____/|_____/_/   \_\_| \_|_____|
"#;

pub fn help_text() -> String {
    let rows: [(&str, &str); 13] = [
        ("/help", "show this help 显示帮助"),
        ("/who", "members of the current room"),
        ("/rooms", "list rooms on the relay"),
        ("/join #room", "join another room"),
        ("/part", "leave the current room"),
        ("/msg @name text", "direct message to one peer"),
        ("/file <path>", "send a file to the current room"),
        ("/nick <name>", "change nickname"),
        ("/key <pass>", "set room passphrase (end-to-end encryption)"),
        ("/me <action>", "emote, e.g. /me 正在调试 payload"),
        ("/ping", "round-trip check to the relay"),
        ("/clear", "clear the screen"),
        ("/quit", "leave the relay"),
    ];
    let mut out = String::from("Commands:\n");
    for (cmd, desc) in rows {
        out.push_str(&format!("  {:<16} {}\n", paint(cmd, CYAN), desc));
    }
    out
}
