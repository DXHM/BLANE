use std::collections::{HashMap, HashSet, VecDeque};
use std::net::TcpStream;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};

use blane_core::discovery::DiscoveryState;
use blane_core::protocol::{
    now_ts, sanitize_file_name, sanitize_name, sanitize_room, Member, RoomInfo, ServerMsg,
};
use blane_core::{Error, Result, MAX_FILE_SIZE};

/// What the per-client writer thread is asked to do.
pub enum Outgoing {
    Msg(ServerMsg),
    Close,
}

#[derive(Clone)]
pub struct ClientHandle {
    pub id: u64,
    pub name: String,
    pub fingerprint: String,
    pub addr: String,
    pub joined_at: u64,
    tx: Sender<Outgoing>,
    ctrl: Arc<TcpStream>,
}

struct Room {
    members: HashSet<u64>,
    topic: Option<String>,
    history: VecDeque<HistoryItem>,
}

struct HistoryItem {
    from: String,
    text: Option<String>,
    enc: Option<String>,
    ts: u64,
    mid: String,
    direct: bool,
}

struct Transfer {
    owner: u64,
    size: u64,
    received: u64,
    name: String,
    sha256: String,
    room: Option<String>,
    to: Option<String>,
}

#[derive(Default)]
struct State {
    clients: HashMap<u64, ClientHandle>,
    rooms: HashMap<String, Room>,
    transfers: HashMap<String, Transfer>,
}

pub struct Hub {
    pub name: String,
    motd: Mutex<String>,
    state: Mutex<State>,
    next_id: AtomicU64,
    pub max_clients: usize,
    pub history_limit: usize,
    discovery: Option<Arc<DiscoveryState>>,
}

