//! Spotify playlist import from the public embed page.
//! Port of the `__NEXT_DATA__` parser in `SpotifyClient_p.h`:
//! `data.entity { name, coverArt.sources[], trackList[] }` where each
//! track is `{uri, title, subtitle, duration}` (duration in ms).

use moodify_core::{Track, TrackSource};
use serde_json::Value;

#[derive(Clone, Debug, Default)]
pub struct ImportedPlaylist {
    pub title: String,
    pub cover_url: String,
    pub tracks: Vec<Track>,
}

fn find_entity_with_tracklist(value: &Value) -> Option<&Value> {
    match value {
        Value::Object(map) => {
            if map.contains_key("trackList") {
                return Some(value);
            }
            map.values().find_map(find_entity_with_tracklist)
        }
        Value::Array(items) => items.iter().find_map(find_entity_with_tracklist),
        _ => None,
    }
}

pub fn parse_embed_playlist(html: &[u8]) -> Option<ImportedPlaylist> {
    let text = String::from_utf8_lossy(html);
    let marker = text.find("__NEXT_DATA__")?;
    let after = &text[marker..];
    let json_start = after.find('>')? + 1;
    let json_end = after.find("</script>")?;
    if json_end <= json_start {
        return None;
    }
    let doc: Value = serde_json::from_str(after[json_start..json_end].trim()).ok()?;
    let entity = find_entity_with_tracklist(&doc)?.as_object()?;
    let title = entity
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let cover_url = entity
        .get("coverArt")
        .and_then(|v| v.as_object())
        .and_then(|c| c.get("sources"))
        .and_then(|v| v.as_array())
        .and_then(|sources| {
            sources
                .iter()
                .filter_map(|s| s.as_object())
                .max_by_key(|s| s.get("width").and_then(|w| w.as_i64()).unwrap_or(0))
                .and_then(|s| s.get("url"))
                .and_then(|u| u.as_str())
                .map(|u| u.to_string())
        })
        .unwrap_or_default();

    let mut tracks = Vec::new();
    if let Some(list) = entity.get("trackList").and_then(|v| v.as_array()) {
        for item in list {
            let Some(obj) = item.as_object() else {
                continue;
            };
            let uri = obj.get("uri").and_then(|v| v.as_str()).unwrap_or_default();
            let title = obj
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            if title.is_empty() {
                continue;
            }
            let duration_ms = obj.get("duration").and_then(|v| v.as_i64()).unwrap_or(0);
            tracks.push(Track {
                source: TrackSource::Spotify,
                id: uri.rsplit(':').next().unwrap_or_default().to_string(),
                title,
                artist: obj
                    .get("subtitle")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string(),
                duration_sec: (duration_ms / 1000) as i32,
                artwork_url: cover_url.clone(),
                ..Default::default()
            });
        }
    }
    Some(ImportedPlaylist {
        title,
        cover_url,
        tracks,
    })
}

/// Playlist id from open.spotify.com links (`/playlist/<id>`,
/// `/intl-xx/playlist/<id>`, `spotify:playlist:<id>`).
pub fn playlist_id_from_url(link: &str) -> Option<String> {
    let trimmed = link.trim();
    if let Some(rest) = trimmed.strip_prefix("spotify:playlist:") {
        let id: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric())
            .collect();
        return (!id.is_empty()).then_some(id);
    }
    let start = trimmed.find("/playlist/")? + "/playlist/".len();
    let id: String = trimmed[start..]
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric())
        .collect();
    (id.len() >= 10).then_some(id)
}

pub async fn fetch_imported_playlist(
    client: &reqwest::Client,
    playlist_id: &str,
) -> Result<ImportedPlaylist, String> {
    let url = format!("https://open.spotify.com/embed/playlist/{playlist_id}");
    let bytes = client
        .get(&url)
        .header(
            "User-Agent",
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36",
        )
        .send()
        .await
        .map_err(|e| e.to_string())?
        .bytes()
        .await
        .map_err(|e| e.to_string())?;
    parse_embed_playlist(&bytes)
        .ok_or_else(|| "Could not read that Spotify playlist page".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_embed_page() {
        let doc = serde_json::json!({
            "props": {"pageProps": {"state": {"data": {"entity": {
                "name": "Mix",
                "coverArt": {"sources": [
                    {"url": "https://x/s.jpg", "width": 60},
                    {"url": "https://x/l.jpg", "width": 640},
                ]},
                "trackList": [
                    {"uri": "spotify:track:abc123", "title": "One", "subtitle": "Artist A", "duration": 201000},
                    {"uri": "spotify:track:def456", "title": "Two", "subtitle": "Artist B", "duration": 97000},
                    {"uri": "spotify:track:x", "title": "", "subtitle": "Skip", "duration": 1},
                ],
            }}}}
        }});
        let html = format!(
            "<html><script id=\"__NEXT_DATA__\" type=\"application/json\">{doc}</script></html>"
        );
        let imported = parse_embed_playlist(html.as_bytes()).expect("embed parses");
        assert_eq!(imported.title, "Mix");
        assert_eq!(imported.cover_url, "https://x/l.jpg");
        assert_eq!(imported.tracks.len(), 2);
        assert_eq!(imported.tracks[0].id, "abc123");
        assert_eq!(imported.tracks[0].artist, "Artist A");
        assert_eq!(imported.tracks[0].duration_sec, 201);
        assert!(parse_embed_playlist(b"<html>nope</html>").is_none());
    }

    #[test]
    fn playlist_ids_from_urls() {
        assert_eq!(
            playlist_id_from_url("https://open.spotify.com/playlist/37i9dQZF1DXcBWIGoYBM5M?si=abc")
                .as_deref(),
            Some("37i9dQZF1DXcBWIGoYBM5M")
        );
        assert_eq!(
            playlist_id_from_url(
                "https://open.spotify.com/intl-de/playlist/37i9dQZF1DXcBWIGoYBM5M"
            )
            .as_deref(),
            Some("37i9dQZF1DXcBWIGoYBM5M")
        );
        assert_eq!(
            playlist_id_from_url("spotify:playlist:37i9dQZF1DXcBWIGoYBM5M").as_deref(),
            Some("37i9dQZF1DXcBWIGoYBM5M")
        );
        assert_eq!(
            playlist_id_from_url("https://open.spotify.com/album/37i9dQZF1DXcBWIGoYBM5M"),
            None
        );
    }
}
