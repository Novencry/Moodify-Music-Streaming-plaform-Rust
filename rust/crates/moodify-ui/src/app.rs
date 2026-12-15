//! `MoodifyApp`: the one owned App/AppContext-equivalent struct.
//!
//! Responsibilities: shell state (page, sidebar, search), playback
//! transport over `PlaybackQueue` + `AudioEngine`, settings-backed
//! volume/EQ/crossfade/quality, listening-stats + history/session
//! persistence, and the tokio→UI bridge. Background work (library
//! snapshot reads, yt-dlp search/resolve/download, lyrics race,
//! artwork fetch, prefetch) runs on a tokio runtime and reports back
//! through an mpsc channel that `update` drains each frame; while any
//! task is pending the UI requests repaints (position ticks are
//! coalesced to at most one engine poll per presented frame).
//!
//! No SQLite/network/process work happens during render: pages render
//! from cached snapshots, and mutations spawn blocking writes that end
//! with a fresh snapshot event.

use moodify_audio::engine::{AudioEngine, EngineEvent, EngineSource, EngineStart};
use moodify_audio::resolver::{FailureDecision, FailurePolicy, ResolvedAudio, Resolver};
use moodify_audio::ytdlp;
use moodify_clients::lyrics::{race_lyrics, CacheEntry, LyricsCache, LyricsHit, LyricsQuery};
use moodify_core::history::{app_data_dir, load_play_history_file, save_play_history_file};
use moodify_core::session::{
    load_playback_session_file, save_playback_session_file, PlaybackSession,
};
use moodify_core::{track_key, PlaybackQueue, RepeatMode, Track};
use moodify_storage::{ListeningStats, LocalLibrary, LocalPlaylist, SettingsStore, TopTrack};
use rust_glass::prelude::*;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Home,
    Search,
    Library,
    Playlist,
    Liked,
    Settings,
}

#[derive(Clone, Debug, Default)]
pub struct AppOptions {
    pub db_path: Option<PathBuf>,
    pub stats_path: Option<PathBuf>,
    /// Overrides the app-data dir for history/session/lyrics/diagnostics
    /// files (headless checks point this at a temp dir).
    pub data_dir: Option<PathBuf>,
    /// Overrides the registry settings root (headless checks use a
    /// dedicated test root so the real tree is never touched).
    pub settings_root: Option<String>,
}

pub(crate) struct LibrarySnapshotData {
    pub playlists: Vec<LocalPlaylist>,
    pub liked: Vec<Track>,
    pub by_playlist: HashMap<i32, Vec<Track>>,
    pub top_tracks: Vec<TopTrack>,
}

pub(crate) enum AppEvent {
    LibrarySnapshot(LibrarySnapshotData),
    TopTracks(Vec<TopTrack>),
    SearchResults(Result<Vec<Track>, String>),
    Resolved {
        generation: u16,
        result: Result<ResolvedAudio, String>,
    },
    LyricsLoaded {
        key: String,
        artist: String,
        title: String,
        hit: Option<LyricsHit>,
    },
    ArtworkLoaded {
        url: String,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    },
    DownloadFinished {
        title: String,
        result: Result<PathBuf, String>,
    },
}

#[derive(Clone, Debug)]
pub(crate) enum RowAction {
    Play(usize),
    PlayNext(Track),
    AddToQueue(Track),
    ToggleLike(Track),
    RemoveFromPlaylist { track: Track, playlist_id: i32 },
    Download(Track),
}

pub(crate) struct PendingArtwork {
    pub url: String,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

pub struct MoodifyApp {
    pub(crate) data_dir: PathBuf,
    pub(crate) history_path: PathBuf,
    pub(crate) session_path: PathBuf,
    pub(crate) settings: SettingsStore,
    pub(crate) library: Arc<LocalLibrary>,
    pub(crate) stats: Arc<ListeningStats>,
    pub(crate) queue: PlaybackQueue,
    pub(crate) engine: Option<AudioEngine>,
    failure_policy: FailurePolicy,
    generation: u16,
    pub(crate) loaded_generation: u16,
    current_source: Option<EngineSource>,
    resolve_base_ms: i64,
    pending_seek_ms: i64,

    runtime: Option<tokio::runtime::Runtime>,
    tx: mpsc::Sender<AppEvent>,
    rx: mpsc::Receiver<AppEvent>,
    pending: Arc<AtomicUsize>,

    pub(crate) page: Page,
    pub(crate) nav_selected: usize,
    pub(crate) page_fade_start: f64,
    pub(crate) library_loaded: bool,
    pub(crate) recovery_notice: String,
    pub(crate) playlists: Vec<LocalPlaylist>,
    pub(crate) liked_tracks: Vec<Track>,
    pub(crate) liked_keys: HashSet<String>,
    pub(crate) tracks_by_playlist: HashMap<i32, Vec<Track>>,
    pub(crate) selected_playlist: Option<i32>,
    pub(crate) history: Vec<Track>,
    pub(crate) top_tracks_cache: Vec<TopTrack>,

    pub(crate) search_query: String,
    pub(crate) online_results: Vec<Track>,
    pub(crate) searching_online: bool,
    pub(crate) new_playlist_name: String,

    pub(crate) want_playing: bool,
    pub(crate) loading: bool,
    pub(crate) current_position_ms: i64,
    pub(crate) seek_secs: f32,
    pub(crate) volume_percent: i32,
    pub(crate) volume_slider: f32,
    pub(crate) shuffle: bool,
    pub(crate) repeat: RepeatMode,
    pub(crate) quality_index: i32,
    pub(crate) offline_only: bool,

    pub(crate) eq_enabled: bool,
    pub(crate) preamp_db: f64,
    pub(crate) eq_bands: [f64; moodify_audio::dsp::BAND_COUNT],
    pub(crate) crossfade: bool,
    pub(crate) crossfade_secs: i32,

    pub(crate) show_now_playing: bool,
    pub(crate) lyrics_text: Option<String>,
    pub(crate) lyrics_provider: String,
    pub(crate) lyrics_lines: Vec<(Option<i64>, String)>,
    lyrics_cache: LyricsCache,
    lyrics_key: String,

    pub(crate) textures: HashMap<String, ImageId>,
    pub(crate) pending_textures: Vec<PendingArtwork>,
    artwork_requested: HashSet<String>,
    pub(crate) backdrop_key: String,
    pub(crate) backdrop_current: Option<ImageId>,
    pub(crate) backdrop_previous: Option<ImageId>,
    pub(crate) backdrop_fade_start: f64,

