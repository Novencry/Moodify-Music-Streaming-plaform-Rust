//! Play-history JSON persistence. Port of `src/player/PlayHistoryStore.*`.
//!
//! Wire format: a JSON array of track objects (most recent first, capped
//! at 60 by default). Parsing skips empty titles; serialization omits
//! local file paths but keeps http(s) stream URLs (for Jamendo/search
//! results the URL is the only way to play the track again).

use crate::track::{ensure_display_data, Track, TrackSource};
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};

pub const DEFAULT_HISTORY_MAX_ITEMS: usize = 60;

pub fn app_data_dir() -> PathBuf {
    if let Some(appdata) = std::env::var_os("APPDATA") {
        PathBuf::from(appdata)
            .join("MusicPlayer")
            .join("MusicPlayer")
    } else if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
        PathBuf::from(xdg).join("MusicPlayer").join("MusicPlayer")
    } else if let Some(home) = std::env::var_os("HOME") {
        PathBuf::from(home)
            .join(".config")
            .join("MusicPlayer")
            .join("MusicPlayer")
    } else {
        PathBuf::from("MusicPlayer").join("MusicPlayer")
    }
}

pub fn default_play_history_path() -> PathBuf {
    app_data_dir().join("play-history.json")
}

pub(crate) fn is_stream_url(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

pub(crate) fn get_str(obj: &Map<String, Value>, key: &str) -> String {
    obj.get(key)
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string()
}

pub(crate) fn get_i32(obj: &Map<String, Value>, key: &str) -> i32 {
    match obj.get(key) {
        Some(Value::Number(n)) => n
            .as_i64()
            .map(|v| v.clamp(i32::MIN as i64, i32::MAX as i64) as i32)
            .or_else(|| n.as_f64().map(|f| f as i32))
            .unwrap_or(0),
        _ => 0,
    }
}

pub(crate) fn get_bool(obj: &Map<String, Value>, key: &str) -> bool {
    obj.get(key).and_then(|v| v.as_bool()).unwrap_or(false)
}

pub(crate) fn track_from_json_value(value: &Value) -> Track {
    let empty = Map::new();
    let obj = value.as_object().unwrap_or(&empty);
    Track {
        source: TrackSource::from_i32(get_i32(obj, "source")),
        id: get_str(obj, "id"),
        title: get_str(obj, "title"),
        artist: get_str(obj, "artist"),
        album: get_str(obj, "album"),
        album_id: get_str(obj, "albumId"),
        year: get_i32(obj, "year"),
        genre: get_str(obj, "genre"),
        duration_sec: get_i32(obj, "durationSec"),
        artwork_url: get_str(obj, "artworkUrl"),
        cover_key: get_str(obj, "coverKey"),
        explicit_flag: get_bool(obj, "explicit"),
        local_file: get_str(obj, "localFile"),
        ..Default::default()
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum LocalFileMode {
    /// History: only http(s) stream URLs are kept.
    StreamOnly,
    /// Session: localFile is always written/read back.
    Always,
}

pub(crate) fn track_to_json_value(track: &Track, mode: LocalFileMode) -> Value {
    let mut obj = Map::new();
    obj.insert("source".into(), Value::from(track.source.as_i32()));
    obj.insert("id".into(), Value::from(track.id.clone()));
    obj.insert("title".into(), Value::from(track.title.clone()));
    obj.insert("artist".into(), Value::from(track.artist.clone()));
    obj.insert("album".into(), Value::from(track.album.clone()));
    obj.insert("albumId".into(), Value::from(track.album_id.clone()));
    obj.insert("year".into(), Value::from(track.year));
    obj.insert("genre".into(), Value::from(track.genre.clone()));
    obj.insert("durationSec".into(), Value::from(track.duration_sec));
    obj.insert("artworkUrl".into(), Value::from(track.artwork_url.clone()));
    obj.insert("coverKey".into(), Value::from(track.cover_key.clone()));
    obj.insert("explicit".into(), Value::from(track.explicit_flag));
    match mode {
        LocalFileMode::StreamOnly => {
            if is_stream_url(&track.local_file) {
                obj.insert("localFile".into(), Value::from(track.local_file.clone()));
            }
        }
        LocalFileMode::Always => {
            obj.insert("localFile".into(), Value::from(track.local_file.clone()));
        }
    }
    Value::Object(obj)
}

pub fn parse_play_history_json(json: &[u8], max_items: usize) -> Vec<Track> {
    let mut history = Vec::new();
    let Ok(value) = serde_json::from_slice::<Value>(json) else {
        return history;
    };
    let Some(items) = value.as_array() else {
        return history;
    };
    for item in items {
        let mut track = track_from_json_value(item);
        // History keeps only stream URLs in localFile (cache paths are a
        // playback detail, not history).
        if !is_stream_url(&track.local_file) {
            track.local_file.clear();
        }
        if track.title.trim().is_empty() {
            continue;
        }
        ensure_display_data(&mut track);
        history.push(track);
        if history.len() >= max_items {
            break;
        }
    }
    history
}

pub fn serialize_play_history_json(history: &[Track]) -> Vec<u8> {
    let items: Vec<Value> = history
        .iter()
        .map(|t| track_to_json_value(t, LocalFileMode::StreamOnly))
        .collect();
    serde_json::to_vec_pretty(&Value::Array(items)).unwrap_or_default()
}

pub(crate) fn atomic_write(path: &Path, bytes: &[u8]) -> bool {
    let Some(parent) = path.parent() else {
        return false;
    };
    if std::fs::create_dir_all(parent).is_err() {
        return false;
    }
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    if std::fs::write(&tmp, bytes).is_err() {
        return false;
    }
    match std::fs::rename(&tmp, path) {
        Ok(()) => true,
        Err(_) => {
            let _ = std::fs::remove_file(&tmp);
            false
        }
    }
}

pub fn load_play_history_file(path: &Path, history: &mut Vec<Track>, max_items: usize) -> bool {
    history.clear();
    match std::fs::read(path) {
        Ok(bytes) => {
            *history = parse_play_history_json(&bytes, max_items);
            true
        }
        Err(_) => false,
    }
}

pub fn save_play_history_file(path: &Path, history: &[Track]) -> bool {
    atomic_write(path, &serialize_play_history_json(history))
}
