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
use moodify_clients::updates::ReleaseUpdate;
use moodify_core::history::{app_data_dir, load_play_history_file, save_play_history_file};
use moodify_core::session::{
    load_playback_session_file, save_playback_session_file, PlaybackSession,
};
use moodify_core::{track_key, PlaybackQueue, RepeatMode, Track};
use moodify_storage::{ListeningStats, LocalLibrary, LocalPlaylist, SettingsStore, TopTrack};
use rust_glass::prelude::*;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Home,
    Search,
    Library,
    Playlist,
    Liked,
    Charts,
    Podcasts,
    Radio,
    Wrapped,
    Profile,
    Equalizer,
    Settings,
    Artist,
    Fullscreen,
    Notifications,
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
    /// Arguments this process was launched with (`moodify://` links,
    /// Discord OAuth callbacks, `--notification-id=…`); processed on
    /// the first frame like forwarded launches.
    pub launch_args: Vec<String>,
}

pub(crate) struct LibrarySnapshotData {
    pub playlists: Vec<LocalPlaylist>,
    pub liked: Vec<Track>,
    pub by_playlist: HashMap<i32, Vec<Track>>,
    pub top_tracks: Vec<TopTrack>,
    pub top_artists: Vec<moodify_storage::TopArtist>,
    pub total_plays: i32,
    pub total_listened_sec: i32,
    pub podcast_subscriptions: Vec<moodify_storage::PodcastSubscription>,
    pub podcast_episodes: HashMap<String, Vec<moodify_storage::PodcastEpisode>>,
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
    ExternalLaunch(Vec<String>),
    UpdateChecked(Result<Option<ReleaseUpdate>, String>),
    UpdateDownloaded(Result<PathBuf, String>),
    DiscordAuthDone(Result<String, String>),
    ChartsLoaded(Vec<Track>),
    PodcastFeedFetched {
        url: String,
        feed: Result<moodify_clients::podcasts::PodcastFeed, String>,
    },
    RadioBuilt(Vec<Track>),
    ArchModulesChanged,
    ArchImportDone(Result<(), String>),
    LocalImportDone {
        name: String,
        count: usize,
    },
}

#[derive(Clone, Debug)]
pub(crate) enum RowAction {
    Play(usize),
    PlayNext(Track),
    AddToQueue(Track),
    ToggleLike(Track),
    GoToArtist(String),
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

    // Phase 6 platform integration.
    launch_args_pending: Vec<String>,
    waker: Option<rust_glass::Waker>,
    server_started: bool,
    pub(crate) foreground_pending: bool,
    hwnd: isize,
    smtc: Option<crate::platform::SmtcSession>,
    smtc_tx: crate::platform::SmtcSender,
    smtc_rx: mpsc::Receiver<crate::platform::SmtcAction>,
    smtc_failed: bool,
    smtc_track_key: String,
    smtc_last_playing: Option<bool>,
    smtc_last_pos_ms: i64,
    smtc_last_dur_ms: i64,
    smtc_last_shuffle_repeat: (bool, i32),
    pub(crate) smtc_artwork_dirty: bool,
    pub(crate) artwork_pixels: HashMap<String, (u32, u32, Vec<u8>)>,
    track_started_epoch: i64,

    pub(crate) discord_enabled: bool,
    pub(crate) discord_app_id: String,
    pub(crate) discord_account: String,
    pub(crate) discord_status: String,
    discord_tx: Option<mpsc::Sender<String>>,
    discord_nonce: u64,

    pub(crate) update_available: Option<ReleaseUpdate>,
    pub(crate) update_status: String,
    pub(crate) update_busy: bool,
    pub(crate) downloaded_update: Option<PathBuf>,
    pub(crate) pending_install: bool,

    pub(crate) share_import_text: String,
    pub(crate) pending_notification_id: Option<String>,