    pub(crate) pending_toast: Option<String>,
    history_dirty_since: Option<Instant>,
    last_session_save: Instant,
    diagnostics_started: bool,
    diagnostics_flushed: bool,
    install_id: String,
}

pub(crate) fn format_time_ms(ms: i64) -> String {
    let total_secs = (ms.max(0) / 1000) as i32;
    moodify_core::format_duration(total_secs)
}

fn track_dedupe_key(track: &Track) -> String {
    format!("{}|{}", track_key(track).to_lowercase(), track.id)
}

pub(crate) fn parse_lrc_lines(text: &str) -> Vec<(Option<i64>, String)> {
    let mut lines = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        let mut time_ms: Option<i64> = None;
        let mut body = line;
        if let Some(rest) = line.strip_prefix('[') {
            if let Some(end) = rest.find(']') {
                if let Some(ms) = parse_lrc_stamp(&rest[..end]) {
                    time_ms = Some(ms);
                    body = rest[end + 1..].trim();
                }
            }
        }
        lines.push((time_ms, strip_word_tags(body)));
    }
    lines
}

fn parse_lrc_stamp(stamp: &str) -> Option<i64> {
    let (mins, rest) = stamp.split_once(':')?;
    let mins: i64 = mins.trim().parse().ok()?;
    let rest = rest.trim();
    let (secs, frac) = match rest.split_once('.') {
        Some((s, f)) => (s, f),
        None => (rest, ""),
    };
    let secs: i64 = secs.parse().ok()?;
    let mut millis: i64 = 0;
    if !frac.is_empty() {
        if !frac.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        let padded = format!("{frac:0<3}");
        millis = padded[..3].parse().ok()?;
    }
    Some((mins * 60 + secs) * 1000 + millis)
}

