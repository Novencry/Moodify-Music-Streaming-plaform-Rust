//! Discord Rich Presence (raw IPC over `\\.\pipe\discord-ipc-N` on Windows,
//! Unix domain sockets on Linux/macOS).
//!
//! Every install uses the built-in public application id [`DEFAULT_CLIENT_ID`].
//! The CLI accepts `MOODIFY_DISCORD_CLIENT_ID` for development/testing.
//! Optional application logo asset key (e.g. `moodify_logo`) via
//! `MOODIFY_DISCORD_ASSET` or `%LOCALAPPDATA%\moodify\discord_asset.txt`.

use crate::{catalog::Track, user_data::data_dir};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::fs;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug, Default)]
pub struct DiscordActivity {
    pub details: String,
    pub state: String,
    pub start_timestamp: Option<u64>,
    pub end_timestamp: Option<u64>,
    cover: Option<String>,
    link: Option<String>,
}

impl DiscordActivity {
    pub fn now(details: impl Into<String>, state: impl Into<String>) -> Self {
        Self {
            details: details.into(),
            state: state.into(),
            start_timestamp: Some(
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0),
            ),
            ..Self::default()
        }
    }

    /// Builds an activity for a track/position; the timer is adjusted by the
    /// current playback position so Discord shows the right elapsed time.
    pub fn for_track(track: &Track, position_ms: u64, duration_ms: u64, paused: bool) -> Self {
        let start_timestamp = if !paused {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            Some(now.saturating_sub(position_ms / 1000))
        } else {
            None
        };
        let end_timestamp = start_timestamp
            .filter(|_| duration_ms > position_ms)
            .map(|start| start.saturating_add(duration_ms / 1000));
        let link = public_link(&track.uri);
        let cover = link
            .as_ref()
            .and_then(|_| track.art.pick(512))
            .filter(|url| {
                url.strip_prefix("https://i.scdn.co/image/")
                    .is_some_and(|id| {
                        !id.is_empty()
                            && id.len() <= 128
                            && id.bytes().all(|c| c.is_ascii_alphanumeric())
                    })
            });
        let artists = track.artist_names.trim();
        let state = match (paused, artists.is_empty()) {
            (true, true) => "Paused".into(),
            (true, false) => format!("Paused · {artists}"),
            _ => artists.to_owned(),
        };
        Self {
            details: track.title.clone(),
            state,
            start_timestamp,
            end_timestamp,
            cover,
            link,
        }
    }
}

// Never turn local paths, private playlist URIs or DJ requests into public links.
fn public_link(uri: &str) -> Option<String> {
    let (kind, id) = uri.strip_prefix("spotify:")?.split_once(':')?;
    if matches!(kind, "track" | "episode")
        && id.len() == 22
        && id.bytes().all(|c| c.is_ascii_alphanumeric())
    {
        Some(format!("https://open.spotify.com/{kind}/{id}"))
    } else {
        None
    }
}

#[derive(Clone)]
pub struct DiscordPresence {
    tx: Sender<Option<DiscordActivity>>,
    connected: Arc<AtomicBool>,
}

impl DiscordPresence {
    pub fn connected(&self) -> bool {
        self.connected.load(Ordering::Relaxed)
    }

    pub fn set(&self, activity: DiscordActivity) {
        let _ = self.tx.send(Some(activity));
    }

    pub fn set_paused(&self, activity: DiscordActivity) {
        let _ = self.tx.send(Some(activity));
    }

    pub fn clear(&self) {
        let _ = self.tx.send(None);
    }
}

/// Public application registered for Moodify's desktop Rich Presence
/// (the same application id the Moodify Qt/Rust apps use).
pub const DEFAULT_CLIENT_ID: &str = "1471077862894207160";
const GITHUB_URL: &str = "https://github.com/Novencry/Moodify-Music-Streaming-plaform";
const MOODIFY_LOGO: &str =
    "https://raw.githubusercontent.com/Novencry/Moodify-Music-Streaming-plaform/main/assets/icons/m.png";

pub fn configured_client_id() -> Option<String> {
    if let Ok(id) = std::env::var("MOODIFY_DISCORD_CLIENT_ID") {
        let id = id.trim();
        if valid_client_id(id) {
            return Some(id.to_string());
        }
    }
    Some(DEFAULT_CLIENT_ID.to_string())
}

