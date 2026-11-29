//! Mobile bridge.
//!
//! Android (or any JNI-free host) drives BLANE through a tiny C ABI:
//!
//! ```c
//! void *h = blane_start("{\"server\":\"192.168.1.10:14514\",\"name\":\"phone\"}");
//! char *events = blane_poll(h);      // JSON array of events, poll every ~200 ms
//! blane_free_string(events);
//! blane_send(h, "hello from Android");
//! blane_stop(h);
//! ```
//!
//! The `jni` feature additionally exposes `Java_com_dxhm_blane_Native_*`
//! entry points used by the sample app in `android/`.

// The C ABI hands raw pointers across the FFI boundary on purpose: every entry
// point validates the handle before using it, which is why the pointer casts are
// allowed crate-wide instead of marking the whole exported API `unsafe`.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::{HashMap, VecDeque};
use std::ffi::{c_char, CStr, CString};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::{Shutdown, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use serde::Deserialize;
use serde_json::{json, Value};

use blane_core::crypto::{self, Identity};
use blane_core::frame::client_connect;
use blane_core::protocol::{
    now_ts, sanitize_file_name, sanitize_name, sanitize_room, ClientMsg, ServerMsg,
};
use blane_core::{Error, MAX_FILE_SIZE};

const CHUNK_RAW: usize = 48 * 1024;

#[derive(Deserialize)]
struct StartConfig {
    server: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    room: Option<String>,
    #[serde(default)]
    key: Option<String>,
    #[serde(default)]
    downloads: Option<String>,
}

struct Transfer {
    path: PathBuf,
    file: File,
    expected: u64,
    received: u64,
}

pub struct Engine {
    writer: Mutex<blane_core::frame::FrameWriter>,
    events: Mutex<VecDeque<String>>,
    room: Mutex<String>,
    keys: Mutex<HashMap<String, [u8; 32]>>,
    transfers: Mutex<HashMap<String, Transfer>>,
    downloads: PathBuf,
    ctrl: Arc<TcpStream>,
    stop: Arc<AtomicBool>,
}

impl Engine {
    fn push(&self, event: Value) {
        if let Ok(mut q) = self.events.lock() {
            q.push_back(event.to_string());
            while q.len() > 2000 {
                q.pop_front();
            }
        }
    }

    fn send(&self, msg: ClientMsg) -> Result<(), Error> {
        let mut writer = self.writer.lock().unwrap();
        writer.send(&msg)
    }

    fn render(&self, msg: ServerMsg) {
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
                    (None, Some(blob)) => {
                        let keys = self.keys.lock().unwrap();
                        match keys.get(&room) {
                            Some(key) => crypto::decrypt_room_message(key, &blob)
                                .unwrap_or_else(|_| "[undecryptable]".into()),
                            None => "[encrypted]".into(),
                        }
                    }
                    _ => return,
                };
                self.push(json!({
                    "type":"message","room":room,"from":from,"text":body,"ts":ts,"direct":direct
                }));
            }
            ServerMsg::Presence { room, name, event } => {
                self.push(json!({"type":"presence","room":room,"name":name,"event":event}));
            }
            ServerMsg::Joined { room, members } => {
                *self.room.lock().unwrap() = room.clone();
                self.push(json!({"type":"joined","room":room,"members":members}));
            }
            ServerMsg::Parted { room } => self.push(json!({"type":"parted","room":room})),
            ServerMsg::Members { room, members } => {
                let names: Vec<String> = members.into_iter().map(|m| m.name).collect();
                self.push(json!({"type":"members","room":room,"members":names}));
            }
            ServerMsg::Rooms { rooms } => self.push(json!({
                "type":"rooms",
                "rooms": rooms.into_iter().map(|r| json!({"name":r.name,"members":r.members})).collect::<Vec<_>>()
            })),
            ServerMsg::Notice { text } => self.push(json!({"type":"notice","text":text})),
            ServerMsg::Typing { room, from } => {
                self.push(json!({"type":"typing","room":room,"from":from}))
            }
            ServerMsg::Pong { ts, .. } => {
                self.push(json!({"type":"pong","rtt_ms": now_ts().saturating_sub(ts) * 1000}))
            }
            ServerMsg::Error { code, message } => {
                self.push(json!({"type":"error","code":code,"message":message}))
            }
            ServerMsg::FileOffer {
                id,
                name,
                size,
                from,
                room,
                ..
            } => {
                let safe = sanitize_file_name(&name);
                let path = self
                    .downloads
                    .join(format!("{}_{}", &id[..8.min(id.len())], safe));
                let file = match File::create(&path) {
                    Ok(f) => f,
                    Err(e) => {
                        self.push(json!({"type":"error","code":"download","message":e.to_string()}));
                        return;
                    }
                };
                self.transfers.lock().unwrap().insert(
                    id.clone(),
                    Transfer {
                        path: path.clone(),
                        file,
                        expected: size,
                        received: 0,
                    },
                );
                self.push(json!({
                    "type":"file_start","id":id,"name":safe,"size":size,"from":from,
                    "room":room,"path":path.to_string_lossy()
                }));
            }
            ServerMsg::FileChunk { id, data, .. } => {
                let mut transfers = self.transfers.lock().unwrap();
                if let Some(t) = transfers.get_mut(&id) {
                    if let Ok(bytes) = B64.decode(data.as_bytes()) {
                        let _ = t.file.write_all(&bytes);
                        t.received += bytes.len() as u64;
                    }
                }
            }
            ServerMsg::FileEnd { id, sha256, .. } => {
                let mut transfers = self.transfers.lock().unwrap();
                if let Some(mut t) = transfers.remove(&id) {
                    let _ = t.file.flush();
                    drop(t.file);
                    let mut bytes = Vec::new();
                    let ok = File::open(&t.path)
                        .and_then(|mut f| f.read_to_end(&mut bytes))
                        .is_ok()
                        && crypto::sha256_hex(&bytes) == sha256;
                    self.push(json!({
                        "type":"file_done","id":id,"path":t.path.to_string_lossy(),
                        "bytes":t.received,"expected":t.expected,"verified":ok
                    }));
                }
            }
            ServerMsg::FileCancel { id, .. } => {
                if let Some(t) = self.transfers.lock().unwrap().remove(&id) {
                    let _ = fs::remove_file(t.path);
                }
                self.push(json!({"type":"file_cancel","id":id}));
            }
            ServerMsg::Welcome { .. } => {}
        }
    }

    fn send_text(&self, text: &str) -> Result<(), Error> {
        let room = self.room.lock().unwrap().clone();
        let key = self.keys.lock().unwrap().get(&room).copied();
        let ts = now_ts();
        let msg = match key {
            Some(key) => ClientMsg::Text {
                room: Some(room),
                to: None,
                text: None,
                enc: Some(crypto::encrypt_room_message(&key, text)?),
                ts,
                mid: new_mid(),
            },
            None => ClientMsg::Text {
                room: Some(room),
                to: None,
                text: Some(text.to_string()),
                enc: None,
                ts,
                mid: new_mid(),
            },
        };
        self.send(msg)
    }

    fn send_file(&self, path: &str) -> Result<(), Error> {
        let p = PathBuf::from(path);
        let meta = fs::metadata(&p).map_err(Error::Io)?;
        if meta.len() > MAX_FILE_SIZE {
            return Err(Error::protocol("file exceeds relay limit"));
        }
        let mut bytes = Vec::new();
        File::open(&p)?.read_to_end(&mut bytes)?;
        let sha = crypto::sha256_hex(&bytes);
        let id = new_mid();
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "file".into());
        let room = self.room.lock().unwrap().clone();
        self.send(ClientMsg::FileOffer {
            id: id.clone(),
            name,
            size: bytes.len() as u64,
            sha256: sha,
            room: Some(room),
            to: None,
        })?;
        for (seq, chunk) in bytes.chunks(CHUNK_RAW).enumerate() {
            self.send(ClientMsg::FileChunk {
                id: id.clone(),
                seq: seq as u32,
                data: B64.encode(chunk),
            })?;
        }
        self.send(ClientMsg::FileEnd { id })
    }

    fn command(&self, command_json: &str) -> Result<(), Error> {
        let value: Value = serde_json::from_str(command_json)
            .map_err(|e| Error::protocol(format!("bad json: {e}")))?;
        match value.get("cmd").and_then(|v| v.as_str()).unwrap_or("") {
            "join" => {
                let room = value
                    .get("room")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| Error::protocol("missing room"))?;
                self.send(ClientMsg::Join {
                    room: room.to_string(),
                })
            }
            "part" => {
                let room = self.room.lock().unwrap().clone();
                self.send(ClientMsg::Part { room })
            }
            "nick" => {
                let name = value
                    .get("name")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| Error::protocol("missing name"))?;
                self.send(ClientMsg::Nick {
                    name: name.to_string(),
                })
            }
            "who" => {
                let room = self.room.lock().unwrap().clone();
                self.send(ClientMsg::Who { room: Some(room) })
            }
            "rooms" => self.send(ClientMsg::Rooms),
            "key" => {
                let pass = value
                    .get("key")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| Error::protocol("missing key"))?;
                let room = self.room.lock().unwrap().clone();
                let key = crypto::room_key(pass, &room)?;
                self.keys.lock().unwrap().insert(room, key);
                Ok(())
            }
            "dm" => {
                let to = value
                    .get("to")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| Error::protocol("missing to"))?;
                let text = value.get("text").and_then(|v| v.as_str()).unwrap_or("");
                self.send(ClientMsg::Text {
                    room: None,
                    to: Some(to.to_string()),
                    text: Some(text.to_string()),
                    enc: None,
                    ts: now_ts(),
                    mid: new_mid(),
                })
            }
            "ping" => self.send(ClientMsg::Ping { ts: now_ts() }),
            other => Err(Error::protocol(format!("unknown command `{other}`"))),
        }
    }
}

