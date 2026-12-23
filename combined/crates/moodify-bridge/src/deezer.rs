//! Deezer catalog search (public API, no key): `GET /search` returns
//! up to 30 s `preview` MP3s. Tracks with a preview carry it as the
//! stream URL (→ `moodify:radio:` URI via the bridge, played through
//! ffmpeg); tracks without one fall back to a yt-dlp title search in
//! the resolver, exactly like generic Moodify tracks.
//!
//! Format adaptation follows Moodify's Deezer parsing
//! (`moodify-clients` charts/metadata), extended with the search
//! endpoint's `preview` field.

use moodify_core::{Track, TrackSource};
use serde_json::Value;

pub fn search_url(query: &str, limit: i32) -> String {
    let mut url = reqwest::Url::parse("https://api.deezer.com/search")
        .unwrap_or_else(|_| reqwest::Url::parse("https://api.deezer.com/").unwrap());
    {
        let mut pairs = url.query_pairs_mut();
        pairs.append_pair("q", query);
        pairs.append_pair("limit", &limit.clamp(1, 50).to_string());
    }
    url.to_string()
}

pub fn parse_search_results(payload: &[u8]) -> Vec<Track> {
    let Ok(value) = serde_json::from_slice::<Value>(payload) else {
        return Vec::new();
    };
    let Some(data) = value.get("data").and_then(|d| d.as_array()) else {
        return Vec::new();
    };
    let mut tracks = Vec::new();
    for item in data {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let get = |k: &str| {
            obj.get(k)
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .trim()
                .to_string()
        };
        let title = get("title");
        if title.is_empty() {
            continue;
        }
        let nested = |parent: &str, k: &str| {
            obj.get(parent)
                .and_then(|v| v.as_object())
                .and_then(|o| o.get(k))
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .trim()
                .to_string()
        };
        let preview = get("preview");
        tracks.push(Track {
            source: TrackSource::YouTube,
            id: obj
                .get("id")
                .and_then(|v| v.as_i64())
                .map(|i| i.to_string())
                .unwrap_or_default(),
            title,
            artist: nested("artist", "name"),
            album: nested("album", "title"),
            artwork_url: nested("album", "cover_big"),
            duration_sec: obj.get("duration").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
            // http(s) local_file => bridge maps it to a stream URI.
            local_file: if preview.starts_with("http") {
                preview
            } else {
                String::new()
            },
            ..Default::default()
        });
    }
    tracks
}

/// Blocking search; empty on network error.
pub fn search_blocking(query: &str, limit: i32) -> Vec<Track> {
    if query.trim().is_empty() {
        return Vec::new();
    }
    let client = match reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
    {
        Ok(c) => c,
        Err(_) => return Vec::new(),
    };
    let body = match client
        .get(search_url(query, limit))
        .header("User-Agent", "Moodify/1.0")
        .send()
        .and_then(|r| r.bytes())
    {
        Ok(b) => b,
        Err(_) => return Vec::new(),
    };
    parse_search_results(&body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_search_results_with_preview() {
        let payload = br#"{"data":[{"id":42,"title":"Song","artist":{"name":"Artist"},"album":{"title":"Album","cover_big":"https://img/big.jpg"},"duration":200,"preview":"https://cdns-preview.dzcdn.net/xyz.mp3"},{"id":43,"title":"NoPreview","artist":{"name":"B"},"album":{"title":"A2"},"duration":100}]}"#;
        let tracks = parse_search_results(payload);
        assert_eq!(tracks.len(), 2);
        assert_eq!(tracks[0].title, "Song");
        assert_eq!(tracks[0].artist, "Artist");
        assert_eq!(tracks[0].album, "Album");
        assert_eq!(tracks[0].duration_sec, 200);
        assert_eq!(tracks[0].local_file, "https://cdns-preview.dzcdn.net/xyz.mp3");
        assert!(tracks[1].local_file.is_empty());
        assert!(parse_search_results(b"nope").is_empty());
    }
}