pub fn configured_asset() -> Option<String> {
    if let Ok(asset) = std::env::var("MOODIFY_DISCORD_ASSET") {
        let trimmed = asset.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    let path = data_dir().join("discord_asset.txt");
    let raw = fs::read_to_string(path).ok()?;
    let asset = raw.trim();
    (!asset.is_empty()).then(|| asset.to_string())
}

pub fn valid_client_id(id: &str) -> bool {
    let id = id.trim();
    (17..=20).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit())
}

/// Starts desktop Rich Presence using the registered Moodify application.
pub fn spawn() -> Option<DiscordPresence> {
    Some(spawn_with_client_id(DEFAULT_CLIENT_ID, configured_asset()))
}

/// Performs only the IPC handshake (for diagnostics / CLI tests).
pub fn test_handshake(client_id: &str) -> bool {
    greet(client_id.trim()).is_some()
}

/// Starts Rich Presence with an explicit client id (used by tests/CLI).
pub fn spawn_with_client_id(client_id: &str, asset: Option<String>) -> DiscordPresence {
    let (tx, rx) = mpsc::channel::<Option<DiscordActivity>>();
    let client_id = client_id.trim().to_string();
    let connected = Arc::new(AtomicBool::new(false));
    let status = connected.clone();
    thread::spawn(move || run_loop(client_id, asset, rx, status, imp::open));
    DiscordPresence { tx, connected }
}

fn truncate_field(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i >= max_chars {
            break;
        }
        out.push(ch);
    }
    out
}

fn activity_json(activity: &DiscordActivity, asset: Option<&str>) -> Value {
    let mut obj = serde_json::Map::new();
    obj.insert(
        "details".into(),
        json!(truncate_field(&activity.details, 128)),
    );
    obj.insert("type".into(), json!(2)); // Listening
    if !activity.state.is_empty() {
        obj.insert("state".into(), json!(truncate_field(&activity.state, 128)));
    }
    if let Some(start) = activity.start_timestamp {
        let mut times = json!({ "start": start });
        if let Some(end) = activity.end_timestamp.filter(|&end| end > start) {
            times["end"] = json!(end);
        }
        obj.insert("timestamps".into(), times);
    }
    let logo = asset.filter(|s| !s.is_empty()).unwrap_or(MOODIFY_LOGO);
    let mut assets = if let Some(cover) = &activity.cover {
        json!({ "large_image": cover })
    } else {
        json!({ "large_image": logo })
    };
    if let Some(url) = &activity.link {
        obj.insert("details_url".into(), json!(url));
        if activity.cover.is_some() {
            assets["large_url"] = json!(url);
        }
    }
    obj.insert(
        "buttons".into(),
        json!([{ "label": "GitHub", "url": GITHUB_URL }]),
    );
    obj.insert("assets".into(), assets);
    Value::Object(obj)
}

fn set_activity_json(
    pid: u32,
    activity: Option<&DiscordActivity>,
    asset: Option<&str>,
    nonce: u64,
) -> Value {
    let act = match activity {
        Some(a) => activity_json(a, asset),
        None => Value::Null,
    };
    json!({
        "cmd": "SET_ACTIVITY",
        "args": { "pid": pid, "activity": act },
        "nonce": format!("moodify-{nonce}")
    })
}

/// Discord answers an app that connects again soon after its last connection
/// only after about 25 seconds. Hanging up earlier starts that over, and the
/// status never appears.
const PATIENCE: Duration = Duration::from_secs(90);
/// Discord takes five updates in 20 seconds and holds back the answers to more.
const UPDATES: usize = 5;
const UPDATES_IN: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 20 });
const OPEN_AGAIN: Duration = Duration::from_secs(2);
const GREET_AGAIN: Duration = Duration::from_secs(15);