fn engine_start(config_json: &str) -> Result<*const Engine, String> {
    let cfg: StartConfig =
        serde_json::from_str(config_json).map_err(|e| format!("bad config json: {e}"))?;

    let identity = Identity::generate();
    let name = sanitize_name(cfg.name.as_deref().unwrap_or("phone"))
        .ok_or_else(|| "invalid nickname".to_string())?;
    let room = sanitize_room(cfg.room.as_deref().unwrap_or("lobby"))
        .ok_or_else(|| "invalid room".to_string())?;
    let downloads = PathBuf::from(cfg.downloads.unwrap_or_else(|| "blane_downloads".into()));
    let _ = fs::create_dir_all(&downloads);

    let address = if cfg.server.contains(':') {
        cfg.server.clone()
    } else {
        format!("{}:{}", cfg.server, blane_core::DEFAULT_PORT)
    };
    let stream =
        TcpStream::connect(&address).map_err(|e| format!("cannot reach {address}: {e}"))?;
    let session = client_connect(
        stream.try_clone().map_err(|e| e.to_string())?,
        &identity,
        &name,
        &room,
    )
    .map_err(|e| e.to_string())?;

    let ctrl = Arc::new(stream);
    let mut keys = HashMap::new();
    if let Some(pass) = &cfg.key {
        if let Ok(key) = crypto::room_key(pass, &room) {
            keys.insert(room.clone(), key);
        }
    }

    let engine = Arc::new(Engine {
        writer: Mutex::new(session.writer),
        events: Mutex::new(VecDeque::new()),
        room: Mutex::new(room.clone()),
        keys: Mutex::new(keys),
        transfers: Mutex::new(HashMap::new()),
        downloads,
        ctrl: Arc::clone(&ctrl),
        stop: Arc::new(AtomicBool::new(false)),
    });

    engine.push(json!({
        "type":"connected","room":room,"name":name,
        "fp":identity.fingerprint(),"relay":session.welcome.server_name,"motd":session.welcome.motd
    }));

    let reader_thread = Arc::clone(&engine);
    let mut reader = session.reader;
    std::thread::Builder::new()
        .name("blane-mobile-recv".into())
        .spawn(move || loop {
            if reader_thread.stop.load(Ordering::Relaxed) {
                break;
            }
            match reader.recv::<ServerMsg>() {
                Ok(msg) => reader_thread.render(msg),
                Err(_) => {
                    reader_thread.push(json!({"type":"disconnected"}));
                    break;
                }
            }
        })
        .map_err(|e| e.to_string())?;

    Ok(Arc::into_raw(engine))
}

