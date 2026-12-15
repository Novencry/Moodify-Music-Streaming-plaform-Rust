//! Track metadata enrichment: iTunes Search first, MusicBrainz fill-in,
//! persisted cache (`metadata-cache.json`). Port of `MetadataClient` /
//! `MusicBrainzClient` response handling.

use moodify_core::{track_key, Track};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TrackMetadata {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub genre: String,
    pub artwork_url: String,
    pub year: i32,
}

impl TrackMetadata {
    pub fn has_data(&self) -> bool {
        !self.album.is_empty() || !self.artwork_url.is_empty() || self.year > 0
    }
}

fn get_str(obj: &serde_json::Map<String, Value>, key: &str) -> String {
    obj.get(key)
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string()
}

fn year_of(date: &str) -> i32 {
    date.chars()
        .take(4)
        .collect::<String>()
        .parse()
        .unwrap_or(0)
}

pub fn parse_itunes_search(json: &[u8]) -> Option<TrackMetadata> {
    let value: Value = serde_json::from_slice(json).ok()?;
    let first = value.get("results")?.as_array()?.first()?.as_object()?;
    let title = {
        let t = get_str(first, "trackName");
        if t.is_empty() {
            get_str(first, "collectionName")
        } else {
            t
        }
    };
    Some(TrackMetadata {
        title,
        artist: get_str(first, "artistName"),
        album: get_str(first, "collectionName"),
        genre: get_str(first, "primaryGenreName"),
        artwork_url: get_str(first, "artworkUrl100").replace("100x100bb", "600x600bb"),
        year: year_of(&get_str(first, "releaseDate")),
    })
}

pub fn parse_deezer_search(json: &[u8]) -> Option<TrackMetadata> {
    let value: Value = serde_json::from_slice(json).ok()?;
    let first = value.get("data")?.as_array()?.first()?.as_object()?;
    let album = first
        .get("album")
        .and_then(|v| v.as_object())
        .cloned()
        .unwrap_or_default();
    Some(TrackMetadata {
        title: get_str(first, "title"),
        artist: first
            .get("artist")
            .and_then(|v| v.as_object())
            .map(|a| get_str(a, "name"))
            .unwrap_or_default(),
        album: get_str(&album, "title"),
        genre: String::new(),
        artwork_url: get_str(&album, "cover_big"),
        year: year_of(&get_str(&album, "release_date")),
    })
}

pub fn parse_musicbrainz_recording(json: &[u8]) -> Option<TrackMetadata> {
    let value: Value = serde_json::from_slice(json).ok()?;
    let first = value.get("recordings")?.as_array()?.first()?.as_object()?;
    let artist = first
        .get("artist-credit")
        .and_then(|v| v.as_array())
        .and_then(|a| a.first())
        .and_then(|c| c.as_object())
        .and_then(|c| c.get("artist"))
        .and_then(|a| a.as_object())
        .map(|a| get_str(a, "name"))
        .unwrap_or_default();
    let (album, year) = first
        .get("releases")
        .and_then(|v| v.as_array())
        .and_then(|a| a.first())
        .and_then(|r| r.as_object())
        .map(|rel| (get_str(rel, "title"), year_of(&get_str(rel, "date"))))
        .unwrap_or_default();
    let genre = first
        .get("tags")
        .and_then(|v| v.as_array())
        .and_then(|a| a.first())
        .and_then(|t| t.as_object())
        .map(|t| get_str(t, "name"))
        .unwrap_or_default();
    Some(TrackMetadata {
        title: get_str(first, "title"),
        artist,
        album,
        genre,
        artwork_url: String::new(),
        year,
    })
}

pub fn itunes_search_url(artist: &str, title: &str) -> String {
    let term = format!("{artist} {title}");
    let mut url = reqwest::Url::parse("https://itunes.apple.com/search").unwrap();
    {
        let mut pairs = url.query_pairs_mut();
        pairs
            .append_pair("term", &term)
            .append_pair("media", "music")
            .append_pair("entity", "song")
            .append_pair("limit", "1");
    }
    url.to_string()
}

pub fn musicbrainz_url(artist: &str, title: &str) -> String {
    let query = format!("recording:\"{title}\" AND artist:\"{artist}\"");
    let mut url = reqwest::Url::parse("https://musicbrainz.org/ws/2/recording/").unwrap();
    {
        let mut pairs = url.query_pairs_mut();
        pairs
            .append_pair("query", &query)
            .append_pair("fmt", "json")
            .append_pair("limit", "1");
    }
    url.to_string()
}