/// Keeps one connection for as long as it lasts and shows the newest activity
/// on it. Ends when the last `DiscordPresence` is gone.
fn run_loop(
    client_id: String,
    asset: Option<String>,
    rx: Receiver<Option<DiscordActivity>>,
    status: Arc<AtomicBool>,
    open: impl Fn(usize) -> Option<imp::Pipe>,
) {
    struct Talk {
        link: Link,
        since: Instant,
        ready: bool,
    }
    let mut talk: Option<Talk> = None;
    let mut wanted: Option<DiscordActivity> = None;
    // The newest activity has not been sent yet.
    let mut unsent = false;
    let mut waiting: Option<Value> = None;
    let mut sent: VecDeque<Instant> = VecDeque::new();
    let mut retry = Instant::now();
    let mut first = 0;
    let mut nonce = 1u64;
    loop {
        // Answers are looked for more often while one is expected.
        let expecting = waiting.is_some() || talk.as_ref().is_some_and(|t| !t.ready);
        let nap = if expecting {
            Duration::from_millis(100)
        } else if unsent {
            Duration::from_millis(250)
        } else {
            Duration::from_secs(2)
        };
        match rx.recv_timeout(nap) {
            Ok(mut newest) => {
                while let Ok(newer) = rx.try_recv() {
                    newest = newer;
                }
                wanted = newest;
                unsent = true;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => (),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                if let Some(t) = talk.as_mut().filter(|t| t.ready) {
                    let clear = set_activity_json(pid(), None, asset.as_deref(), nonce);
                    let _ = t.link.send(1, &clear);
                }
                status.store(false, Ordering::Relaxed);
                return;
            }
        }
        let now = Instant::now();
        if talk.is_none() {
            // Nothing to show needs no connection.
            if wanted.is_none() || now < retry {
                continue;
            }
            retry = now + OPEN_AGAIN;
            let found = (0..10).map(|n| (first + n) % 10).find_map(|n| Some((n, open(n)?)));
            let Some((n, pipe)) = found else { continue };
            // Another Discord, if this one never answers.
            first = n + 1;
            let mut link = Link::new(pipe);
            if link.send(0, &json!({ "v": 1, "client_id": client_id })).is_err() {
                continue;
            }
            talk = Some(Talk {
                link,
                since: now,
                ready: false,
            });
            unsent = true;
        }
        let Some(t) = &mut talk else { continue };
        let mut lost = false;
        loop {
            match t.link.next(Duration::ZERO) {
                Ok(None) => break,
                Ok(Some((3, ping))) => lost |= t.link.write(4, &ping).is_err(),
                Ok(Some((1, bytes))) if !t.ready => {
                    if ready(&bytes) {
                        t.ready = true;
                        first = 0;
                    } else {
                        lost = true;
                    }
                }
                Ok(Some((1, bytes))) => {
                    let reply = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
                    let answer = waiting.as_ref().and_then(|w| accepted(&reply, w));
                    if let Some(ok) = answer {
                        let shown = !waiting.take().unwrap()["args"]["activity"].is_null();
                        status.store(ok && shown, Ordering::Relaxed);
                        if !ok && shown && !unsent {
                            // Rather nothing than the song before this one.
                            wanted = None;
                            unsent = true;
                        }
                    }
                }
                _ => lost = true,
            }
            if lost {
                break;
            }
        }
        if !lost && t.ready && unsent {
            while sent.front().is_some_and(|at| now - *at >= UPDATES_IN) {
                sent.pop_front();
            }
            if sent.len() < UPDATES {
                let msg = set_activity_json(pid(), wanted.as_ref(), asset.as_deref(), nonce);
                nonce = nonce.wrapping_add(1);
                lost = t.link.send(1, &msg).is_err();
                sent.push_back(now);
                unsent = false;
                waiting = Some(msg);
            }
        }
        if lost || !t.ready && now - t.since >= PATIENCE {
            retry = now + if t.ready { OPEN_AGAIN } else { GREET_AGAIN };
            talk = None;
            waiting = None;
            sent.clear();
            unsent = wanted.is_some();
            status.store(false, Ordering::Relaxed);
        }
    }
}

/// Reads and writes whole messages.
struct Link {
    pipe: imp::Pipe,
    /// The start of a message that has not arrived completely.
    inbox: Vec<u8>,
}

impl Link {
    fn new(pipe: imp::Pipe) -> Self {
        Self {
            pipe,
            inbox: Vec::new(),
        }
    }

    fn send(&mut self, op: u32, message: &Value) -> Result<(), ()> {
        self.write(op, message.to_string().as_bytes())
    }

    fn write(&mut self, op: u32, payload: &[u8]) -> Result<(), ()> {
        let mut frame = Vec::with_capacity(8 + payload.len());
        frame.extend_from_slice(&op.to_le_bytes());
        frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        frame.extend_from_slice(payload);
        self.pipe.write_all(&frame)
    }

