//! radio-browser.info stations, grafted from Moodify's Rust port
//! (`moodify-clients/src/radiobrowser.rs`, port of `RadioBrowserClient`).
//! A station arrives as a Moodify `Track` with the stream URL in
//! `local_file`, id `radiobrowser:<uuid>`, duration 0 (live). The
//! bridge converts those to `moodify:radio:{percent-encoded URL}`
//! Moodify tracks (see `lib.rs`), played through the ffmpeg decoder.

use moodify_core::{Track, TrackSource};
use serde_json::Value;

pub fn parse_stations(payload: &[u8]) -> Vec<Track> {
    let Ok(value) = serde_json::from_slice::<Value>(payload) else {
        return Vec::new();
    };
    let Some(stations) = value.as_array() else {
        return Vec::new();
    };
    let mut tracks = Vec::new();
    for entry in stations {
        let Some(obj) = entry.as_object() else {
            continue;
        };
        let get = |k: &str| {
            obj.get(k)
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .trim()
                .to_string()
        };
        let uuid = get("stationuuid");
        let name = get("name");
        let mut stream = get("url_resolved");
        if stream.is_empty() {
            stream = get("url");
        }
        if uuid.is_empty() || name.is_empty() || stream.is_empty() || !stream.starts_with("http") {
            continue;
        }
        let country = get("country");
        let tags = get("tags");
        let genre = tags
            .split(',')
            .next()
            .unwrap_or_default()
            .trim()
            .to_string();
        tracks.push(Track {
            source: TrackSource::YouTube,
            id: format!("radiobrowser:{uuid}"),
            title: name,
            artist: if !country.is_empty() {
                country
            } else {
                genre.clone()
            },
            album: tags,
            genre,
            duration_sec: 0,
            artwork_url: get("favicon"),
            local_file: stream,
            ..Default::default()
        });
    }
    tracks
}

pub fn search_url(query: &str, limit: i32) -> String {
    let mut url = reqwest::Url::parse("https://api.radio-browser.info/json/stations/search")
        .unwrap_or_else(|_| reqwest::Url::parse("https://api.radio-browser.info/").unwrap());
    {
        let mut pairs = url.query_pairs_mut();
        pairs
            .append_pair("name", query)
            .append_pair("limit", &limit.to_string())
            .append_pair("hidebroken", "true")
            .append_pair("order", "clickcount")
            .append_pair("reverse", "true");
    }
    url.to_string()
}

/// Blocking variant of Moodify's async `search_stations` (the bridge's
/// search entry points are blocking/subprocess-style; callers run this
/// on `spawn_blocking`). Returns empty on any network error.
pub fn search_stations_blocking(query: &str, limit: i32) -> Vec<Track> {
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
    parse_stations(&body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_stations_shape() {
        let payload = br#"[{"stationuuid":"u1","name":"Radio One","url_resolved":"https://stream.example/1","url":"http://x/1","country":"Philippines","tags":"pop, top 40","favicon":"https://x/f.png"},{"stationuuid":"","name":"NoId","url":"http://x/2"},{"stationuuid":"u3","name":"NoStream","url":""}]"#;
        let tracks = parse_stations(payload);
        assert_eq!(tracks.len(), 1);
        let t = &tracks[0];
        assert_eq!(t.id, "radiobrowser:u1");
        assert_eq!(t.title, "Radio One");
        assert_eq!(t.artist, "Philippines");
        assert_eq!(t.genre, "pop");
        assert_eq!(t.album, "pop, top 40");
        assert_eq!(t.local_file, "https://stream.example/1");
        assert_eq!(t.duration_sec, 0);
        assert!(parse_stations(b"not json").is_empty());
    }
}