/// iTunes first; MusicBrainz fills gaps (album/year/genre).
pub async fn fetch_metadata(client: &reqwest::Client, track: &Track) -> Option<TrackMetadata> {
    let mut merged = TrackMetadata::default();
    if let Ok(resp) = client
        .get(itunes_search_url(&track.artist, &track.title))
        .header("User-Agent", "Moodify/0.2")
        .send()
        .await
    {
        if let Ok(bytes) = resp.bytes().await {
            if let Some(meta) = parse_itunes_search(&bytes) {
                merged = meta;
            }
        }
    }
    if merged.album.is_empty() || merged.year == 0 {
        if let Ok(resp) = client
            .get(musicbrainz_url(&track.artist, &track.title))
            .header(
                "User-Agent",
                "Moodify/0.2 ( https://github.com/MusicPlayer )",
            )
            .header("Accept", "application/json")
            .send()
            .await
        {
            if let Ok(bytes) = resp.bytes().await {
                if let Some(mb) = parse_musicbrainz_recording(&bytes) {
                    if merged.album.is_empty() {
                        merged.album = mb.album;
                    }
                    if merged.year == 0 {
                        merged.year = mb.year;
                    }
                    if merged.genre.is_empty() {
                        merged.genre = mb.genre;
                    }
                    if merged.title.is_empty() {
                        merged.title = mb.title;
                    }
                    if merged.artist.is_empty() {
                        merged.artist = mb.artist;
                    }
                }
            }
        }
    }
    merged.has_data().then_some(merged)
}

/// `metadata-cache.json`: lowercased `artist|title` → metadata row.
#[derive(Clone, Debug, Default)]
pub struct MetadataCache {
    map: HashMap<String, TrackMetadata>,
    pub path: PathBuf,
}

impl MetadataCache {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        let mut cache = MetadataCache {
            map: HashMap::new(),
            path: path.into(),
        };
        cache.load();
        cache
    }

    pub fn key_for(track: &Track) -> String {
        track_key(track).to_lowercase()
    }

    pub fn get(&self, track: &Track) -> Option<&TrackMetadata> {
        self.map.get(&Self::key_for(track))
    }

    pub fn insert(&mut self, track: &Track, meta: TrackMetadata) {
        self.map.insert(Self::key_for(track), meta);
    }

    pub fn load(&mut self) {
        let Ok(bytes) = std::fs::read(&self.path) else {
            return;
        };
        let Ok(value) = serde_json::from_slice::<Value>(&bytes) else {
            return;
        };
        let Some(root) = value.as_object() else {
            return;
        };
        for (key, entry) in root {
            let Some(obj) = entry.as_object() else {
                continue;
            };
            self.map.insert(
                key.clone(),
                TrackMetadata {
                    title: get_str(obj, "title"),
                    artist: get_str(obj, "artist"),
                    album: get_str(obj, "album"),
                    genre: get_str(obj, "genre"),
                    artwork_url: get_str(obj, "artworkUrl"),
                    year: obj.get("year").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
                },
            );
        }
    }

    pub fn save(&self) {
        let mut root = serde_json::Map::new();
        for (key, meta) in &self.map {
            let mut obj = serde_json::Map::new();
            obj.insert("title".into(), Value::from(meta.title.clone()));
            obj.insert("artist".into(), Value::from(meta.artist.clone()));
            obj.insert("album".into(), Value::from(meta.album.clone()));
            obj.insert("year".into(), Value::from(meta.year));
            obj.insert("genre".into(), Value::from(meta.genre.clone()));
            obj.insert("artworkUrl".into(), Value::from(meta.artwork_url.clone()));
            root.insert(key.clone(), Value::Object(obj));
        }
        let bytes = serde_json::to_vec(&Value::Object(root)).unwrap_or_default();
        if let Some(parent) = self.path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let tmp = self
            .path
            .with_extension(format!("tmp-{}", std::process::id()));
        if std::fs::write(&tmp, &bytes).is_ok() {
            let _ = std::fs::rename(&tmp, &self.path);
        }
    }
}

pub fn default_cache_path(app_data_dir: &Path) -> PathBuf {
    app_data_dir.join("metadata-cache.json")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_itunes_deezer_musicbrainz() {
        let itunes = br#"{"resultCount":1,"results":[{"trackName":"Song","artistName":"Artist","collectionName":"Album","primaryGenreName":"Pop","artworkUrl100":"https://example.invalid/100x100bb.jpg","releaseDate":"2020-05-01T07:00:00Z"}]}"#;
        let m = parse_itunes_search(itunes).expect("itunes");
        assert_eq!(m.title, "Song");
        assert_eq!(m.album, "Album");
        assert_eq!(m.genre, "Pop");
        assert_eq!(m.year, 2020);
        assert!(m.artwork_url.contains("600x600bb"));

        let deezer = br#"{"data":[{"title":"Song","artist":{"name":"Artist"},"album":{"title":"Album","cover_big":"https://example.invalid/big.jpg","release_date":"2019-01-01"},"duration":200}]}"#;
        let d = parse_deezer_search(deezer).expect("deezer");
        assert_eq!(d.artist, "Artist");
        assert_eq!(d.year, 2019);

        let mb = br#"{"recordings":[{"title":"Song","artist-credit":[{"artist":{"name":"Artist"}}],"releases":[{"title":"Album","date":"2018-03-01"}],"tags":[{"name":"rock"}]}]}"#;
        let b = parse_musicbrainz_recording(mb).expect("mb");
        assert_eq!(b.album, "Album");
        assert_eq!(b.year, 2018);
        assert_eq!(b.genre, "rock");
        assert!(parse_itunes_search(b"{}").is_none());
    }
}