    /// The next message, if it arrives in time. `Err`: the connection is gone.
    fn next(&mut self, wait: Duration) -> Result<Option<(u32, Vec<u8>)>, ()> {
        let until = Instant::now() + wait;
        loop {
            if let Some(head) = self.inbox.first_chunk::<8>() {
                let op = u32::from_le_bytes(head[..4].try_into().unwrap());
                let len = u32::from_le_bytes(head[4..].try_into().unwrap()) as usize;
                if len > 1024 * 1024 {
                    return Err(());
                }
                if self.inbox.len() >= 8 + len {
                    let rest = self.inbox.split_off(8 + len);
                    let mut frame = std::mem::replace(&mut self.inbox, rest);
                    return Ok(Some((op, frame.split_off(8))));
                }
            }
            let mut buf = [0; 4096];
            let got = self.pipe.read_some(&mut buf)?;
            self.inbox.extend_from_slice(&buf[..got]);
            if got == 0 {
                if Instant::now() >= until {
                    return Ok(None);
                }
                thread::sleep(Duration::from_millis(5));
            }
        }
    }
}

/// Connects and waits for Discord to say hello.
fn greet(client_id: &str) -> Option<Link> {
    let mut link = Link::new((0..10).find_map(imp::open)?);
    link.send(0, &json!({ "v": 1, "client_id": client_id })).ok()?;
    let (op, bytes) = link.next(Duration::from_secs(40)).ok()??;
    (op == 1 && ready(&bytes)).then_some(link)
}

fn pid() -> u32 {
    std::process::id()
}

fn ready(payload: &[u8]) -> bool {
    serde_json::from_slice::<Value>(payload).is_ok_and(|v| v["evt"] == "READY")
}

