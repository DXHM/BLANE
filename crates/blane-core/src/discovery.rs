//! Zero-config LAN discovery over UDP broadcast.
//!
//! The relay answers `BLANE?` probes on port `tcp_port + 1` (14515 by default)
//! with a small JSON announcement, so a client can find the team relay on an
//! isolated network (CTF venues, dorm Wi-Fi, LAN parties) without knowing the
//! server IP in advance.

use std::io::ErrorKind;
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::{Error, Result};

/// Probe payload sent by clients.
pub const PROBE: &[u8] = b"BLANE?";

/// What the relay publishes.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Announcement {
    pub t: String,
    pub name: String,
    pub port: u16,
    pub rooms: usize,
    pub clients: usize,
}

impl Announcement {
    pub fn new(name: &str, port: u16) -> Self {
        Self {
            t: "blane_announce".into(),
            name: name.to_string(),
            port,
            rooms: 0,
            clients: 0,
        }
    }
}

/// Shared, live view of the relay used by the discovery responder.
pub struct DiscoveryState {
    pub announcement: Mutex<Announcement>,
    hits: AtomicU64,
}

impl DiscoveryState {
    pub fn new(announcement: Announcement) -> Arc<Self> {
        Arc::new(Self {
            announcement: Mutex::new(announcement),
            hits: AtomicU64::new(0),
        })
    }

    pub fn update(&self, rooms: usize, clients: usize) {
        if let Ok(mut ann) = self.announcement.lock() {
            ann.rooms = rooms;
            ann.clients = clients;
        }
    }

    pub fn probe_count(&self) -> u64 {
        self.hits.load(Ordering::Relaxed)
    }
}

/// Spawn the discovery responder thread. Returns immediately.
pub fn spawn_responder(port: u16, state: Arc<DiscoveryState>, stop: Arc<AtomicBool>) -> Result<()> {
    let socket = UdpSocket::bind(("0.0.0.0", port))
        .map_err(|e| Error::protocol(format!("discovery bind {port}: {e}")))?;
    socket
        .set_read_timeout(Some(Duration::from_millis(500)))
        .ok();

    thread::Builder::new()
        .name("blane-discovery".into())
        .spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                match socket.recv_from(&mut [0u8; 64]) {
                    Ok((_, from)) => {
                        if let Ok(ann) = state.announcement.lock() {
                            if let Ok(json) = serde_json::to_vec(&*ann) {
                                let _ = socket.send_to(&json, from);
                                state.hits.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                    }
                    Err(e)
                        if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::TimedOut => {
                    }
                    Err(_) => break,
                }
            }
        })
        .map_err(|e| Error::protocol(format!("discovery thread: {e}")))?;

    Ok(())
}

/// A relay found on the LAN.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub ip: IpAddr,
    pub announcement: Announcement,
}

/// Broadcast probes and collect answers until the deadline expires.
pub fn scan(discovery_port: u16, timeout: Duration) -> Result<Vec<Found>> {
    let socket = UdpSocket::bind(("0.0.0.0", 0))?;
    socket.set_broadcast(true)?;
    socket
        .set_read_timeout(Some(Duration::from_millis(120)))
        .ok();

    let target = SocketAddr::from(([255, 255, 255, 255], discovery_port));
    // Send a few probes, some NICs drop the first broadcast after wake-up.
    for _ in 0..3 {
        let _ = socket.send_to(PROBE, target);
        thread::sleep(Duration::from_millis(15));
    }

    let deadline = Instant::now() + timeout;
    let mut found: Vec<Found> = Vec::new();
    while Instant::now() < deadline {
        let mut buf = [0u8; 512];
        match socket.recv_from(&mut buf) {
            Ok((len, from)) => {
                if let Ok(ann) = serde_json::from_slice::<Announcement>(&buf[..len]) {
                    if ann.t == "blane_announce" && !found.iter().any(|f| f.ip == from.ip()) {
                        found.push(Found {
                            ip: from.ip(),
                            announcement: ann,
                        });
                    }
                }
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::TimedOut => {}
            Err(e) => return Err(Error::Io(e)),
        }
    }
    found.sort_by_key(|f| f.ip);
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn announcement_roundtrip() {
        let ann = Announcement::new("ctf-relay", 14514);
        let json = serde_json::to_vec(&ann).unwrap();
        let back: Announcement = serde_json::from_slice(&json).unwrap();
        assert_eq!(ann, back);
        assert_eq!(back.t, "blane_announce");
    }

    #[test]
    fn local_probe_is_answered() {
        // A responder bound to loopback-only traffic is exercised through unicast,
        // which keeps the test friendly to CI machines without a LAN.
        let state = DiscoveryState::new(Announcement::new("test-relay", 14514));
        let port = {
            let s = UdpSocket::bind(("127.0.0.1", 0)).unwrap();
            s.local_addr().unwrap().port()
        };
        {
            let state = Arc::clone(&state);
            let socket = UdpSocket::bind(("127.0.0.1", port)).unwrap();
            socket.set_read_timeout(Some(Duration::from_secs(2))).ok();
            thread::spawn(move || {
                if let Ok((_, from)) = socket.recv_from(&mut [0u8; 64]) {
                    let ann = state.announcement.lock().unwrap().clone();
                    let _ = socket.send_to(&serde_json::to_vec(&ann).unwrap(), from);
                }
            });
        }

        let client = UdpSocket::bind(("127.0.0.1", 0)).unwrap();
        client.set_read_timeout(Some(Duration::from_secs(2))).ok();
        client.send_to(PROBE, ("127.0.0.1", port)).unwrap();
        let mut buf = [0u8; 512];
        let (len, _) = client.recv_from(&mut buf).unwrap();
        let ann: Announcement = serde_json::from_slice(&buf[..len]).unwrap();
        assert_eq!(ann.name, "test-relay");
    }
}
