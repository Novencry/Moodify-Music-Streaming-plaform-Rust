//! Country top-songs charts: iTunes RSS (by detected country, falling
//! back to the US chart) and the Deezer global chart. Port of
//! `CountryChartClient` response handling.

use moodify_core::{Track, TrackSource};
use serde_json::Value;

fn label(obj: &serde_json::Map<String, Value>, key: &str) -> String {
    obj.get(key)
        .and_then(|v| v.as_object())
        .and_then(|o| o.get("label"))
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string()
}

pub fn parse_itunes_chart(json: &[u8]) -> Vec<Track> {
    let Ok(value) = serde_json::from_slice::<Value>(json) else {
        return Vec::new();
    };
    let Some(entries) = value
        .get("feed")
        .and_then(|f| f.as_object())
        .and_then(|f| f.get("entry"))
        .and_then(|e| e.as_array())
    else {
        return Vec::new();
    };
    let mut tracks = Vec::new();
    for entry in entries {
        let Some(obj) = entry.as_object() else {
            continue;
        };
        let title = label(obj, "im:name");
        if title.is_empty() {
            continue;
        }
        let artist = label(obj, "im:artist");
        let album = obj
            .get("im:collection")
            .and_then(|v| v.as_object())
            .map(|c| label(c, "im:name"))
            .unwrap_or_default();
        let id = obj
            .get("id")
            .and_then(|v| v.as_object())
            .and_then(|i| i.get("attributes"))
            .and_then(|a| a.as_object())
            .and_then(|a| a.get("im:id"))
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        let artwork = obj
            .get("im:image")
            .and_then(|v| v.as_array())
            .and_then(|imgs| imgs.last())
            .and_then(|img| img.as_object())
            .and_then(|o| o.get("label"))
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        tracks.push(Track {
            source: TrackSource::YouTube,
            id,
            title,
            artist,
            album,
            artwork_url: artwork,
            ..Default::default()
        });
    }
    tracks
}

pub fn parse_deezer_chart(json: &[u8]) -> Vec<Track> {
    let Ok(value) = serde_json::from_slice::<Value>(json) else {
        return Vec::new();
    };
    let Some(data) = value
        .get("tracks")
        .and_then(|t| t.as_object())
        .and_then(|t| t.get("data"))
        .and_then(|d| d.as_array())
    else {
        return Vec::new();
    };
    data.iter()
        .filter_map(|item| item.as_object())
        .map(|obj| {
            let album_obj = obj.get("album").and_then(|v| v.as_object());
            Track {
                source: TrackSource::YouTube,
                id: obj
                    .get("id")
                    .and_then(|v| v.as_i64())
                    .map(|i| i.to_string())
                    .unwrap_or_default(),
                title: obj
                    .get("title")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string(),
                artist: obj
                    .get("artist")
                    .and_then(|v| v.as_object())
                    .and_then(|a| a.get("name"))
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string(),
                album: album_obj
                    .and_then(|a| a.get("title"))
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string(),
                artwork_url: album_obj
                    .and_then(|a| a.get("cover_big"))
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string(),
                duration_sec: obj.get("duration").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
                ..Default::default()
            }
        })
        .filter(|t| !t.title.is_empty())
        .collect()
}

pub fn itunes_chart_url(country_code: &str) -> String {
    let code = if country_code.trim().is_empty() {
        "us"
    } else {
        country_code.trim()
    };
    format!("https://itunes.apple.com/{code}/rss/topsongs/limit=50/json")
}

pub const DEEZER_CHART_URL: &str = "https://api.deezer.com/chart/0/tracks";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_itunes_and_deezer_charts() {
        let itunes = br#"{"feed":{"entry":[{"im:name":{"label":"Song One"},"im:artist":{"label":"Artist A"},"im:collection":{"im:name":{"label":"Album A"}},"id":{"attributes":{"im:id":"111"}},"im:image":[{"label":"https://x/55.jpg","attributes":{"height":"55"}},{"label":"https://x/100.jpg","attributes":{"height":"100"}}]}]}}"#;
        let tracks = parse_itunes_chart(itunes);
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].title, "Song One");
        assert_eq!(tracks[0].artist, "Artist A");
        assert_eq!(tracks[0].id, "111");
        assert_eq!(tracks[0].artwork_url, "https://x/100.jpg");

        let deezer = br#"{"tracks":{"data":[{"id":42,"title":"D Song","artist":{"name":"D Artist"},"album":{"title":"D Album","cover_big":"https://x/big.jpg"},"duration":201}]}}"#;
        let tracks = parse_deezer_chart(deezer);
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].duration_sec, 201);
        assert!(parse_itunes_chart(b"{}").is_empty());
    }
}