fn accepted(reply: &Value, request: &Value) -> Option<bool> {
    if reply["nonce"] != request["nonce"] {
        return None;
    }
    Some(reply["cmd"] == "SET_ACTIVITY" && reply["evt"] != "ERROR")
}

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;
    use std::ptr;

    type Handle = *mut c_void;
    const INVALID_HANDLE_VALUE: Handle = -1isize as Handle;
    const GENERIC_READ: u32 = 0x8000_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const OPEN_EXISTING: u32 = 3;

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateFileW(
            name: *const u16,
            access: u32,
            share: u32,
            sa: *mut c_void,
            disposition: u32,
            flags: u32,
            template: Handle,
        ) -> Handle;
        fn WriteFile(
            handle: Handle,
            buf: *const u8,
            len: u32,
            written: *mut u32,
            overlapped: *mut c_void,
        ) -> i32;
        fn ReadFile(
            handle: Handle,
            buf: *mut u8,
            len: u32,
            read: *mut u32,
            overlapped: *mut c_void,
        ) -> i32;
        fn PeekNamedPipe(
            handle: Handle,
            buf: *mut c_void,
            len: u32,
            read: *mut u32,
            avail: *mut u32,
            left: *mut u32,
        ) -> i32;
        fn CloseHandle(handle: Handle) -> i32;
    }

    pub struct Pipe {
        handle: Handle,
    }

    unsafe impl Send for Pipe {}

    impl Drop for Pipe {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.handle);
            }
        }
    }

    impl Pipe {
        pub fn write_all(&mut self, mut data: &[u8]) -> Result<(), ()> {
            while !data.is_empty() {
                let mut written = 0u32;
                let ok = unsafe {
                    WriteFile(
                        self.handle,
                        data.as_ptr(),
                        data.len() as u32,
                        &mut written,
                        ptr::null_mut(),
                    )
                };
                if ok == 0 || written == 0 {
                    return Err(());
                }
                data = &data[written as usize..];
            }
            Ok(())
        }

        /// Reads what is there without waiting. `Err`: the other side is gone.
        pub fn read_some(&mut self, buf: &mut [u8]) -> Result<usize, ()> {
            let mut there = 0u32;
            let ok = unsafe {
                PeekNamedPipe(
                    self.handle,
                    ptr::null_mut(),
                    0,
                    ptr::null_mut(),
                    &mut there,
                    ptr::null_mut(),
                )
            };
            if ok == 0 {
                return Err(());
            }
            if there == 0 {
                return Ok(0);
            }
            let mut read = 0u32;
            let ok = unsafe {
                ReadFile(
                    self.handle,
                    buf.as_mut_ptr(),
                    there.min(buf.len() as u32),
                    &mut read,
                    ptr::null_mut(),
                )
            };
            if ok == 0 || read == 0 {
                return Err(());
            }
            Ok(read as usize)
        }
    }

    pub fn open(index: usize) -> Option<Pipe> {
        open_path(&format!("\\\\.\\pipe\\discord-ipc-{index}"))
    }

    pub fn open_path(path: &str) -> Option<Pipe> {
        let path: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        let handle = unsafe {
            CreateFileW(
                path.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                ptr::null_mut(),
                OPEN_EXISTING,
                0,
                ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE || handle.is_null() {
            None
        } else {
            Some(Pipe { handle })
        }
    }
}

#[cfg(unix)]
mod imp {
    use std::io::{ErrorKind, Read, Write};
    use std::os::unix::net::UnixStream;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    pub struct Pipe {
        stream: UnixStream,
    }

    impl Pipe {
        pub fn write_all(&mut self, data: &[u8]) -> Result<(), ()> {
            self.stream.set_nonblocking(false).map_err(|_| ())?;
            self.stream.write_all(data).map_err(|_| ())
        }

        /// Reads what is there without waiting. `Err`: the other side is gone.
        pub fn read_some(&mut self, buf: &mut [u8]) -> Result<usize, ()> {
            self.stream.set_nonblocking(true).map_err(|_| ())?;
            match self.stream.read(buf) {
                Ok(0) => Err(()),
                Ok(n) => Ok(n),
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => Ok(0),
                Err(_) => Err(()),
            }
        }
    }

    pub fn open(index: usize) -> Option<Pipe> {
        socket_paths(index).iter().find_map(|path| open_path(path))
    }

    pub fn open_path(path: impl AsRef<Path>) -> Option<Pipe> {
        let stream = UnixStream::connect(path).ok()?;
        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
        Some(Pipe { stream })
    }

    fn socket_paths(index: usize) -> Vec<PathBuf> {
        let name = format!("discord-ipc-{index}");
        let mut dirs: Vec<PathBuf> = Vec::new();
        for key in ["XDG_RUNTIME_DIR", "TMPDIR"] {
            if let Some(dir) = std::env::var_os(key).filter(|v| !v.is_empty()) {
                dirs.push(PathBuf::from(&dir));
                dirs.push(
                    PathBuf::from(&dir)
                        .join("app")
                        .join("com.discordapp.Discord"),
                );
                dirs.push(PathBuf::from(&dir).join("snap.discord"));
            }
        }
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            let support = PathBuf::from(home)
                .join("Library")
                .join("Application Support");
            for app in ["discord", "discordcanary", "discordptb"] {
                dirs.push(support.join(app));
            }
        }
        dirs.push(PathBuf::from("/tmp"));
        dirs.sort();
        dirs.dedup();
        dirs.into_iter().map(|d| d.join(&name)).collect()
    }
}

#[cfg(not(any(windows, unix)))]
mod imp {
    pub struct Pipe;

    impl Pipe {
        pub fn write_all(&mut self, _data: &[u8]) -> Result<(), ()> {
            Err(())
        }
        pub fn read_some(&mut self, _buf: &mut [u8]) -> Result<usize, ()> {
            Err(())
        }
    }

    pub fn open(_index: usize) -> Option<Pipe> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_client_id() {
        assert!(valid_client_id("302050872383242240"));
        assert!(valid_client_id("123456789012345678"));
        assert!(!valid_client_id("12345"));
        assert!(!valid_client_id("PASTE_DISCORD_APP_CLIENT_ID"));
        assert!(!valid_client_id("30205087238324224a"));
        assert!(!valid_client_id(""));
    }

    #[test]
    fn built_in_application_id_is_valid() {
        assert_eq!(DEFAULT_CLIENT_ID, "1471077862894207160");
        assert!(valid_client_id(DEFAULT_CLIENT_ID));
    }

