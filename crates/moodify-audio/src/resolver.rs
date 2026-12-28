//! Stream resolution chain + Spotify track matching + prefetch + the
//! load-failure policy.
//!
//! Resolver order (first hit wins, ARCHITECTURE.md): local/downloaded
//! file → audio cache → .arch providers → yt-dlp progressive stream →
//! yt-dlp download/cache-fill. Stream URLs are never persisted.

use crate::ytdlp;
use moodify_core::{Track, TrackSource};
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Debug, thiserror::Error)]
pub enum ResolveError {
    #[error("not found: {0}")]
    NotFound(String),
    #[error("offline mode: no cached/local audio for this track")]
    Offline,
    #[error("yt-dlp: {0}")]
    YtDlp(#[from] ytdlp::YtDlpError),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
}

/// Provider trait for `.arch` JS modules (Phase 7 engine plugs in here;
/// consulted between cache and yt-dlp, exactly like the C++ chain).
pub trait ArchProvider: Send + Sync {
    fn search_tracks(&self, query: &str) -> Vec<Track>;
    fn track_stream_url(&self, track: &Track) -> Option<String>;
}

#[derive(Clone, Debug)]
pub enum ResolvedAudio {
    File(PathBuf),
    Stream(String),
}

// ---------------------------------------------------------------------------
// Spotify matching (SpotifyTrackResolver.*)
// ---------------------------------------------------------------------------

pub const MAX_REJECTED_IDS: usize = 5;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SpotifyMatch {
    pub video_id: String,
    pub title: String,
    pub duration_sec: i32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SpotifyTrackMeta {
    pub title: String,
    pub artist: String,
    pub duration_sec: i32,
}

pub fn is_spotify_track_id(id: &str) -> bool {
    id.len() == 22 && id.chars().all(|c| c.is_ascii_alphanumeric())
}

fn decode_entities(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("&#") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find(';') else {
            out.push_str(&rest[start..]);
            rest = "";
            break;
        };
        let code = &after[..end];
        let value = if let Some(hex) = code.strip_prefix('x') {
            u32::from_str_radix(hex, 16).ok()
        } else {
            code.parse::<u32>().ok()
        };
        match value.and_then(char::from_u32) {
            Some(ch) => out.push(ch),
            None => out.push_str(&rest[start..=start + 2 + end]),
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out.replace("&quot;", "\"")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
        .trim()
        .to_string()
}

fn pick_meta(html: &str, marker: &str) -> String {
    let Some(start) = html.find(marker) else {
        return String::new();
    };
    let after = &html[start + marker.len()..];
    let Some(end) = after.find('"') else {
        return String::new();
    };
    decode_entities(&after[..end])
}

pub fn parse_spotify_page(html: &[u8]) -> SpotifyTrackMeta {
    let html = String::from_utf8_lossy(html);
    let title = pick_meta(&html, "property=\"og:title\" content=\"");
    let description = pick_meta(&html, "property=\"og:description\" content=\"");
    let duration_raw = pick_meta(&html, "name=\"music:duration\" content=\"");
    let duration_sec = duration_raw.parse::<i32>().unwrap_or(0);

    let mut artist = String::new();
    if !description.is_empty() {
        for part in description.split('\u{00B7}') {
            let part = part.trim();
            if part.is_empty()
                || part == title
                || (part.len() == 4 && part.chars().all(|c| c.is_ascii_digit()))
                || part.eq_ignore_ascii_case("song")
            {
                continue;
            }
            artist = part.to_string();
            break;
        }
    }
    if artist.is_empty() {
        // `<title>... by Artist | ...</title>` fallback
        if let Some(t_start) = html.find("<title") {
            let after = &html[t_start..];
            if let Some(gt) = after.find('>') {
                let rest = &after[gt + 1..];
                if let Some(end) = rest.find("</title>") {
                    let page_title = &rest[..end];
                    let lower = page_title.to_lowercase();
                    if let Some(by) = lower.find("by ") {
                        let after_by = &page_title[by + 3..];
                        if let Some(pipe) = after_by.find('|') {
                            artist = after_by[..pipe].trim().to_string();
                        }
                    }
                }
            }
        }
    }
    SpotifyTrackMeta {
        title,
        artist,
        duration_sec,
    }
}

pub fn spotify_search_query(meta: &SpotifyTrackMeta) -> String {
    if meta.artist.is_empty() {
        format!("{} audio", meta.title)
    } else {
        format!("{} - {} audio", meta.artist, meta.title)
    }
}

pub fn duration_fits(cached_sec: i32, expected_sec: i32) -> bool {
    if cached_sec <= 0 || expected_sec <= 0 {
        return true;
    }
    let cand = [ytdlp::YtSearchCandidate::new("", cached_sec as f64)];
    ytdlp::pick_search_match(&cand, expected_sec) >= 0
}

fn match_from_entry(entry: &Value) -> SpotifyMatch {
    let get = |k: &str| {
        entry
            .as_object()
            .and_then(|o| o.get(k))
            .cloned()
            .unwrap_or(Value::Null)
    };
    SpotifyMatch {
        video_id: get("v").as_str().unwrap_or_default().to_string(),
        title: get("t").as_str().unwrap_or_default().to_string(),
        duration_sec: get("d").as_i64().unwrap_or(0) as i32,
    }
}

pub fn lookup_match(
    store: &Map<String, Value>,
    spotify_id: &str,
    expected_sec: i32,
) -> (Option<SpotifyMatch>, bool) {
    let Some(entry) = store.get(spotify_id) else {
        return (None, false);
    };
    let m = match_from_entry(entry);
    if m.video_id.is_empty() {
        return (None, false);
    }
    if !duration_fits(m.duration_sec, expected_sec) {
        return (None, true);
    }
    (Some(m), false)
}

pub fn rejected_ids_in(store: &Map<String, Value>, spotify_id: &str) -> Vec<String> {
    let mut ids = Vec::new();
    if let Some(arr) = store
        .get(spotify_id)
        .and_then(|e| e.as_object())
        .and_then(|o| o.get("x"))
        .and_then(|v| v.as_array())
    {
        for v in arr {
            if let Some(s) = v.as_str() {
                if !s.is_empty() && !ids.iter().any(|x| x == s) {
                    ids.push(s.to_string());
                }
            }
        }
    }
    ids
}

pub fn with_match(
    mut store: Map<String, Value>,
    spotify_id: &str,
    m: &SpotifyMatch,
) -> Map<String, Value> {
    let mut entry = Map::new();
    entry.insert("v".into(), Value::from(m.video_id.clone()));
    entry.insert("t".into(), Value::from(m.title.clone()));
    if m.duration_sec > 0 {
        entry.insert("d".into(), Value::from(m.duration_sec));
    }
    let rejected = rejected_ids_in(&store, spotify_id);
    if !rejected.is_empty() {
        entry.insert(
            "x".into(),
            Value::Array(rejected.into_iter().map(Value::from).collect()),
        );
    }
    store.insert(spotify_id.to_string(), Value::Object(entry));
    store
}

pub fn without_match(
    mut store: Map<String, Value>,
    spotify_id: &str,
    reject: bool,
) -> Map<String, Value> {
    if !store.contains_key(spotify_id) {
        return store;
    }
    let mut rejected = rejected_ids_in(&store, spotify_id);
    let video_id = store
        .get(spotify_id)
        .map(|e| match_from_entry(e).video_id)
        .unwrap_or_default();
    if reject && !video_id.is_empty() && !rejected.contains(&video_id) {
        rejected.push(video_id);
    }
    while rejected.len() > MAX_REJECTED_IDS {
        rejected.remove(0);
    }
    if rejected.is_empty() {
        store.remove(spotify_id);
    } else {
        let mut entry = Map::new();
        entry.insert(
            "x".into(),
            Value::Array(rejected.into_iter().map(Value::from).collect()),
        );
        store.insert(spotify_id.to_string(), Value::Object(entry));
    }
    store
}

pub fn without_rejected(
    candidates: &[ytdlp::YtSearchCandidate],
    rejected: &[String],
) -> Vec<ytdlp::YtSearchCandidate> {
    candidates
        .iter()
        .filter(|c| !rejected.contains(&c.video_id))
        .cloned()
        .collect()
}

/// File-backed match store (`spotify-matches.json`).
#[derive(Clone, Debug)]
pub struct SpotifyMatcher {
    pub path: PathBuf,
}

impl SpotifyMatcher {
    pub fn new(path: PathBuf) -> Self {
        SpotifyMatcher { path }
    }
    pub fn default_path() -> PathBuf {
        moodify_core::history::app_data_dir().join("spotify-matches.json")
    }
    fn load_store(&self) -> Map<String, Value> {
        std::fs::read(&self.path)
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default()
    }
    fn save_store(&self, store: &Map<String, Value>) {
        let _ = crate::resolver::atomic_write_json(&self.path, &Value::Object(store.clone()));
    }
    pub fn cached_match(&self, spotify_id: &str, expected_sec: i32) -> Option<SpotifyMatch> {
        let store = self.load_store();
        let (m, mismatched) = lookup_match(&store, spotify_id, expected_sec);
        if mismatched {
            self.save_store(&without_match(store, spotify_id, true));
        }
        m
    }
    pub fn remember_match(&self, spotify_id: &str, m: &SpotifyMatch) {
        if spotify_id.is_empty() || m.video_id.is_empty() {
            return;
        }
        let store = self.load_store();
        self.save_store(&with_match(store, spotify_id, m));
    }
    pub fn forget_match(&self, spotify_id: &str) {
        let store = self.load_store();
        if !store.contains_key(spotify_id) {
            return;
        }
        self.save_store(&without_match(store, spotify_id, false));
    }
    /// "Wrong song? Find another match": drops the current match and
    /// remembers its video id as rejected. Returns the rejected id.
    pub fn reject_match(&self, spotify_id: &str) -> String {
        let store = self.load_store();
        let video_id = store
            .get(spotify_id)
            .map(|e| match_from_entry(e).video_id)
            .unwrap_or_default();
        if video_id.is_empty() {
            return String::new();
        }
        self.save_store(&without_match(store, spotify_id, true));
        video_id
    }
    pub fn rejected_ids(&self, spotify_id: &str) -> Vec<String> {
        rejected_ids_in(&self.load_store(), spotify_id)
    }
}

pub(crate) fn atomic_write_json(path: &Path, value: &Value) -> Result<(), std::io::Error> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let bytes = serde_json::to_vec(value).unwrap_or_default();
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

/// Fetches a Spotify track page and parses its metadata (15 s timeout,
/// browser UA — same request shape as `fetchMeta`).
pub fn fetch_spotify_meta(spotify_id: &str) -> SpotifyTrackMeta {
    if !is_spotify_track_id(spotify_id) {
        return SpotifyTrackMeta::default();
    }
    let client = reqwest::blocking::Client::builder()
        .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36")
        .timeout(std::time::Duration::from_secs(15))
        .build();
    let Ok(client) = client else {
        return SpotifyTrackMeta::default();
    };
    let Ok(resp) = client
        .get(format!("https://open.spotify.com/track/{spotify_id}"))
        .header("Accept-Language", "en-US,en;q=0.9")
        .send()
    else {
        return SpotifyTrackMeta::default();
    };
    if !resp.status().is_success() {
        return SpotifyTrackMeta::default();
    }
    let Ok(bytes) = resp.bytes() else {
        return SpotifyTrackMeta::default();
    };
    parse_spotify_page(&bytes)
}

// ---------------------------------------------------------------------------
// Resolver chain
// ---------------------------------------------------------------------------

pub struct Resolver {
    pub cache_dir: PathBuf,
    pub quality_index: i32,
    pub offline_only: bool,
    pub sponsor_block_remove: bool,
    pub arch: Option<Arc<dyn ArchProvider>>,
    pub matcher: SpotifyMatcher,
    pub yt_dlp_exe: Option<PathBuf>,
}

impl Default for Resolver {
    fn default() -> Self {
        Resolver {
            cache_dir: ytdlp::cache_dir(),
            quality_index: 0,
            offline_only: false,
            sponsor_block_remove: false,
            arch: None,
            matcher: SpotifyMatcher::new(SpotifyMatcher::default_path()),
            yt_dlp_exe: None,
        }
    }
}

fn is_youtube_id(id: &str) -> bool {
    id.len() == 11
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

impl Resolver {
    fn exe(&self) -> Result<PathBuf, ResolveError> {
        match &self.yt_dlp_exe {
            Some(p) => Ok(p.clone()),
            None => ytdlp::find_yt_dlp().ok_or(ResolveError::YtDlp(ytdlp::YtDlpError::NotFound)),
        }
    }

    /// Determines the YouTube video id for a track (Spotify matching,
    /// remembered matches, or a `ytsearch` fallback).
    pub fn video_id_for(&self, track: &Track) -> Result<String, ResolveError> {
        if track.source == TrackSource::Spotify && is_spotify_track_id(&track.id) {
            if let Some(m) = self.matcher.cached_match(&track.id, track.duration_sec) {
                return Ok(m.video_id);
            }
            // The page is only needed when the song's name isn't known yet.
            let mut meta = if track.title.is_empty() {
                fetch_spotify_meta(&track.id)
            } else {
                SpotifyTrackMeta::default()
            };
            if meta.title.is_empty() {
                meta = SpotifyTrackMeta {
                    title: track.title.clone(),
                    artist: track.artist.clone(),
                    duration_sec: track.duration_sec,
                };
            }
            let query = spotify_search_query(&meta);
            let expected = if meta.duration_sec > 0 {
                meta.duration_sec
            } else {
                track.duration_sec
            };
            let found = self.search_youtube(&query)?;
            let rejected = self.matcher.rejected_ids(&track.id);
            let kept = without_rejected(&found, &rejected);
            let pick = ytdlp::pick_search_match(&kept, expected);
            if pick < 0 {
                return Err(ResolveError::NotFound(format!(
                    "no YouTube match for {} - {}",
                    track.artist, track.title
                )));
            }
            let cand = &kept[pick as usize];
            let m = SpotifyMatch {
                video_id: cand.video_id.clone(),
                title: cand.title.clone(),
                duration_sec: cand.duration_sec as i32,
            };
            self.matcher.remember_match(&track.id, &m);
            return Ok(m.video_id.clone());
        }
        if is_youtube_id(&track.id) {
            return Ok(track.id.clone());
        }
        // Generic track: search by "artist - title".
        let found = self.search_youtube(&track.search_query())?;
        let pick = ytdlp::pick_search_match(&found, track.duration_sec);
        if pick < 0 {
            return Err(ResolveError::NotFound(format!(
                "no YouTube match for {} - {}",
                track.artist, track.title
            )));
        }
        Ok(found[pick as usize].video_id.clone())
    }

    fn search_youtube(&self, query: &str) -> Result<Vec<ytdlp::YtSearchCandidate>, ResolveError> {
        let exe = self.exe()?;
        let tracks = ytdlp::search_exe(&exe, query, 3)?;
        Ok(tracks
            .into_iter()
            .map(|t| ytdlp::YtSearchCandidate {
                video_id: t.id,
                title: t.title,
                duration_sec: t.duration_sec as f64,
            })
            .collect())
    }

    fn cached_file(&self, video_id: &str) -> Option<PathBuf> {
        let names = ytdlp::list_cache_file_names(&self.cache_dir);
        let tier = ytdlp::quality_tier(self.quality_index);
        ytdlp::pick_cached_audio(&names, video_id, tier).map(|n| self.cache_dir.join(n))
    }

    /// The file for a track that is on this device already. Never goes online
    /// or starts yt-dlp.
    pub fn on_disk(&self, track: &Track) -> Option<PathBuf> {
        if !track.local_file.is_empty() {
            let path = PathBuf::from(&track.local_file);
            return path.is_file().then_some(path);
        }
        if track.source == TrackSource::Spotify && is_spotify_track_id(&track.id) {
            let found = self.matcher.cached_match(&track.id, track.duration_sec)?;
            return self.cached_file(&found.video_id);
        }
        is_youtube_id(&track.id).then(|| self.cached_file(&track.id))?
    }

    /// First-hit-wins resolution (see module docs).
    pub fn resolve(&self, track: &Track) -> Result<ResolvedAudio, ResolveError> {
        if !track.local_file.is_empty() {
            let lower = track.local_file.to_lowercase();
            if lower.starts_with("http://") || lower.starts_with("https://") {
                return Ok(ResolvedAudio::Stream(track.local_file.clone()));
            }
            let path = PathBuf::from(&track.local_file);
            if path.is_file() {
                return Ok(ResolvedAudio::File(path));
            }
        }
        let video_id = self.video_id_for(track)?;
        if let Some(cached) = self.cached_file(&video_id) {
            return Ok(ResolvedAudio::File(cached));
        }
        if self.offline_only {
            return Err(ResolveError::Offline);
        }
        if let Some(arch) = &self.arch {
            for candidate in arch.search_tracks(&track.search_query()) {
                if let Some(url) = arch.track_stream_url(&candidate) {
                    if !url.is_empty() {
                        return Ok(ResolvedAudio::Stream(url));
                    }
                }
            }
        }
        let exe = self.exe()?;
        match ytdlp::resolve_stream_url_exe(&exe, &video_id, self.quality_index) {
            Ok(url) => Ok(ResolvedAudio::Stream(url)),
            Err(_) => {
                // Stream failed: fall back to download/cache-fill.
                let path = self.download_for_video_id(&video_id)?;
                Ok(ResolvedAudio::File(path))
            }
        }
    }

    fn download_for_video_id(&self, video_id: &str) -> Result<PathBuf, ResolveError> {
        self.download_for_video_id_with(video_id, &mut |_| true)
    }

    fn download_for_video_id_with(
        &self,
        video_id: &str,
        progress: &mut dyn FnMut(f32) -> bool,
    ) -> Result<PathBuf, ResolveError> {
        if let Some(cached) = self.cached_file(video_id) {
            return Ok(cached);
        }
        let exe = self.exe()?;
        std::fs::create_dir_all(&self.cache_dir)?;
        let tier = ytdlp::quality_tier(self.quality_index);
        let template = self
            .cache_dir
            .join(format!("{video_id}.{}%(ext)s", ytdlp::audio_file_tag(tier)))
            .to_string_lossy()
            .into_owned();
        ytdlp::download_audio_exe_with(
            &exe,
            video_id,
            &template,
            self.quality_index,
            self.sponsor_block_remove,
            progress,
        )?;
        self.cached_file(video_id)
            .ok_or_else(|| ResolveError::NotFound("download produced no cache file".into()))
    }

    /// Downloads (or finds in cache) the audio for `track` — the
    /// cache-fill path used by prefetch and explicit downloads.
    pub fn download_for_cache(&self, track: &Track) -> Result<PathBuf, ResolveError> {
        self.download_for_cache_with(track, &mut |_| true)
    }

    /// Like [`Self::download_for_cache`], reporting percent complete.
    /// Returning `false` from `progress` cancels the download.
    pub fn download_for_cache_with(
        &self,
        track: &Track,
        progress: &mut dyn FnMut(f32) -> bool,
    ) -> Result<PathBuf, ResolveError> {
        if !track.local_file.is_empty() && Path::new(&track.local_file).is_file() {
            return Ok(PathBuf::from(&track.local_file));
        }
        let video_id = self.video_id_for(track)?;
        self.download_for_video_id_with(&video_id, progress)
    }
}

// ---------------------------------------------------------------------------
// Failure policy + prefetch (PlayerController semantics)
// ---------------------------------------------------------------------------

pub const MAX_CONSECUTIVE_FAILURES: i32 = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailureDecision {
    /// Paused: Play retries the load instead of faking playback.
    RetryLoad,
    /// Playing: skip this song and move on as if it had ended.
    SkipNext,
    /// Stop (5 in a row, repeat-one, or end of queue).
    Stop,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct FailurePolicy {
    consecutive: i32,
}

impl FailurePolicy {
    pub fn new() -> Self {
        FailurePolicy { consecutive: 0 }
    }
    pub fn consecutive(&self) -> i32 {
        self.consecutive
    }
    pub fn on_success(&mut self) {
        self.consecutive = 0;
    }
    pub fn on_failure(
        &mut self,
        playing: bool,
        repeat_one: bool,
        has_upcoming: bool,
    ) -> FailureDecision {
        self.consecutive += 1;
        if !playing {
            return FailureDecision::RetryLoad;
        }
        if !repeat_one && self.consecutive < MAX_CONSECUTIVE_FAILURES && has_upcoming {
            FailureDecision::SkipNext
        } else {
            FailureDecision::Stop
        }
    }
}

/// Background prefetch of the next tracks (silent downloads).
pub struct PrefetchHandle {
    handles: Vec<std::thread::JoinHandle<Option<PathBuf>>>,
}

impl PrefetchHandle {
    pub fn spawn<F>(tracks: Vec<Track>, download: F) -> Self
    where
        F: Fn(&Track) -> Result<PathBuf, ResolveError> + Send + Sync + 'static,
    {
        let download = Arc::new(download);
        let handles = tracks
            .into_iter()
            .map(|track| {
                let dl = download.clone();
                std::thread::spawn(move || dl(&track).ok())
            })
            .collect();
        PrefetchHandle { handles }
    }
    pub fn join(self) -> Vec<Option<PathBuf>> {
        self.handles
            .into_iter()
            .map(|h| h.join().unwrap_or(None))
            .collect()
    }
    pub fn is_empty(&self) -> bool {
        self.handles.is_empty()
    }
}

/// Convenience: prefetch the next `count` upcoming indices of a queue.
pub fn prefetch_upcoming<F>(
    queue: &moodify_core::PlaybackQueue,
    shuffle: bool,
    repeat_all: bool,
    count: usize,
    download: F,
) -> PrefetchHandle
where
    F: Fn(&Track) -> Result<PathBuf, ResolveError> + Send + Sync + 'static,
{
    let upcoming = queue.upcoming_indices(shuffle, repeat_all, count as i32);
    let tracks: Vec<Track> = upcoming
        .iter()
        .filter_map(|i| queue.queue().get(*i as usize).cloned())
        .collect();
    PrefetchHandle::spawn(tracks, download)
}
