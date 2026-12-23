//! Bridge between Moodify's multi-source backend and Moodify's player/UI.
//!
//! The combined app uses Moodify's shell, queue state machine and audio
//! output unchanged. Moodify contributes *sources*:
//! - YouTube tracks resolved/downloaded through Moodify's yt-dlp resolver
//!   (`moodify-audio`), then decoded by Moodify's `StreamDecoder`
//!   (yt-dlp prefers `ext=m4a`, which Moodify's Symphonia features cover).
//! - Moodify local files, handed to the same decoder as a plain path.
//!
//! Track identity across the seam is the URI. Moodify-native tracks keep
//! their `spotify:…` URIs (handled by the unmodified spclient/PlayPlay
//! path); Moodify-sourced tracks use `moodify:…` URIs:
//!
//! | URI | Meaning |
//! |---|---|
//! | `moodify:yt:{video_id}` | YouTube video (11-char id) |
//! | `moodify:spotify:{id}` | Spotify track resolved Moodify-style (YouTube match) |
//! | `moodify:local:{path}` | Local file path (verbatim after the prefix) |
//! | `moodify:search:{query}` | Unresolved title/artist search (resolver searches) |
//! | `moodify:radio:{url}` | Live radio stream URL (percent-encoded; played via ffmpeg) |
//!
//! Phase 1 scope: conversions + yt-dlp search + file resolution. The
//! Moodify storage/clients crates (SQLite library, RSS, Together, .arch)
//! graft on behind this same URI scheme in later phases; see
//! `INTEGRATION.md` at the combined workspace root.

pub mod deezer;
pub mod radiobrowser;

use moodify_audio::resolver::{ResolvedAudio, Resolver};
use moodify_core::{Track as MoodifyTrack, TrackSource};
use moodify_spotify::catalog::{
    AlbumRef, ArtistRef, Card, EntityKind, HomeSection, ImageSet, ImageSource,
    LibraryItem, LibraryKind, PlaylistPage, RecentItem, Track,
};
use serde_json::{json, Value};
use std::path::PathBuf;

pub const MOODIFY_PREFIX: &str = "moodify:";

pub fn is_moodify_uri(uri: &str) -> bool {
    uri.starts_with(MOODIFY_PREFIX)
}

/// Minimal playable track carrying only a URI (for prefetch jobs, which
/// queue by URI). `moodify:yt:{id}` needs nothing else: the resolver
/// takes the video id straight from the URI.
pub fn track_for_uri(uri: &str) -> Track {
    Track {
        uri: uri.to_string(),
        playable: true,
        ..Default::default()
    }
}