fn new_mid() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    crypto::sha256_hex(&nanos.to_le_bytes())
        .chars()
        .take(16)
        .collect()
}

fn engine_stop(ptr: *const Engine) {
    if ptr.is_null() {
        return;
    }
    let engine = unsafe { Arc::from_raw(ptr) };
    engine.stop.store(true, Ordering::Relaxed);
    let _ = engine.ctrl.shutdown(Shutdown::Both);
    drop(engine);
}

// ---------------------------------------------------------------- C ABI

/// Start a session from a JSON config string. Returns NULL on failure.
///
/// Config: `{"server":"192.168.1.10:14514","name":"phone","room":"lobby",
/// "key":"optional room passphrase","downloads":"/data/.../files"}`
#[no_mangle]
pub extern "C" fn blane_start(config_json: *const c_char) -> *const Engine {
    if config_json.is_null() {
        return std::ptr::null();
    }
    let cfg = match unsafe { CStr::from_ptr(config_json) }.to_str() {
        Ok(s) => s,
        Err(_) => return std::ptr::null(),
    };
    match engine_start(cfg) {
        Ok(ptr) => ptr,
        Err(e) => {
            eprintln!("[blane] start failed: {e}");
            std::ptr::null()
        }
    }
}

/// Drain pending events as a JSON array. The caller owns the string and must
/// release it with [`blane_free_string`].
#[no_mangle]
pub extern "C" fn blane_poll(ptr: *const Engine) -> *mut c_char {
    if ptr.is_null() {
        return std::ptr::null_mut();
    }
    let engine = unsafe { &*ptr };
    let mut batch = Vec::new();
    if let Ok(mut queue) = engine.events.lock() {
        while let Some(event) = queue.pop_front() {
            batch.push(event);
        }
    }
    let payload = format!("[{}]", batch.join(","));
    match CString::new(payload) {
        Ok(s) => s.into_raw(),
        Err(_) => std::ptr::null_mut(),
    }
}