impl Hub {
    pub fn new(
        name: &str,
        motd: &str,
        max_clients: usize,
        history_limit: usize,
        discovery: Option<Arc<DiscoveryState>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            name: name.to_string(),
            motd: Mutex::new(motd.to_string()),
            state: Mutex::new(State::default()),
            next_id: AtomicU64::new(1),
            max_clients,
            history_limit,
            discovery,
        })
    }

    pub fn motd(&self) -> String {
        self.motd.lock().map(|m| m.clone()).unwrap_or_default()
    }

    pub fn set_motd(&self, text: &str) {
        if let Ok(mut m) = self.motd.lock() {
            *m = text.to_string();
        }
    }

    fn touch_discovery(&self) {
        if let Some(d) = &self.discovery {
            if let Ok(state) = self.state.lock() {
                d.update(state.rooms.len(), state.clients.len());
            }
        }
    }

    /// Register a freshly handshaked client. Returns its id and the channel
    /// the writer thread must read.
    pub fn register(
        &self,
        name: &str,
        fingerprint: &str,
        addr: &str,
        room: &str,
        ctrl: Arc<TcpStream>,
    ) -> Result<(u64, Receiver<Outgoing>, Vec<ServerMsg>)> {
        let clean_name = sanitize_name(name)
            .ok_or_else(|| Error::protocol("invalid nickname (2-20 chars, no spaces)"))?;
        let clean_room = sanitize_room(room).ok_or_else(|| Error::protocol("invalid room name"))?;

        let (tx, rx) = mpsc::channel();

        let mut state = self.state.lock().unwrap();
        if state.clients.len() >= self.max_clients {
            return Err(Error::protocol("relay is full"));
        }
        if state
            .clients
            .values()
            .any(|c| c.name.eq_ignore_ascii_case(&clean_name))
        {
            return Err(Error::protocol(format!("nickname `{clean_name}` is taken")));
        }

        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let handle = ClientHandle {
            id,
            name: clean_name.clone(),
            fingerprint: fingerprint.to_string(),
            addr: addr.to_string(),
            joined_at: now_ts(),
            tx,
            ctrl,
        };
        state.clients.insert(id, handle);

        {
            let room = state
                .rooms
                .entry(clean_room.clone())
                .or_insert_with(|| Room {
                    members: HashSet::new(),
                    topic: None,
                    history: VecDeque::new(),
                });
            room.members.insert(id);
        }

        let room_list = room_list_of(&state);
        let history = state
            .rooms
            .get(&clean_room)
            .map(|room| {
                room.history
                    .iter()
                    .map(|h| ServerMsg::Text {
                        room: clean_room.clone(),
                        from: h.from.clone(),
                        text: h.text.clone(),
                        enc: h.enc.clone(),
                        ts: h.ts,
                        mid: h.mid.clone(),
                        direct: h.direct,
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        drop(state);

        self.touch_discovery();

        let mut initial = vec![ServerMsg::Welcome {
            name: clean_name.clone(),
            fingerprint: fingerprint.to_string(),
            room: clean_room.clone(),
            motd: self.motd(),
            room_list,
        }];
        initial.push(ServerMsg::Joined {
            room: clean_room.clone(),
            members: self.room_names(&clean_room),
        });
        initial.extend(history.into_iter().take(20));

        Ok((id, rx, initial))
    }

    pub fn unregister(&self, id: u64) {
        let (name, rooms) = {
            let mut state = self.state.lock().unwrap();
            let Some(handle) = state.clients.remove(&id) else {
                return;
            };
            let mut rooms = Vec::new();
            for (room_name, room) in state.rooms.iter_mut() {
                if room.members.remove(&id) {
                    rooms.push(room_name.clone());
                }
            }
            state.transfers.retain(|_, t| t.owner != id);
            state.rooms.retain(|_, r| !r.members.is_empty());
            (handle.name, rooms)
        };

        for room in &rooms {
            self.broadcast_room(
                room,
                ServerMsg::Presence {
                    room: room.clone(),
                    name: name.clone(),
                    event: "leave".into(),
                },
                None,
            );
            self.push_members(room);
        }
        self.touch_discovery();
    }

    pub fn rename(&self, id: u64, new_name: &str) -> Result<()> {
        let clean = sanitize_name(new_name)
            .ok_or_else(|| Error::protocol("invalid nickname (2-20 chars, no spaces)"))?;
        let mut state = self.state.lock().unwrap();
        if state.clients.contains_key(&id)
            && state
                .clients
                .values()
                .any(|c| c.id != id && c.name.eq_ignore_ascii_case(&clean))
        {
            return Err(Error::protocol(format!("nickname `{clean}` is taken")));
        }
        let rooms: Vec<String> = state
            .rooms
            .iter()
            .filter(|(_, r)| r.members.contains(&id))
            .map(|(n, _)| n.clone())
            .collect();
        if let Some(handle) = state.clients.get_mut(&id) {
            handle.name = clean.clone();
        }
        drop(state);

        for room in rooms {
            self.broadcast_room(
                &room,
                ServerMsg::Notice {
                    text: format!("`{clean}` 修改了昵称"),
                },
                None,
            );
            self.push_members(&room);
        }
        Ok(())
    }

    pub fn send(&self, id: u64, msg: ServerMsg) {
        let tx = {
            let state = self.state.lock().unwrap();
            state.clients.get(&id).map(|c| c.tx.clone())
        };
        if let Some(tx) = tx {
            let _ = tx.send(Outgoing::Msg(msg));
        }
    }

    pub fn kick(&self, name: &str) -> bool {
        let id = {
            let state = self.state.lock().unwrap();
            state
                .clients
                .values()
                .find(|c| c.name.eq_ignore_ascii_case(name))
                .map(|c| c.id)
        };
        if let Some(id) = id {
            self.send(
                id,
                ServerMsg::Error {
                    code: "kicked".into(),
                    message: "你已被管理员移出服务器".into(),
                },
            );
            self.close(id);
            true
        } else {
            false
        }
    }

    pub fn close(&self, id: u64) {
        let (tx, ctrl) = {
            let state = self.state.lock().unwrap();
            match state.clients.get(&id) {
                Some(c) => (Some(c.tx.clone()), Some(Arc::clone(&c.ctrl))),
                None => (None, None),
            }
        };
        if let Some(tx) = tx {
            let _ = tx.send(Outgoing::Close);
        }
        if let Some(ctrl) = ctrl {
            let _ = ctrl.shutdown(std::net::Shutdown::Both);
        }
    }

    pub fn broadcast_room(&self, room: &str, msg: ServerMsg, except: Option<u64>) {
        let targets: Vec<Sender<Outgoing>> = {
            let state = self.state.lock().unwrap();
            state
                .rooms
                .get(room)
                .map(|r| {
                    r.members
                        .iter()
                        .filter(|id| Some(**id) != except)
                        .filter_map(|id| state.clients.get(id).map(|c| c.tx.clone()))
                        .collect()
                })
                .unwrap_or_default()
        };
        for tx in targets {
            let _ = tx.send(Outgoing::Msg(msg.clone()));
        }
    }

    pub fn send_direct(&self, to_name: &str, msg: ServerMsg) -> bool {
        let tx = {
            let state = self.state.lock().unwrap();
            state
                .clients
                .values()
                .find(|c| c.name.eq_ignore_ascii_case(to_name))
                .map(|c| c.tx.clone())
        };
        match tx {
            Some(tx) => {
                let _ = tx.send(Outgoing::Msg(msg));
                true
            }
            None => false,
        }
    }

    pub fn room_names(&self, room: &str) -> Vec<String> {
        let state = self.state.lock().unwrap();
        let mut names: Vec<String> = state
            .rooms
            .get(room)
            .map(|r| {
                r.members
                    .iter()
                    .filter_map(|id| state.clients.get(id).map(|c| c.name.clone()))
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }

    pub fn push_members(&self, room: &str) {
        let members = self.members(room);
        self.broadcast_room(
            room,
            ServerMsg::Members {
                room: room.to_string(),
                members,
            },
            None,
        );
    }

    pub fn members(&self, room: &str) -> Vec<Member> {
        let state = self.state.lock().unwrap();
        let mut out: Vec<Member> = state
            .rooms
            .get(room)
            .map(|r| {
                r.members
                    .iter()
                    .filter_map(|id| {
                        state.clients.get(id).map(|c| Member {
                            name: c.name.clone(),
                            fingerprint: c.fingerprint.clone(),
                            addr: c.addr.clone(),
                            joined_at: c.joined_at,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }

    pub fn room_list(&self) -> Vec<RoomInfo> {
        let state = self.state.lock().unwrap();
        room_list_of(&state)
    }

    pub fn counts(&self) -> (usize, usize) {
        let state = self.state.lock().unwrap();
        (state.rooms.len(), state.clients.len())
    }

    pub fn client_name(&self, id: u64) -> Option<String> {
        let state = self.state.lock().unwrap();
        state.clients.get(&id).map(|c| c.name.clone())
    }

    /// Add a client to another room, seeding it with recent history.
    pub fn join_room(&self, id: u64, raw_room: &str) -> Result<String> {
        let room_name =
            sanitize_room(raw_room).ok_or_else(|| Error::protocol("invalid room name"))?;
        {
            let mut state = self.state.lock().unwrap();
            if !state.clients.contains_key(&id) {
                return Err(Error::protocol("unknown client"));
            }
            let room = state
                .rooms
                .entry(room_name.clone())
                .or_insert_with(|| Room {
                    members: HashSet::new(),
                    topic: None,
                    history: VecDeque::new(),
                });
            if !room.members.insert(id) {
                return Err(Error::protocol("already in that room"));
            }
        }
        self.touch_discovery();
        self.send(
            id,
            ServerMsg::Joined {
                room: room_name.clone(),
                members: self.room_names(&room_name),
            },
        );
        if let Some(name) = self.client_name(id) {
            self.broadcast_room(
                &room_name,
                ServerMsg::Presence {
                    room: room_name.clone(),
                    name,
                    event: "join".into(),
                },
                Some(id),
            );
            self.broadcast_room(
                &room_name,
                ServerMsg::Notice {
                    text: format!("`{}` 加入了房间", self.client_name(id).unwrap_or_default()),
                },
                Some(id),
            );
        }
        self.push_members(&room_name);
        Ok(room_name)
    }

    pub fn part_room(&self, id: u64, raw_room: &str) -> Result<()> {
        let room_name =
            sanitize_room(raw_room).ok_or_else(|| Error::protocol("invalid room name"))?;
        {
            let mut state = self.state.lock().unwrap();
            if let Some(room) = state.rooms.get_mut(&room_name) {
                if !room.members.remove(&id) {
                    return Err(Error::protocol("not in that room"));
                }
            } else {
                return Err(Error::protocol("unknown room"));
            }
            state.rooms.retain(|_, r| !r.members.is_empty());
        }
        self.send(
            id,
            ServerMsg::Parted {
                room: room_name.clone(),
            },
        );
        if let Some(name) = self.client_name(id) {
            self.broadcast_room(
                &room_name,
                ServerMsg::Presence {
                    room: room_name.clone(),
                    name,
                    event: "leave".into(),
                },
                None,
            );
        }
        self.push_members(&room_name);
        self.touch_discovery();
        Ok(())
    }

    /// Store a text message in room history (bounded).
    pub fn remember(
        &self,
        room: &str,
        from: &str,
        text: Option<String>,
        enc: Option<String>,
        ts: u64,
        mid: &str,
    ) {
        let mut state = self.state.lock().unwrap();
        if let Some(room) = state.rooms.get_mut(room) {
            room.history.push_back(HistoryItem {
                from: from.to_string(),
                text,
                enc,
                ts,
                mid: mid.to_string(),
                direct: false,
            });
            while room.history.len() > self.history_limit {
                room.history.pop_front();
            }
        }
    }

    /// Register a transfer so chunks can be validated against its owner.
    #[allow(clippy::too_many_arguments)]
    pub fn start_transfer(
        &self,
        id: &str,
        owner: u64,
        name: &str,
        size: u64,
        sha256: &str,
        room: Option<String>,
        to: Option<String>,
    ) -> Result<()> {
        if size > MAX_FILE_SIZE {
            return Err(Error::protocol("file exceeds the relay limit"));
        }
        let mut state = self.state.lock().unwrap();
        if state.transfers.contains_key(id) {
            return Err(Error::protocol("duplicate transfer id"));
        }
        state.transfers.insert(
            id.to_string(),
            Transfer {
                owner,
                size,
                received: 0,
                name: sanitize_file_name(name),
                sha256: sha256.to_string(),
                room,
                to,
            },
        );
        Ok(())
    }

    /// Validate and account a chunk. Returns routing info when it is legitimate.
    pub fn accept_chunk(
        &self,
        id: &str,
        owner: u64,
        len: usize,
    ) -> Result<(Option<String>, Option<String>)> {
        let mut state = self.state.lock().unwrap();
        let transfer = state
            .transfers
            .get_mut(id)
            .ok_or_else(|| Error::protocol("unknown transfer"))?;
        if transfer.owner != owner {
            return Err(Error::protocol("transfer belongs to another client"));
        }
        transfer.received += len as u64;
        if transfer.received > transfer.size {
            return Err(Error::protocol("transfer exceeded declared size"));
        }
        Ok((transfer.room.clone(), transfer.to.clone()))
    }

    pub fn finish_transfer(
        &self,
        id: &str,
        owner: u64,
    ) -> Result<(Option<String>, Option<String>)> {
        let mut state = self.state.lock().unwrap();
        match state.transfers.get(id) {
            Some(t) if t.owner == owner => {
                let route = (t.room.clone(), t.to.clone());
                state.transfers.remove(id);
                Ok(route)
            }
            Some(_) => Err(Error::protocol("transfer belongs to another client")),
            None => Err(Error::protocol("unknown transfer")),
        }
    }

    pub fn transfer_name(&self, id: &str) -> Option<String> {
        let state = self.state.lock().unwrap();
        state.transfers.get(id).map(|t| t.name.clone())
    }

    pub fn transfer_sha256(&self, id: &str) -> Option<String> {
        let state = self.state.lock().unwrap();
        state.transfers.get(id).map(|t| t.sha256.clone())
    }

    pub fn cancel_transfer(
        &self,
        id: &str,
        owner: u64,
    ) -> Result<(Option<String>, Option<String>)> {
        self.finish_transfer(id, owner)
    }
}

fn room_list_of(state: &State) -> Vec<RoomInfo> {
    let mut list: Vec<RoomInfo> = state
        .rooms
        .iter()
        .map(|(name, room)| RoomInfo {
            name: name.clone(),
            members: room.members.len(),
            topic: room.topic.clone(),
        })
        .collect();
    list.sort_by(|a, b| a.name.cmp(&b.name));
    list
}
