//! YouTube Data API OAuth builders + search parsing. Playback search
//! itself stays on yt-dlp (Phase 3); this covers the account-API surface
//! of `YouTubeClient` (PKCE loopback on 127.0.0.1:8889, readonly scope).

use moodify_core::{Track, TrackSource};
use serde_json::Value;

pub const REDIRECT_URI: &str = "http://127.0.0.1:8889/callback";
pub const AUTHORIZE_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
pub const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
pub const API_BASE: &str = "https://www.googleapis.com/youtube/v3";
pub const READONLY_SCOPE: &str = "https://www.googleapis.com/auth/youtube.readonly";

pub fn authorize_url(client_id: &str, state: &str, code_challenge: &str) -> String {
    let mut url = reqwest::Url::parse(AUTHORIZE_URL).unwrap();
    {
        let mut pairs = url.query_pairs_mut();
        pairs
            .append_pair("client_id", client_id)
            .append_pair("response_type", "code")
            .append_pair("redirect_uri", REDIRECT_URI)
            .append_pair("scope", READONLY_SCOPE)
            .append_pair("state", state)
            .append_pair("code_challenge", code_challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("access_type", "offline")
            .append_pair("prompt", "consent");
    }
    url.to_string()
}

pub fn search_url(api_key: &str, query: &str, max_results: i32) -> String {
    let mut url = reqwest::Url::parse(&format!("{API_BASE}/search")).unwrap();
    {
        let mut pairs = url.query_pairs_mut();
        pairs
            .append_pair("key", api_key)
            .append_pair("part", "snippet")
            .append_pair("type", "video")
            .append_pair("videoCategoryId", "10")
            .append_pair("maxResults", &max_results.to_string())
            .append_pair("q", query);
    }
    url.to_string()
}

pub fn parse_search_response(json: &[u8]) -> Vec<Track> {
    let Ok(value) = serde_json::from_slice::<Value>(json) else {
        return Vec::new();
    };
    let Some(items) = value.get("items").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    let mut tracks = Vec::new();
    for item in items {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let video_id = obj
            .get("id")
            .and_then(|v| v.as_object())
            .and_then(|i| i.get("videoId"))
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        if video_id.is_empty() {
            continue;
        }
        let snippet = obj
            .get("snippet")
            .and_then(|v| v.as_object())
            .cloned()
            .unwrap_or_default();
        let get = |k: &str| {
            snippet
                .get(k)
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string()
        };
        let artwork = snippet
            .get("thumbnails")
            .and_then(|v| v.as_object())
            .and_then(|t| t.get("high"))
            .and_then(|h| h.as_object())
            .and_then(|h| h.get("url"))
            .and_then(|u| u.as_str())
            .unwrap_or_default()
            .to_string();
        tracks.push(Track {
            source: TrackSource::YouTube,
            id: video_id,
            title: get("title"),
            artist: get("channelTitle"),
            artwork_url: artwork,
            ..Default::default()
        });
    }
    tracks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_response_parses() {
        let json = br#"{"items":[{"id":{"videoId":"abc123XYZ09"},"snippet":{"title":"Song","channelTitle":"Artist","thumbnails":{"high":{"url":"https://x/h.jpg"}}}}]}"#;
        let tracks = parse_search_response(json);
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].id, "abc123XYZ09");
        assert_eq!(tracks[0].artist, "Artist");
        assert!(authorize_url("cid", "st", "ch").contains("code_challenge_method=S256"));
    }
}