fn strip_word_tags(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '<' {
            let mut inner = String::new();
            let mut closed = false;
            for next in chars.by_ref() {
                if next == '>' {
                    closed = true;
                    break;
                }
                inner.push(next);
            }
            if closed && inner.contains(':') {
                continue;
            }
            out.push('<');
            out.push_str(&inner);
            if closed {
                out.push('>');
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Detects a single remove+insert permutation (one `reorder` drop) and
/// returns `(from, to)` old/new indices for `PlaybackQueue::move_item`.
pub(crate) fn single_move(old: &[usize], new: &[usize]) -> Option<(usize, usize)> {
    if old.len() != new.len() || old == new {
        return None;
    }
    let first_diff = old.iter().zip(new.iter()).position(|(a, b)| a != b)?;
    for moved in [old[first_diff], new[first_diff]] {
        let destination = new.iter().position(|v| *v == moved)?;
        let mut rebuilt: Vec<usize> = old.iter().copied().filter(|v| *v != moved).collect();
        rebuilt.insert(destination, moved);
        if rebuilt == new {
            return Some((moved, destination));
        }
    }
    None
}

pub(crate) fn placeholder_rgba(key: &str) -> (u32, u32, Vec<u8>) {
    let (w, h) = (256u32, 256u32);
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in key.bytes() {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    let c1 = [
        (hash >> 16) as u8,
        (hash >> 32) as u8,
        (hash >> 48) as u8,
        255,
    ];
    let c2 = [
        c1[0].wrapping_add(90),
        c1[1].wrapping_add(70),
        c1[2].wrapping_add(110),
        255,
    ];
    let mut rgba = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let t = (x + y) as f32 / (w + h) as f32;
            let i = ((y * w + x) * 4) as usize;
            for ch in 0..3 {
                rgba[i + ch] = (c1[ch] as f32 * (1.0 - t) + c2[ch] as f32 * t) as u8;
            }
            rgba[i + 3] = 255;
        }
    }
    (w, h, rgba)
}

fn load_snapshot(library: &LocalLibrary, stats: &ListeningStats) -> LibrarySnapshotData {
    let playlists = library.playlists();
    let liked = library.liked_tracks();
    let mut by_playlist = HashMap::new();
    for playlist in &playlists {
        by_playlist.insert(playlist.id, library.tracks(playlist.id));
    }
    let top_tracks = stats.top_tracks(10, 0);
    LibrarySnapshotData {
        playlists,
        liked,
        by_playlist,
        top_tracks,
    }
}

impl MoodifyApp {
    pub fn new() -> Self {
        Self::with_options(AppOptions::default())
    }

    pub fn with_options(options: AppOptions) -> Self {
        let settings = match &options.settings_root {
            Some(root) => SettingsStore::with_root(root.clone()),
            None => SettingsStore::new(),
        };
        let data_dir = options.data_dir.clone().unwrap_or_else(app_data_dir);
        let history_path = data_dir.join("play-history.json");
        let session_path = data_dir.join("playback-session.json");
        let library = Arc::new(match &options.db_path {
            Some(path) => LocalLibrary::open(path),
            None => LocalLibrary::open_default(),
        });
        let stats = Arc::new(match &options.stats_path {
            Some(path) => ListeningStats::open(path),
            None => ListeningStats::open_default(),
        });
        let recovery_notice = library.recovery_notice().to_string();

        let volume_percent = settings
            .get_i32("moodify/volume")
            .unwrap_or(40)
            .clamp(0, 100);
        let shuffle = settings.get_bool("moodify/shuffle").unwrap_or(false);
        let repeat = RepeatMode::from_i32(settings.get_i32("moodify/repeat").unwrap_or(0));
        let quality_index = settings
            .get_i32("moodify/settings/streamingQuality")
            .unwrap_or(4)
            .clamp(0, 4);
        let offline_only = settings.get_bool("moodify/offlineOnly").unwrap_or(false);
        let eq_enabled = settings.get_bool("eq/enabled").unwrap_or(false);
        let preamp_db = settings.get_f64("eq/preamp").unwrap_or(0.0);
        let mut eq_bands = [0.0f64; moodify_audio::dsp::BAND_COUNT];
        for (i, band) in eq_bands.iter_mut().enumerate() {
            *band = settings.get_f64(&format!("eq/band{i}")).unwrap_or(0.0);
        }
        let crossfade = settings
            .get_bool("moodify/settings/crossfade")
            .unwrap_or(false);
        let crossfade_secs = settings
            .get_i32("moodify/settings/crossfadeSeconds")
            .unwrap_or(4)
            .clamp(1, 12);

        let mut history = Vec::new();
        load_play_history_file(&history_path, &mut history, 60);

        let mut queue = PlaybackQueue::new();
        let mut pending_seek_ms = 0i64;
        if let Some(session) = load_playback_session_file(&session_path) {
            queue.queue_mut().extend(session.queue.iter().cloned());
            queue.set_current_index(session.current_index);
            pending_seek_ms = session.position_ms as i64;
        }

        let (tx, rx) = mpsc::channel::<AppEvent>();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .ok();
        let lyrics_cache = LyricsCache::new(data_dir.join("lyrics-cache.json"));
        let liked = library.liked_tracks();
        let liked_keys: HashSet<String> =
            liked.iter().map(|t| track_key(t).to_lowercase()).collect();

        MoodifyApp {
            data_dir,
            history_path,
            session_path,
            settings,
            library,
            stats,
            queue,
            engine: None,
            failure_policy: FailurePolicy::new(),
            generation: 0,
            loaded_generation: 0,
            current_source: None,
            resolve_base_ms: 0,
            pending_seek_ms,
            runtime,
            tx,
            rx,
            pending: Arc::new(AtomicUsize::new(0)),
            page: Page::Home,
            nav_selected: 0,
            page_fade_start: 0.0,
            library_loaded: false,
            recovery_notice,
            playlists: Vec::new(),
            liked_tracks: liked,
            liked_keys,
            tracks_by_playlist: HashMap::new(),
            selected_playlist: None,
            history,
            top_tracks_cache: Vec::new(),
            search_query: String::new(),
            online_results: Vec::new(),
            searching_online: false,
            new_playlist_name: String::new(),
            want_playing: false,
            loading: false,
            current_position_ms: pending_seek_ms,
            seek_secs: (pending_seek_ms as f32) / 1000.0,
            volume_percent,
            volume_slider: volume_percent as f32,
            shuffle,
            repeat,
            quality_index,
            offline_only,
            eq_enabled,
            preamp_db,
            eq_bands,
            crossfade,
            crossfade_secs,
            show_now_playing: false,
            lyrics_text: None,
            lyrics_provider: String::new(),
            lyrics_lines: Vec::new(),
            lyrics_cache,
            lyrics_key: String::new(),
            textures: HashMap::new(),
            pending_textures: Vec::new(),
            artwork_requested: HashSet::new(),
            backdrop_key: "ph-default".into(),
            backdrop_current: None,
            backdrop_previous: None,
            backdrop_fade_start: 0.0,
            pending_toast: None,
            history_dirty_since: None,
            last_session_save: Instant::now(),
            diagnostics_started: false,
            diagnostics_flushed: false,
            install_id: String::new(),
        }
    }

    pub(crate) fn current_track(&self) -> Option<Track> {
        self.queue.current_track().cloned()
    }

    pub(crate) fn current_duration_ms(&self) -> i64 {
        if let Some(engine) = &self.engine {
            let ms = engine.duration_ms();
            if ms > 0 {
                return ms;
            }
        }
        self.current_track()
            .map(|t| t.duration_sec as i64 * 1000)
            .unwrap_or(0)
    }

    pub(crate) fn is_liked(&self, track: &Track) -> bool {
        self.liked_keys.contains(&track_key(track).to_lowercase())
    }

    fn refresh_liked_keys(&mut self) {
        self.liked_keys = self
            .liked_tracks
            .iter()
            .map(|t| track_key(t).to_lowercase())
            .collect();
    }

    fn go_to_page(&mut self, page: Page) {
        if self.page != page {
            self.page = page;
            self.page_fade_start = -1.0; // stamped with ctx.time in update
        }
    }

    pub(crate) fn set_page(&mut self, page: Page, nav_index: usize) {
        self.nav_selected = nav_index;
        self.go_to_page(page);
    }

    fn toast(&mut self, message: impl Into<String>) {
        self.pending_toast = Some(message.into());
    }

    fn make_mix(&self) -> moodify_audio::dsp::DspMix {
        moodify_audio::dsp::make_dsp_mix(
            self.eq_enabled,
            false,
            false,
            self.preamp_db,
            &self.eq_bands,
            self.volume_percent as f32,
            self.crossfade,
            i64::from(self.crossfade_secs) * 1000,
        )
    }

    pub(crate) fn apply_mix(&self) {
        if let Some(engine) = &self.engine {
            engine.set_mix(self.make_mix());
        }
    }

    pub(crate) fn set_volume(&mut self, percent: f32) {
        self.volume_percent = percent.round().clamp(0.0, 100.0) as i32;
        self.volume_slider = self.volume_percent as f32;
        self.settings.set_i32("moodify/volume", self.volume_percent);
        self.apply_mix();
    }

    pub(crate) fn set_shuffle(&mut self, on: bool) {
        self.shuffle = on;
        self.settings.set_bool("moodify/shuffle", on);
        if on {
            self.queue.rebuild_shuffle_bag();
        } else {
            self.queue.clear_shuffle_bag();
        }
    }

    pub(crate) fn set_repeat(&mut self, mode: RepeatMode) {
        self.repeat = mode;
        self.settings.set_i32("moodify/repeat", mode.as_i32());
    }

    pub(crate) fn cycle_repeat(&mut self) {
        self.set_repeat(self.repeat.cycle());
    }

    // -- background spawns --------------------------------------------------

    fn spawn_refresh_library(&self) {
        let Some(runtime) = &self.runtime else { return };
        let library = self.library.clone();
        let stats = self.stats.clone();
        let tx = self.tx.clone();
        let pending = self.pending.clone();
        pending.fetch_add(1, Ordering::Relaxed);
        runtime.spawn(async move {
            let snapshot =
                tokio::task::spawn_blocking(move || load_snapshot(&library, &stats)).await;
            if let Ok(snap) = snapshot {
                let _ = tx.send(AppEvent::LibrarySnapshot(snap));
            }
            pending.fetch_sub(1, Ordering::Relaxed);
        });
    }

    fn spawn_refresh_top_tracks(&self) {
        let Some(runtime) = &self.runtime else { return };
        let stats = self.stats.clone();
        let tx = self.tx.clone();
        let pending = self.pending.clone();
        pending.fetch_add(1, Ordering::Relaxed);
        runtime.spawn(async move {
            let top = tokio::task::spawn_blocking(move || stats.top_tracks(10, 0)).await;
            if let Ok(top) = top {
                let _ = tx.send(AppEvent::TopTracks(top));
            }
            pending.fetch_sub(1, Ordering::Relaxed);
        });
    }

    pub(crate) fn spawn_library_write<F>(&self, work: F)
    where
        F: FnOnce(&LocalLibrary) + Send + 'static,
    {
        let Some(runtime) = &self.runtime else { return };
        let library = self.library.clone();
        let stats = self.stats.clone();
        let tx = self.tx.clone();
        let pending = self.pending.clone();
        pending.fetch_add(1, Ordering::Relaxed);
        runtime.spawn(async move {
            let snapshot = tokio::task::spawn_blocking(move || {
                work(&library);
                load_snapshot(&library, &stats)
            })
            .await;
            if let Ok(snap) = snapshot {
                let _ = tx.send(AppEvent::LibrarySnapshot(snap));
            }
            pending.fetch_sub(1, Ordering::Relaxed);
        });
    }

    pub(crate) fn spawn_online_search(&mut self, query: String) {
        if query.trim().is_empty() {
            return;
        }
        let Some(runtime) = &self.runtime else {
            self.toast("Background tasks unavailable");
            return;
        };
        self.searching_online = true;
        let tx = self.tx.clone();
        let pending = self.pending.clone();
        pending.fetch_add(1, Ordering::Relaxed);
        runtime.spawn(async move {
            let result = tokio::task::spawn_blocking(move || {
                let exe = ytdlp::find_yt_dlp().ok_or_else(|| "yt-dlp not found".to_string())?;
                ytdlp::search_exe(&exe, &query, 20).map_err(|e| e.to_string())
            })
            .await
            .unwrap_or_else(|e| Err(e.to_string()));
            let _ = tx.send(AppEvent::SearchResults(result));
            pending.fetch_sub(1, Ordering::Relaxed);
        });
    }

    fn spawn_resolve(&self, track: Track, generation: u16) {
        let Some(runtime) = &self.runtime else {
            return;
        };
        let quality_index = self.quality_index;
        let offline_only = self.offline_only;
        let tx = self.tx.clone();
        let pending = self.pending.clone();
        pending.fetch_add(1, Ordering::Relaxed);
        runtime.spawn(async move {
            let result = tokio::task::spawn_blocking(move || {
                let resolver = Resolver {
                    quality_index,
                    offline_only,
                    ..Resolver::default()
                };
                resolver.resolve(&track).map_err(|e| e.to_string())
            })
            .await
            .unwrap_or_else(|e| Err(e.to_string()));
            let _ = tx.send(AppEvent::Resolved { generation, result });
            pending.fetch_sub(1, Ordering::Relaxed);
        });
    }

    fn spawn_prefetch(&self) {
        let Some(runtime) = &self.runtime else { return };
        let upcoming: Vec<Track> = self
            .queue
            .upcoming_indices(self.shuffle, self.repeat == RepeatMode::All, 3)
            .iter()
            .filter_map(|i| self.queue.queue().get(*i as usize).cloned())
            .collect();
        if upcoming.is_empty() {
            return;
        }
        let quality_index = self.quality_index;
        let pending = self.pending.clone();
        pending.fetch_add(1, Ordering::Relaxed);
        runtime.spawn(async move {
            let _ = tokio::task::spawn_blocking(move || {
                let resolver = Resolver {
                    quality_index,
                    ..Resolver::default()
                };
                for track in &upcoming {
                    let _ = resolver.download_for_cache(track);
                }
            })
            .await;
            pending.fetch_sub(1, Ordering::Relaxed);
        });
    }

    fn spawn_lyrics(&mut self, track: &Track) {
        let key = track_dedupe_key(track);
        if self.lyrics_key == key {
            return;
        }
        self.lyrics_key = key.clone();
        self.lyrics_text = None;
        self.lyrics_lines = Vec::new();
        self.lyrics_provider = String::new();
        if let Some(entry) = self.lyrics_cache.get(&track.artist, &track.title) {
            self.lyrics_text = Some(entry.text.clone());
            self.lyrics_provider = entry.provider.clone();
            self.lyrics_lines = parse_lrc_lines(&entry.text);
            return;
        }
        let Some(runtime) = &self.runtime else { return };
        let query = LyricsQuery {
            artist: track.artist.clone(),
            title: track.title.clone(),
            album: track.album.clone(),
            duration_sec: track.duration_sec,
            video_id: track.id.clone(),
        };
        let artist = track.artist.clone();
        let title = track.title.clone();
        let tx = self.tx.clone();
        let pending = self.pending.clone();
        pending.fetch_add(1, Ordering::Relaxed);
        runtime.spawn(async move {
            let hit = race_lyrics(
                moodify_clients::lyrics::default_providers(),
                query,
                &HashSet::new(),
            )
            .await;
            let _ = tx.send(AppEvent::LyricsLoaded {
                key,
                artist,
                title,
                hit,
            });
            pending.fetch_sub(1, Ordering::Relaxed);
        });
    }

    fn spawn_artwork(&mut self, track: &Track) {
        let url = track.artwork_url.trim().to_string();
        if url.is_empty() || !url.starts_with("http") {
            return;
        }
        if self.textures.contains_key(&url) || !self.artwork_requested.insert(url.clone()) {
            return;
        }
        let Some(runtime) = &self.runtime else { return };
        let tx = self.tx.clone();
        let pending = self.pending.clone();
        pending.fetch_add(1, Ordering::Relaxed);
        runtime.spawn(async move {
            let fetched = async {
                let client = reqwest::Client::builder()
                    .timeout(Duration::from_secs(10))
                    .build()
                    .ok()?;
                let bytes = client.get(&url).send().await.ok()?.bytes().await.ok()?;
                let img = image::load_from_memory(&bytes).ok()?;
                let img = img.resize(512, 512, image::imageops::FilterType::Triangle);
                let rgba = img.to_rgba8();
                let (width, height) = (rgba.width(), rgba.height());
                Some((width, height, rgba.into_raw()))
            }
            .await;
            if let Some((width, height, rgba)) = fetched {
                let _ = tx.send(AppEvent::ArtworkLoaded {
                    url,
                    width,
                    height,
                    rgba,
                });
            }
            pending.fetch_sub(1, Ordering::Relaxed);
        });
    }

    fn spawn_download(&mut self, track: Track) {
        let Some(runtime) = &self.runtime else {
            self.toast("Background tasks unavailable");
            return;
        };
        let title = format!("{} — {}", track.artist, track.title);
        let quality_index = self.quality_index;
        let tx = self.tx.clone();
        let pending = self.pending.clone();
        pending.fetch_add(1, Ordering::Relaxed);
        runtime.spawn(async move {
            let result = tokio::task::spawn_blocking(move || {
                let resolver = Resolver {
                    quality_index,
                    ..Resolver::default()
                };
                resolver
                    .download_for_cache(&track)
                    .map_err(|e| e.to_string())
            })
            .await
            .unwrap_or_else(|e| Err(e.to_string()));
            let _ = tx.send(AppEvent::DownloadFinished { title, result });
            pending.fetch_sub(1, Ordering::Relaxed);
        });
    }

    fn save_history_async(&self) {
        let Some(runtime) = &self.runtime else { return };
        let history = self.history.clone();
        let history_path = self.history_path.clone();
        let pending = self.pending.clone();
        pending.fetch_add(1, Ordering::Relaxed);
        runtime.spawn(async move {
            let _ = tokio::task::spawn_blocking(move || {
                save_play_history_file(&history_path, &history);
            })
            .await;
            pending.fetch_sub(1, Ordering::Relaxed);
        });
    }

    pub(crate) fn save_session_async(&self) {
        let Some(runtime) = &self.runtime else { return };
        let session = PlaybackSession {
            queue: self.queue.queue().to_vec(),
            current_index: self.queue.current_index(),
            position_ms: self.current_position_ms as i32,
        };
        let session_path = self.session_path.clone();
        let pending = self.pending.clone();
        pending.fetch_add(1, Ordering::Relaxed);
        runtime.spawn(async move {
            let _ = tokio::task::spawn_blocking(move || {
                save_playback_session_file(&session_path, &session);
            })
            .await;
            pending.fetch_sub(1, Ordering::Relaxed);
        });
    }

    fn spawn_diagnostics_flush(&mut self) {
        if self.diagnostics_flushed {
            return;
        }
        let endpoint = moodify_clients::diagnostics::diagnostics_endpoint(&self.settings);
        if endpoint.is_empty() {
            return;
        }
        self.diagnostics_flushed = true;
        let device = moodify_clients::diagnostics::DeviceInfo::default();
        let counts = moodify_clients::diagnostics::SnapshotCounts {
            playlists: self.playlists.len(),
            liked_tracks: self.liked_tracks.len(),
            downloads: self.library.downloads().len(),
            podcast_subscriptions: self.library.podcast_subscriptions().len(),
        };
        let home = self.data_dir.to_string_lossy().into_owned();
        let input = moodify_clients::diagnostics::SnapshotInput {
            install_id: &self.install_id,
            crashed_last_session: false,
            device: &device,
            counts: &counts,
            offline_only: self.offline_only,
            font_scale: 1.0,
            log_tail: "",
            home: &home,
            app_data: &home,
        };
        let snapshot = moodify_clients::diagnostics::collect_snapshot(&input);
        let outbox = moodify_clients::diagnostics::outbox_directory(&self.data_dir);
        if moodify_clients::diagnostics::queue_report(&outbox, &snapshot).is_err() {
            return;
        }
        let Some(runtime) = &self.runtime else { return };
        let pending = self.pending.clone();
        pending.fetch_add(1, Ordering::Relaxed);
        runtime.spawn(async move {
            let client = reqwest::Client::new();
            let _ = moodify_clients::diagnostics::flush_outbox(&client, &endpoint, &outbox).await;
            pending.fetch_sub(1, Ordering::Relaxed);
        });
    }

    // -- playback core ------------------------------------------------------

    fn record_history(&mut self, track: &Track) {
        if track.title.trim().is_empty() {
            return;
        }
        let key = track_key(track).to_lowercase();
        self.history
            .retain(|entry| track_key(entry).to_lowercase() != key);
        let mut entry = track.clone();
        let lower = entry.local_file.to_lowercase();
        if !(lower.starts_with("http://") || lower.starts_with("https://")) {
            entry.local_file.clear();
        }
        self.history.insert(0, entry);
        self.history.truncate(60);
        self.history_dirty_since = Some(Instant::now());
    }

    fn finalize_stats(&mut self, completed: bool) {
        let duration_ms = self.current_duration_ms();
        let fraction = if duration_ms > 0 {
            (self.current_position_ms as f64 / duration_ms as f64).clamp(0.0, 1.0)
        } else if completed {
            1.0
        } else {
            0.0
        };
        self.stats.finalize_current(completed, fraction);
    }

    fn start_engine(&mut self, source: EngineSource, base_ms: i64) {
        let Some(track) = self.current_track() else {
            return;
        };
        if self.engine.is_none() {
            match AudioEngine::new() {
                Ok(engine) => self.engine = Some(engine),
                Err(err) => {
                    self.loading = false;
                    self.handle_failure(format!("audio output unavailable: {err}"));
                    return;
                }
            }
        }
        self.generation = self.generation.wrapping_add(1);
        if self.generation == 0 {
            self.generation = 1;
        }
        let generation = self.generation;
        let mut start = EngineStart::new(source.clone(), self.make_mix());
        start.generation = generation;
        start.base_ms = base_ms;
        start.duration_hint_ms = track.duration_sec as i64 * 1000;
        start.fade_in = self.crossfade && base_ms <= 0;
        start.paused = !self.want_playing;
        let engine = self.engine.as_mut().expect("engine just ensured");
        match engine.start(start) {
            Ok(()) => {
                self.current_source = Some(source);
                self.loaded_generation = generation;
                self.loading = false;
                self.current_position_ms = base_ms;
                self.seek_secs = base_ms as f32 / 1000.0;
                self.failure_policy.on_success();
                self.spawn_prefetch();
            }
            Err(err) => {
                self.loading = false;
                self.handle_failure(format!("could not start audio: {err}"));
            }
        }
    }

    fn begin_track(&mut self, track: Track, base_ms: i64) {
        self.stats.record_start(&track);
        self.record_history(&track);
        self.spawn_lyrics(&track);
        self.spawn_artwork(&track);
        self.resolve_base_ms = base_ms;
        self.current_position_ms = base_ms;
        self.seek_secs = base_ms as f32 / 1000.0;
        self.loading = true;
        self.loaded_generation = 0;
        self.current_source = None;

        let local = track.local_file.clone();
        let lower = local.to_lowercase();
        if !local.is_empty()
            && !lower.starts_with("http://")
            && !lower.starts_with("https://")
            && std::path::Path::new(&local).is_file()
        {
            self.start_engine(EngineSource::File(PathBuf::from(local)), base_ms);
            return;
        }
        // Bump generation so a late resolve for the previous track is ignored.
        self.generation = self.generation.wrapping_add(1);
        if self.generation == 0 {
            self.generation = 1;
        }
        self.spawn_resolve(track, self.generation);
    }

    fn restart_current(&mut self, base_ms: i64) {
        let Some(track) = self.current_track() else {
            return;
        };
        self.resolve_base_ms = base_ms;
        self.current_position_ms = base_ms;
        self.seek_secs = base_ms as f32 / 1000.0;
        if let Some(source) = self.current_source.clone() {
            self.start_engine(source, base_ms);
        } else {
            self.loading = true;
            self.generation = self.generation.wrapping_add(1);
            if self.generation == 0 {
                self.generation = 1;
            }
            self.spawn_resolve(track, self.generation);
        }
    }

    fn handle_failure(&mut self, message: String) {
        self.loading = false;
        self.finalize_stats(false);
        self.spawn_refresh_top_tracks();
        let has_upcoming = !self
            .queue
            .upcoming_indices(self.shuffle, self.repeat == RepeatMode::All, 1)
            .is_empty();
        let decision = self.failure_policy.on_failure(
            self.want_playing,
            self.repeat == RepeatMode::One,
            has_upcoming,
        );
        match decision {
            FailureDecision::RetryLoad => {
                self.want_playing = false;
                self.toast(format!("{message} — press play to retry"));
            }
            FailureDecision::SkipNext => {
                self.toast(format!("{message} — skipping"));
                self.advance_to_next(false);
            }
            FailureDecision::Stop => {
                self.want_playing = false;
                if let Some(engine) = &mut self.engine {
                    engine.stop();
                }
                self.loaded_generation = 0;
                self.toast(message);
            }
        }
    }

    fn advance_to_next(&mut self, natural_finish: bool) {
        // Repeat-one applies only to natural finishes.
        if natural_finish && self.repeat == RepeatMode::One {
            if let Some(track) = self.current_track() {
                self.begin_track(track, 0);
            }
            return;
        }
        let next = self
            .queue
            .pick_next_index(self.shuffle, self.repeat == RepeatMode::All);
        if next < 0 {
            self.want_playing = false;
            if let Some(engine) = &mut self.engine {
                engine.stop();
            }
            self.loaded_generation = 0;
            if !natural_finish {
                self.toast("End of queue");
            }
            return;
        }
        self.queue.set_current_index(next);
        if let Some(track) = self.current_track() {
            self.begin_track(track, 0);
        }
    }

    pub(crate) fn play_context(&mut self, context: Vec<Track>, index: usize) {
        if context.is_empty() || index >= context.len() {
            return;
        }
        self.finalize_stats(false);
        let picked = context[index].clone();
        self.queue.set_queue(&context, &picked, self.shuffle);
        self.queue.set_current_index(index as i32);
        self.want_playing = true;
        self.pending_seek_ms = 0;
        self.begin_track(picked, 0);
        self.save_session_async();
    }

    pub(crate) fn play_queue_index(&mut self, index: usize) {
        let Some(track) = self.queue.queue().get(index).cloned() else {
            return;
        };
        self.finalize_stats(false);
        self.queue.advance_to(index as i32);
        self.want_playing = true;
        self.begin_track(track, 0);
        self.save_session_async();
    }

    pub(crate) fn toggle_play_pause(&mut self) {
        if self.loading {
            self.want_playing = !self.want_playing;
            return;
        }
        if self.loaded_generation != 0 && self.engine.is_some() {
            self.want_playing = !self.want_playing;
            if let Some(engine) = &mut self.engine {
                engine.set_paused(!self.want_playing);
            }
            if self.want_playing {
                self.failure_policy.on_success();
            } else {
                self.save_session_async();
            }
            return;
        }
        if let Some(track) = self.current_track() {
            self.want_playing = true;
            self.begin_track(track, self.pending_seek_ms);
            self.pending_seek_ms = 0;
        } else if !self.queue.is_empty() {
            self.queue.set_current_index(0);
            self.want_playing = true;
            if let Some(track) = self.current_track() {
                self.begin_track(track, 0);
            }
        }
    }

    pub(crate) fn next_track(&mut self) {
        self.finalize_stats(false);
        self.advance_to_next(false);
        self.save_session_async();
    }

    pub(crate) fn previous_track(&mut self) {
        if self.current_position_ms > 3000 && self.current_track().is_some() {
            self.restart_current(0);
            return;
        }
        self.finalize_stats(false);
        let previous = self
            .queue
            .take_previous_index(self.repeat == RepeatMode::All);
        if previous >= 0 {
            self.queue.set_current_index(previous);
            if let Some(track) = self.current_track() {
                self.want_playing = true;
                self.begin_track(track, 0);
            }
        } else {
            self.restart_current(0);
        }
        self.save_session_async();
    }

    pub(crate) fn seek_to_ms(&mut self, ms: i64) {
        if self.current_track().is_none() {
            return;
        }
        self.pending_seek_ms = ms;
        self.current_position_ms = ms;
        self.restart_current(ms);
    }

    pub(crate) fn toggle_like(&mut self, track: Track) {
        let desired = !self.is_liked(&track);
        if desired {
            if !self.liked_tracks.iter().any(|t| t == &track) {
                self.liked_tracks.push(track.clone());
            }
        } else {
            self.liked_tracks.retain(|t| t != &track);
        }
        self.refresh_liked_keys();
        self.spawn_library_write(move |library| {
            library.set_liked(&track, desired);
        });
    }

    pub(crate) fn handle_row_action(
        &mut self,
        action: RowAction,
        context: Vec<Track>,
        playlist_id: Option<i32>,
    ) {
        match action {
            RowAction::Play(index) => self.play_context(context, index),
            RowAction::PlayNext(track) => {
                self.queue.insert_next(&track);
                self.toast("Will play next");
                self.save_session_async();
            }
            RowAction::AddToQueue(track) => {
                self.queue.append_tracks(&[track]);
                self.toast("Added to queue");
                self.save_session_async();
            }
            RowAction::ToggleLike(track) => self.toggle_like(track),
            RowAction::RemoveFromPlaylist {
                track,
                playlist_id: pid,
            } => {
                if let Some(list) = self.tracks_by_playlist.get_mut(&pid) {
                    if let Some(pos) = list.iter().position(|t| t == &track) {
                        list.remove(pos);
                    }
                }
                self.spawn_library_write(move |library| {
                    library.remove_track(pid, &track);
                });
            }
            RowAction::Download(track) => {
                if self.offline_only {
                    self.toast("Offline mode: downloads are disabled");
                } else {
                    self.spawn_download(track);
                }
            }
        }
        let _ = playlist_id;
    }

    pub(crate) fn local_search_results(&self) -> Vec<Track> {
        let query = self.search_query.trim().to_lowercase();
        if query.is_empty() {
            return Vec::new();
        }
        let mut seen: HashSet<String> = HashSet::new();
        let mut out = Vec::new();
        let mut consider = |track: &Track, out: &mut Vec<Track>| {
            let hay = format!(
                "{} {} {} {}",
                track.artist, track.title, track.album, track.id
            )
            .to_lowercase();
            if hay.contains(&query) {
                let key = track_dedupe_key(track);
                if seen.insert(key) {
                    out.push(track.clone());
                }
            }
        };
        for track in &self.liked_tracks {
            consider(track, &mut out);
        }
        for tracks in self.tracks_by_playlist.values() {
            for track in tracks {
                consider(track, &mut out);
            }
        }
        out
    }

    pub(crate) fn current_playlist_tracks(&self) -> Vec<Track> {
        match self.selected_playlist {
            Some(id) => self
                .tracks_by_playlist
                .get(&id)
                .cloned()
                .unwrap_or_default(),
            None => Vec::new(),
        }
    }

    pub(crate) fn current_playlist_name(&self) -> String {
        match self.selected_playlist {
            Some(id) => self
                .playlists
                .iter()
                .find(|p| p.id == id)
                .map(|p| p.name.clone())
                .unwrap_or_default(),
            None => String::new(),
        }
    }

    // -- event loops --------------------------------------------------------

    fn poll_bridge(&mut self) {
        while let Ok(event) = self.rx.try_recv() {
            match event {
                AppEvent::LibrarySnapshot(snap) => {
                    self.playlists = snap.playlists;
                    self.liked_tracks = snap.liked;
                    self.refresh_liked_keys();
                    self.tracks_by_playlist = snap.by_playlist;
                    self.top_tracks_cache = snap.top_tracks;
                    self.library_loaded = true;
                    self.spawn_diagnostics_flush();
                }
                AppEvent::TopTracks(top) => {
                    self.top_tracks_cache = top;
                }
                AppEvent::SearchResults(result) => {
                    self.searching_online = false;
                    match result {
                        Ok(tracks) => {
                            self.online_results = tracks;
                        }
                        Err(err) => self.toast(format!("Search failed: {err}")),
                    }
                }
                AppEvent::Resolved { generation, result } => {
                    if generation != self.generation {
                        continue;
                    }
                    self.loading = false;
                    match result {
                        Ok(ResolvedAudio::File(path)) => {
                            self.start_engine(EngineSource::File(path), self.resolve_base_ms)
                        }
                        Ok(ResolvedAudio::Stream(url)) => {
                            self.start_engine(EngineSource::StreamUrl(url), self.resolve_base_ms)
                        }
                        Err(err) => self.handle_failure(err),
                    }
                }
                AppEvent::LyricsLoaded {
                    key,
                    artist,
                    title,
                    hit,
                } => {
                    if let Some(hit) = hit {
                        self.lyrics_cache.insert(
                            &artist,
                            &title,
                            CacheEntry {
                                text: hit.text.clone(),
                                format: hit.format,
                                provider: hit.provider.clone(),
                            },
                        );
                        self.lyrics_cache.save();
                        if key == self.lyrics_key {
                            self.lyrics_text = Some(hit.text.clone());
                            self.lyrics_provider = hit.provider.clone();
                            self.lyrics_lines = parse_lrc_lines(&hit.text);
                        }
                    } else if key == self.lyrics_key {
                        self.lyrics_text = None;
                        self.lyrics_lines = Vec::new();
                    }
                }
                AppEvent::ArtworkLoaded {
                    url,
                    width,
                    height,
                    rgba,
                } => {
                    self.pending_textures.push(PendingArtwork {
                        url,
                        width,
                        height,
                        rgba,
                    });
                }
                AppEvent::DownloadFinished { title, result } => match result {
                    Ok(_) => self.toast(format!("Downloaded {title}")),
                    Err(err) => self.toast(format!("Download failed for {title}: {err}")),
                },
            }
        }
    }

    fn poll_engine(&mut self) {
        if self.engine.is_none() {
            return;
        }
        let events = self
            .engine
            .as_mut()
            .map(|engine| engine.poll_events())
            .unwrap_or_default();
        for event in events {
            match event {
                EngineEvent::DurationProbed { generation, .. } => {
                    if generation == self.generation {
                        self.failure_policy.on_success();
                    }
                }
                EngineEvent::Finished { generation, error } => {
                    if generation != self.generation || self.loaded_generation == 0 {
                        continue;
                    }
                    self.loaded_generation = 0;
                    match error {
                        None => {
                            self.finalize_stats(true);
                            self.spawn_refresh_top_tracks();
                            self.advance_to_next(true);
                        }
                        Some(message) => {
                            self.handle_failure(format!("playback failed: {message}"));
                        }
                    }
                }
                EngineEvent::SinkFailed { generation } => {
                    if generation == self.generation && self.loaded_generation != 0 {
                        self.loaded_generation = 0;
                        self.handle_failure("audio output failed".into());
                    }
                }
            }
        }
        if self.loaded_generation != 0 {
            if let Some(engine) = &self.engine {
                self.current_position_ms = engine.position_ms();
            }
        }
    }

    fn poll_timers(&mut self) {
        if let Some(since) = self.history_dirty_since {
            if since.elapsed() >= Duration::from_secs(1) {
                self.history_dirty_since = None;
                self.save_history_async();
            }
        }
        if self.want_playing
            && self.loaded_generation != 0
            && self.last_session_save.elapsed() >= Duration::from_secs(2)
        {
            self.last_session_save = Instant::now();
            self.save_session_async();
        }
    }
}

impl Default for MoodifyApp {
    fn default() -> Self {
        Self::new()
    }
}

impl App for MoodifyApp {
    fn setup(&mut self, ctx: &mut Context) {
        ctx.theme.dark = true;
        ctx.theme.accent = Color::hex(0xFA2D48);
        ctx.quality = Quality::Auto;
        ctx.text
            .add_font(include_bytes!("../../../../assets/fonts/poppins.ttf").to_vec());
        ctx.text.sans = "Poppins".into();
        let (w, h, rgba) = placeholder_rgba("Moodify default artwork");
        let id = ctx.add_image(w, h, rgba);
        self.textures.insert("ph-default".into(), id);
        self.backdrop_current = Some(id);

        if !self.diagnostics_started {
            self.diagnostics_started = true;
            let (install_id, crashed) = moodify_clients::diagnostics::begin_session(&self.settings);
            self.install_id = install_id;
            if crashed {
                self.pending_toast = Some(
                    "Moodify last closed unexpectedly; your library was recovered intact.".into(),
                );
            }
        }
        // Session queue/position were restored in the constructor; the
        // restored track becomes the latest history entry (as in C++).
        if let Some(track) = self.current_track() {
            self.record_history(&track);
            self.spawn_lyrics(&track.clone());
            self.spawn_artwork(&track.clone());
        }
        self.spawn_refresh_library();
        if !self.recovery_notice.is_empty() && self.pending_toast.is_none() {
            self.pending_toast = Some(self.recovery_notice.clone());
        }
    }

    fn update(&mut self, ctx: &mut Context, info: &FrameInfo) {
        self.poll_bridge();
        self.poll_engine();
        self.poll_timers();

        if self.page_fade_start < 0.0 {
            self.page_fade_start = ctx.time;
        }
        let pending = self.pending.load(Ordering::Relaxed) > 0;
        if pending || self.loading {
            ctx.request_repaint();
        } else if self.want_playing && self.loaded_generation != 0 {
            ctx.request_repaint_after(Duration::from_millis(50));
        }

        if let Some(message) = self.pending_toast.take() {
            ctx.toast(None, message);
        }

        self.render_backdrop(ctx, info);
        let screen = ctx.screen;
        let content_bottom = screen.max.y - 122.0;
        self.render_sidebar(ctx, rect(14.0, 14.0, 212.0, content_bottom - 14.0));
        self.render_content(
            ctx,
            rect(238.0, 14.0, screen.width() - 252.0, content_bottom - 14.0),
        );
        self.render_player_bar(ctx, screen);
        self.render_now_playing(ctx, screen);
    }

    fn close_requested(&mut self, _ctx: &mut Context) -> bool {
        let session = PlaybackSession {
            queue: self.queue.queue().to_vec(),
            current_index: self.queue.current_index(),
            position_ms: self.current_position_ms as i32,
        };
        save_playback_session_file(&self.session_path, &session);
        save_play_history_file(&self.history_path, &self.history);
        moodify_clients::diagnostics::mark_clean_exit(&self.settings);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lrc_timestamps_parse_to_ms() {
        let lines = parse_lrc_lines("[00:01.50]hello <00:02.000>world\nplain line");
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].0, Some(1500));
        assert_eq!(lines[0].1, "hello world");
        assert_eq!(lines[1].0, None);
        let lines = parse_lrc_lines("[01:02]minute stamp");
        assert_eq!(lines[0].0, Some(62_000));
    }

    #[test]
    fn single_move_detection() {
        assert_eq!(single_move(&[0, 1, 2, 3], &[0, 2, 3, 1]), Some((1, 3)));
        assert_eq!(single_move(&[0, 1, 2, 3], &[3, 0, 1, 2]), Some((3, 0)));
        assert_eq!(single_move(&[0, 1, 2], &[0, 1, 2]), None);
        assert_eq!(single_move(&[0, 1, 2, 3], &[3, 2, 1, 0]), None);
    }

    #[test]
    fn app_constructs_with_temp_databases() {
        let dir = std::env::temp_dir().join(format!("moodify-ui-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let app = MoodifyApp::with_options(AppOptions {
            db_path: Some(dir.join("moodify.db")),
            stats_path: Some(dir.join("listening-stats.db")),
            data_dir: Some(dir.clone()),
            settings_root: Some(format!(
                r"Software\MoodifyRustPortTest\UiTest{}",
                std::process::id()
            )),
        });
        assert!(app.library.available());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn write_sine_wav(path: &std::path::Path, seconds: u32) {
        let sample_rate: u32 = 8000;
        let frames = sample_rate * seconds;
        let mut data = Vec::with_capacity((frames * 2) as usize);
        for i in 0..frames {
            let t = i as f64 / sample_rate as f64;
            let sample = (t * 440.0 * 2.0 * std::f64::consts::PI).sin() * 0.3;
            data.extend_from_slice(&(sample * i16::MAX as f64).to_le_bytes());
        }
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&((36 + data.len()) as u32).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
        wav.extend_from_slice(&1u16.to_le_bytes()); // mono
        wav.extend_from_slice(&sample_rate.to_le_bytes());
        wav.extend_from_slice(&(sample_rate * 2).to_le_bytes()); // byte rate
        wav.extend_from_slice(&2u16.to_le_bytes()); // block align
        wav.extend_from_slice(&16u16.to_le_bytes()); // bits
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&(data.len() as u32).to_le_bytes());
        wav.extend_from_slice(&data);
        std::fs::write(path, wav).unwrap();
    }

    #[test]
    fn local_file_playback_starts_engine_and_pauses() {
        let dir = std::env::temp_dir().join(format!("moodify-ui-play-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let wav_path = dir.join("tone.wav");
        write_sine_wav(&wav_path, 3);
        let mut app = MoodifyApp::with_options(AppOptions {
            db_path: Some(dir.join("moodify.db")),
            stats_path: Some(dir.join("listening-stats.db")),
            data_dir: Some(dir.clone()),
            settings_root: Some(format!(
                r"Software\MoodifyRustPortTest\UiPlay{}",
                std::process::id()
            )),
        });
        let track = Track {
            title: "Tone".into(),
            artist: "Test Artist".into(),
            duration_sec: 3,
            local_file: wav_path.to_string_lossy().into_owned(),
            ..Default::default()
        };
        app.play_context(vec![track], 0);
        let mut loaded = false;
        for _ in 0..100 {
            app.poll_engine();
            if app.loaded_generation != 0 {
                loaded = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(loaded, "engine should start for a local file");
        assert!(app.current_source.is_some());
        assert!(app.want_playing);

        app.toggle_play_pause();
        assert!(!app.want_playing);

        app.seek_to_ms(1000);
        let mut reloaded = false;
        for _ in 0..100 {
            app.poll_engine();
            if app.loaded_generation != 0 && app.current_position_ms >= 1000 {
                reloaded = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(reloaded, "seek should restart the stream at the offset");

        if let Some(engine) = &mut app.engine {
            engine.stop();
        }
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
