//! Playlist share links + `.moodify-playlist.json` files. Port of
//! `src/services/PlaylistShare.*`.
//!
//! Link format: `moodify://playlist/<base64url>` where the payload is
//! Qt `qCompress` (4-byte BE length + zlib) of the compact v2 JSON
//! `{"v":2,"t":title,"tr":[[source,id,title,artist,album,duration],…]}`.
//! Legacy v1 links (base64 of the full JSON file format) still decode.

use crate::b64;
use moodify_core::track::ensure_display_data;
use moodify_core::{Track, TrackSource};
use serde_json::{Map, Value};
use std::io::{Read, Write};

pub const LINK_PREFIX: &str = "moodify://playlist/";

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SharedPlaylistTrack {
    pub source: String, // "youtube" | "spotify"
    pub id: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_sec: i32,
    pub artwork_url: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SharedPlaylist {
    pub title: String,
    pub tracks: Vec<SharedPlaylistTrack>,
}

pub fn shared_track_from_track(track: &Track) -> SharedPlaylistTrack {
    SharedPlaylistTrack {
        source: if track.source == TrackSource::Spotify {
            "spotify".into()
        } else {
            "youtube".into()
        },
        id: track.id.clone(),
        title: track.title.clone(),
        artist: track.artist.clone(),
        album: track.album.clone(),
        duration_sec: track.duration_sec,
        artwork_url: track.artwork_url.clone(),
    }
}

pub fn track_from_shared(shared: &SharedPlaylistTrack) -> Track {
    let mut track = Track {
        source: if shared.source == "spotify" {
            TrackSource::Spotify
        } else {
            TrackSource::YouTube
        },
        id: shared.id.clone(),
        title: shared.title.clone(),
        artist: shared.artist.clone(),
        album: shared.album.clone(),
        duration_sec: shared.duration_sec,
        artwork_url: shared.artwork_url.clone(),
        ..Default::default()
    };
    ensure_display_data(&mut track);
    track
}

pub fn shared_playlist_from_tracks(title: &str, tracks: &[Track]) -> SharedPlaylist {
    SharedPlaylist {
        title: title.to_string(),
        tracks: tracks.iter().map(shared_track_from_track).collect(),
    }
}

fn track_to_json(track: &SharedPlaylistTrack) -> Value {
    let mut obj = Map::new();
    obj.insert("s".into(), Value::from(track.source.clone()));
    obj.insert("id".into(), Value::from(track.id.clone()));
    obj.insert("t".into(), Value::from(track.title.clone()));
    obj.insert("a".into(), Value::from(track.artist.clone()));
    obj.insert("al".into(), Value::from(track.album.clone()));
    obj.insert("d".into(), Value::from(track.duration_sec));
    obj.insert("art".into(), Value::from(track.artwork_url.clone()));
    Value::Object(obj)
}

pub fn shared_playlist_to_json(playlist: &SharedPlaylist) -> Vec<u8> {
    let mut root = Map::new();
    root.insert("format".into(), Value::from("moodify-playlist"));
    root.insert("version".into(), Value::from(1));
    root.insert("title".into(), Value::from(playlist.title.clone()));
    root.insert(
        "tracks".into(),
        Value::Array(playlist.tracks.iter().map(track_to_json).collect()),
    );
    serde_json::to_vec(&Value::Object(root)).unwrap_or_default()
}

pub fn shared_playlist_from_json(json: &[u8]) -> Result<SharedPlaylist, String> {
    let value: Value =
        serde_json::from_slice(json).map_err(|e| format!("not a playlist file: {e}"))?;
    let Some(root) = value.as_object() else {
        return Err("not a playlist file".into());
    };
    if root.get("format").and_then(|v| v.as_str()) != Some("moodify-playlist") {
        return Err("not a Moodify playlist file".into());
    }
    if root.get("version").and_then(|v| v.as_i64()).unwrap_or(0) != 1 {
        return Err("unsupported playlist version".into());
    }
    let mut playlist = SharedPlaylist {
        title: root
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string(),
        tracks: Vec::new(),
    };
    if let Some(arr) = root.get("tracks").and_then(|v| v.as_array()) {
        for item in arr {
            let Some(obj) = item.as_object() else {
                continue;
            };
            let get = |k: &str| {
                obj.get(k)
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string()
            };
            let track = SharedPlaylistTrack {
                source: get("s"),
                id: get("id"),
                title: get("t"),
                artist: get("a"),
                album: get("al"),
                duration_sec: obj.get("d").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
                artwork_url: get("art"),
            };
            if !track.title.is_empty() {
                playlist.tracks.push(track);
            }
        }
    }
    Ok(playlist)
}

fn link_json_v2(playlist: &SharedPlaylist) -> Vec<u8> {
    let mut root = Map::new();
    root.insert("v".into(), Value::from(2));
    root.insert("t".into(), Value::from(playlist.title.clone()));
    let tracks: Vec<Value> = playlist
        .tracks
        .iter()
        .map(|t| {
            Value::Array(vec![
                Value::from(t.source.clone()),
                Value::from(t.id.clone()),
                Value::from(t.title.clone()),
                Value::from(t.artist.clone()),
                Value::from(t.album.clone()),
                Value::from(t.duration_sec),
            ])
        })
        .collect();
    root.insert("tr".into(), Value::Array(tracks));
    serde_json::to_vec(&Value::Object(root)).unwrap_or_default()
}

fn playlist_from_link_json(json: &[u8]) -> Result<SharedPlaylist, String> {
    let value: Value =
        serde_json::from_slice(json).map_err(|_| "not a playlist link".to_string())?;
    let Some(root) = value.as_object() else {
        return Err("not a playlist link".into());
    };
    if root.get("v").and_then(|v| v.as_i64()).unwrap_or(0) != 2 {
        return Err("unsupported playlist link version".into());
    }
    let mut playlist = SharedPlaylist {
        title: root
            .get("t")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string(),
        tracks: Vec::new(),
    };
    if let Some(arr) = root.get("tr").and_then(|v| v.as_array()) {
        for item in arr {
            let Some(fields) = item.as_array() else {
                continue;
            };
            if fields.len() < 4 {
                continue;
            }
            let get = |i: usize| fields[i].as_str().unwrap_or_default().to_string();
            let track = SharedPlaylistTrack {
                source: get(0),
                id: get(1),
                title: get(2),
                artist: get(3),
                album: if fields.len() > 4 {
                    get(4)
                } else {
                    String::new()
                },
                duration_sec: if fields.len() > 5 {
                    fields[5].as_i64().unwrap_or(0) as i32
                } else {
                    0
                },
                artwork_url: String::new(),
            };
            if !track.title.is_empty() {
                playlist.tracks.push(track);
            }
        }
    }
    Ok(playlist)
}

fn q_compress(data: &[u8]) -> Vec<u8> {
    // Qt qCompress: 4-byte BE uncompressed size + zlib stream.
    let mut out = Vec::with_capacity(data.len() + 16);
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
    let _ = encoder.write_all(data);
    if let Ok(compressed) = encoder.finish() {
        out.extend_from_slice(&compressed);
    }
    out
}

fn q_uncompress(data: &[u8]) -> Vec<u8> {
    if data.len() < 4 {
        return Vec::new();
    }
    let expected = u32::from_be_bytes([data[0], data[1], data[2], data[3]]) as usize;
    let mut decoder = flate2::read::ZlibDecoder::new(&data[4..]);
    let mut out = Vec::with_capacity(expected);
    match decoder.read_to_end(&mut out) {
        Ok(_) if out.len() == expected => out,
        _ => Vec::new(),
    }
}

pub fn encode_share_link(playlist: &SharedPlaylist) -> String {
    let compressed = q_compress(&link_json_v2(playlist));
    format!("{}{}", LINK_PREFIX, b64::encode_url_no_pad(&compressed))
}

pub fn decode_share_link(link: &str) -> Result<SharedPlaylist, String> {
    let trimmed = link.trim();
    let Some(payload) = trimmed.strip_prefix(LINK_PREFIX) else {
        return Err("not a Moodify playlist link".into());
    };
    let Some(decoded) = b64::decode_url_no_pad(payload) else {
        return Err("corrupt playlist link".into());
    };
    let mut json = q_uncompress(&decoded);
    if json.is_empty() {
        json = decoded; // legacy v1: uncompressed JSON payload
    }
    let is_v2 = serde_json::from_slice::<Value>(&json)
        .ok()
        .and_then(|v| v.as_object().map(|o| o.contains_key("tr")))
        .unwrap_or(false);
    if is_v2 {
        playlist_from_link_json(&json)
    } else {
        shared_playlist_from_json(&json)
    }
}
