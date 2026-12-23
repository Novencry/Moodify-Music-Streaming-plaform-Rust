//! Playback-session JSON persistence. Port of
//! `src/player/PlaybackSessionStore.*`.
//!
//! Unlike play history, session tracks keep their `localFile` so
//! downloaded/imported tracks resume instantly after relaunch.

use crate::history::{
    app_data_dir, atomic_write, get_i32, track_from_json_value, track_to_json_value, LocalFileMode,
};
use crate::track::{ensure_display_data, Track};
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};

pub const MAX_SESSION_TRACKS: usize = 1000;

#[derive(Clone, Debug, Default)]
pub struct PlaybackSession {
    pub queue: Vec<Track>,
    pub current_index: i32,
    pub position_ms: i32,
}

pub fn default_playback_session_path() -> PathBuf {
    app_data_dir().join("playback-session.json")
}

pub fn serialize_playback_session(session: &PlaybackSession) -> Vec<u8> {
    let items: Vec<Value> = session
        .queue
        .iter()
        .map(|t| track_to_json_value(t, LocalFileMode::Always))
        .collect();
    let mut root = Map::new();
    root.insert("version".into(), Value::from(1));
    root.insert("currentIndex".into(), Value::from(session.current_index));
    root.insert("positionMs".into(), Value::from(session.position_ms));
    root.insert("queue".into(), Value::Array(items));
    serde_json::to_vec_pretty(&Value::Object(root)).unwrap_or_default()
}

/// Tolerant parse: returns `None` for empty/malformed input or an empty
/// queue (the C++ returns false and a default session). Empty-title
/// entries are skipped and the current index remapped; bad indices clamp
/// to -1 and negative positions to 0; the queue caps at 1000.
pub fn parse_playback_session(json: &[u8]) -> Option<PlaybackSession> {
    let value: Value = serde_json::from_slice(json).ok()?;
    let root = value.as_object()?;
    if root.is_empty() {
        return None;
    }
    let mut current_index = match root.get("currentIndex") {
        Some(_) => get_i32(root, "currentIndex"),
        None => -1,
    };
    let position_ms = get_i32(root, "positionMs").max(0);
    let mut queue: Vec<Track> = Vec::new();
    if let Some(items) = root.get("queue").and_then(|q| q.as_array()) {
        for item in items {
            let mut track = track_from_json_value(item);
            if track.title.trim().is_empty() {
                if (queue.len() as i32) < current_index {
                    current_index -= 1;
                }
                continue;
            }
            ensure_display_data(&mut track);
            queue.push(track);
            if queue.len() >= MAX_SESSION_TRACKS {
                break;
            }
        }
    }
    if queue.is_empty() {
        return None;
    }
    let current_index = if current_index >= 0 && (current_index as usize) < queue.len() {
        current_index
    } else {
        -1
    };
    Some(PlaybackSession {
        queue,
        current_index,
        position_ms,
    })
}

pub fn load_playback_session_file(path: &Path) -> Option<PlaybackSession> {
    let bytes = std::fs::read(path).ok()?;
    parse_playback_session(&bytes)
}

pub fn save_playback_session_file(path: &Path, session: &PlaybackSession) -> bool {
    atomic_write(path, &serialize_playback_session(session))
}