    // Phase 7: .arch modules, i18n, extra pages.
    pub(crate) arch: Arc<moodify_clients::arch::ArchModuleManager>,
    pub(crate) arch_modules: Vec<moodify_clients::arch::ArchModuleInfo>,
    pub(crate) arch_import_path: String,
    pub(crate) locale_code: String,
    pub(crate) charts_tracks: Vec<Track>,
    pub(crate) charts_loading: bool,
    pub(crate) charts_country_input: String,
    pub(crate) podcast_subscriptions: Vec<moodify_storage::PodcastSubscription>,
    pub(crate) podcast_episodes: HashMap<String, Vec<moodify_storage::PodcastEpisode>>,
    pub(crate) podcast_url_input: String,
    pub(crate) podcast_loading: bool,
    pub(crate) radio_tracks: Vec<Track>,
    pub(crate) radio_loading: bool,
    pub(crate) top_artists_cache: Vec<moodify_storage::TopArtist>,
    pub(crate) stats_total_plays: i32,
    pub(crate) stats_total_listened_sec: i32,
    pub(crate) profile: moodify_storage::UserProfile,
    pub(crate) profile_name_input: String,
    pub(crate) profile_bio_input: String,
    pub(crate) profile_avatar_path_input: String,
    pub(crate) artist_name: String,
    pub(crate) page_before_fullscreen: Page,
    pub(crate) notifications: moodify_clients::notifications::NotificationStore,
    pub(crate) local_import_path: String,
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
    let top_artists = stats.top_artists(10, 0);
    let podcast_subscriptions = library.podcast_subscriptions();
    let mut podcast_episodes: HashMap<String, Vec<moodify_storage::PodcastEpisode>> =
        HashMap::new();
    for subscription in &podcast_subscriptions {
        podcast_episodes.insert(
            subscription.feed_url.clone(),
            library.podcast_episodes(&subscription.feed_url),
        );
    }
    LibrarySnapshotData {
        playlists,
        liked,
        by_playlist,
        top_tracks,
        top_artists,
        total_plays: stats.total_plays(0),
        total_listened_sec: stats.total_listened_sec(0),
        podcast_subscriptions,
        podcast_episodes,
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
        let (smtc_tx_raw, smtc_rx) = mpsc::channel::<crate::platform::SmtcAction>();
        let smtc_tx = Arc::new(Mutex::new(smtc_tx_raw));
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .ok();
        let lyrics_cache = LyricsCache::new(data_dir.join("lyrics-cache.json"));
        let liked = library.liked_tracks();
        let liked_keys: HashSet<String> =
            liked.iter().map(|t| track_key(t).to_lowercase()).collect();
        let discord_enabled = settings.get_bool("discord/enabled").unwrap_or(true);
        let discord_app_id = settings
            .get_string("discord/applicationId")
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| moodify_clients::discord::DEFAULT_APPLICATION_ID.to_string());
        let discord_account = settings
            .get_string("discord/accountName")
            .unwrap_or_default();
        let arch = moodify_clients::arch::ArchModuleManager::shared(
            data_dir.join("modules"),
            settings.clone(),
        );
        let arch_modules = arch.modules();
        let locale_code = crate::i18n::resolve_locale(
            &settings.get_string("moodify/language").unwrap_or_default(),
        );
        let charts_country_input = settings
            .get_string("moodify/charts/country")
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "US".to_string());
        let notifications =
            moodify_clients::notifications::NotificationStore::new(settings.clone());
        let profile = moodify_storage::UserProfile::new(data_dir.join("profile.json"));
        let profile_name_input = profile.local_name().to_string();
        let profile_bio_input = profile.bio().to_string();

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
            launch_args_pending: options.launch_args.clone(),
            waker: None,
            server_started: false,
            foreground_pending: false,
            hwnd: 0,
            smtc: None,
            smtc_tx,
            smtc_rx,
            smtc_failed: false,
            smtc_track_key: String::new(),
            smtc_last_playing: None,
            smtc_last_pos_ms: -1,
            smtc_last_dur_ms: -1,
            smtc_last_shuffle_repeat: (false, -1),
            smtc_artwork_dirty: false,
            artwork_pixels: HashMap::new(),
            track_started_epoch: 0,
            discord_enabled,
            discord_app_id,
            discord_account,
            discord_status: String::new(),
            discord_tx: None,
            discord_nonce: 0,
            update_available: None,
            update_status: String::new(),
            update_busy: false,
            downloaded_update: None,
            pending_install: false,
            share_import_text: String::new(),
            pending_notification_id: None,
            arch,
            arch_modules,
            arch_import_path: String::new(),
            locale_code,
            charts_tracks: Vec::new(),
            charts_loading: false,
            charts_country_input,
            podcast_subscriptions: Vec::new(),
            podcast_episodes: HashMap::new(),
            podcast_url_input: String::new(),
            podcast_loading: false,
            radio_tracks: Vec::new(),
            radio_loading: false,
            top_artists_cache: Vec::new(),
            stats_total_plays: 0,
            stats_total_listened_sec: 0,
            profile,
            profile_name_input,
            profile_bio_input,
            profile_avatar_path_input: String::new(),
            artist_name: String::new(),
            page_before_fullscreen: Page::Home,
            notifications,
            local_import_path: String::new(),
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

    fn arch_provider(&self) -> Arc<dyn moodify_audio::resolver::ArchProvider> {
        let arch: Arc<dyn moodify_audio::resolver::ArchProvider> = self.arch.clone();
        arch
    }

    fn spawn_resolve(&self, track: Track, generation: u16) {
        let Some(runtime) = &self.runtime else {
            return;
        };
        let quality_index = self.quality_index;
        let offline_only = self.offline_only;
        let arch = self.arch_provider();
        let tx = self.tx.clone();
        let pending = self.pending.clone();
        pending.fetch_add(1, Ordering::Relaxed);
        runtime.spawn(async move {
            let result = tokio::task::spawn_blocking(move || {
                let resolver = Resolver {
                    quality_index,
                    offline_only,
                    arch: Some(arch),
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
        let arch = self.arch_provider();
        let pending = self.pending.clone();
        pending.fetch_add(1, Ordering::Relaxed);
        runtime.spawn(async move {
            let _ = tokio::task::spawn_blocking(move || {
                let resolver = Resolver {
                    quality_index,
                    arch: Some(arch),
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
        let mut providers = moodify_clients::lyrics::default_providers();
        providers.extend(self.arch.lyrics_providers());
        let tx = self.tx.clone();
        let pending = self.pending.clone();
        pending.fetch_add(1, Ordering::Relaxed);
        runtime.spawn(async move {
            let hit = race_lyrics(providers, query, &HashSet::new()).await;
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
        let arch = self.arch_provider();
        let tx = self.tx.clone();
        let pending = self.pending.clone();
        pending.fetch_add(1, Ordering::Relaxed);
        runtime.spawn(async move {
            let result = tokio::task::spawn_blocking(move || {
                let resolver = Resolver {
                    quality_index,
                    arch: Some(arch),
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
        self.track_started_epoch = moodify_storage::library::now_secs() - base_ms / 1000;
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
            RowAction::GoToArtist(name) => self.open_artist(name),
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
                    self.top_artists_cache = snap.top_artists;
                    self.stats_total_plays = snap.total_plays;
                    self.stats_total_listened_sec = snap.total_listened_sec;
                    self.podcast_subscriptions = snap.podcast_subscriptions;
                    self.podcast_episodes = snap.podcast_episodes;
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
                AppEvent::ExternalLaunch(lines) => {
                    self.handle_external_lines(lines);
                }
                AppEvent::UpdateChecked(result) => {
                    self.update_busy = false;
                    match result {
                        Ok(Some(release)) => {
                            self.notifications.add_update_notification(&release.tag);
                            self.update_status = format!(
                                "Update available: {} — download it from Settings.",
                                release.tag
                            );
                            let launch = crate::platform::notification_launch_argument(&format!(
                                "update:{}",
                                release.tag
                            ));
                            self.spawn_toast_show(
                                "Moodify update available".into(),
                                format!("Version {} is ready to install", release.tag),
                                launch,
                            );
                            self.toast(format!(
                                "Moodify {} is available — see Settings to install",
                                release.tag
                            ));
                            self.update_available = Some(release);
                        }
                        Ok(None) => {
                            self.update_status = format!(
                                "You're up to date (v{}).",
                                moodify_clients::updates::current_version()
                            );
                        }
                        Err(err) => {
                            self.update_status = format!("Update check failed: {err}");
                        }
                    }
                }
                AppEvent::UpdateDownloaded(result) => {
                    self.update_busy = false;
                    match result {
                        Ok(path) => {
                            self.update_status =
                                "Update downloaded — press Install update to apply it.".into();
                            self.downloaded_update = Some(path);
                        }
                        Err(err) => {
                            self.update_status = format!("Update download failed: {err}");
                            self.toast(format!("Update download failed: {err}"));
                        }
                    }
                }
                AppEvent::ChartsLoaded(tracks) => {
                    self.charts_loading = false;
                    if tracks.is_empty() {
                        self.toast("No chart tracks could be loaded right now");
                    }
                    self.charts_tracks = tracks;
                }
                AppEvent::PodcastFeedFetched { url, feed } => {
                    self.podcast_loading = false;
                    match feed {
                        Ok(feed) => {
                            let title = feed.title.clone();
                            let count = feed.episodes.len();
                            let artwork = feed.artwork_url.clone();
                            let mut episodes = feed.episodes;
                            for episode in &mut episodes {
                                episode.feed_url = url.clone();
                            }
                            let url_for_write = url.clone();
                            let toast_title = title.clone();
                            self.spawn_library_write(move |library| {
                                library.add_podcast_subscription(&url_for_write, &title, &artwork);
                                library.upsert_podcast_episodes(&url_for_write, &episodes);
                                library.touch_podcast_checked(
                                    &url_for_write,
                                    moodify_storage::library::now_secs(),
                                );
                            });
                            self.toast(format!("Subscribed to {toast_title} ({count} episodes)"));
                        }
                        Err(err) => self.toast(format!("Could not load podcast feed: {err}")),
                    }
                }
                AppEvent::RadioBuilt(tracks) => {
                    self.radio_loading = false;
                    if tracks.is_empty() {
                        self.toast("Not enough library songs to build radio yet");
                    } else {
                        self.radio_tracks = tracks.clone();
                        self.play_context(tracks, 0);
                    }
                }
                AppEvent::ArchModulesChanged => {
                    self.arch_modules = self.arch.modules();
                }
                AppEvent::LocalImportDone { name, count } => {
                    self.toast(format!("Imported {count} songs from {name}"));
                }
                AppEvent::ArchImportDone(result) => {
                    self.arch_modules = self.arch.modules();
                    match result {
                        Ok(()) => self.toast("Module imported"),
                        Err(err) => self.toast(format!("Module import failed: {err}")),
                    }
                }
                AppEvent::DiscordAuthDone(result) => match result {
                    Ok(name) => {
                        self.discord_account = name.clone();
                        self.discord_status = "Connected to Discord.".into();
                        self.toast(if name.is_empty() {
                            "Connected to Discord".to_string()
                        } else {
                            format!("Connected to Discord as {name}")
                        });
                    }
                    Err(err) => {
                        self.discord_status = err.clone();
                        self.toast(err);
                    }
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

    // -- Phase 6: external launches, SMTC, Discord, updater ----------------

    fn handle_external_lines(&mut self, lines: Vec<String>) {
        self.foreground_pending = true;
        for raw in lines {
            let arg = raw.trim().to_string();
            if arg.is_empty() {
                continue;
            }
            if arg.starts_with("moodify://") {
                self.handle_share_link(&arg);
            } else if arg.starts_with("discord-") && arg.contains(":/authorize/callback") {
                self.handle_discord_callback(&arg);
            } else if let Some(id) = crate::platform::notification_id_from_launch_argument(&arg) {
                self.notifications.mark_read(&id);
                self.pending_notification_id = Some(id.clone());
                self.toast(format!("Opening notification: {id}"));
            }
        }
    }

    pub(crate) fn handle_share_link(&mut self, link: &str) {
        match moodify_storage::decode_share_link(link) {
            Ok(shared) => {
                let title = shared.title.clone();
                let tracks: Vec<Track> = shared
                    .tracks
                    .iter()
                    .map(moodify_storage::track_from_shared)
                    .collect();
                let count = tracks.len();
                let toast_title = title.clone();
                self.spawn_library_write(move |library| {
                    let id = library.create_playlist(&title, "");
                    if id > 0 {
                        library.add_tracks(id, &tracks);
                    }
                });
                self.toast(format!(
                    "Imported playlist \"{toast_title}\" ({count} songs)"
                ));
            }
            Err(err) => self.toast(format!("Could not open share link: {err}")),
        }
    }

    pub(crate) fn tr(&self, source: &str) -> String {
        crate::i18n::translate(&self.locale_code, source)
    }

    pub(crate) fn set_language(&mut self, setting_code: &str) {
        self.settings.set_string("moodify/language", setting_code);
        self.locale_code = crate::i18n::resolve_locale(setting_code);
    }

    pub(crate) fn open_artist(&mut self, name: String) {
        self.artist_name = name;
        let nav = self.nav_selected;
        self.set_page(Page::Artist, nav);
    }

    pub(crate) fn artist_tracks(&self) -> Vec<Track> {
        let wanted = self.artist_name.trim().to_lowercase();
        if wanted.is_empty() {
            return Vec::new();
        }
        let mut seen: HashSet<String> = HashSet::new();
        let mut out = Vec::new();
        let mut consider = |tracks: &[Track]| {
            for track in tracks {
                if track.artist.trim().to_lowercase() == wanted
                    && seen.insert(track_dedupe_key(track))
                {
                    out.push(track.clone());
                }
            }
        };
        consider(&self.liked_tracks);
        for tracks in self.tracks_by_playlist.values() {
            consider(tracks);
        }
        consider(&self.history);
        let top: Vec<Track> = self
            .top_tracks_cache
            .iter()
            .map(|top| top.track.clone())
            .collect();
        consider(&top);
        consider(&self.charts_tracks);
        consider(&self.radio_tracks);
        out
    }

    pub(crate) fn spawn_charts_load(&mut self) {
        let Some(runtime) = &self.runtime else {
            self.toast("Background tasks unavailable");
            return;
        };
        let country = self.charts_country_input.trim().to_string();
        self.settings.set_string("moodify/charts/country", &country);
        self.charts_loading = true;
        let tx = self.tx.clone();
        let pending = self.pending.clone();
        pending.fetch_add(1, Ordering::Relaxed);
        runtime.spawn(async move {
            let client = reqwest::Client::builder()
                .timeout(Duration::from_secs(15))
                .build()
                .unwrap_or_default();
            let mut tracks = Vec::new();
            if let Ok(response) = client
                .get(moodify_clients::charts::itunes_chart_url(&country))
                .header("User-Agent", "Moodify/0.2")
                .send()
                .await
            {
                if let Ok(bytes) = response.bytes().await {
                    tracks = moodify_clients::charts::parse_itunes_chart(&bytes);
                }
            }
            if tracks.is_empty() {
                if let Ok(response) = client
                    .get(moodify_clients::charts::DEEZER_CHART_URL)
                    .send()
                    .await
                {
                    if let Ok(bytes) = response.bytes().await {
                        tracks = moodify_clients::charts::parse_deezer_chart(&bytes);
                    }
                }
            }
            for track in &mut tracks {
                track.ensure_display_data();
            }
            let _ = tx.send(AppEvent::ChartsLoaded(tracks));
            pending.fetch_sub(1, Ordering::Relaxed);
        });
    }

    pub(crate) fn spawn_podcast_fetch(&mut self, url: String) {
        let Some(runtime) = &self.runtime else {
            self.toast("Background tasks unavailable");
            return;
        };
        self.podcast_loading = true;
        let tx = self.tx.clone();
        let pending = self.pending.clone();
        pending.fetch_add(1, Ordering::Relaxed);
        runtime.spawn(async move {
            let client = reqwest::Client::builder()
                .timeout(Duration::from_secs(20))
                .build()
                .unwrap_or_default();
            let feed = moodify_clients::podcasts::fetch_feed(&client, &url).await;
            let _ = tx.send(AppEvent::PodcastFeedFetched { url, feed });
            pending.fetch_sub(1, Ordering::Relaxed);
        });
    }

    pub(crate) fn spawn_radio_build(&mut self) {
        let Some(runtime) = &self.runtime else {
            self.toast("Background tasks unavailable");
            return;
        };
        let mut candidates: Vec<Track> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        let mut consider = |tracks: &[Track]| {
            for track in tracks {
                if seen.insert(track_dedupe_key(track)) {
                    candidates.push(track.clone());
                }
            }
        };
        consider(&self.liked_tracks.clone());
        let playlist_tracks: Vec<Track> = self
            .tracks_by_playlist
            .values()
            .flat_map(|tracks| tracks.iter().cloned())
            .collect();
        consider(&playlist_tracks);
        consider(&self.history.clone());
        let Some(seed) = self
            .current_track()
            .or_else(|| self.top_tracks_cache.first().map(|top| top.track.clone()))
            .or_else(|| candidates.first().cloned())
        else {
            self.toast("Play something or like a song first, then build radio from your library");
            return;
        };
        let liked_keys = self.liked_keys.clone();
        let offline_only = self.offline_only;
        let library = self.library.clone();
        let stats = self.stats.clone();
        let tx = self.tx.clone();
        let pending = self.pending.clone();
        self.radio_loading = true;
        pending.fetch_add(1, Ordering::Relaxed);
        runtime.spawn(async move {
            let tracks = tokio::task::spawn_blocking(move || {
                let bonuses = stats.scoring_bonuses(&candidates);
                let bonus_by_key: HashMap<String, i32> = candidates
                    .iter()
                    .zip(bonuses.iter())
                    .map(|(track, bonus)| (track_key(track), *bonus))
                    .collect();
                let prefs = moodify_clients::radio::RadioPreferences {
                    hidden_track_keys: library
                        .taste_feedback_key_set(moodify_storage::TasteFeedbackKind::Hide),
                    disliked_track_keys: library
                        .taste_feedback_key_set(moodify_storage::TasteFeedbackKind::Dislike),
                    banned_artist_keys: library
                        .taste_feedback_key_set(moodify_storage::TasteFeedbackKind::BanArtist),
                    liked_track_keys: liked_keys,
                    bonus_by_key,
                    offline_only,
                };
                moodify_clients::radio::build_track_radio(&seed, &candidates, &prefs, 25)
            })
            .await
            .unwrap_or_default();
            let _ = tx.send(AppEvent::RadioBuilt(tracks));
            pending.fetch_sub(1, Ordering::Relaxed);
        });
    }

    pub(crate) fn spawn_arch_reload(&self) {
        let Some(runtime) = &self.runtime else { return };
        let manager = self.arch.clone();
        let tx = self.tx.clone();
        let pending = self.pending.clone();
        pending.fetch_add(1, Ordering::Relaxed);
        runtime.spawn(async move {
            let _ = tokio::task::spawn_blocking(move || manager.reload_modules()).await;
            let _ = tx.send(AppEvent::ArchModulesChanged);
            pending.fetch_sub(1, Ordering::Relaxed);
        });
    }

    pub(crate) fn spawn_arch_import(&self, path: String) {
        let Some(runtime) = &self.runtime else {
            return;
        };
        let manager = self.arch.clone();
        let tx = self.tx.clone();
        let pending = self.pending.clone();
        pending.fetch_add(1, Ordering::Relaxed);
        runtime.spawn(async move {
            let result =
                tokio::task::spawn_blocking(move || manager.import_module_file(Path::new(&path)))
                    .await
                    .unwrap_or_else(|e| Err(e.to_string()));
            let _ = tx.send(AppEvent::ArchImportDone(result));
            pending.fetch_sub(1, Ordering::Relaxed);
        });
    }

    pub(crate) fn spawn_local_import(&self, folder: String) {
        let Some(runtime) = &self.runtime else {
            return;
        };
        let library = self.library.clone();
        let stats = self.stats.clone();
        let tx = self.tx.clone();
        let pending = self.pending.clone();
        pending.fetch_add(1, Ordering::Relaxed);
        runtime.spawn(async move {
            let imported = tokio::task::spawn_blocking(move || {
                let tracks = moodify_clients::localimport::import_folder(&folder);
                let name = Path::new(&folder)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| folder.clone());
                let playlist_id = library.create_playlist(&name, "");
                let count = if playlist_id > 0 {
                    library.add_tracks(playlist_id, &tracks) as usize
                } else {
                    0
                };
                let snapshot = load_snapshot(&library, &stats);
                (snapshot, name, count)
            })
            .await;
            if let Ok((snapshot, name, count)) = imported {
                let _ = tx.send(AppEvent::LibrarySnapshot(snapshot));
                let _ = tx.send(AppEvent::LocalImportDone { name, count });
            }
            pending.fetch_sub(1, Ordering::Relaxed);
        });
    }

    fn poll_smtc_actions(&mut self) {
        while let Ok(action) = self.smtc_rx.try_recv() {
            self.apply_smtc_action(action);
        }
    }

    fn apply_smtc_action(&mut self, action: crate::platform::SmtcAction) {
        use crate::platform::SmtcAction;
        match action {
            SmtcAction::Play => {
                if !self.want_playing {
                    self.toggle_play_pause();
                }
            }
            SmtcAction::Pause | SmtcAction::Stop => {
                if self.want_playing {
                    self.toggle_play_pause();
                }
            }
            SmtcAction::Previous => self.previous_track(),
            SmtcAction::Next => self.next_track(),
            SmtcAction::FastForward => {
                let duration_ms = self.current_duration_ms();
                let target_secs =
                    (self.current_position_ms / 1000 + 10).min((duration_ms / 1000).max(0));
                self.seek_to_ms(target_secs * 1000);
            }
            SmtcAction::Rewind => {
                self.seek_to_ms((self.current_position_ms - 10_000).max(0));
            }
            SmtcAction::Seek(ms) => self.seek_to_ms(ms.max(0)),
            SmtcAction::SetShuffle(on) => {
                if self.shuffle != on {
                    self.set_shuffle(on);
                }
            }
            SmtcAction::SetRepeat(mode) => {
                let target = RepeatMode::from_i32(mode);
                if self.repeat != target {
                    self.set_repeat(target);
                }
            }
        }
    }

    fn smtc_thumbnail_path(&self, track: &Track) -> Option<PathBuf> {
        let dir = self.data_dir.join("cache").join("smtc");
        std::fs::create_dir_all(&dir).ok()?;
        let key_src = format!("{}|{}|{}", track.cover_key, track.title, track.artist);
        let digest = Sha256::digest(key_src.as_bytes());
        let hash: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
        let path = dir.join(format!("{hash}.png"));
        let pixels = if !track.artwork_url.is_empty() {
            self.artwork_pixels.get(track.artwork_url.trim()).cloned()
        } else {
            None
        };
        let (width, height, rgba) = match pixels {
            Some(pixels) => pixels,
            None => {
                let key = if track.cover_key.is_empty() {
                    track_key(track)
                } else {
                    track.cover_key.clone()
                };
                placeholder_rgba(&key)
            }
        };
        let image = image::RgbaImage::from_raw(width, height, rgba)?;
        let resized = image::DynamicImage::ImageRgba8(image).resize(
            256,
            256,
            image::imageops::FilterType::Triangle,
        );
        resized.save(&path).ok()?;
        Some(path)
    }

    fn publish_discord_activity(&mut self, track: &Track) {
        let Some(tx) = &self.discord_tx else { return };
        self.discord_nonce = self.discord_nonce.wrapping_add(1);
        let payload = crate::discord_loop::activity_payload(
            &track.title,
            &track.artist,
            &track.album,
            self.track_started_epoch,
            &track.artwork_url,
            track.duration_sec,
            self.discord_nonce,
        );
        let _ = tx.send(payload);
    }

    fn publish_platform_state(&mut self) {
        let track = self.current_track();
        let key_now = track
            .as_ref()
            .map(|t| format!("{}|{}", track_key(t), t.id))
            .unwrap_or_default();
        let playing = self.want_playing && self.loaded_generation != 0;

        if self.smtc.is_none() && !self.smtc_failed && track.is_some() && self.hwnd != 0 {
            match crate::platform::smtc_ensure(self.hwnd, &self.settings, &self.smtc_tx) {
                Some(session) => {
                    self.smtc = Some(session);
                    self.smtc_track_key.clear();
                    self.smtc_last_shuffle_repeat = (false, -1);
                }
                None => self.smtc_failed = true,
            }
        }

        let track_changed = key_now != self.smtc_track_key;
        if track_changed || self.smtc_artwork_dirty {
            self.smtc_artwork_dirty = false;
            if let Some(session) = &self.smtc {
                if let Some(current) = &track {
                    let thumb = self.smtc_thumbnail_path(current);
                    if !session.publish_display(
                        &current.title,
                        &current.artist,
                        &current.album,
                        thumb.as_deref(),
                    ) {
                        self.smtc = None;
                        self.smtc_failed = true;
                    }
                }
            }
            if track_changed {
                self.smtc_track_key = key_now.clone();
                self.smtc_last_playing = None;
                self.smtc_last_pos_ms = -1;
                self.smtc_last_dur_ms = -1;
                if let Some(current) = &track {
                    self.publish_discord_activity(current);
                }
            }
        }

        let mut session_died = false;
        if let Some(session) = &self.smtc {
            if self.smtc_last_playing != Some(playing) {
                if session.publish_status(track.is_some(), playing) {
                    self.smtc_last_playing = Some(playing);
                } else {
                    session_died = true;
                }
            }
            if !session_died {
                let shuffle_repeat = (self.shuffle, self.repeat.as_i32());
                if shuffle_repeat != self.smtc_last_shuffle_repeat
                    && session.publish_shuffle_repeat(shuffle_repeat.0, shuffle_repeat.1)
                {
                    self.smtc_last_shuffle_repeat = shuffle_repeat;
                }
            }
        }
        if session_died {
            self.smtc = None;
            self.smtc_failed = true;
        }

        if playing && self.smtc.is_some() {
            let position = self.current_position_ms;
            let duration = self.current_duration_ms();
            if duration > 0
                && ((position - self.smtc_last_pos_ms).abs() >= 1000
                    || duration != self.smtc_last_dur_ms)
            {
                let ok = self
                    .smtc
                    .as_ref()
                    .map(|session| session.publish_timeline(position, duration))
                    .unwrap_or(false);
                if ok {
                    self.smtc_last_pos_ms = position;
                    self.smtc_last_dur_ms = duration;
                } else {
                    self.smtc = None;
                    self.smtc_failed = true;
                }
            }
        }
    }

    fn start_discord_loop(&mut self) {
        if self.discord_tx.is_some() {
            return;
        }
        let (tx, rx) = crate::discord_loop::cmd_sender();
        crate::discord_loop::spawn_loop(self.discord_app_id.clone(), rx);
        self.discord_tx = Some(tx);
    }

    pub(crate) fn set_discord_enabled(&mut self, on: bool) {
        self.discord_enabled = on;
        self.settings.set_bool("discord/enabled", on);
        if on {
            self.start_discord_loop();
        } else {
            self.discord_tx = None;
        }
    }

    pub(crate) fn prepare_discord_auth(&mut self) -> Option<String> {
        if self.discord_app_id.trim().is_empty() {
            self.discord_status = "Set a Discord Application ID first.".into();
            return None;
        }
        let verifier = crate::platform::random_auth_string(64);
        let state = crate::platform::random_auth_string(32);
        moodify_storage::secrets::write_secret(&self.settings, "discord/authVerifier", &verifier);
        moodify_storage::secrets::write_secret(&self.settings, "discord/authState", &state);
        crate::platform::register_discord_protocol_handler(&self.discord_app_id);
        let challenge =
            moodify_storage::b64::encode_url_no_pad(&Sha256::digest(verifier.as_bytes()));
        self.discord_status = "Opening your browser so you can authorize Discord…".into();
        Some(moodify_clients::discord::authorize_url(
            &self.discord_app_id,
            &state,
            &challenge,
        ))
    }

    pub(crate) fn sign_out_discord(&mut self) {
        for key in [
            "discord/accessToken",
            "discord/refreshToken",
            "discord/authVerifier",
            "discord/authState",
        ] {
            moodify_storage::secrets::remove_secret(&self.settings, key);
        }
        for key in [
            "discord/tokenApplicationId",
            "discord/expiresAt",
            "discord/accountName",
            "discord/accountUsername",
            "discord/accountAvatarUrl",
        ] {
            self.settings.remove(key);
        }
        self.discord_account.clear();
        self.discord_status = "Signed out of Discord.".into();
        self.toast("Signed out of Discord");
    }

    fn handle_discord_callback(&mut self, arg: &str) {
        let query = arg.split_once('?').map(|(_, q)| q).unwrap_or("");
        let mut params: HashMap<String, String> = HashMap::new();
        for pair in query.split('&') {
            if let Some((key, value)) = pair.split_once('=') {
                params.insert(percent_decode(key), percent_decode(value));
            }
        }
        let stored_state =
            moodify_storage::secrets::read_secret(&self.settings, "discord/authState");
        let verifier =
            moodify_storage::secrets::read_secret(&self.settings, "discord/authVerifier");
        let code = params.get("code").cloned().unwrap_or_default();
        let state_ok = !stored_state.is_empty()
            && params.get("state").map(|s| s.as_str()) == Some(stored_state.as_str());
        if code.is_empty() || !state_ok || verifier.is_empty() {
            moodify_storage::secrets::remove_secret(&self.settings, "discord/authVerifier");
            moodify_storage::secrets::remove_secret(&self.settings, "discord/authState");
            let detail = params
                .get("error_description")
                .or_else(|| params.get("error"))
                .cloned()
                .unwrap_or_else(|| {
                    "authorization state mismatch — start the sign-in again from Settings."
                        .to_string()
                });
            self.discord_status = format!("Discord authorization failed: {detail}");
            self.toast(format!("Discord authorization failed: {detail}"));
            return;
        }
        self.discord_status = "Exchanging the Discord authorization code…".into();
        let Some(runtime) = &self.runtime else { return };
        let app_id = self.discord_app_id.clone();
        let settings = self.settings.clone();
        let tx = self.tx.clone();
        let pending = self.pending.clone();
        pending.fetch_add(1, Ordering::Relaxed);
        runtime.spawn(async move {
            let result = exchange_discord_code(settings.clone(), &app_id, &code, &verifier).await;
            moodify_storage::secrets::remove_secret(&settings, "discord/authVerifier");
            moodify_storage::secrets::remove_secret(&settings, "discord/authState");
            let _ = tx.send(AppEvent::DiscordAuthDone(result));
            pending.fetch_sub(1, Ordering::Relaxed);
        });
    }

    pub(crate) fn spawn_update_check(&mut self) {
        if self.update_busy {
            return;
        }
        let Some(runtime) = &self.runtime else {
            self.toast("Background tasks unavailable");
            return;
        };
        self.update_busy = true;
        self.update_status = "Checking for updates…".into();
        let repo = self
            .settings
            .get_string("moodify/updateRepo")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Novencry/Moodify-Music-Streaming-plaform".to_string());
        let tx = self.tx.clone();
        let pending = self.pending.clone();
        pending.fetch_add(1, Ordering::Relaxed);
        runtime.spawn(async move {
            let client = reqwest::Client::builder()
                .timeout(Duration::from_secs(15))
                .build()
                .unwrap_or_default();
            let result = moodify_clients::updates::check_for_updates(&client, &repo).await;
            let _ = tx.send(AppEvent::UpdateChecked(result));
            pending.fetch_sub(1, Ordering::Relaxed);
        });
    }

    pub(crate) fn spawn_update_download(&mut self) {
        let Some(update) = self.update_available.clone() else {
            return;
        };
        let Some(runtime) = &self.runtime else {
            self.toast("Background tasks unavailable");
            return;
        };
        self.update_busy = true;
        self.update_status = "Downloading update…".into();
        let file_name = update
            .download_url
            .rsplit('/')
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or("MoodifyUpdater.exe")
            .to_string();
        let path = std::env::temp_dir().join(file_name);
        let tx = self.tx.clone();
        let pending = self.pending.clone();
        pending.fetch_add(1, Ordering::Relaxed);
        runtime.spawn(async move {
            let fetched = async {
                let client = reqwest::Client::builder()
                    .timeout(Duration::from_secs(120))
                    .build()
                    .map_err(|e| e.to_string())?;
                let bytes = client
                    .get(&update.download_url)
                    .send()
                    .await
                    .map_err(|e| e.to_string())?
                    .bytes()
                    .await
                    .map_err(|e| e.to_string())?;
                let write_path = path.clone();
                tokio::task::spawn_blocking(move || std::fs::write(&write_path, &bytes))
                    .await
                    .map_err(|e| e.to_string())?
                    .map_err(|e| e.to_string())?;
                Ok::<PathBuf, String>(path)
            }
            .await;
            let _ = tx.send(AppEvent::UpdateDownloaded(fetched));
            pending.fetch_sub(1, Ordering::Relaxed);
        });
    }

    fn launch_updater(&self) -> bool {
        let Some(path) = &self.downloaded_update else {
            return false;
        };
        let is_updater = path
            .file_name()
            .map(|n| {
                n.to_string_lossy()
                    .to_lowercase()
                    .ends_with("moodifyupdater.exe")
            })
            .unwrap_or(false);
        let mut command = std::process::Command::new(path);
        if is_updater {
            if let Some(dir) = std::env::current_exe()
                .ok()
                .and_then(|exe| exe.parent().map(|p| p.to_path_buf()))
            {
                command.arg("--install-dir").arg(dir).arg("--from-app");
            }
        }
        command.spawn().is_ok()
    }

    fn spawn_toast_show(&self, title: String, subtitle: String, launch_arg: String) {
        let Some(runtime) = &self.runtime else { return };
        let settings = self.settings.clone();
        let pending = self.pending.clone();
        pending.fetch_add(1, Ordering::Relaxed);
        runtime.spawn(async move {
            let _ = tokio::task::spawn_blocking(move || {
                crate::platform::show_toast(&settings, &title, &subtitle, &launch_arg, None);
            })
            .await;
            pending.fetch_sub(1, Ordering::Relaxed);
        });
    }
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
            if let Ok(value) = u8::from_str_radix(hex, 16) {
                out.push(value);
                i += 3;
                continue;
            }
        }
        out.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Discord authorization-code exchange + account fetch (port of
/// `exchangeCode`/`fetchAccount`): persists tokens to the secret store
/// and account labels to settings, returns the display name.
async fn exchange_discord_code(
    settings: SettingsStore,
    application_id: &str,
    code: &str,
    verifier: &str,
) -> Result<String, String> {
    use serde_json::Value;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(12))
        .build()
        .map_err(|e| e.to_string())?;
    let form = [
        ("grant_type", "authorization_code"),
        ("code", code),
        (
            "redirect_uri",
            &moodify_clients::discord::redirect_uri_for(application_id),
        ),
        ("client_id", application_id),
        ("code_verifier", verifier),
    ];
    let value: Value = client
        .post(moodify_clients::discord::TOKEN_URL)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .form(&form)
        .send()
        .await
        .map_err(|e| e.to_string())?
        .json()
        .await
        .map_err(|e| e.to_string())?;
    let access_token = value
        .get("access_token")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    if access_token.is_empty() {
        return Err(format!("Discord token exchange failed: {value}"));
    }
    let refresh_token = value
        .get("refresh_token")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let expires_in = value
        .get("expires_in")
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    moodify_storage::secrets::write_secret(&settings, "discord/accessToken", &access_token);
    if !refresh_token.is_empty() {
        moodify_storage::secrets::write_secret(&settings, "discord/refreshToken", &refresh_token);
    }
    settings.set_string("discord/tokenApplicationId", application_id);
    if expires_in > 0 {
        settings.set_i64(
            "discord/expiresAt",
            moodify_storage::library::now_secs() + expires_in,
        );
    }
    // Account label (best-effort, like the C++).
    let mut account_name = String::new();
    if let Ok(user) = client
        .get(moodify_clients::discord::USER_URL)
        .bearer_auth(&access_token)
        .send()
        .await
    {
        if let Ok(user) = user.json::<Value>().await {
            let username = user
                .get("username")
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            let display = user
                .get("global_name")
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            account_name = if display.is_empty() {
                username.to_string()
            } else {
                display.to_string()
            };
            settings.set_string("discord/accountName", &account_name);
            settings.set_string("discord/accountUsername", username);
            let avatar_url = discord_avatar_url(&user);
            if !avatar_url.is_empty() {
                settings.set_string("discord/accountAvatarUrl", &avatar_url);
            }
        }
    }
    Ok(account_name)
}

fn discord_avatar_url(user: &serde_json::Value) -> String {
    let id = user.get("id").and_then(|v| v.as_str()).unwrap_or_default();
    if id.is_empty() {
        return String::new();
    }
    let avatar = user
        .get("avatar")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    if !avatar.is_empty() {
        let extension = if avatar.starts_with("a_") {
            "gif"
        } else {
            "png"
        };
        format!("https://cdn.discordapp.com/avatars/{id}/{avatar}.{extension}?size=256")
    } else {
        let discriminator = user
            .get("discriminator")
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(0);
        let index = if discriminator > 0 {
            discriminator % 6
        } else {
            (id.parse::<i64>().unwrap_or(0) >> 22) % 6
        };
        format!("https://cdn.discordapp.com/embed/avatars/{index}.png")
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

        // Phase 6: single-instance forwarder server (wakes the UI via
        // the rust-glass waker), Discord presence loop, update check.
        self.waker = ctx.waker();
        if !crate::platform::allow_multiple_instances() && !self.server_started {
            self.server_started = true;
            let tx = self.tx.clone();
            let waker = self.waker.clone();
            crate::platform::start_single_instance_server(move |lines| {
                let _ = tx.send(AppEvent::ExternalLaunch(lines));
                if let Some(waker) = &waker {
                    waker.wake();
                }
            });
        }
        if self.discord_enabled {
            self.start_discord_loop();
        }
        if self
            .settings
            .get_bool("moodify/autoUpdateCheck")
            .unwrap_or(true)
        {
            self.spawn_update_check();
        }
    }

    fn window_created(&mut self, window: &rust_glass::winit::window::Window) {
        use rust_glass::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
        if let Ok(handle) = window.window_handle() {
            if let RawWindowHandle::Win32(win32) = handle.as_raw() {
                self.hwnd = win32.hwnd.get();
            }
        }
    }

    fn update(&mut self, ctx: &mut Context, info: &FrameInfo) {
        self.poll_bridge();
        self.poll_engine();
        self.poll_timers();
        if !self.launch_args_pending.is_empty() {
            let lines = std::mem::take(&mut self.launch_args_pending);
            self.handle_external_lines(lines);
        }
        self.poll_smtc_actions();
        self.publish_platform_state();
        if self.foreground_pending {
            self.foreground_pending = false;
            ctx.show_window();
        }
        if self.pending_install {
            self.pending_install = false;
            if self.launch_updater() {
                ctx.host_commands
                    .push(rust_glass::context::HostCommand::Close);
            } else {
                self.toast("Could not start the installer");
            }
        }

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
            launch_args: Vec::new(),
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
            launch_args: Vec::new(),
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