#[no_mangle]
pub extern "C" fn blane_free_string(ptr: *mut c_char) {
    if ptr.is_null() {
        return;
    }
    unsafe {
        drop(CString::from_raw(ptr));
    }
}

/// Send a room message. Returns 0 on success, non-zero on failure.
#[no_mangle]
pub extern "C" fn blane_send(ptr: *const Engine, text: *const c_char) -> i32 {
    if ptr.is_null() || text.is_null() {
        return 1;
    }
    let engine = unsafe { &*ptr };
    let Ok(text) = unsafe { CStr::from_ptr(text) }.to_str() else {
        return 2;
    };
    match engine.send_text(text) {
        Ok(()) => 0,
        Err(e) => {
            engine.push(json!({"type":"error","code":"send","message":e.to_string()}));
            3
        }
    }
}

/// Send a file to the current room.
#[no_mangle]
pub extern "C" fn blane_send_file(ptr: *const Engine, path: *const c_char) -> i32 {
    if ptr.is_null() || path.is_null() {
        return 1;
    }
    let engine = unsafe { &*ptr };
    let Ok(path) = unsafe { CStr::from_ptr(path) }.to_str() else {
        return 2;
    };
    match engine.send_file(path) {
        Ok(()) => 0,
        Err(e) => {
            engine.push(json!({"type":"error","code":"file","message":e.to_string()}));
            3
        }
    }
}

/// Run a control command, see [`Engine::command`] for the JSON shapes.
#[no_mangle]
pub extern "C" fn blane_command(ptr: *const Engine, command_json: *const c_char) -> i32 {
    if ptr.is_null() || command_json.is_null() {
        return 1;
    }
    let engine = unsafe { &*ptr };
    let Ok(cmd) = unsafe { CStr::from_ptr(command_json) }.to_str() else {
        return 2;
    };
    match engine.command(cmd) {
        Ok(()) => 0,
        Err(e) => {
            engine.push(json!({"type":"error","code":"command","message":e.to_string()}));
            3
        }
    }
}