    #[test]
    fn activity_payload_shape() {
        let act = DiscordActivity {
            details: "Song".into(),
            state: "Artist".into(),
            start_timestamp: Some(123),
            ..Default::default()
        };
        let v = activity_json(&act, Some("logo"));
        assert_eq!(v["type"], 2);
        assert_eq!(v["details"], "Song");
        assert_eq!(v["state"], "Artist");
        assert_eq!(v["timestamps"]["start"], 123);
        assert_eq!(v["assets"]["large_image"], "logo");
        let payload = set_activity_json(42, Some(&act), None, 7);
        assert_eq!(payload["cmd"], "SET_ACTIVITY");
        assert_eq!(payload["args"]["pid"], 42);
        assert_eq!(payload["nonce"], "moodify-7");
        assert_eq!(
            accepted(&json!({"cmd":"SET_ACTIVITY","nonce":"moodify-7"}), &payload),
            Some(true)
        );
        assert_eq!(
            accepted(
                &json!({"cmd":"SET_ACTIVITY","evt":"ERROR","nonce":"moodify-7"}),
                &payload
            ),
            Some(false)
        );
        assert_eq!(accepted(&json!({"nonce":"other"}), &payload), None);
        let clear = set_activity_json(42, None, None, 8);
        assert!(clear["args"]["activity"].is_null());
    }