fn is_youtube_id(id: &str) -> bool {
    id.len() == 11
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Percent-encodes every byte outside the unreserved set, so arbitrary
/// stream URLs survive round-tripping through a URI string.
fn pct_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn pct_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let decoded = if bytes[i] == b'%' && i + 2 < bytes.len() {
            u8::from_str_radix(&s[i + 1..i + 3], 16).ok()
        } else {
            None
        };
        match decoded {
            Some(v) => {
                out.push(v);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// If this track is a live radio stream, its stream URL.
pub fn stream_url_for(track: &Track) -> Option<String> {
    track
        .uri
        .strip_prefix("moodify:radio:")
        .map(pct_decode)
        .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
}

fn bare_spotify_id(id: &str) -> String {
    id.strip_prefix("spotify:track:")
        .unwrap_or(id)
        .to_string()
}

/// Moodify track -> Moodify track (URI is the only identity that matters;
/// everything else is display metadata).
pub fn to_combined_track(m: &MoodifyTrack) -> Track {
    let uri = if m.local_file.starts_with("http://") || m.local_file.starts_with("https://") {
        // Live stream (Radio Browser): carry the URL in the URI, played
        // through ffmpeg by the player (no local file exists).
        format!("moodify:radio:{}", pct_encode(&m.local_file))
    } else if !m.local_file.is_empty() {
        format!("moodify:local:{}", m.local_file)
    } else {
        match m.source {
            TrackSource::Spotify => format!("moodify:spotify:{}", bare_spotify_id(&m.id)),
            TrackSource::YouTube if is_youtube_id(&m.id) => format!("moodify:yt:{}", m.id),
            TrackSource::YouTube => format!("moodify:search:{}", m.search_query()),
        }
    };
    let artists = if m.artist.is_empty() {
        Vec::new()
    } else {
        vec![ArtistRef {
            uri: String::new(),
            name: m.artist.clone(),
        }]
    };
    let album = if m.album.is_empty() {
        None
    } else {
        Some(AlbumRef {
            uri: String::new(),
            name: m.album.clone(),
        })
    };
    let art = if m.artwork_url.is_empty() {
        ImageSet::default()
    } else {
        ImageSet {
            sources: vec![ImageSource {
                url: m.artwork_url.clone(),
                width: None,
                height: None,
            }],
        }
    };
    Track {
        uri,
        title: m.title.clone(),
        artists,
        artist_names: if m.artist.is_empty() {
            "Unknown artist".into()
        } else {
            m.artist.clone()
        },
        album,
        duration_ms: (m.duration_sec.max(0) as u64) * 1000,
        art,
        color: None,
        playable: true,
        explicit: m.explicit_flag,
        track_number: 0,
        disc_number: 0,
        playcount: None,
        narration: None,
    }
}

/// Moodify track -> Moodify track (inverse of [`to_combined_track`], plus
/// pass-through for native `spotify:` URIs so the resolver's Spotify
/// matcher can be reused when a native fetch is license-denied).
pub fn to_moodify_track(t: &Track) -> MoodifyTrack {
    let mut m = MoodifyTrack {
        title: t.title.clone(),
        artist: if t.artist_names == "Unknown artist" {
            String::new()
        } else {
            t.artist_names.clone()
        },
        album: t.album.as_ref().map(|a| a.name.clone()).unwrap_or_default(),
        duration_sec: (t.duration_ms / 1000) as i32,
        artwork_url: t.art.pick(300).unwrap_or_default(),
        explicit_flag: t.explicit,
        ..Default::default()
    };
    let uri = t.uri.as_str();
    if let Some(rest) = uri.strip_prefix("moodify:radio:") {
        m.local_file = pct_decode(rest);
    } else if let Some(rest) = uri.strip_prefix("moodify:local:") {
        m.local_file = rest.to_string();
    } else if let Some(rest) = uri.strip_prefix("moodify:yt:") {
        m.source = TrackSource::YouTube;
        m.id = rest.to_string();
    } else if let Some(rest) = uri.strip_prefix("moodify:spotify:") {
        m.source = TrackSource::Spotify;
        m.id = bare_spotify_id(rest);
    } else if uri.starts_with(MOODIFY_PREFIX) {
        // `moodify:search:…` (and anything unknown): the resolver falls
        // back to an "artist - title" yt-dlp search from the fields above.
        m.source = TrackSource::YouTube;
    } else if let Some(rest) = uri.strip_prefix("spotify:track:") {
        m.source = TrackSource::Spotify;
        m.id = rest.to_string();
    } else if moodify_spotify::local_files::is_local_uri(uri) {
        m.local_file = moodify_spotify::local_files::path_for_uri(uri)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
    }
    m
}

/// YouTube search via Moodify's yt-dlp contract. Returns an empty vec
/// when yt-dlp is not installed/found anywhere Moodify looks (PATH,
/// managed tools dir, ...), so callers can treat it as "no extra
/// results" rather than an error.
///
/// Blocking (subprocess) — call from `spawn_blocking`, never the UI thread.
pub fn search(query: &str, limit: i32) -> Vec<Track> {
    let Some(exe) = moodify_audio::ytdlp::find_yt_dlp() else {
        return Vec::new();
    };
    match moodify_audio::ytdlp::search_exe(&exe, query, limit) {
        Ok(found) => found.iter().map(to_combined_track).collect(),
        Err(_) => Vec::new(),
    }
}

/// Radio Browser station search. Blocking HTTP — call from
/// `spawn_blocking`. Empty on network error / empty query.
pub fn search_radio(query: &str, limit: i32) -> Vec<Track> {
    radiobrowser::search_stations_blocking(query, limit)
        .iter()
        .map(to_combined_track)
        .collect()
}

/// Runs text of a `{runs:[{text},...]}` object ("" when absent).
fn runs_text(obj: &Value) -> String {
    obj.get("runs")
        .and_then(|v| v.as_array())
        .map(|runs| {
            runs.iter()
                .filter_map(|r| r.get("text").and_then(|v| v.as_str()))
                .collect::<Vec<_>>()
                .join("")
        })
        .unwrap_or_default()
}

fn flex_column_text(renderer: &Value, column: usize) -> String {
    let Some(flex) = renderer
        .get("flexColumns")
        .and_then(|v| v.as_array())
        .and_then(|cols| cols.get(column))
        .and_then(|c| c.get("musicResponsiveListItemFlexColumnRenderer"))
    else {
        return String::new();
    };
    flex.get("text").map(runs_text).unwrap_or_default()
}

fn flex_column_first_run(renderer: &Value, column: usize) -> (String, String) {
    let Some(flex) = renderer
        .get("flexColumns")
        .and_then(|v| v.as_array())
        .and_then(|cols| cols.get(column))
        .and_then(|c| c.get("musicResponsiveListItemFlexColumnRenderer"))
    else {
        return (String::new(), String::new());
    };
    let Some(run) = flex
        .get("text")
        .and_then(|t| t.get("runs"))
        .and_then(|v| v.as_array())
        .and_then(|runs| runs.first())
    else {
        return (String::new(), String::new());
    };
    let browse_id = run
        .get("navigationEndpoint")
        .and_then(|n| n.get("browseEndpoint"))
        .and_then(|b| b.get("browseId"))
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    (
        run.get("text").and_then(|v| v.as_str()).unwrap_or_default().to_string(),
        browse_id,
    )
}

fn best_thumbnail_url(renderer: &Value) -> String {
    let Some(thumbs) = renderer
        .get("thumbnail")
        .and_then(|v| v.get("musicThumbnailRenderer"))
        .and_then(|v| v.get("thumbnail"))
        .and_then(|v| v.get("thumbnails"))
        .and_then(|v| v.as_array())
    else {
        return String::new();
    };
    let mut best = String::new();
    let mut best_w = -1i64;
    for thumb in thumbs {
        let w = thumb.get("width").and_then(|v| v.as_i64()).unwrap_or(-1);
        if w >= best_w {
            best_w = w;
            best = thumb
                .get("url")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
        }
    }
    best
}

fn bullet_segments(text: &str) -> Vec<String> {
    text.split('\u{2022}')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

fn middle_segments(mut segments: Vec<String>) -> Vec<String> {
    const TYPES: [&str; 7] = [
        "Song", "Video", "Episode", "Album", "Artist", "Playlist", "Podcast",
    ];
    if segments
        .first()
        .is_some_and(|s| TYPES.iter().any(|t| t.eq_ignore_ascii_case(s)))
    {
        segments.remove(0);
    }
    while let Some(last) = segments.last() {
        let numeric = !last.is_empty() && last.chars().all(|c| c.is_ascii_digit());
        let lower = last.to_lowercase();
        if numeric
            || lower.ends_with("plays")
            || lower.ends_with("views")
            || lower.ends_with("monthly audience")
        {
            segments.pop();
        } else {
            break;
        }
    }
    segments
}

/// Parses a YouTube Music `get_search_suggestions` payload.
pub fn parse_innertube_suggestions(payload: &[u8]) -> (Vec<String>, Vec<MoodifyTrack>) {
    let Ok(document) = serde_json::from_slice::<Value>(payload) else {
        return (Vec::new(), Vec::new());
    };
    let Some(sections) = document.get("contents").and_then(|v| v.as_array()) else {
        return (Vec::new(), Vec::new());
    };
    let mut queries: Vec<String> = Vec::new();
    let mut songs: Vec<MoodifyTrack> = Vec::new();
    for section in sections {
        let Some(rows) = section
            .get("searchSuggestionsSectionRenderer")
            .and_then(|v| v.get("contents"))
            .and_then(|v| v.as_array())
        else {
            continue;
        };
        for row in rows {
            if let Some(suggestion) = row.get("searchSuggestionRenderer") {
                let q = suggestion
                    .get("suggestion")
                    .map(runs_text)
                    .unwrap_or_default();
                if !q.is_empty() {
                    queries.push(q);
                }
                continue;
            }
            let Some(renderer) = row.get("musicResponsiveListItemRenderer") else {
                continue;
            };
            let navigation = renderer
                .get("navigationEndpoint")
                .cloned()
                .unwrap_or(Value::Null);
            let page_type = navigation
                .get("browseEndpoint")
                .and_then(|b| b.get("browseEndpointContextSupportedConfigs"))
                .and_then(|b| b.get("browseEndpointContextMusicConfig"))
                .and_then(|b| b.get("pageType"))
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            let browse_id = navigation
                .get("browseEndpoint")
                .and_then(|b| b.get("browseId"))
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            let is_watch = navigation.get("watchEndpoint").is_some()
                || navigation.get("watchPlaylistEndpoint").is_some();
            let title = flex_column_text(renderer, 0);
            let thumbnail = best_thumbnail_url(renderer);
            if title.is_empty() || thumbnail.is_empty() || (browse_id.is_empty() && !is_watch) {
                continue;
            }
            if page_type.contains("ARTIST") {
                queries.push(title);
                continue;
            }
            if page_type.contains("ALBUM") || page_type.contains("AUDIOBOOK") {
                let segments = bullet_segments(&flex_column_text(renderer, 1));
                let artists = middle_segments(segments);
                let query_text = if artists.is_empty() {
                    title
                } else {
                    format!("{} {}", artists.join(" "), title)
                };
                queries.push(query_text);
                continue;
            }
            if !is_watch && !navigation.is_null() {
                continue;
            }
            let video_id = renderer
                .get("playlistItemData")
                .and_then(|v| v.get("videoId"))
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            if video_id.is_empty() {
                continue;
            }
            let (album, album_id) = flex_column_first_run(renderer, 2);
            let artists =
                middle_segments(bullet_segments(&flex_column_text(renderer, 1)));
            let explicit = renderer
                .get("badges")
                .and_then(|v| v.as_array())
                .is_some_and(|badges| {
                    badges.iter().any(|b| {
                        b.get("musicInlineBadgeRenderer")
                            .and_then(|r| r.get("icon"))
                            .and_then(|i| i.get("iconType"))
                            .and_then(|v| v.as_str())
                            == Some("MUSIC_EXPLICIT_BADGE")
                    })
                });
            songs.push(MoodifyTrack {
                source: TrackSource::YouTube,
                id: video_id,
                title,
                artist: artists.join(", "),
                album,
                album_id,
                artwork_url: thumbnail,
                explicit_flag: explicit,
                ..Default::default()
            });
        }
    }
    (queries, songs)
}

/// YouTube Music InnerTube suggestions — the same single POST the
/// C++ Moodify app uses (anonymous WEB_REMIX client, no key). Returns
/// (query completions incl. artist/album searches, song tracks).
/// Blocking HTTP — call from `spawn_blocking`.
pub fn innertube_suggestions(query: &str) -> (Vec<String>, Vec<Track>) {
    if query.trim().is_empty() {
        return (Vec::new(), Vec::new());
    }
    let lang_raw = std::env::var("LANG").unwrap_or_default();
    let (hl, gl) = match lang_raw.split('_').collect::<Vec<_>>().as_slice() {
        [l, c, ..] if !l.is_empty() => (l.to_string(), c.to_string()),
        [l] if !l.is_empty() => (l.to_string(), "US".to_string()),
        _ => ("en".to_string(), "US".to_string()),
    };
    let body = json!({
        "context": {"client": {
            "clientName": "WEB_REMIX",
            "clientVersion": "1.20260707.12.00",
            "gl": gl,
            "hl": hl,
        }},
        "input": query,
    });
    let client = match reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(8))
        .build()
    {
        Ok(c) => c,
        Err(_) => return (Vec::new(), Vec::new()),
    };
    let body_bytes = match client
        .post("https://music.youtube.com/youtubei/v1/music/get_search_suggestions?prettyPrint=false")
        .header("Content-Type", "application/json")
        .header("X-Goog-Api-Format-Version", "1")
        .header("X-YouTube-Client-Name", "67")
        .header("X-YouTube-Client-Version", "1.20260707.12.00")
        .header("X-Origin", "https://music.youtube.com")
        .header("Referer", "https://music.youtube.com/")
        .header(
            "User-Agent",
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:140.0) Gecko/20100101 Firefox/140.0",
        )
        .body(body.to_string())
        .send()
        .and_then(|r| r.bytes())
    {
        Ok(b) => b,
        Err(_) => return (Vec::new(), Vec::new()),
    };
    let (queries, songs) = parse_innertube_suggestions(&body_bytes);
    (
        queries,
        songs.iter().map(to_combined_track).collect(),
    )
}

/// Deezer catalog search (30 s previews play as streams; full tracks
/// fall back to yt-dlp search in the resolver). Blocking — call from
/// `spawn_blocking`. Empty on network error / empty query.

pub fn search_deezer(query: &str, limit: i32) -> Vec<Track> {
    deezer::search_blocking(query, limit)
        .iter()
        .map(to_combined_track)
        .collect()
}

// ---------------------------------------------------------------------------
// Moodify storage (SQLite library) -> Moodify Library page + list pages
// ---------------------------------------------------------------------------
//
// The DB is Moodify's own (`%APPDATA%\MusicPlayer\MusicPlayer\moodify.db`
// by default, `$MOODIFY_DB` overrides — used by tests). It is only
// opened when the file already exists: `LocalLibrary::open` creates a
// fresh schema, and the combined app must not manufacture an empty
// Moodify database on machines that never ran Moodify.

fn open_library() -> Option<moodify_storage::LocalLibrary> {
    let path = std::env::var_os("MOODIFY_DB")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(moodify_storage::LocalLibrary::default_database_path);
    if !path.is_file() {
        return None;
    }
    let lib = moodify_storage::LocalLibrary::open(path);
    lib.available().then_some(lib)
}

fn art(url: &str) -> ImageSet {
    if url.is_empty() {
        ImageSet::default()
    } else {
        ImageSet {
            sources: vec![ImageSource {
                url: url.to_string(),
                width: None,
                height: None,
            }],
        }
    }
}

/// Library-page entries contributed by Moodify storage: playlists,
/// smart playlists, and liked tracks (when non-empty). URIs:
/// `moodify:lib:{id}`, `moodify:smart:{id}`, `moodify:liked`.
/// (RSS podcast subscriptions are intentionally not surfaced.)
pub fn library_items() -> Vec<LibraryItem> {
    let Some(lib) = open_library() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for p in lib.playlists() {
        let cover = if !p.cover_url.is_empty() {
            &p.cover_url
        } else {
            &p.first_artwork_url
        };
        out.push(LibraryItem {
            uri: format!("moodify:lib:{}", p.id),
            kind: LibraryKind::Playlist,
            name: p.name.clone(),
            subtitle: format!("Moodify · {} tracks", p.track_count.max(0)),
            art: art(cover),
            ..Default::default()
        });
    }
    for sp in lib.smart_playlists() {
        let cover = sp
            .tracks
            .first()
            .map(|t| t.artwork_url.clone())
            .unwrap_or_default();
        out.push(LibraryItem {
            uri: format!("moodify:smart:{}", sp.id),
            kind: LibraryKind::Playlist,
            name: sp.name.clone(),
            subtitle: format!("Moodify Smart · {} tracks", sp.tracks.len()),
            art: art(&cover),
            ..Default::default()
        });
    }
    let liked = lib.liked_tracks();
    if !liked.is_empty() {
        let cover = liked
            .first()
            .map(|t| t.artwork_url.clone())
            .unwrap_or_default();
        out.push(LibraryItem {
            uri: "moodify:liked".into(),
            kind: LibraryKind::Playlist,
            name: "Moodify Liked".into(),
            subtitle: format!("Moodify · {} tracks", liked.len()),
            art: art(&cover),
            ..Default::default()
        });
    }
    out
}

pub fn is_library_uri(uri: &str) -> bool {
    uri == "moodify:liked"
        || uri.starts_with("moodify:lib:")
        || uri.starts_with("moodify:smart:")
}

/// Directory downloaded albums/playlists are saved into (decrypted
/// audio files, registered in the local-files registry by the
/// download job in the app crate).
pub fn downloads_dir() -> std::path::PathBuf {
    moodify_spotify::user_data::data_dir().join("downloads")
}

/// Resolves a `moodify:lib:/smart:/liked` URI to a standard
/// Moodify list page (existing rendering + playback apply unchanged).
pub fn library_playlist_page(uri: &str) -> Option<PlaylistPage> {
    if !is_library_uri(uri) {
        return None;
    }
    let lib = open_library()?;
    let (title, art_url, tracks_m): (String, String, Vec<MoodifyTrack>) =
        if let Some(id) = uri.strip_prefix("moodify:lib:") {
            let id: i32 = id.parse().ok()?;
            let playlist = lib.playlists().into_iter().find(|p| p.id == id)?;
            let cover = if !playlist.cover_url.is_empty() {
                playlist.cover_url.clone()
            } else {
                playlist.first_artwork_url.clone()
            };
            (playlist.name.clone(), cover, lib.tracks(id))
        } else if let Some(id) = uri.strip_prefix("moodify:smart:") {
            let id: i32 = id.parse().ok()?;
            let sp = lib.smart_playlists().into_iter().find(|p| p.id == id)?;
            let cover = sp
                .tracks
                .first()
                .map(|t| t.artwork_url.clone())
                .unwrap_or_default();
            (sp.name.clone(), cover, sp.tracks)
        } else if uri == "moodify:liked" {
            let tracks = lib.liked_tracks();
            let cover = tracks
                .first()
                .map(|t| t.artwork_url.clone())
                .unwrap_or_default();
            ("Moodify Liked".into(), cover, tracks)
        } else {
            unreachable!("is_library_uri gate above")
        };
    let tracks: Vec<Track> = tracks_m.iter().map(to_combined_track).collect();
    let total_ms = tracks.iter().map(|t| t.duration_ms).sum();
    Some(PlaylistPage {
        uri: uri.to_string(),
        title,
        description: "Moodify library".into(),
        owner: "Moodify".into(),
        art: art(&art_url),
        color: None,
        total_tracks: tracks.len() as u64,
        total_ms,
        tracks,
        uids: Vec::new(),
    })
}

/// Embedded cover art of a local MP3/FLAC file, re-encoded as PNG
/// bytes (raw bytes returned when decoding fails). Used for the
/// Windows SMTC thumbnail for local files, which have no art URL.
pub fn embedded_cover_png(path: &std::path::Path) -> Option<Vec<u8>> {
    let tags = moodify_clients::tags::read_audio_tags(path).ok()?;
    if tags.cover_image.is_empty() {
        return None;
    }
    match image::load_from_memory(&tags.cover_image) {
        Ok(img) => {
            let mut buf = Vec::new();
            let mut cursor = std::io::Cursor::new(&mut buf);
            img.write_to(&mut cursor, image::ImageFormat::Png).ok()?;
            Some(buf)
        }
        Err(_) => Some(tags.cover_image),
    }
}

fn blocking_get_bytes(url: &str) -> Option<Vec<u8>> {
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .ok()?;
    client
        .get(url)
        .header("User-Agent", "Moodify/1.0")
        .send()
        .ok()?
        .bytes()
        .ok()
        .map(|b| b.to_vec())
}

fn chart_cards(tracks: &[MoodifyTrack], limit: usize) -> Vec<Card> {
    tracks
        .iter()
        .take(limit)
        .map(|m| {
            let track = to_combined_track(m);
            Card {
                uri: track.uri.clone(),
                kind: EntityKind::Track,
                title: track.title.clone(),
                subtitle: track.artist_names.clone(),
                art: track.art.clone(),
                color: track.color,
                round: false,
                track: Some(track),
            }
        })
        .collect()
}

/// Home chart sections from the same APIs the C++ Moodify app uses:
/// the iTunes Top Songs RSS feed for `country` (plus an Albums row
/// derived from it) and the Deezer global chart. Blocking HTTP —
/// call from `spawn_blocking`. Empty sections are omitted.
pub fn home_chart_sections(country: &str) -> Vec<HomeSection> {
    let mut out = Vec::new();
    if let Some(bytes) = blocking_get_bytes(&moodify_clients::charts::itunes_chart_url(country)) {
        let tracks = moodify_clients::charts::parse_itunes_chart(&bytes);
        if !tracks.is_empty() {
            out.push(HomeSection {
                title: "Top Songs".into(),
                subtitle: String::new(),
                cards: chart_cards(&tracks, 20),
            });
            let mut seen = std::collections::HashSet::new();
            let mut albums = Vec::new();
            for m in &tracks {
                if m.album.is_empty() {
                    continue;
                }
                let key = format!("{}|{}", m.artist.to_lowercase(), m.album.to_lowercase());
                if !seen.insert(key) {
                    continue;
                }
                let query = if m.artist.is_empty() {
                    m.album.clone()
                } else {
                    format!("{} {}", m.artist, m.album)
                };
                albums.push(Card {
                    uri: format!("moodify:search:{}", pct_encode(&query)),
                    kind: EntityKind::Album,
                    title: m.album.clone(),
                    subtitle: m.artist.clone(),
                    art: art(&m.artwork_url),
                    color: None,
                    round: false,
                    track: None,
                });
                if albums.len() >= 12 {
                    break;
                }
            }
            if !albums.is_empty() {
                out.push(HomeSection {
                    title: "Albums".into(),
                    subtitle: String::new(),
                    cards: albums,
                });
            }
        }
    }
    if let Some(bytes) = blocking_get_bytes(moodify_clients::charts::DEEZER_CHART_URL) {
        let tracks = moodify_clients::charts::parse_deezer_chart(&bytes);
        if !tracks.is_empty() {
            out.push(HomeSection {
                title: "Deezer Chart".into(),
                subtitle: String::new(),
                cards: chart_cards(&tracks, 20),
            });
        }
    }
    out
}

/// Guest-mode Recents: Moodify's own play-history file, newest first.
pub fn recent_items(limit: u64) -> Vec<RecentItem> {
    let mut history: Vec<MoodifyTrack> = Vec::new();
    moodify_core::history::load_play_history_file(
        &moodify_core::history::default_play_history_path(),
        &mut history,
        60,
    );
    history
        .iter()
        .take(limit as usize)
        .map(|m| {
            let t = to_combined_track(m);
            RecentItem {
                uri: t.uri.clone(),
                kind: EntityKind::Track,
                title: t.title.clone(),
                subtitle: t.artist_names.clone(),
                art: t.art.clone(),
                color: None,
                added_at: String::new(),
            }
        })
        .collect()
}

/// `.arch` JS module providers, shared process-wide (the manager owns
/// per-module worker threads). Only constructed when Moodify's modules
/// directory exists, so machines without Moodify modules are unaffected.
fn arch_provider() -> Option<std::sync::Arc<dyn moodify_audio::resolver::ArchProvider>> {
    use std::sync::OnceLock;
    static ARCH: OnceLock<
        Option<std::sync::Arc<dyn moodify_audio::resolver::ArchProvider>>,
    > = OnceLock::new();
    ARCH.get_or_init(|| {
        let dir = moodify_core::history::app_data_dir().join("modules");
        if !dir.is_dir() {
            return None;
        }
        Some(moodify_clients::arch::ArchModuleManager::shared(
            dir,
            moodify_storage::SettingsStore::new(),
        ) as std::sync::Arc<dyn moodify_audio::resolver::ArchProvider>)
    })
    .clone()
}

fn resolver() -> Resolver {
    let mut r = Resolver::default();
    r.arch = arch_provider();
    r
}

/// Resolve a Moodify-sourced Moodify track to a local audio file the
/// Moodify decoder can play.
///
/// - Local tracks and resolver cache hits return immediately.
/// - Progressive-stream resolutions fall back to Moodify's
///   download-to-cache path (`download_for_cache`), which is also what
///   fills the cache for later plays/prefetch.
///
/// Blocking (may run yt-dlp) — call from the player engine thread or
/// `spawn_blocking`, never the UI thread.
pub fn resolve_to_path(track: &Track) -> Result<PathBuf, String> {
    let m = to_moodify_track(track);
    if m.local_file.starts_with("http://") || m.local_file.starts_with("https://") {
        return Err("Moodify: remote-URL tracks are not supported yet".into());
    }
    let resolver = resolver();
    match resolver.resolve(&m) {
        Ok(ResolvedAudio::File(path)) => Ok(path),
        Ok(ResolvedAudio::Stream(_)) => resolver
            .download_for_cache(&m)
            .map_err(|e| format!("Moodify download: {e}")),
        Err(e) => Err(format!("Moodify resolve: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn moodify_yt() -> MoodifyTrack {
        MoodifyTrack {
            source: TrackSource::YouTube,
            id: "dQw4w9WgXcQ".into(),
            title: "Never Gonna Give You Up".into(),
            artist: "Rick Astley".into(),
            album: "Whenever You Need Somebody".into(),
            duration_sec: 213,
            artwork_url: "https://i.ytimg.com/vi/dQw4w9WgXcQ/default.jpg".into(),
            explicit_flag: false,
            ..Default::default()
        }
    }

    #[test]
    fn yt_roundtrip() {
        let r = to_combined_track(&moodify_yt());
        assert_eq!(r.uri, "moodify:yt:dQw4w9WgXcQ");
        assert_eq!(r.duration_ms, 213_000);
        assert_eq!(r.artist_names, "Rick Astley");
        assert_eq!(
            r.art.pick(100).as_deref(),
            Some("https://i.ytimg.com/vi/dQw4w9WgXcQ/default.jpg")
        );
        let back = to_moodify_track(&r);
        assert_eq!(back.source, TrackSource::YouTube);
        assert_eq!(back.id, "dQw4w9WgXcQ");
        assert_eq!(back.duration_sec, 213);
    }

    #[test]
    fn spotify_roundtrip() {
        let mut m = moodify_yt();
        m.source = TrackSource::Spotify;
        m.id = "4uLU6hMCjMI75M1A2tKUQC".into();
        let r = to_combined_track(&m);
        assert_eq!(r.uri, "moodify:spotify:4uLU6hMCjMI75M1A2tKUQC");
        let back = to_moodify_track(&r);
        assert_eq!(back.source, TrackSource::Spotify);
        assert_eq!(back.id, "4uLU6hMCjMI75M1A2tKUQC");
        // Native spotify: URIs convert the same way (matcher reuse).
        let native = Track {
            uri: "spotify:track:4uLU6hMCjMI75M1A2tKUQC".into(),
            ..Default::default()
        };
        let back = to_moodify_track(&native);
        assert_eq!(back.source, TrackSource::Spotify);
        assert_eq!(back.id, "4uLU6hMCjMI75M1A2tKUQC");
    }

    #[test]
    fn local_roundtrip_and_resolve() {
        let mut m = moodify_yt();
        m.local_file = r"C:\music\song.mp3".into();
        let r = to_combined_track(&m);
        assert_eq!(r.uri, r"moodify:local:C:\music\song.mp3");
        assert_eq!(to_moodify_track(&r).local_file, r"C:\music\song.mp3");

        // resolve_to_path returns an existing local file untouched.
        let path = std::env::temp_dir().join(format!(
            "moodify-bridge-test-{}.mp3",
            std::process::id()
        ));
        std::fs::write(&path, b"fakedata").unwrap();
        let r = to_combined_track(&MoodifyTrack {
            local_file: path.to_string_lossy().into_owned(),
            ..Default::default()
        });
        assert_eq!(resolve_to_path(&r).unwrap(), path);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn library_pages_from_seeded_db() {
        use moodify_storage::LocalLibrary;
        let dir = std::env::temp_dir().join(format!(
            "moodify-bridge-lib-{}",
            std::process::id()
        ));
        let db = dir.join("moodify.db");
        let _ = std::fs::remove_dir_all(&dir);
        std::env::set_var("MOODIFY_DB", &db);
        let playlist_id = {
            let lib = LocalLibrary::open(&db);
            let id = lib.create_playlist("Rainy", "");
            assert!(id > 0);
            assert!(lib.add_track(id, &moodify_yt()));
            id
        };
        let items = library_items();
        let lib_uri = format!("moodify:lib:{playlist_id}");
        assert!(items.iter().any(|i| i.uri == lib_uri), "{items:?}");
        let page = library_playlist_page(&lib_uri).expect("playlist page");
        assert_eq!(page.title, "Rainy");
        assert_eq!(page.tracks.len(), 1);
        assert_eq!(page.tracks[0].uri, "moodify:yt:dQw4w9WgXcQ");
        // RSS/podcast subscriptions are not surfaced (removed by request).
        assert!(items.iter().all(|i| !i.uri.starts_with("moodify:pod:")));
        assert!(items.iter().all(|i| i.uri != "moodify:offline"));
        std::env::remove_var("MOODIFY_DB");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn innertube_suggestions_parse() {
        let payload = br#"{"contents":[{"searchSuggestionsSectionRenderer":{"contents":[
          {"searchSuggestionRenderer":{"suggestion":{"runs":[{"text":"rick astley never gonna give you up"}]}}},
          {"musicResponsiveListItemRenderer":{
            "navigationEndpoint":{"watchEndpoint":{"videoId":"dQw4w9WgXcQ"}},
            "playlistItemData":{"videoId":"dQw4w9WgXcQ"},
            "thumbnail":{"musicThumbnailRenderer":{"thumbnail":{"thumbnails":[{"url":"https://img/small.jpg","width":60},{"url":"https://img/big.jpg","width":226}]}}},
            "flexColumns":[
              {"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[{"text":"Never Gonna Give You Up"}]}}},
              {"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[{"text":"Song"},{"text":" \u2022 "},{"text":"Rick Astley"}]}}},
              {"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[{"text":"Whenever You Need Somebody"}]}}}
            ]
          }},
          {"musicResponsiveListItemRenderer":{
            "navigationEndpoint":{"browseEndpoint":{"browseId":"UCabc","browseEndpointContextSupportedConfigs":{"browseEndpointContextMusicConfig":{"pageType":"MUSIC_PAGE_TYPE_ARTIST"}}}},
            "thumbnail":{"musicThumbnailRenderer":{"thumbnail":{"thumbnails":[{"url":"https://img/artist.jpg","width":226}]}}},
            "flexColumns":[
              {"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[{"text":"Rick Astley"}]}}},
              {"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[{"text":"Artist"}]}}}
            ]
          }}
        ]}}]}"#;
        let (queries, songs) = parse_innertube_suggestions(payload);
        assert_eq!(queries[0], "rick astley never gonna give you up");
        assert_eq!(queries[1], "Rick Astley");
        assert_eq!(songs.len(), 1);
        assert_eq!(songs[0].id, "dQw4w9WgXcQ");
        assert_eq!(songs[0].title, "Never Gonna Give You Up");
        assert_eq!(songs[0].artist, "Rick Astley");
        assert_eq!(songs[0].album, "Whenever You Need Somebody");
        assert_eq!(songs[0].artwork_url, "https://img/big.jpg");
        assert!(parse_innertube_suggestions(b"not json").0.is_empty());
    }

    #[test]
    fn radio_roundtrip() {
        let mut m = moodify_yt();
        m.id = "radiobrowser:u1".into();
        m.local_file = "https://stream.example:8000/live?x=1&y=a b".into();
        m.duration_sec = 0;
        let r = to_combined_track(&m);
        assert!(r.uri.starts_with("moodify:radio:"), "{}", r.uri);
        assert!(!r.uri.contains(' '));
        assert_eq!(
            stream_url_for(&r).as_deref(),
            Some("https://stream.example:8000/live?x=1&y=a b")
        );
        assert_eq!(
            to_moodify_track(&r).local_file,
            "https://stream.example:8000/live?x=1&y=a b"
        );
        assert!(stream_url_for(&Track {
            uri: "spotify:track:4uLU6hMCjMI75M1A2tKUQC".into(),
            ..Default::default()
        })
        .is_none());
    }

    #[test]
    fn generic_track_becomes_search_uri() {
        let mut m = moodify_yt();
        m.id = String::new();
        let r = to_combined_track(&m);
        assert_eq!(
            r.uri,
            "moodify:search:Rick Astley - Never Gonna Give You Up"
        );
        assert!(is_moodify_uri(&r.uri));
        assert!(!is_moodify_uri("spotify:track:4uLU6hMCjMI75M1A2tKUQC"));
    }
}