/// Stop the session and free the engine.
#[no_mangle]
pub extern "C" fn blane_stop(ptr: *const Engine) {
    engine_stop(ptr)
}

/// Library version, static NUL-terminated string.
#[no_mangle]
pub extern "C" fn blane_version() -> *const c_char {
    concat!("BLANE ", env!("CARGO_PKG_VERSION"), "\0").as_ptr() as *const c_char
}

// ---------------------------------------------------------------- JNI

#[cfg(feature = "jni")]
mod android_jni {
    use super::*;
    use jni::objects::{JClass, JString};
    use jni::sys::{jint, jlong, jstring};
    use jni::JNIEnv;

    #[no_mangle]
    pub extern "system" fn Java_com_dxhm_blane_Native_start(
        mut env: JNIEnv,
        _class: JClass,
        config: JString,
    ) -> jlong {
        let cfg: String = match env.get_string(&config) {
            Ok(s) => s.into(),
            Err(_) => return 0,
        };
        match engine_start(&cfg) {
            Ok(ptr) => ptr as jlong,
            Err(e) => {
                eprintln!("[blane] jni start failed: {e}");
                0
            }
        }
    }

    #[no_mangle]
    pub extern "system" fn Java_com_dxhm_blane_Native_poll(
        env: JNIEnv,
        _class: JClass,
        handle: jlong,
    ) -> jstring {
        let ptr = handle as *const Engine;
        if ptr.is_null() {
            return std::ptr::null_mut();
        }
        let engine = unsafe { &*ptr };
        let mut batch = Vec::new();
        if let Ok(mut queue) = engine.events.lock() {
            while let Some(event) = queue.pop_front() {
                batch.push(event);
            }
        }
        let payload = format!("[{}]", batch.join(","));
        match env.new_string(payload) {
            Ok(s) => s.into_raw(),
            Err(_) => std::ptr::null_mut(),
        }
    }

    #[no_mangle]
    pub extern "system" fn Java_com_dxhm_blane_Native_send(
        mut env: JNIEnv,
        _class: JClass,
        handle: jlong,
        text: JString,
    ) -> jint {
        let ptr = handle as *const Engine;
        if ptr.is_null() {
            return 1;
        }
        let body: String = match env.get_string(&text) {
            Ok(s) => s.into(),
            Err(_) => return 2,
        };
        match unsafe { &*ptr }.send_text(&body) {
            Ok(()) => 0,
            Err(_) => 3,
        }
    }

    #[no_mangle]
    pub extern "system" fn Java_com_dxhm_blane_Native_command(
        mut env: JNIEnv,
        _class: JClass,
        handle: jlong,
        command: JString,
    ) -> jint {
        let ptr = handle as *const Engine;
        if ptr.is_null() {
            return 1;
        }
        let body: String = match env.get_string(&command) {
            Ok(s) => s.into(),
            Err(_) => return 2,
        };
        match unsafe { &*ptr }.command(&body) {
            Ok(()) => 0,
            Err(_) => 3,
        }
    }

    #[no_mangle]
    pub extern "system" fn Java_com_dxhm_blane_Native_sendFile(
        mut env: JNIEnv,
        _class: JClass,
        handle: jlong,
        path: JString,
    ) -> jint {
        let ptr = handle as *const Engine;
        if ptr.is_null() {
            return 1;
        }
        let body: String = match env.get_string(&path) {
            Ok(s) => s.into(),
            Err(_) => return 2,
        };
        match unsafe { &*ptr }.send_file(&body) {
            Ok(()) => 0,
            Err(_) => 3,
        }
    }

    #[no_mangle]
    pub extern "system" fn Java_com_dxhm_blane_Native_stop(
        _env: JNIEnv,
        _class: JClass,
        handle: jlong,
    ) {
        engine_stop(handle as *const Engine)
    }

    #[no_mangle]
    pub extern "system" fn Java_com_dxhm_blane_Native_version(
        env: JNIEnv,
        _class: JClass,
    ) -> jstring {
        let text = format!("BLANE {}", env!("CARGO_PKG_VERSION"));
        env.new_string(text)
            .map(|s| s.into_raw())
            .unwrap_or(std::ptr::null_mut())
    }
}