    #[test]
    fn listening_activity_and_pause() {
        let track = Track {
            uri: "spotify:track:0123456789abcdefghijkL".into(),
            title: "Test track".into(),
            artist_names: "Artist".into(),
            art: crate::catalog::ImageSet {
                sources: vec![crate::catalog::ImageSource {
                    url: "https://i.scdn.co/image/abc123".into(),
                    ..Default::default()
                }],
            },
            album: Some(crate::catalog::AlbumRef {
                uri: "spotify:album:0123456789abcdefghijkL".into(),
                name: "Test album".into(),
            }),
            ..Default::default()
        };
        let activity = DiscordActivity::for_track(&track, 25_000, 180_000, false);
        let json = activity_json(&activity, None);
        assert_eq!(
            json["assets"]["large_image"],
            "https://i.scdn.co/image/abc123"
        );
        assert!(json["assets"].get("small_image").is_none());
        assert!(json["assets"].get("large_text").is_none());
        assert_eq!(
            json["buttons"],
            json!([{"label": "GitHub", "url": "https://github.com/Novencry/Moodify-Music-Streaming-plaform"}])
        );
        assert_eq!(
            json["details_url"],
            "https://open.spotify.com/track/0123456789abcdefghijkL"
        );
        assert_eq!(json["assets"]["large_url"], json["details_url"]);
        assert_eq!(
            activity.end_timestamp.unwrap() - activity.start_timestamp.unwrap(),
            180
        );
        let long_tail = DiscordActivity::for_track(&track, 25_000, 180_900, false);
        assert_eq!(long_tail.end_timestamp.unwrap() - long_tail.start_timestamp.unwrap(), 180);
        let paused = activity_json(
            &DiscordActivity::for_track(&track, 25_000, 180_000, true),
            None,
        );
        assert!(paused.get("timestamps").is_none());
        assert_eq!(paused["state"], "Paused · Artist");
        assert_eq!(paused["buttons"], json["buttons"]);
        let local = Track {
            uri: "spotify:local:private".into(),
            ..track
        };
        let local = activity_json(&DiscordActivity::for_track(&local, 0, 0, false), None);
        assert_eq!(local["buttons"], json["buttons"]);
        assert!(local.get("details_url").is_none());
        assert!(local["assets"].get("large_url").is_none());
        assert_eq!(local["assets"]["large_image"], MOODIFY_LOGO);
        assert!(public_link("spotify:episode:0123456789abcdefghijkL").is_some());
        assert!(public_link("spotify:track:0123456789abcdefghijkL?token").is_none());
        assert!(ready(br#"{"evt":"READY"}"#));
        assert!(!ready(br#"{"evt":"ERROR","data":"READY"}"#));
    }

    #[test]
    #[ignore = "briefly sets and clears a diagnostic activity in Discord desktop"]
    fn live_discord_application() {
        let mut link = greet(DEFAULT_CLIENT_ID).expect("Discord READY");
        let mut send = |activity: Option<&DiscordActivity>, nonce| {
            let msg = set_activity_json(pid(), activity, None, nonce);
            link.send(1, &msg).ok()?;
            loop {
                let (_, bytes) = link.next(Duration::from_secs(25)).ok()??;
                let reply: Value = serde_json::from_slice(&bytes).ok()?;
                if let Some(ok) = accepted(&reply, &msg) {
                    return ok.then_some(reply);
                }
            }
        };
        let mut activity = DiscordActivity::now("Moodify", "Rich Presence");
        activity.end_timestamp = activity.start_timestamp.map(|s| s + 60);
        activity.link = Some("https://open.spotify.com/".into());
        let reply = send(Some(&activity), 1);
        let cleared = send(None, 2);
        let data = &reply.expect("SET_ACTIVITY rejected")["data"];
        assert!(cleared.is_some(), "clear rejected");
        assert_eq!(data["application_id"], DEFAULT_CLIENT_ID);
        assert_eq!(data["type"], 2);
        assert!(data["assets"]["large_image"].is_string());
        let start = data["timestamps"]["start"].as_u64().unwrap();
        let end = data["timestamps"]["end"].as_u64().unwrap();
        assert!(matches!(end - start, 60 | 60_000));
        assert_eq!(data["buttons"], json!(["GitHub"]));
        if let Some(urls) = data["metadata"].get("button_urls") {
            assert_eq!(urls, &json!([GITHUB_URL]));
        }
    }

    #[test]
    #[ignore = "connects twice to Discord desktop, without showing anything; takes half a minute"]
    fn live_discord_reconnect() {
        for n in 1..=2 {
            let start = Instant::now();
            assert!(test_handshake(DEFAULT_CLIENT_ID), "no answer to connection {n}");
            println!("connection {n} answered after {:.1?}", start.elapsed());
        }
    }

    /// Stands in for Discord: waits for one connection at a time.
    #[cfg(windows)]
    mod fake {
        use std::{ffi::c_void, fs::File, os::windows::io::FromRawHandle, ptr};
        #[link(name = "kernel32")]
        extern "system" {
            fn CreateNamedPipeW(
                name: *const u16,
                open: u32,
                mode: u32,
                most: u32,
                output: u32,
                input: u32,
                timeout: u32,
                sa: *mut c_void,
            ) -> *mut c_void;
            fn ConnectNamedPipe(pipe: *mut c_void, overlapped: *mut c_void) -> i32;
        }
        pub struct Server(String);
        impl Server {
            pub fn new(name: &str) -> Self {
                Self(format!(r"\\.\pipe\moodify-test-{name}-{}", std::process::id()))
            }
            pub fn path(&self) -> String {
                self.0.clone()
            }
            pub fn accept(&self) -> File {
                let name: Vec<u16> = self.0.encode_utf16().chain([0]).collect();
                unsafe {
                    // Both directions, bytes, any number of connections.
                    let pipe =
                        CreateNamedPipeW(name.as_ptr(), 3, 0, 255, 65536, 65536, 0, ptr::null_mut());
                    ConnectNamedPipe(pipe, ptr::null_mut());
                    File::from_raw_handle(pipe)
                }
            }
        }
    }
    #[cfg(unix)]
    mod fake {
        use std::os::unix::net::{UnixListener, UnixStream};
        pub struct Server(UnixListener, String);
        impl Server {
            pub fn new(name: &str) -> Self {
                let path = std::env::temp_dir()
                    .join(format!("moodify-test-{name}-{}", std::process::id()));
                let _ = std::fs::remove_file(&path);
                let path = path.to_string_lossy().into_owned();
                Self(UnixListener::bind(&path).unwrap(), path)
            }
            pub fn path(&self) -> String {
                self.1.clone()
            }
            pub fn accept(&self) -> UnixStream {
                self.0.accept().unwrap().0
            }
        }
    }

    fn read(from: &mut impl std::io::Read) -> Option<(u32, Value)> {
        let mut head = [0; 8];
        from.read_exact(&mut head).ok()?;
        let mut body = vec![0; u32::from_le_bytes(head[4..].try_into().unwrap()) as usize];
        from.read_exact(&mut body).ok()?;
        let op = u32::from_le_bytes(head[..4].try_into().unwrap());
        Some((op, serde_json::from_slice(&body).unwrap()))
    }
    fn write(to: &mut impl std::io::Write, op: u32, v: Value) {
        let body = v.to_string();
        let mut frame = op.to_le_bytes().to_vec();
        frame.extend_from_slice(&(body.len() as u32).to_le_bytes());
        frame.extend_from_slice(body.as_bytes());
        // In two parts, as a pipe may deliver it.
        let _ = to.write_all(&frame[..5]);
        thread::sleep(Duration::from_millis(20));
        let _ = to.write_all(&frame[5..]);
    }
    fn song(name: &str) -> DiscordActivity {
        DiscordActivity::now(name, "Artist")
    }
    fn until(what: &str, seconds: u64, check: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(seconds);
        while !check() {
            assert!(Instant::now() < end, "{what}");
            thread::sleep(Duration::from_millis(10));
        }
    }

    /// Discord takes its time to answer an app that was connected before, and
    /// to accept the first song. Hanging up meanwhile kept the status away
    /// until sharing was switched off and on.
    #[test]
    fn a_slow_discord_gets_the_newest_song() {
        let server = fake::Server::new("slow");
        let path = server.path();
        let (tx, rx) = mpsc::channel();
        let status = Arc::new(AtomicBool::new(false));
        let presence = DiscordPresence { tx, connected: status.clone() };
        let seen = Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
        let log = seen.clone();
        let host = thread::spawn(move || {
            // The first connection: everything takes longer than two seconds.
            let mut pipe = server.accept();
            assert_eq!(read(&mut pipe).unwrap().1["client_id"], "42");
            thread::sleep(Duration::from_millis(2600));
            write(&mut pipe, 1, json!({"cmd": "DISPATCH", "evt": "READY"}));
            let mut slow = true;
            let mut shown = Vec::new();
            while let Some((op, msg)) = read(&mut pipe) {
                assert_eq!(op, 1);
                let details = msg["args"]["activity"]["details"].clone();
                shown.push((Instant::now(), details.clone()));
                log.lock().unwrap().push(details.clone());
                if std::mem::take(&mut slow) {
                    thread::sleep(Duration::from_millis(2600));
                }
                let bad = details == "Refused";
                let evt = if bad { json!("ERROR") } else { Value::Null };
                write(&mut pipe, 1, json!({"cmd": "SET_ACTIVITY", "evt": evt, "nonce": msg["nonce"]}));
                if details == "Restart" {
                    break;
                }
            }
            drop(pipe);
            // Discord was started again.
            let mut pipe = server.accept();
            read(&mut pipe).unwrap();
            write(&mut pipe, 1, json!({"cmd": "DISPATCH", "evt": "READY"}));
            let again = read(&mut pipe).unwrap().1;
            write(&mut pipe, 1, json!({"cmd": "SET_ACTIVITY", "nonce": again["nonce"]}));
            let end = read(&mut pipe).unwrap().1;
            (shown, again, end)
        });
        thread::spawn(move || {
            run_loop("42".into(), None, rx, status, |n| (n == 0).then(|| imp::open_path(&path))?)
        });
        presence.set(song("First"));
        thread::sleep(Duration::from_millis(300));
        presence.set(song("Second"));
        until("the first song was accepted", 12, || presence.connected());
        assert_eq!(*seen.lock().unwrap(), ["Second"], "one connection, newest song");
        // Refused: nothing is better than the song before.
        presence.set(song("Refused"));
        until("the refused song is taken away", 5, || seen.lock().unwrap().last() == Some(&Value::Null));
        // Many changes at once stay within what Discord takes.
        for n in 0..12 {
            presence.set(song(&format!("Skip {n}")));
            thread::sleep(Duration::from_millis(150));
        }
        until("the last song arrives", 8, || seen.lock().unwrap().last().is_some_and(|v| v == "Skip 11"));
        presence.set(song("Restart"));
        until("the end of the connection is noticed", 8, || !presence.connected());
        until("the song is shown again", 12, || presence.connected());
        drop(presence);
        let (shown, again, end) = host.join().unwrap();
        for w in shown.windows(UPDATES + 1) {
            let took = w[UPDATES].0 - w[0].0;
            assert!(took >= UPDATES_IN - Duration::from_millis(120), "{took:?}");
        }
        assert_eq!(again["args"]["activity"]["details"], "Restart");
        assert!(end["args"]["activity"].is_null(), "taken away in the end");
    }

    #[test]
    fn long_fields_are_truncated() {
        let s = "я".repeat(200);
        let out = truncate_field(&s, 128);
        assert_eq!(out.chars().count(), 128);
    }
}
