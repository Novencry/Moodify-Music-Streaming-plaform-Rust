//! Self-contained background player service: context/queue/shuffle/repeat state,
//! audio fetching/caching/decoding and output. UI layers only send commands and
//! read immutable snapshots.

use moodify_audio_engine::{DecodedAudio, FfmpegDecoder, PacketDecoder, Player as AudioOutput, StreamDecoder};
pub use moodify_audio_engine::{find_ffmpeg, EQ_BANDS, EQ_FREQUENCIES, EQ_MAX_DB};
pub use moodify_audio_engine::{eq::{DspSettings, EqConfig, EqEffect, EqShared, BASIC, PRO_FREQ}, Spectrum};
use moodify_spotify::catalog::{self, Track};
use moodify_spotify::{ApiClient, AudioCache, AuthSession, SpClient, SpotifyError};

/// How many consecutive license-restricted tracks auto-advance may skip before
/// stopping with the last error.
const MAX_AUTO_SKIPS: u8 = 8;

fn license_restricted(err: &SpotifyError) -> bool {
    matches!(err, SpotifyError::Status { status, .. } if *status == 403)
}
use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RepeatMode {
    Off,
    Context,
    Track,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpcomingSource {
    /// Index in the user queue (`play next` / `add to queue`).
    UserQueue(usize),
    /// Index in the active playback context.
    Context(usize),
    /// Index in the autoplay continuation appended after the context.
    Autoplay(usize),
}

#[derive(Clone, Debug)]
pub struct UpcomingItem {
    pub source: UpcomingSource,
    pub track: Track,
}

#[derive(Clone)]
pub struct PlayerState {
    pub now_playing: Option<Track>,
    pub context_uri: String,
    pub context_label: String,
    pub context_len: usize,
    pub context_revision: u64,
    pub context_index: usize,
    pub shuffle: bool,
    pub repeat: RepeatMode,
    pub auto_advance: bool,
    pub audio_loading: bool,
    pub playing: bool,
    pub paused: bool,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub volume: f32,
    pub finished_serial: u64,
    /// Manual Next reached the end without a playable continuation.
    pub empty_next_serial: u64,
    pub error_serial: u64,
    pub error: Option<String>,
    pub format_label: String,
    /// The current Spotify song is playing from YouTube, so Spotify must
    /// not be told it was streamed there.
    pub from_youtube: bool,
    pub dj_level: f32,
    pub upcoming: Arc<Vec<UpcomingItem>>,
}

impl Default for PlayerState {
    fn default() -> Self {
        Self {
            now_playing: None,
            context_uri: String::new(),
            context_label: String::new(),
            context_len: 0,
            context_revision: 0,
            context_index: 0,
            shuffle: false,
            repeat: RepeatMode::Off,
            auto_advance: true,
            audio_loading: false,
            playing: false,
            paused: false,
            position_ms: 0,
            duration_ms: 0,
            volume: 0.8,
            finished_serial: 0,
            empty_next_serial: 0,
            error_serial: 0,
            error: None,
            format_label: String::new(),
            from_youtube: false,
            dj_level: 0.,
            upcoming: Arc::new(Vec::new()),
        }
    }
}

impl PlayerState {
    pub fn is_playing(&self) -> bool {
        self.playing && !self.paused && self.now_playing.is_some()
    }

    pub fn is_context_active(&self, uri: &str) -> bool {
        self.context_uri == uri && self.now_playing.is_some()
    }
}

/// Commands accepted by the player service.
pub enum PlayerCommand {
    #[cfg(test)]
    LoseDevice,
    /// Asks whether the output device rests.
    #[cfg(test)]
    DeviceRests(std::sync::mpsc::Sender<bool>),
    PlayContext {
        label: String,
        uri: String,
        tracks: Vec<Track>,
        start: usize,
    },
    PlayTrack(Track),
    Prefetch(String),
    TogglePause,
    SetPaused(bool),
    Transfer {
        label: String,
        uri: String,
        tracks: Vec<Track>,
        index: usize,
        position_ms: u64,
        paused: bool,
    },
    Next,
    Previous,
    SeekMs(u64),
    SetVolume(f32),
    SetEqualizer {
        enabled: bool,
        gains: [f32; EQ_BANDS],
    },
    ToggleShuffle,
    SetShuffle(bool),
    CycleRepeat,
    SetRepeat(RepeatMode),
    SetAutoAdvance(bool),
    SetBlockedArtists(Vec<String>),
    SetOutput(Option<String>),
    ClearQueue,
    PlayNext(Track),
    AddToQueue(Track),
    /// Plays the item at this index of the published `upcoming` snapshot.
    PlayUpcoming(usize),
    AppendDj { revision: u64, tracks: Vec<Track> },
    SkipDjSpeech(bool),
    /// Stop when this song has ended, with the next one ready but paused.
    StopAfterTrack(bool),
    Stop,
    /// Replaces the context/volume without starting playback (used for restore).
    Restore {
        label: String,
        uri: String,
        tracks: Vec<Track>,
        index: usize,
        position_ms: u64,
        volume: f32,
    },
}

/// What the player shows the app.
#[derive(Default)]
struct Shared {
    state: Mutex<Arc<PlayerState>>,
    /// What to call at the next change, see [`Player::on_change`].
    change: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Beats per minute of the songs that were played, by uri. `None` while a
    /// song is being measured and for one without a beat.
    tempos: Mutex<HashMap<String, Option<f32>>>,
}

impl Shared {
    fn get(&self) -> Arc<PlayerState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn set(&self, state: PlayerState) {
        *self.state.lock().unwrap_or_else(|e| e.into_inner()) = Arc::new(state);
        let change = self.change.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(call) = change {
            call()
        }
    }

    /// Measures the tempo of a song on a thread of its own, once.
    fn measure(self: &Arc<Self>, uri: &str, path: std::path::PathBuf) {
        let mut tempos = self.tempos.lock().unwrap_or_else(|e| e.into_inner());
        if tempos.contains_key(uri) {
            return;
        }
        tempos.insert(uri.to_owned(), None);
        drop(tempos);
        let (shared, uri) = (self.clone(), uri.to_owned());
        std::thread::spawn(move || {
            let bpm = open_file(&path, 0, None)
                .ok()
                .and_then(|mut song| moodify_audio_engine::tempo(&mut *song));
            if bpm.is_some() {
                shared.tempos.lock().unwrap_or_else(|e| e.into_inner()).insert(uri, bpm);
            }
        });
    }
}

/// A handle to the background player service.
#[derive(Clone)]
pub struct Player {
    eq: Arc<EqShared>,
    tx: Sender<PlayerCommand>,
    shared: Arc<Shared>,
}

impl Player {
    pub fn outputs() -> Vec<(String, String)> {
        AudioOutput::outputs()
    }
    pub fn spawn(session: AuthSession) -> Self {
        Self::spawn_with(session, AudioCache::default_dir())
    }

    pub fn spawn_with(session: AuthSession, cache: AudioCache) -> Self {
        let (tx, rx) = mpsc::channel::<PlayerCommand>();
        let shared = Arc::new(Shared::default());
        let shared2 = shared.clone();
        let eq = Arc::new(EqShared::new());
        let output_eq = eq.clone();
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("player runtime");
            let api = ApiClient::from_session(&session);
            let sp = SpClient::new(api);
            let engine = Engine::new(shared2, rx, sp, session, cache, rt, output_eq);
            engine.run();
        });
        Self { tx, shared, eq }
    }

    /// Cheap snapshot of the full player state.
    pub fn snapshot(&self) -> Arc<PlayerState> {
        self.shared.get()
    }

    /// Calls `call` once, on the player's thread, as soon as there is another
    /// state than `seen`. Returns false, and forgets `call`, if there already
    /// is. Only the last one given is kept.
    pub fn on_change(&self, seen: &Arc<PlayerState>, call: impl FnOnce() + Send + 'static) -> bool {
        let keep = |call| *self.shared.change.lock().unwrap_or_else(|e| e.into_inner()) = call;
        keep(Some(Box::new(call)));
        let current = Arc::ptr_eq(&self.shared.get(), seen);
        if !current {
            keep(None)
        }
        current
    }

    pub fn send(&self, cmd: PlayerCommand) {
        let _ = self.tx.send(cmd);
    }

    pub fn play_context(&self, label: String, uri: String, tracks: Vec<Track>, start: usize) {
        self.send(PlayerCommand::PlayContext {
            label,
            uri,
            tracks,
            start,
        });
    }

    pub fn play_track(&self, track: Track) {
        self.send(PlayerCommand::PlayTrack(track));
    }

    pub fn prefetch(&self, uri: &str) {
        if !uri.is_empty() {
            self.send(PlayerCommand::Prefetch(uri.to_string()));
        }
    }

    pub fn toggle_pause(&self) {
        self.send(PlayerCommand::TogglePause);
    }

    pub fn next(&self) {
        self.send(PlayerCommand::Next);
    }

    pub fn previous(&self) {
        self.send(PlayerCommand::Previous);
    }

    pub fn seek_ms(&self, ms: u64) {
        self.send(PlayerCommand::SeekMs(ms));
    }

    pub fn set_volume(&self, volume: f32) {
        self.send(PlayerCommand::SetVolume(volume));
    }

    pub fn set_equalizer(&self, enabled: bool, gains: [f32; EQ_BANDS]) {
        self.eq.set(enabled, &gains);
    }

    /// Grafted Moodify DSP around the EQ: ffmpeg loudnorm (`None` = off,
    /// LUFS units), duration-preserving pitch shift in semitones, and
    /// auto-advance crossfade length. Pitch glides to its new value in the
    /// audio that is playing. A loudnorm change reopens the current track at
    /// the same position; crossfade is read live by the engine loop.
    pub fn set_dsp(&self, loudnorm_target: Option<f32>, pitch_semitones: f32, crossfade_ms: u32) {
        self.eq.set_dsp(loudnorm_target, pitch_semitones, crossfade_ms);
    }

    pub fn dsp_settings(&self) -> DspSettings {
        self.eq.dsp_settings()
    }

    pub fn equalizer(&self) -> &EqShared {
        &self.eq
    }

    /// Beats per minute of a song this player has played, soon after it
    /// starts. `None` for live radio, songs on other devices and speech.
    pub fn tempo(&self, uri: &str) -> Option<f32> {
        let tempos = self.shared.tempos.lock().unwrap_or_else(|e| e.into_inner());
        tempos.get(uri).copied().flatten()
    }

    pub fn toggle_shuffle(&self) {
        self.send(PlayerCommand::ToggleShuffle);
    }

    pub fn set_shuffle(&self, on: bool) {
        self.send(PlayerCommand::SetShuffle(on));
    }

    pub fn cycle_repeat(&self) {
        self.send(PlayerCommand::CycleRepeat);
    }

    pub fn set_repeat(&self, mode: RepeatMode) {
        self.send(PlayerCommand::SetRepeat(mode));
    }

    pub fn set_auto_advance(&self, on: bool) {
        self.send(PlayerCommand::SetAutoAdvance(on));
    }

    pub fn set_blocked_artists(&self, artists: Vec<String>) {
        self.send(PlayerCommand::SetBlockedArtists(artists));
    }

    pub fn play_next(&self, track: Track) {
        self.send(PlayerCommand::PlayNext(track));
    }

    pub fn add_to_queue(&self, track: Track) {
        self.send(PlayerCommand::AddToQueue(track));
    }

    pub fn play_upcoming(&self, index: usize) {
        self.send(PlayerCommand::PlayUpcoming(index));
    }

    pub fn stop(&self) {
        self.send(PlayerCommand::Stop);
    }
}

/// Pure queue/context state machine, independent of audio I/O.
#[derive(Clone)]
pub struct QueueModel {
    pub context_tracks: Vec<Track>,
    pub context_label: String,
    pub context_uri: String,
    pub context_index: usize,
    pub shuffle: bool,
    pub repeat: RepeatMode,
    shuffle_order: Vec<usize>,
    shuffle_pos: usize,
    pub up_next: Vec<Track>,
    pub auto_advance: bool,
    autoplay_tracks: Vec<Track>,
    autoplay_next: usize,
    autoplay_current: Option<usize>,
    seen_uris: HashSet<String>,
    before_dj: Option<(bool, RepeatMode, bool)>,
    revision: u64,
    skip_dj_speech: bool,
    blocked_artists: HashSet<String>,
}

impl Default for QueueModel {
    fn default() -> Self {
        Self {
            context_tracks: Vec::new(),
            context_label: String::new(),
            context_uri: String::new(),
            context_index: 0,
            shuffle: false,
            repeat: RepeatMode::Off,
            shuffle_order: Vec::new(),
            shuffle_pos: 0,
            up_next: Vec::new(),
            auto_advance: true,
            autoplay_tracks: Vec::new(),
            autoplay_next: 0,
            autoplay_current: None,
            seen_uris: HashSet::new(),
            before_dj: None,
            revision: 0,
            skip_dj_speech: false,
            blocked_artists: HashSet::new(),
        }
    }
}

fn time_seed(extra: usize) -> u64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x9E37_79B9_7F4A_7C15);
    nanos ^ ((extra as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)) ^ 0xA5A5_5A5A_1234_5678
}

fn shuffle_with_seed(len: usize, first: usize, mut seed: u64) -> Vec<usize> {
    if len == 0 {
        return Vec::new();
    }
    let first = first.min(len - 1);
    let mut rest: Vec<usize> = (0..len).filter(|i| *i != first).collect();
    for i in (1..rest.len()).rev() {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        let j = (seed as usize) % (i + 1);
        rest.swap(i, j);
    }
    let mut order = Vec::with_capacity(len);
    order.push(first);
    order.extend(rest);
    order
}

impl QueueModel {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_blocked_artists(&mut self, artists: Vec<String>) {
        self.blocked_artists = artists.into_iter().collect();
    }

    fn is_blocked(&self, track: &Track) -> bool {
        track
            .artists
            .iter()
            .any(|a| !a.uri.is_empty() && self.blocked_artists.contains(&a.uri))
    }

    pub fn set_context(&mut self, label: String, uri: String, tracks: Vec<Track>, start: usize) {
        if tracks.is_empty() {
            return;
        }
        let len = tracks.len();
        let mut start = start.min(len - 1);
        if uri == moodify_spotify::dj::URI {
            if self.skip_dj_speech {
                start = (start..len).find(|i| tracks[*i].narration.is_none()).unwrap_or(start);
            }
            self.before_dj.get_or_insert((self.shuffle, self.repeat, self.auto_advance));
            self.shuffle = false;
            self.repeat = RepeatMode::Off;
            self.auto_advance = true;
        } else if let Some((shuffle, repeat, advance)) = self.before_dj.take() {
            self.shuffle = shuffle;
            self.repeat = repeat;
            self.auto_advance = advance;
        }
        self.revision = self.revision.wrapping_add(1);
        self.context_tracks = tracks;
        self.context_label = label;
        self.context_uri = uri;
        self.context_index = start;
        self.up_next.clear();
        self.autoplay_tracks.clear();
        self.autoplay_next = 0;
        self.autoplay_current = None;
        self.seen_uris.clear();
        for t in &self.context_tracks {
            if !t.uri.is_empty() {
                self.seen_uris.insert(t.uri.clone());
            }
        }
        self.reset_shuffle(start);
    }

    pub fn set_single(&mut self, track: Track) {
        self.set_context("Single".into(), String::new(), vec![track], 0);
    }

    fn append_dj(&mut self, revision: u64, tracks: Vec<Track>) {
        if self.context_uri != moodify_spotify::dj::URI || self.revision != revision {
            return;
        }
        self.revision = self.revision.wrapping_add(1);
        // Keep a short rewind history without retaining hours of narration.
        let drop_count = self.context_index.saturating_sub(32);
        self.context_tracks.drain(..drop_count);
        self.context_index -= drop_count;
        self.context_tracks.extend(tracks);
    }

    /// Appends an autoplay continuation, skipping tracks already seen in this
    /// context/continuation. Returns the number of newly added tracks.
    pub fn append_autoplay(&mut self, tracks: Vec<Track>) -> usize {
        let mut added = 0;
        for t in tracks {
            if t.uri.is_empty() || self.is_blocked(&t) || !self.seen_uris.insert(t.uri.clone()) {
                continue;
            }
            self.autoplay_tracks.push(t);
            added += 1;
        }
        added
    }

    fn reset_shuffle(&mut self, first: usize) {
        if self.shuffle && !self.context_tracks.is_empty() {
            self.shuffle_order =
                shuffle_with_seed(self.context_tracks.len(), first, time_seed(first));
            self.shuffle_pos = 0;
        } else {
            self.shuffle_order.clear();
            self.shuffle_pos = 0;
        }
    }

    pub fn current_track(&self) -> Option<Track> {
        if let Some(t) = self
            .autoplay_current
            .and_then(|i| self.autoplay_tracks.get(i))
        {
            return Some(t.clone());
        }
        self.context_tracks.get(self.context_index).cloned()
    }

    pub fn set_shuffle(&mut self, on: bool) {
        if self.shuffle == on {
            return;
        }
        self.shuffle = on;
        self.reset_shuffle(self.context_index);
    }

    pub fn toggle_shuffle(&mut self) {
        self.set_shuffle(!self.shuffle);
    }

    pub fn cycle_repeat(&mut self) -> RepeatMode {
        self.repeat = match self.repeat {
            RepeatMode::Off => RepeatMode::Context,
            RepeatMode::Context => RepeatMode::Track,
            RepeatMode::Track => RepeatMode::Off,
        };
        self.repeat
    }

    fn next_context_index(&mut self, _auto: bool) -> Option<usize> {
        let len = self.context_tracks.len();
        if len == 0 {
            return None;
        }
        if self.shuffle {
            if self.shuffle_order.len() != len {
                self.shuffle_order = shuffle_with_seed(len, self.context_index.min(len - 1), time_seed(1));
                self.shuffle_pos = 0;
            }
            let mut n = self.shuffle_pos + 1;
            while n < self.shuffle_order.len() {
                let idx = self.shuffle_order[n];
                if idx < len {
                    self.shuffle_pos = n;
                    return Some(idx);
                }
                n += 1;
            }
            if self.repeat == RepeatMode::Context {
                let start = (time_seed(2) as usize) % len;
                self.shuffle_order = shuffle_with_seed(len, start, time_seed(start));
                self.shuffle_pos = 0;
                return Some(start);
            }
            None
        } else {
            let n = self.context_index + 1;
            if n < len {
                Some(n)
            } else if self.repeat == RepeatMode::Context {
                Some(0)
            } else {
                None
            }
        }
    }

    /// Returns the next playable track, taking the user queue first.
    pub fn next_track(&mut self, auto: bool) -> Option<Track> {
        while let Some(track) = self.up_next.first().cloned() {
            self.up_next.remove(0);
            if track.is_playable() && !self.is_blocked(&track) {
                return Some(track);
            }
        }
        let len = self.context_tracks.len();
        for _ in 0..len.max(1) {
            let Some(idx) = self.next_context_index(auto) else {
                break;
            };
            self.context_index = idx;
            if let Some(track) = self.context_tracks.get(idx) {
                if track.is_playable()
                    && !self.is_blocked(track)
                    && !(self.skip_dj_speech && track.narration.is_some())
                {
                    self.autoplay_current = None;
                    return Some(track.clone());
                }
            }
        }
        while self.autoplay_next < self.autoplay_tracks.len() {
            let idx = self.autoplay_next;
            self.autoplay_next += 1;
            if let Some(track) = self.autoplay_tracks.get(idx).cloned() {
                if track.is_playable() && !self.is_blocked(&track) {
                    self.autoplay_current = Some(idx);
                    return Some(track);
                }
            }
        }
        None
    }

    /// The song [`Self::next_track`] is going to pick at the end of this one,
    /// or `None` if that is not certain yet.
    fn following(&self) -> Option<Track> {
        let item = self.upcoming(1).pop()?;
        if let (true, UpcomingSource::Context(i)) = (self.shuffle, item.source) {
            // A shuffled list is shuffled again each time it starts over.
            let rest = self.shuffle_order.get(self.shuffle_pos + 1..)?;
            if self.shuffle_order.len() != self.context_tracks.len() || !rest.contains(&i) {
                return None;
            }
        }
        item.track.is_playable().then_some(item.track)
    }

    /// Returns the previous track (caller handles >3s restart behavior itself).
    pub fn previous_track(&mut self) -> Option<Track> {
        let len = self.context_tracks.len();
        if len == 0 {
            return None;
        }
        if let Some(mut cur) = self.autoplay_current {
            while cur > 0 {
                cur -= 1;
                if let Some(t) = self.autoplay_tracks.get(cur) {
                    if t.is_playable() && !self.is_blocked(t) {
                        self.autoplay_current = Some(cur);
                        self.autoplay_next = cur + 1;
                        return Some(t.clone());
                    }
                }
            }
            self.autoplay_current = None;
            self.autoplay_next = 0;
            if let Some(t) = self.context_tracks.get(self.context_index) {
                if t.is_playable() && !self.is_blocked(t) {
                    return Some(t.clone());
                }
            }
        }
        if self.shuffle {
            if self.shuffle_order.len() != len {
                self.reset_shuffle(self.context_index.min(len - 1));
                return None;
            }
            while self.shuffle_pos > 0 {
                self.shuffle_pos -= 1;
                let idx = self.shuffle_order[self.shuffle_pos];
                if let Some(t) = self.context_tracks.get(idx) {
                    if t.is_playable() && !self.is_blocked(t) {
                        self.context_index = idx;
                        return Some(t.clone());
                    }
                }
            }
            None
        } else if self.skip_dj_speech && self.before_dj.is_some() {
            let idx = (0..self.context_index).rev().find(|i| {
                let t = &self.context_tracks[*i];
                t.narration.is_none() && !self.is_blocked(t)
            })?;
            self.context_index = idx;
            self.context_tracks.get(idx).cloned()
        } else {
            if self.context_index > 0 {
                for idx in (0..self.context_index).rev() {
                    if let Some(t) = self.context_tracks.get(idx) {
                        if t.is_playable() && !self.is_blocked(t) {
                            self.context_index = idx;
                            return Some(t.clone());
                        }
                    }
                }
            }
            if self.repeat == RepeatMode::Context {
                for idx in (0..len).rev() {
                    if let Some(t) = self.context_tracks.get(idx) {
                        if t.is_playable() && !self.is_blocked(t) {
                            self.context_index = idx;
                            return Some(t.clone());
                        }
                    }
                }
            }
            None
        }
    }

    pub fn play_context_index(&mut self, idx: usize) -> Option<Track> {
        let track = self.context_tracks.get(idx)?.clone();
        self.context_index = idx;
        self.autoplay_current = None;
        if self.shuffle {
            self.reset_shuffle(idx);
        }
        Some(track)
    }

    pub fn add_to_queue(&mut self, track: Track) {
        self.up_next.push(track);
    }

    pub fn play_next(&mut self, track: Track) {
        self.up_next.insert(0, track);
    }

    /// Upcoming list: user queue first, then context order (respecting shuffle
    /// and repeat-context wrapping).
    pub fn upcoming(&self, limit: usize) -> Vec<UpcomingItem> {
        let mut out = Vec::new();
        for (i, t) in self.up_next.iter().enumerate() {
            if self.is_blocked(t) {
                continue;
            }
            if out.len() >= limit {
                return out;
            }
            out.push(UpcomingItem {
                source: UpcomingSource::UserQueue(i),
                track: t.clone(),
            });
        }
        let len = self.context_tracks.len();
        if len == 0 {
            return out;
        }
        if self.shuffle && self.shuffle_order.len() == len {
            let mut n = self.shuffle_pos + 1;
            while n < len && out.len() < limit {
                let idx = self.shuffle_order[n];
                if let Some(t) = self.context_tracks.get(idx) {
                    if !self.is_blocked(t) {
                        out.push(UpcomingItem {
                            source: UpcomingSource::Context(idx),
                            track: t.clone(),
                        });
                    }
                }
                n += 1;
            }
            if self.repeat == RepeatMode::Context {
                let mut n = 0;
                while n < len && out.len() < limit {
                    let idx = self.shuffle_order[n];
                    if let Some(t) = self.context_tracks.get(idx) {
                        if !self.is_blocked(t) {
                            out.push(UpcomingItem {
                                source: UpcomingSource::Context(idx),
                                track: t.clone(),
                            });
                        }
                    }
                    n += 1;
                }
            }
        } else {
            for idx in self.context_index + 1..len {
                if self.skip_dj_speech && self.context_tracks[idx].narration.is_some() {
                    continue;
                }
                if self.is_blocked(&self.context_tracks[idx]) {
                    continue;
                }
                if out.len() >= limit {
                    return out;
                }
                out.push(UpcomingItem {
                    source: UpcomingSource::Context(idx),
                    track: self.context_tracks[idx].clone(),
                });
            }
            if self.repeat == RepeatMode::Context {
                for idx in 0..=self.context_index.min(len - 1) {
                    if out.len() >= limit {
                        break;
                    }
                    if let Some(t) = self.context_tracks.get(idx) {
                        if self.is_blocked(t) {
                            continue;
                        }
                        out.push(UpcomingItem {
                            source: UpcomingSource::Context(idx),
                            track: t.clone(),
                        });
                    }
                }
            }
        }
        if self.repeat != RepeatMode::Context {
            let mut idx = self.autoplay_next;
            while idx < self.autoplay_tracks.len() && out.len() < limit {
                if let Some(t) = self.autoplay_tracks.get(idx) {
                    if !self.is_blocked(t) {
                        out.push(UpcomingItem {
                            source: UpcomingSource::Autoplay(idx),
                            track: t.clone(),
                        });
                    }
                }
                idx += 1;
            }
        }
        out
    }

    /// Selects an item from the current upcoming snapshot by index.
    pub fn select_upcoming(&mut self, upcoming_index: usize) -> Option<Track> {
        let items = self.upcoming(usize::MAX);
        let item = items.get(upcoming_index)?;
        match item.source {
            UpcomingSource::UserQueue(i) => {
                if i < self.up_next.len() {
                    let track = self.up_next.remove(i);
                    Some(track)
                } else {
                    None
                }
            }
            UpcomingSource::Context(idx) => self.play_context_index(idx),
            UpcomingSource::Autoplay(idx) => {
                if idx >= self.autoplay_tracks.len() {
                    return None;
                }
                self.autoplay_current = Some(idx);
                self.autoplay_next = idx + 1;
                self.autoplay_tracks.get(idx).cloned()
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Background engine

struct AutoplayJob {
    key: (String, String),
    rx: Receiver<Result<Vec<Track>, String>>,
}

/// How long the loudness slider must rest before it is applied.
const DSP_REST: Duration = Duration::from_millis(300);
/// How long a song is paused before the output device rests too.
const DEVICE_REST: Duration = Duration::from_millis(if cfg!(test) { 400 } else { 10_000 });
/// How often a paused player looks around. A command wakes it at once.
const PAUSED_LOOK: Duration = Duration::from_millis(250);

struct PrefetchJob {
    uri: String,
    /// The same song on YouTube, if Spotify can't deliver it.
    fallback: Option<Track>,
    cache: AudioCache,
    prefetching: Arc<Mutex<HashSet<String>>>,
    refused: Arc<Mutex<HashSet<String>>>,
}

/// Opens a file for playing: through ffmpeg if its loudness has to change and
/// ffmpeg can do it, otherwise directly.
fn open_file(
    path: &std::path::Path,
    duration_ms: u64,
    loudness: Option<f32>,
) -> Result<Box<dyn PacketDecoder>, String> {
    if let Some(target) = loudness {
        if let Ok(decoder) = FfmpegDecoder::file(path, duration_ms, Some(target)) {
            return Ok(Box::new(decoder));
        }
    }
    // Spotify puts a page of its own in front of its songs, which only
    // `cached` can read.
    let decoder = StreamDecoder::file(path).or_else(|e| {
        std::fs::File::open(path)
            .map_err(|e| e.to_string())
            .and_then(StreamDecoder::cached)
            .map_err(|_| e)
    })?;
    Ok(Box::new(decoder))
}

/// The next song, opened a little early so it can follow without a gap.
struct Following {
    track: Track,
    format: u32,
    from_youtube: bool,
    /// Loudness target it is opened with.
    loudness: Option<f32>,
    /// Its decoder, from the thread that opens it. `None` once the output has it.
    opening: Option<Receiver<Option<Box<dyn PacketDecoder>>>>,
    label: String,
    audio_ms: u64,
}

/// How long before the end of a song the next one is opened.
const FOLLOW_MS: u64 = 8000;

struct Engine {
    output: Option<String>,
    shared: Arc<Shared>,
    rx: Receiver<PlayerCommand>,
    sp: SpClient,
    session: AuthSession,
    cache: AudioCache,
    rt: tokio::runtime::Runtime,
    queue: QueueModel,
    state: PlayerState,
    player: Option<AudioOutput>,
    pending: Option<Track>,
    pending_seek: Option<u64>,
    /// Loudness target the current track was opened with.
    opened_loudness: Option<f32>,
    following: Option<Following>,
    /// When a next song was last looked for, and one that can't follow.
    follow_tried: Option<Instant>,
    follow_skip: Option<String>,
    /// Length of the audio itself, which can differ from the track's details.
    audio_ms: u64,
    /// How many outputs in a row were lost as soon as they were opened.
    losses: u8,
    /// See [`PlayerCommand::StopAfterTrack`].
    stop_after: bool,
    transfer_sync: Option<(Instant, u64, String)>,
    stop_requested: bool,
    prefetching: Arc<Mutex<HashSet<String>>>,
    /// Songs Spotify couldn't deliver when they were last fetched ahead, so
    /// their YouTube version was fetched instead.
    refused: Arc<Mutex<HashSet<String>>>,
    prefetch_tx: Sender<PrefetchJob>,
    autoplay: Option<AutoplayJob>,
    autoplay_suppress: Option<(String, String)>,
    eq: Arc<EqShared>,
    /// The pending track was chosen by playback finishing, not by a user action.
    pending_auto: bool,
    auto_skips: u8,
    dj_levels: Vec<f32>,
    /// Outgoing player kept alive (fading out) during a crossfade.
    ending_player: Option<AudioOutput>,
    /// Crossfade requested for the incoming track: (duration_ms, base volume).
    /// Converted to an active ramp in `start_output`, when the incoming
    /// track actually starts (so load time doesn't eat the fade window).
    crossfade_pending: Option<(u64, f32)>,
    /// Where the outgoing song ends, in ms.
    ending_at: u64,
    /// Active ramp: (started_at, duration_ms, base volume).
    crossfade_ramp: Option<(Instant, u64, f32)>,
}

impl Engine {
    fn new(
        shared: Arc<Shared>,
        rx: Receiver<PlayerCommand>,
        sp: SpClient,
        session: AuthSession,
        cache: AudioCache,
        rt: tokio::runtime::Runtime,
        eq: Arc<EqShared>,
    ) -> Self {
        let state = PlayerState {
            auto_advance: true,
            ..Default::default()
        };
        let (prefetch_tx, prefetch_rx) = mpsc::channel::<PrefetchJob>();
        let prefetch_session = session.clone();
        std::thread::spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
            else {
                return;
            };
            let _guard = rt.enter();
            let sp = SpClient::new(ApiClient::from_session(&prefetch_session));
            let permits = Arc::new(tokio::sync::Semaphore::new(2));
            let handle = rt.handle().clone();
            while let Ok(job) = prefetch_rx.recv() {
                let sp = sp.clone();
                let permits = permits.clone();
                handle.spawn(async move {
                    let Ok(permit) = permits.acquire_owned().await else {
                        return;
                    };
                    if moodify_bridge::is_moodify_uri(&job.uri) {
                        // Moodify sources resolve to a local file via
                        // yt-dlp (blocking subprocess + download), so run
                        // it off the async runtime. A later play then hits
                        // the resolver's cache branch immediately. Live
                        // radio streams have nothing to prefetch.
                        let uri = job.uri.clone();
                        let is_radio = moodify_bridge::stream_url_for(
                            &moodify_bridge::track_for_uri(&uri),
                        )
                        .is_some();
                        if !is_radio {
                            let _ = tokio::task::spawn_blocking(move || {
                                let _ = moodify_bridge::resolve_to_path(
                                    &moodify_bridge::track_for_uri(&uri),
                                );
                            })
                            .await;
                        }
                    } else if job.cache.open(&job.uri).is_none() {
                        let got = sp.fetch_decrypted_ogg_cached(&job.uri, Some(&job.cache)).await;
                        if let (Err(_), Some(song)) = (got, job.fallback) {
                            let found = tokio::task::spawn_blocking(move || {
                                moodify_bridge::resolve_to_path(&song).is_ok()
                            })
                            .await;
                            if let (Ok(true), Ok(mut guard)) = (found, job.refused.lock()) {
                                guard.insert(job.uri.clone());
                            }
                        }
                    }
                    drop(permit);
                    if let Ok(mut guard) = job.prefetching.lock() {
                        guard.remove(&job.uri);
                    }
                });
            }
        });
        Self {
            output: None,
            shared,
            rx,
            sp,
            session,
            cache,
            rt,
            queue: QueueModel::new(),
            state,
            player: None,
            pending: None,
            pending_seek: None,
            opened_loudness: None,
            following: None,
            follow_tried: None,
            follow_skip: None,
            audio_ms: 0,
            losses: 0,
            stop_after: false,
            transfer_sync: None,
            stop_requested: false,
            prefetching: Arc::new(Mutex::new(HashSet::new())),
            refused: Arc::new(Mutex::new(HashSet::new())),
            prefetch_tx,
            autoplay: None,
            autoplay_suppress: None,
            eq,
            pending_auto: false,
            auto_skips: 0,
            dj_levels: Vec::new(),
            ending_player: None,
            crossfade_pending: None,
            ending_at: 0,
            crossfade_ramp: None,
        }
    }

    fn can_autoplay(&self) -> bool {
        self.queue.before_dj.is_none() && self.queue.auto_advance && self.queue.repeat == RepeatMode::Off
    }

    /// Playback context used for autoplay resolution: the real context URI,
    /// or the track itself for single-track playback.
    fn autoplay_seed(&self) -> Option<(String, String)> {
        let seed = self.state.now_playing.as_ref()?;
        if !seed.uri.starts_with("spotify:track:") {
            return None;
        }
        let context = if self.queue.context_uri.is_empty() {
            seed.uri.clone()
        } else {
            self.queue.context_uri.clone()
        };
        if !context.starts_with("spotify:") || moodify_spotify::local_files::is_local_uri(&context) {
            return None;
        }
        let context = if context == catalog::COLLECTION_TRACKS_URI {
            catalog::LIKED_SONGS_URI.to_string()
        } else {
            context
        };
        Some((context, seed.uri.clone()))
    }

    /// Fetch the autoplay continuation in the background while the last
    /// context track is still playing, so the transition stays gapless.
    fn maybe_prefetch_autoplay(&mut self) {
        if !self.can_autoplay() || !self.queue.upcoming(1).is_empty() {
            return;
        }
        let Some((context, recent)) = self.autoplay_seed() else {
            return;
        };
        let key = (context.clone(), recent.clone());
        if self.autoplay_suppress.as_ref() == Some(&key) {
            return;
        }
        if self.autoplay.as_ref().is_some_and(|j| j.key == key) {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let session = self.session.clone();
        std::thread::spawn(move || {
            let res = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt.block_on(async {
                    let api = ApiClient::from_session(&session);
                    let sp = SpClient::new(api.clone());
                    catalog::load_autoplay(&sp, &api, &context, &recent)
                        .await
                        .map_err(|e| e.to_string())
                }),
                Err(e) => Err(e.to_string()),
            };
            let _ = tx.send(res);
        });
        self.autoplay = Some(AutoplayJob { key, rx });
    }

    /// Moves a finished autoplay prefetch into the queue while the last context
    /// track is still playing. This makes manual Next work at the end and lets
    /// `upcoming` show the continuation immediately.
    fn absorb_autoplay(&mut self) {
        let fetched = match self.autoplay.as_ref() {
            Some(job) => Some((job.key.clone(), job.rx.try_recv())),
            None => None,
        };
        let Some((key, res)) = fetched else {
            return;
        };
        match res {
            Ok(Ok(tracks)) => {
                self.autoplay = None;
                if self.queue.append_autoplay(tracks) > 0 {
                    self.sync_queue_state();
                    self.publish();
                    if self.state.playing && self.queue.auto_advance {
                        self.prefetch_next();
                    }
                }
            }
            Ok(Err(_)) | Err(TryRecvError::Disconnected) => {
                self.autoplay = None;
                self.autoplay_suppress = Some(key);
            }
            Err(TryRecvError::Empty) => {}
        }
    }

    fn empty_next(&mut self) {
        self.state.empty_next_serial = self.state.empty_next_serial.wrapping_add(1);
        self.publish();
    }

    /// Manual Next at the end of a context: fetch/attach autoplay and start it.
    fn next_from_autoplay(&mut self) -> bool {
        if !self.can_autoplay() || self.autoplay_seed().is_none() {
            self.empty_next();
            return false;
        }
        self.state.playing = false;
        self.state.paused = false;
        self.state.audio_loading = true;
        self.state.format_label = "Finding more music…".into();
        self.publish();
        self.fade_player();
        self.player = None;
        self.maybe_prefetch_autoplay();
        if let Some(tracks) = self.wait_for_autoplay() {
            if self.stop_requested || self.pending.is_some() {
                return true;
            }
            if self.queue.append_autoplay(tracks) > 0 {
                if let Some(t) = self.queue.next_track(true) {
                    self.sync_queue_state();
                    self.pending = Some(t);
                    self.pending_seek = None;
                    self.pending_auto = false;
                    self.auto_skips = 0;
                    return true;
                }
            }
        }
        if self.pending.is_some() || self.stop_requested {
            return true;
        }
        self.state.audio_loading = false;
        self.state.format_label.clear();
        self.empty_next();
        true
    }

    /// Waits for the prefetched autoplay batch while keeping player commands
    /// responsive. Returns `None` on stop/context change/error.
    fn wait_for_autoplay(&mut self) -> Option<Vec<Track>> {
        let started = Instant::now();
        loop {
            while let Ok(cmd) = self.rx.try_recv() {
                match cmd {
                    PlayerCommand::Stop => {
                        self.pending = None;
                        self.pending_seek = None;
                        self.stop_requested = true;
                        self.state.playing = false;
                        self.state.paused = false;
                        self.state.audio_loading = false;
                        self.state.position_ms = 0;
                        self.state.format_label.clear();
                        self.autoplay = None;
                        self.publish();
                        return None;
                    }
                    PlayerCommand::TogglePause => {}
                    other => {
                        let changes = self.apply_meta_command(other);
                        if changes {
                            self.autoplay = None;
                            self.state.audio_loading = false;
                            self.state.format_label.clear();
                            return None;
                        }
                    }
                }
            }
            let result = match self.autoplay.as_ref() {
                Some(job) => match job.rx.try_recv() {
                    Ok(res) => Some(res),
                    Err(TryRecvError::Empty) => None,
                    Err(TryRecvError::Disconnected) => {
                        Some(Err("autoplay worker stopped".to_string()))
                    }
                },
                None => return None,
            };
            if let Some(res) = result {
                self.autoplay = None;
                return match res {
                    Ok(tracks) if !tracks.is_empty() => Some(tracks),
                    _ => None,
                };
            }
            if started.elapsed() > Duration::from_secs(20) {
                self.autoplay = None;
                return None;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn prefetch_uri(&mut self, uri: &str) {
        if uri.is_empty() || moodify_spotify::local_files::is_local_uri(uri) {
            return;
        }
        if self.state.is_playing()
            && self.state.now_playing.as_ref().is_some_and(|t| t.uri == uri)
        {
            return;
        }
        if self
            .prefetching
            .lock()
            .map(|g| g.contains(uri))
            .unwrap_or(false)
            || self.cache.open(uri).is_some()
        {
            return;
        }
        if let Ok(mut guard) = self.prefetching.lock() {
            if !guard.insert(uri.to_string()) {
                return;
            }
        }
        let job = PrefetchJob {
            uri: uri.to_string(),
            fallback: None,
            cache: self.cache.clone(),
            prefetching: self.prefetching.clone(),
            refused: self.refused.clone(),
        };
        if self.prefetch_tx.send(job).is_err() {
            if let Ok(mut guard) = self.prefetching.lock() {
                guard.remove(uri);
            }
        }
    }

    /// Warm the shared in-memory/disk cache for the next queue item in the
    /// background so auto-advance can start without a network round trip.
    fn prefetch_next(&mut self) {
        if !self.queue.auto_advance || self.queue.repeat == RepeatMode::Track {
            return;
        }
        let Some(next) = self.queue.upcoming(4).into_iter().map(|u| u.track).find(|t| t.narration.is_none()) else {
            return;
        };
        if next.uri.is_empty()
            || moodify_spotify::local_files::is_local_uri(&next.uri)
            || next.duration_ms > 10 * 60 * 1000
            || self
                .state
                .now_playing
                .as_ref()
                .map(|t| t.uri == next.uri)
                .unwrap_or(false)
        {
            return;
        }
        {
            let Ok(mut guard) = self.prefetching.lock() else {
                return;
            };
            if !guard.insert(next.uri.clone()) {
                return;
            }
        }
        let fallback = moodify_bridge::youtube_version(&next);
        let uri = next.uri;
        if let Ok(mut guard) = self.refused.lock() {
            guard.remove(&uri);
        }
        let job = PrefetchJob {
            uri: uri.clone(),
            fallback,
            cache: self.cache.clone(),
            prefetching: self.prefetching.clone(),
            refused: self.refused.clone(),
        };
        if self.prefetch_tx.send(job).is_err() {
            if let Ok(mut guard) = self.prefetching.lock() {
                guard.remove(&uri);
            }
        }
    }

    fn publish(&self) {
        self.shared.set(self.state.clone())
    }

    fn sync_queue_state(&mut self) {
        self.state.context_uri = self.queue.context_uri.clone();
        self.state.context_label = self.queue.context_label.clone();
        self.state.context_len = self.queue.context_tracks.len();
        self.state.context_revision = self.queue.revision;
        self.state.context_index = self.queue.context_index;
        self.state.shuffle = self.queue.shuffle;
        self.state.repeat = self.queue.repeat;
        self.state.auto_advance = self.queue.auto_advance;
        self.state.upcoming = Arc::new(self.queue.upcoming(64));
    }

    /// Fades out whatever can be heard: the song and, during a crossfade, the
    /// one before it.
    fn fade_player(&mut self) {
        let before = self.ending_player.take();
        self.cancel_crossfade();
        if let Some(player) = &before {
            player.pause();
        }
        for player in self.player.take().into_iter().chain(before) {
            player.fade_out(Duration::from_millis(190));
        }
    }

    fn fail(&mut self, message: String) {
        self.state.audio_loading = false;
        self.state.playing = false;
        self.state.paused = false;
        self.state.error = Some(message);
        self.state.error_serial = self.state.error_serial.wrapping_add(1);
        self.publish();
        self.fade_player();
    }

    /// Drops any crossfading-outgoing player/ramp state, without a fade.
    fn cancel_crossfade(&mut self) {
        self.ending_player = None;
        self.crossfade_pending = None;
        self.crossfade_ramp = None;
    }

    /// The loudness target, which is applied while decoding.
    fn loudness(&self) -> Option<f32> {
        self.eq.dsp_settings().loudnorm_target
    }

    /// A song that is on this device: its file, format label, and whether it
    /// comes from YouTube instead of Spotify. Nothing is looked up online.
    fn on_disk(&self, track: &Track) -> Option<(std::path::PathBuf, u32, bool)> {
        let uri = &track.uri;
        if track.narration.is_some() || moodify_bridge::stream_url_for(track).is_some() {
            return None;
        }
        if moodify_spotify::local_files::is_local_uri(uri) {
            return Some((moodify_spotify::local_files::path_for_uri(uri)?, 100, false));
        }
        if moodify_bridge::is_moodify_uri(uri) {
            return Some((moodify_bridge::file_on_disk(track)?, 102, false));
        }
        if let Some((format, _)) = self.cache.open(uri) {
            return Some((self.cache.path_for_uri(uri)?, format, false));
        }
        // From YouTube only if Spotify was just asked and couldn't deliver it.
        if !self.refused.lock().is_ok_and(|g| g.contains(uri)) {
            return None;
        }
        let song = moodify_bridge::youtube_version(track)?;
        Some((moodify_bridge::file_on_disk(&song)?, 103, true))
    }

    /// Opens the next song shortly before this one ends and hands it to the
    /// output, which then plays both as if they were one. A song that still
    /// has to be fetched starts the usual way instead. `left` is the rest of
    /// this song in ms.
    fn follow_on(&mut self, left: u64) {
        let loudness = self.loudness();
        let next = (left <= FOLLOW_MS
            && !self.stop_after
            && self.queue.auto_advance
            && self.queue.repeat != RepeatMode::Track
            && self.eq.dsp_settings().crossfade_ms == 0
            && self.crossfade_ramp.is_none()
            && loudness == self.opened_loudness)
            .then(|| self.queue.following())
            .flatten();
        let Some(player) = self.player.as_ref() else {
            return;
        };
        let still = |f: &Following| {
            f.loudness == loudness && next.as_ref().is_some_and(|t| t.uri == f.track.uri)
        };
        if self.following.as_ref().is_some_and(|f| !still(f)) {
            // The queue or a setting changed.
            player.stay();
            self.following = None;
        }
        if let Some(f) = self.following.as_mut() {
            let opened = match f.opening.as_ref().map(|rx| rx.try_recv()) {
                None | Some(Err(TryRecvError::Empty)) => return,
                Some(Ok(decoder)) => decoder,
                Some(Err(TryRecvError::Disconnected)) => None,
            };
            f.opening = None;
            if let Some(decoder) = opened {
                f.label = Self::audio_format_label(f.format, decoder.pkt_rate());
                f.audio_ms = decoder.pkt_duration_ms();
                if player.follow_with(decoder, f.track.duration_ms) {
                    return;
                }
            }
            self.follow_skip = self.following.take().map(|f| f.track.uri);
            return;
        }
        let Some(track) = next.filter(|t| self.follow_skip.as_ref() != Some(&t.uri)) else {
            return;
        };
        if self.follow_tried.is_some_and(|at| at.elapsed() < Duration::from_millis(500)) {
            return;
        }
        self.follow_tried = Some(Instant::now());
        let Some((path, format, from_youtube)) = self.on_disk(&track) else {
            return;
        };
        self.shared.measure(&track.uri, path.clone());
        let (tx, rx) = mpsc::channel();
        let duration_ms = track.duration_ms;
        std::thread::spawn(move || {
            let _ = tx.send(open_file(&path, duration_ms, loudness).ok());
        });
        self.following = Some(Following {
            track,
            format,
            from_youtube,
            loudness,
            opening: Some(rx),
            label: String::new(),
            audio_ms: 0,
        });
    }

    /// The output has gone on to the song from [`Self::follow_on`]: the same
    /// bookkeeping as for a song that ends and one that starts. Returns its
    /// length, or `None` if another song has to be started after all.
    fn followed(&mut self, pos: u64) -> Option<u64> {
        let heard = self.following.take();
        let next = self.queue.next_track(true);
        self.sync_queue_state();
        self.state.finished_serial = self.state.finished_serial.wrapping_add(1);
        let (track, f) = match (next, heard) {
            (Some(track), Some(f)) if track.uri == f.track.uri => (track, f),
            (next, _) => {
                // The queue changed in the last moment.
                self.state.playing = false;
                self.publish();
                self.pending = next;
                self.pending_auto = true;
                return None;
            }
        };
        self.auto_skips = 0;
        self.opened_loudness = f.loudness;
        self.follow_skip = None;
        self.audio_ms = f.audio_ms;
        let duration_ms = match (track.duration_ms, self.player.as_ref()) {
            (0, Some(player)) => player.total_ms(),
            (ms, _) => ms,
        };
        self.state.now_playing = Some(track);
        self.state.from_youtube = f.from_youtube;
        self.state.format_label = f.label;
        self.state.position_ms = pos.min(duration_ms);
        self.state.duration_ms = duration_ms;
        self.state.error = None;
        self.publish();
        Some(duration_ms)
    }

    /// Plays a track from a local file path. Either decoder reaches the same
    /// EQ chain in the output callback.
    fn play_file_source(&mut self, track: Track, path: std::path::PathBuf, format: u32) {
        match open_file(&path, track.duration_ms, self.loudness()) {
            Ok(audio) => {
                self.shared.measure(&track.uri, path);
                self.play_stream(track, format, audio)
            }
            Err(e) => self.fail(format!("Decode error: {e}")),
        }
    }

    /// Seeks in the song that is playing. The output forgets the next one, so
    /// it is prepared again when its time comes.
    fn seek_player(&mut self, ms: u64) {
        self.following = None;
        if let Some(player) = self.player.as_ref() {
            let _ = player.seek_ms(ms);
        }
    }

    /// Takes a track queued by a command received while the previous load was
    /// in flight. Returns `false` when loading should stop.
    fn take_loaded_pending(&mut self, track: &mut Track, auto: &mut bool) -> bool {
        match self.pending.take() {
            Some(next) => {
                *auto = self.pending_auto;
                self.pending_auto = false;
                *track = next;
                true
            }
            None => false,
        }
    }

    fn start_pending(&mut self, mut track: Track) {
        // Load/decrypt/decode with command draining between blocking stages.
        let mut auto = self.pending_auto;
        self.pending_auto = false;
        'load: loop {
            track = self.begin_track(track);
            if let Some(clip) = &track.narration {
                match clip.decode() {
                    Ok(audio) => {
                        let window = (audio.sample_rate as usize / 40 * audio.channels as usize).max(1);
                        self.dj_levels = audio.samples.chunks(window).map(|samples| {
                            let energy = samples.iter().map(|s| s*s).sum::<f32>() / samples.len() as f32;
                            (energy.sqrt() * 5.).min(1.)
                        }).collect();
                        self.play_audio(track, 101, audio)
                    }
                    Err(_) => {
                        if let Some(next) = self.queue.next_track(true) {
                            self.sync_queue_state();
                            track = next;
                            continue 'load;
                        }
                        self.fail("DJ voice unavailable".into());
                    }
                }
                return;
            }
            if moodify_spotify::local_files::is_local_uri(&track.uri) {
                self.state.format_label = "Decoding local file…".into();
                self.publish();
                let path = moodify_spotify::local_files::path_for_uri(&track.uri);
                if self.drain_during_load() {
                    if self.take_loaded_pending(&mut track, &mut auto) {
                        continue 'load;
                    }
                    return;
                }
                match path {
                    Some(path) => self.play_file_source(track, path, 100),
                    None => self.fail(
                        "Decode error: local file is not registered (run local-scan)".into(),
                    ),
                }
                return;
            }
            if moodify_bridge::is_moodify_uri(&track.uri) {
                if let Some(url) = moodify_bridge::stream_url_for(&track) {
                    // Live radio: no local file exists — decode the stream
                    // URL through ffmpeg (loudnorm applies as usual).
                    self.state.format_label = "Streaming live radio…".into();
                    self.publish();
                    let opened = FfmpegDecoder::url(&url, track.duration_ms, self.loudness());
                    if self.drain_during_load() {
                        if self.take_loaded_pending(&mut track, &mut auto) {
                            continue 'load;
                        }
                        return;
                    }
                    match opened {
                        Ok(dec) => self.play_stream(track, 102, Box::new(dec)),
                        Err(e) => {
                            if auto
                                && self.queue.auto_advance
                                && self.auto_skips < MAX_AUTO_SKIPS
                            {
                                if let Some(next) = self.queue.next_track(true) {
                                    self.auto_skips = self.auto_skips.saturating_add(1);
                                    self.sync_queue_state();
                                    track = next;
                                    continue 'load;
                                }
                            }
                            self.fail(format!("Radio stream error: {e}"));
                        }
                    }
                    return;
                }
                // Moodify-sourced track (YouTube via yt-dlp, or a Moodify
                // local file): resolve to a file through the bridge, then
                // play it through the same decoder/EQ path as local files.
                // Blocking (subprocess download on cache miss) — the
                // engine thread is the right place; commands drain after.
                self.state.format_label = "Resolving via Moodify…".into();
                self.publish();
                let resolved = moodify_bridge::resolve_to_path(&track);
                if self.drain_during_load() {
                    if self.take_loaded_pending(&mut track, &mut auto) {
                        continue 'load;
                    }
                    return;
                }
                match resolved {
                    Ok(path) => self.play_file_source(track, path, 102),
                    Err(e) => {
                        if auto
                            && self.queue.auto_advance
                            && self.auto_skips < MAX_AUTO_SKIPS
                        {
                            if let Some(next) = self.queue.next_track(true) {
                                self.auto_skips = self.auto_skips.saturating_add(1);
                                self.sync_queue_state();
                                track = next;
                                continue 'load;
                            }
                        }
                        self.fail(format!("Moodify playback error: {e}"));
                    }
                }
                return;
            }
            let fetched = if let Some((format, file)) = self.cache.open(&track.uri) {
                Ok((format, StreamDecoder::cached(file)))
            } else {
                self.rt
                    .block_on(self.sp.fetch_decrypted_ogg_cached(&track.uri, Some(&self.cache)))
                    .map(|(format, data)| {
                        // On a cache miss the download has just been written to disk.
                        // Release its buffer before starting a long playback session.
                        let decoder = match self.cache.open(&track.uri) {
                            Some((f, file)) if f == format => StreamDecoder::cached(file),
                            _ => StreamDecoder::audio(data),
                        };
                        (format, decoder)
                    })
            };
            if self.drain_during_load() {
                if self.take_loaded_pending(&mut track, &mut auto) {
                    continue 'load;
                }
                return;
            }
            let (format, decoded) = match fetched {
                Ok(v) => v,
                Err(e) => {
                    let mut message = format!("Playback error: {e}");
                    // Not connected, or Spotify can't deliver this song: play
                    // it from YouTube.
                    let song = moodify_bridge::youtube_version(&track);
                    let tried = song.is_some();
                    if let Some(song) = song {
                        self.state.format_label = "Finding it on YouTube…".into();
                        self.publish();
                        let found = moodify_bridge::resolve_to_path(&song);
                        if self.drain_during_load() {
                            if self.take_loaded_pending(&mut track, &mut auto) {
                                continue 'load;
                            }
                            return;
                        }
                        match found {
                            Ok(path) => {
                                self.state.from_youtube = true;
                                self.play_file_source(track, path, 103);
                                return;
                            }
                            Err(y) => message = format!("Spotify: {e}. {y}"),
                        }
                    }
                    // A song that can't be played must not halt auto-advance:
                    // skip it and try the following queue/autoplay entry.
                    if auto
                        && self.queue.auto_advance
                        && (tried || license_restricted(&e))
                        && self.auto_skips < MAX_AUTO_SKIPS
                    {
                        if let Some(next) = self.queue.next_track(true) {
                            self.auto_skips = self.auto_skips.saturating_add(1);
                            self.sync_queue_state();
                            track = next;
                            continue 'load;
                        }
                    }
                    self.fail(message);
                    return;
                }
            };
            match decoded {
                Ok(audio) => {
                    if self.cache.open(&track.uri).is_some() {
                        if let Some(path) = self.cache.path_for_uri(&track.uri) {
                            self.shared.measure(&track.uri, path)
                        }
                    }
                    // Loudnorm decodes the cache file instead, where the
                    // song has just been written.
                    let file = match self.loudness() {
                        Some(_) => self.cache.path_for_uri(&track.uri),
                        None => None,
                    };
                    let audio = file
                        .and_then(|p| open_file(&p, track.duration_ms, self.loudness()).ok())
                        .unwrap_or_else(|| Box::new(audio));
                    self.play_stream(track, format, audio);
                }
                Err(e) => self.fail(format!("Decode error: {e}")),
            }
            return;
        }
    }

    fn audio_format_label(format: u32, sample_rate: u32) -> String {
        let label = match format {
            0 => "Ogg Vorbis 96 kbps",
            1 => "Ogg Vorbis 160 kbps",
            2 => "Ogg Vorbis 320 kbps",
            16 => "FLAC 16-bit",
            22 => "FLAC 24-bit",
            100 => "Local file",
            101 => "Spotify DJ",
            102 => "Moodify",
            103 => "YouTube",
            _ => "Audio",
        };
        if sample_rate > 0 {
            format!("{} · {:.1} kHz", label, sample_rate as f32 / 1000.0)
        } else {
            label.to_string()
        }
    }

    fn play_stream(&mut self, track: Track, format: u32, audio: Box<dyn PacketDecoder>) {
        let sample_rate = audio.pkt_rate();
        self.audio_ms = audio.pkt_duration_ms();
        // A crossfading-in incoming track starts silent; run_active
        // ramps it (and the outgoing track) over the crossfade window.
        let initial_volume = if self.crossfade_pending.is_some() || self.crossfade_ramp.is_some() {
            0.
        } else {
            self.state.volume
        };
        let output = AudioOutput::play_decoder(
            audio,
            track.duration_ms,
            self.output.as_deref(),
            self.eq.clone(),
            initial_volume,
        );
        self.start_output(output, track.duration_ms, format, sample_rate);
    }

    fn start_output(&mut self, output: Result<AudioOutput, String>, duration_ms: u64, format: u32, sample_rate: u32) {
        let player = match output {
            Ok(p) => p,
            Err(e) => {
                self.fail(format!("Audio output error: {e}"));
                return;
            }
        };
        let duration_ms = if duration_ms == 0 { player.total_ms() } else { duration_ms };
        self.auto_skips = 0;
        self.state.audio_loading = false;
        self.state.playing = true;
        self.state.paused = false;
        self.state.position_ms = 0;
        self.state.duration_ms = duration_ms;
        self.state.format_label = Self::audio_format_label(format, sample_rate);
        self.state.error = None;
        if let Some((at, base, uri)) = self.transfer_sync.take() {
            if self.state.now_playing.as_ref().is_some_and(|t| t.uri == uri)
                && self.pending_seek.unwrap_or(0) == base
            {
                self.pending_seek = Some(
                    base.saturating_add(at.elapsed().as_millis() as u64)
                        .min(duration_ms),
                );
            }
        }
        if let Some(ms) = self.pending_seek.take() {
            let target = ms.min(duration_ms);
            // Seeking live radio would only connect to it a second time.
            if target > 0 {
                let _ = player.seek_ms(target);
            }
            self.state.position_ms = target;
        }
        self.publish();
        self.player = Some(player);
        // Activate a requested crossfade now that the incoming track is
        // actually sounding (load time doesn't eat the fade window).
        // If loading did take a while, what is left of the other song decides.
        if let Some((dur_ms, base)) = self.crossfade_pending.take() {
            let left = self
                .ending_player
                .as_ref()
                .map_or(0, |p| self.ending_at.saturating_sub(p.position_ms()));
            self.crossfade_ramp = Some((Instant::now(), dur_ms.min(left).max(200), base));
        }
        self.run_active(duration_ms);
    }

    fn begin_track(&mut self, track: Track) -> Track {
        self.dj_levels.clear();
        self.state.dj_level = 0.;
        self.opened_loudness = self.loudness();
        self.following = None;
        self.follow_skip = None;
        self.audio_ms = 0;
        self.state.from_youtube = false;
        self.state.now_playing = Some(track.clone());
        self.state.audio_loading = true;
        self.state.playing = false;
        self.state.paused = false;
        self.state.position_ms = self.pending_seek.unwrap_or_default().min(track.duration_ms);
        self.state.duration_ms = track.duration_ms;
        self.state.error = None;
        self.state.format_label.clear();
        self.stop_requested = false;
        self.publish();
        track
    }

    /// Drains commands while a track is loading. Returns `true` if the current
    /// load was superseded by a new playback request or a stop.
    fn drain_during_load(&mut self) -> bool {
        let mut interrupted = false;
        while let Ok(cmd) = self.rx.try_recv() {
            match cmd {
                PlayerCommand::PlayContext {
                    label,
                    uri,
                    tracks,
                    start,
                } => {
                    self.queue.set_context(label, uri, tracks, start);
                    self.autoplay = None;
                    self.autoplay_suppress = None;
                    self.auto_skips = 0;
                    self.pending_auto = false;
                    self.sync_queue_state();
                    if let Some(t) = self.queue.current_track() {
                        self.pending = Some(t);
                        self.pending_seek = None;
                        interrupted = true;
                    }
                }
                PlayerCommand::PlayTrack(t) => {
                    self.queue.set_single(t.clone());
                    self.autoplay = None;
                    self.autoplay_suppress = None;
                    self.auto_skips = 0;
                    self.pending_auto = false;
                    self.sync_queue_state();
                    self.pending = Some(t);
                    self.pending_seek = None;
                    interrupted = true;
                }
                PlayerCommand::Next => {
                    if let Some(t) = self.queue.next_track(false) {
                        self.sync_queue_state();
                        self.pending = Some(t);
                        self.pending_seek = None;
                        self.auto_skips = 0;
                        self.pending_auto = false;
                        interrupted = true;
                    } else {
                        self.empty_next();
                    }
                }
                PlayerCommand::Previous => {
                    if let Some(t) = self.queue.previous_track() {
                        self.sync_queue_state();
                        self.pending = Some(t);
                        self.pending_seek = None;
                        self.auto_skips = 0;
                        self.pending_auto = false;
                        interrupted = true;
                    }
                }
                PlayerCommand::PlayUpcoming(i) => {
                    if let Some(t) = self.queue.select_upcoming(i) {
                        self.sync_queue_state();
                        self.pending = Some(t);
                        self.pending_seek = None;
                        self.auto_skips = 0;
                        self.pending_auto = false;
                        interrupted = true;
                    }
                }
                PlayerCommand::TogglePause => {}
                cmd @ PlayerCommand::Transfer { .. } => {
                    self.apply_meta_command(cmd);
                    interrupted = true;
                }
                PlayerCommand::SetPaused(true) => {
                    self.pending = None;
                    self.state.paused = true;
                    self.state.audio_loading = false;
                    self.state.position_ms = self.pending_seek.unwrap_or_default();
                    self.fade_player();
                    interrupted = true;
                }
                PlayerCommand::Stop => {
                    self.pending = None;
                    self.pending_seek = None;
                    self.autoplay = None;
                    self.state.audio_loading = false;
                    self.state.playing = false;
                    self.state.paused = false;
                    self.stop_requested = true;
                    self.publish();
                    self.fade_player();
                    interrupted = true;
                }
                PlayerCommand::SeekMs(ms) => {
                    self.pending_seek = Some(ms);
                }
                other => {
                    self.apply_meta_command(other);
                }
            }
        }
        if interrupted {
            self.publish();
        }
        interrupted
    }

    /// Applies commands that don't need an active audio stream. Returns true if
    /// the command changed playback context / requested a new track.
    fn apply_meta_command(&mut self, cmd: PlayerCommand) -> bool {
        if !matches!(&cmd, PlayerCommand::Transfer { .. }) {
            self.transfer_sync = None;
        }
        match cmd {
            PlayerCommand::Prefetch(uri) => self.prefetch_uri(&uri),
            #[cfg(test)]
            PlayerCommand::LoseDevice => {
                if let Some(player) = self.player.as_ref() {
                    player.lose()
                }
            }
            #[cfg(test)]
            PlayerCommand::DeviceRests(answer) => {
                let _ = answer.send(self.player.as_ref().is_some_and(|p| p.is_resting()));
            }
            PlayerCommand::StopAfterTrack(stop) => self.stop_after = stop,
            PlayerCommand::SkipDjSpeech(skip) => {
                self.queue.skip_dj_speech = skip;
                self.sync_queue_state();
                self.publish();
            }
            PlayerCommand::AppendDj { revision, tracks } => {
                if self.queue.revision != revision || self.queue.before_dj.is_none() {
                    return false;
                }
                self.queue.append_dj(revision, tracks);
                self.sync_queue_state();
                self.publish();
                if self.player.is_none() && self.pending.is_none() && !self.state.paused
                    && !self.state.audio_loading && self.state.duration_ms > 0
                    && self.state.position_ms >= self.state.duration_ms {
                    return self.apply_meta_command(PlayerCommand::Next);
                }
            }
            PlayerCommand::ToggleShuffle | PlayerCommand::SetShuffle(_)
            | PlayerCommand::SetRepeat(_) | PlayerCommand::CycleRepeat | PlayerCommand::SetAutoAdvance(_)
                if self.queue.before_dj.is_some() => {}
            PlayerCommand::SetBlockedArtists(artists) => {
                self.queue.set_blocked_artists(artists);
                self.sync_queue_state();
                self.publish();
            }
            PlayerCommand::SetVolume(v) => {
                self.state.volume = v.clamp(0.0, 1.5);
                self.publish();
            }
            PlayerCommand::SetEqualizer { enabled, gains } => {
                self.eq.set(enabled, &gains);
            }
            PlayerCommand::ToggleShuffle => {
                self.queue.toggle_shuffle();
                self.sync_queue_state();
                self.publish();
            }
            PlayerCommand::SetShuffle(on) => {
                self.queue.set_shuffle(on);
                self.sync_queue_state();
                self.publish();
            }
            PlayerCommand::CycleRepeat => {
                self.queue.cycle_repeat();
                self.sync_queue_state();
                self.publish();
            }
            PlayerCommand::SetRepeat(mode) => {
                self.queue.repeat = mode;
                self.sync_queue_state();
                self.publish();
            }
            PlayerCommand::ClearQueue => {
                self.queue.up_next.clear();
                self.sync_queue_state();
                self.publish();
            }
            PlayerCommand::SetOutput(id) => {
                if self.output == id { return false; }
                self.output = id;
                if let Some(stream) = self.player.take() {
                    self.pending_seek = Some(stream.position_ms());
                    stream.fade_out(Duration::from_millis(120));
                    if self.state.playing {
                        self.pending = self.state.now_playing.clone();
                        self.pending_auto = false;
                    }
                    return true;
                }
            }
            PlayerCommand::SetAutoAdvance(on) => {
                self.queue.auto_advance = on;
                self.state.auto_advance = on;
                self.publish();
            }
            PlayerCommand::AddToQueue(t) => {
                self.queue.add_to_queue(t);
                self.sync_queue_state();
                self.publish();
            }
            PlayerCommand::PlayNext(t) => {
                self.queue.play_next(t);
                self.sync_queue_state();
                self.publish();
            }
            PlayerCommand::PlayContext {
                label,
                uri,
                tracks,
                start,
            } => {
                self.queue.set_context(label, uri, tracks, start);
                self.autoplay = None;
                self.autoplay_suppress = None;
                self.auto_skips = 0;
                self.pending_auto = false;
                self.sync_queue_state();
                self.pending = self.queue.current_track();
                self.pending_seek = None;
                return true;
            }
            PlayerCommand::PlayTrack(t) => {
                self.queue.set_single(t.clone());
                self.autoplay = None;
                self.autoplay_suppress = None;
                self.auto_skips = 0;
                self.pending_auto = false;
                self.sync_queue_state();
                self.pending = Some(t);
                self.pending_seek = None;
                return true;
            }
            PlayerCommand::Next => {
                if let Some(t) = self.queue.next_track(false) {
                    self.sync_queue_state();
                    self.pending = Some(t);
                    self.pending_seek = None;
                    self.auto_skips = 0;
                    self.pending_auto = false;
                    return true;
                }
            }
            PlayerCommand::Previous => {
                if let Some(t) = self.queue.previous_track() {
                    self.sync_queue_state();
                    self.pending = Some(t);
                    self.pending_seek = None;
                    self.auto_skips = 0;
                    self.pending_auto = false;
                    return true;
                }
            }
            PlayerCommand::PlayUpcoming(i) => {
                if let Some(t) = self.queue.select_upcoming(i) {
                    self.sync_queue_state();
                    self.pending = Some(t);
                    self.pending_seek = None;
                    self.auto_skips = 0;
                    self.pending_auto = false;
                    return true;
                }
            }
            PlayerCommand::Stop => {
                self.pending = None;
                self.pending_seek = None;
                self.autoplay = None;
                self.stop_requested = true;
                self.state.playing = false;
                self.state.paused = false;
                self.state.audio_loading = false;
                self.state.position_ms = 0;
                self.publish();
            }
            PlayerCommand::SetPaused(false) if !self.state.playing && !self.state.audio_loading => {
                self.pending = self.state.now_playing.clone();
                self.pending_auto = false;
                return self.pending.is_some();
            }
            PlayerCommand::TogglePause | PlayerCommand::SetPaused(_) => {
                // Handled by the active/idle loops.
            }
            PlayerCommand::SeekMs(_) => {}
            PlayerCommand::Transfer { label, uri, tracks, index, position_ms, paused } => {
                if tracks.is_empty() {
                    return false;
                }
                self.state.playing = false;
                self.state.paused = paused;
                self.state.audio_loading = !paused;
                self.state.error = None;
                self.state.format_label.clear();
                self.apply_meta_command(PlayerCommand::Restore {
                    label, uri, tracks, index, position_ms, volume: self.state.volume,
                });
                self.pending = if paused { None } else { self.queue.current_track() };
                if !paused {
                    if let Some(uri) = self.queue.current_track().map(|t| t.uri) {
                        self.transfer_sync = Some((Instant::now(), position_ms, uri));
                    }
                }
                return true;
            }
            PlayerCommand::Restore {
                label,
                uri,
                tracks,
                index,
                position_ms,
                volume,
            } => {
                self.queue.set_context(label, uri, tracks, index);
                self.queue.up_next.clear();
                self.autoplay = None;
                self.autoplay_suppress = None;
                self.auto_skips = 0;
                self.pending_auto = false;
                self.state.volume = volume.clamp(0.0, 1.5);
                self.state.position_ms = position_ms;
                self.state.now_playing = self.queue.current_track();
                self.state.duration_ms = self.state.now_playing.as_ref().map_or(0, |t| t.duration_ms);
                self.pending_seek = (position_ms > 0).then_some(position_ms);
                self.sync_queue_state();
                self.publish();
            }
        }
        false
    }

    fn play_audio(&mut self, track: Track, format: u32, audio: DecodedAudio) {
        // DJ narration is already mastered speech; keep it out of music EQ/effects.
        let output = AudioOutput::play_owned(audio.samples, audio.sample_rate, audio.channels,
            self.output.as_deref(), Arc::new(EqShared::new()), self.state.volume);
        self.start_output(output, track.duration_ms, format, audio.sample_rate);
    }

    fn run_active(&mut self, mut duration_ms: u64) {
        let opened = Instant::now();
        let mut songs = 0;
        let mut warmed = false;
        let mut crossfade_tried = false;
        let mut loudness_change: Option<(Instant, Option<f32>)> = None;
        let mut paused_at: Option<Instant> = None;
        // The command that ended the wait of a paused player.
        let mut early = None;
        loop {
            // Drain pending commands.
            loop {
                let cmd = match early.take().map_or_else(|| self.rx.try_recv(), Ok) {
                    Ok(cmd) => cmd,
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        self.fade_player();
                        return;
                    }
                };
                match cmd {
                    PlayerCommand::SetPaused(paused) => {
                        if let Some(player) = self.player.as_ref() {
                            if paused { player.pause(); } else { player.resume(); }
                            // Keep a crossfading-outgoing track in sync so
                            // pause never leaves it audible alone.
                            if let Some(out) = self.ending_player.as_ref() {
                                if paused { out.pause(); } else { out.resume(); }
                            }
                            self.state.paused = paused;
                            self.state.playing = !paused;
                            self.publish();
                        }
                    }
                    PlayerCommand::TogglePause => {
                        let toggled = if let Some(player) = self.player.as_ref() {
                            Some(player.toggle_pause())
                        } else {
                            None
                        };
                        if let Some(running) = toggled {
                            if let Some(out) = self.ending_player.as_ref() {
                                if running { out.resume(); } else { out.pause(); }
                            }
                            self.state.paused = !running;
                            self.state.playing = running;
                            self.publish();
                        }
                    }
                    PlayerCommand::SetVolume(v) => {
                        self.state.volume = v.clamp(0.0, 1.5);
                        if let Some((_, _, base)) = self.crossfade_ramp.as_mut() {
                            *base = self.state.volume;
                            // Ramp application below owns both volumes for
                            // the rest of the window; don't fight it here.
                        } else if let Some(player) = self.player.as_ref() {
                            player.set_volume(self.state.volume);
                        }
                        self.publish();
                    }
                    PlayerCommand::SeekMs(ms) => {
                        let target = ms.min(duration_ms);
                        self.seek_player(target);
                        self.state.position_ms = target;
                        self.publish();
                    }
                    PlayerCommand::Stop => {
                        self.stop_requested = true;
                        self.autoplay = None;
                        self.state.playing = false;
                        self.state.paused = false;
                        self.state.audio_loading = false;
                        self.state.position_ms = 0;
                        self.state.format_label.clear();
                        self.publish();
                        self.fade_player();
                        return;
                    }
                    PlayerCommand::Next => {
                        if let Some(t) = self.queue.next_track(false) {
                            self.sync_queue_state();
                            self.pending = Some(t);
                            self.pending_seek = None;
                            self.auto_skips = 0;
                            self.pending_auto = false;
                            self.fade_player();
                            return;
                        } else if self.next_from_autoplay() {
                            return;
                        }
                    }
                    PlayerCommand::Previous => {
                        let pos = self
                            .player
                            .as_ref()
                            .map(|p| p.position_ms())
                            .unwrap_or(0);
                        if pos > 3000 {
                            self.seek_player(0);
                            self.state.position_ms = 0;
                            self.publish();
                        } else if let Some(t) = self.queue.previous_track() {
                            self.sync_queue_state();
                            self.pending = Some(t);
                            self.pending_seek = None;
                            self.auto_skips = 0;
                            self.pending_auto = false;
                            self.fade_player();
                            return;
                        } else {
                            self.seek_player(0);
                            self.state.position_ms = 0;
                            self.publish();
                        }
                    }
                    other => {
                        let changes_track = self.apply_meta_command(other);
                        if changes_track {
                            self.fade_player();
                            return;
                        }
                    }
                }
            }
            if self.stop_requested || self.pending.is_some() {
                self.fade_player();
                return;
            }
            // Crossfade ramps: incoming fades in from silence, the kept
            // outgoing player fades to zero and is dropped at f = 1.
            // Both are plain `cpal` streams the OS mixes. Two different songs
            // add up by power, so quarter sine curves keep the level even
            // where straight lines would dip in the middle.
            if let Some((started, dur_ms, base)) = self.crossfade_ramp {
                let f = (started.elapsed().as_millis() as u64).min(dur_ms) as f32
                    / dur_ms.max(1) as f32;
                if let Some(player) = self.player.as_ref() {
                    player.set_volume(base * (f * std::f32::consts::FRAC_PI_2).sin());
                }
                if let Some(out) = self.ending_player.as_ref() {
                    out.set_volume(base * (f * std::f32::consts::FRAC_PI_2).cos());
                }
                if f >= 1. {
                    self.ending_player = None;
                    self.crossfade_ramp = None;
                }
            }
            self.absorb_autoplay();
            self.maybe_prefetch_autoplay();
            let (song, pos, finished, lost) = {
                let Some(p) = self.player.as_ref() else {
                    return;
                };
                let (song, pos) = p.now();
                (song, pos, p.is_finished(), p.is_lost())
            };
            if song != songs {
                songs = song;
                let Some(ms) = self.followed(pos) else {
                    self.fade_player();
                    return;
                };
                duration_ms = ms;
                warmed = false;
                crossfade_tried = false;
                loudness_change = None;
                continue;
            }
            // Unplugged, or the system uses another output now: carry on there.
            if lost && !finished && self.state.playing {
                self.cancel_crossfade();
                self.player = None;
                self.pending_seek = Some(pos);
                self.pending_auto = false;
                self.losses = if opened.elapsed() < Duration::from_secs(2) {
                    self.losses + 1
                } else {
                    0
                };
                if self.losses > 4 {
                    // Pressing play tries again.
                    self.losses = 0;
                    self.state.position_ms = pos;
                    self.fail("Audio output error: the device keeps failing".into());
                } else {
                    self.pending = self.state.now_playing.clone();
                }
                return;
            }
            // The audio can be a little shorter than the track's details say.
            // Live radio has no end.
            let end = match (self.audio_ms, duration_ms) {
                (0, ms) | (ms, 0) => ms,
                (audio, details) => audio.min(details),
            };
            // Wait out rapid skips, then warm the next track early enough to
            // cover slower links (especially Linux/WSL) before this one ends.
            if !warmed && !finished && self.state.playing && self.queue.auto_advance
                && self.queue.repeat != RepeatMode::Track
                && (pos >= 1500 || duration_ms.saturating_sub(pos) <= 12000) {
                warmed = true;
                self.prefetch_next();
            }
            if !finished && self.state.playing && end > 0 {
                self.follow_on(end.saturating_sub(pos));
            }
            // Crossfade trigger: start the next track early so the two
            // overlap for the configured window. The current player is
            // kept alive as `ending_player` (NOT fade_player()'d) and
            // ramped out by the incoming track's run_active loop.
            if !finished
                && !crossfade_tried
                && self.crossfade_ramp.is_none()
                && self.ending_player.is_none()
                && !self.stop_after
                && self.queue.auto_advance
                && self.queue.repeat != RepeatMode::Track
                && self.state.playing
            {
                let cf_ms = self.eq.dsp_settings().crossfade_ms as u64;
                if cf_ms > 0
                    && end > cf_ms + 1000
                    && pos >= end.saturating_sub(cf_ms)
                {
                    crossfade_tried = true;
                    if let Some(t) = self.queue.next_track(true) {
                        self.sync_queue_state();
                        self.pending = Some(t);
                        self.pending_auto = true;
                        self.pending_seek = None;
                        self.crossfade_pending = Some((cf_ms, self.state.volume));
                        self.ending_at = end;
                        self.ending_player = self.player.take();
                        self.publish();
                        return;
                    }
                }
            }
            // Loudness changed: reopen this track where it is, once the slider
            // has rested. A paused track waits until it is resumed.
            let loudness = self.loudness();
            if loudness == self.opened_loudness {
                loudness_change = None;
            } else if loudness_change.is_none_or(|(_, seen)| seen != loudness) {
                loudness_change = Some((Instant::now(), loudness));
            } else if !finished
                && self.state.playing
                && self.crossfade_ramp.is_none()
                && loudness_change.is_some_and(|(at, _)| at.elapsed() >= DSP_REST)
            {
                if let Some(track) = self.state.now_playing.clone().filter(|t| t.narration.is_none()) {
                    self.pending = Some(track);
                    self.pending_seek = Some(pos);
                    self.pending_auto = false;
                    self.fade_player();
                    return;
                }
            }
            let Some(player) = self.player.as_ref() else {
                return;
            };
            if finished {
                if let Some(error) = player.stream_error() {
                    self.fail(format!("Decode error: {error}"));
                    return;
                }
                if std::mem::take(&mut self.stop_after) {
                    let next = (self.queue.auto_advance && self.queue.repeat != RepeatMode::Track)
                        .then(|| self.queue.next_track(true))
                        .flatten();
                    if let Some(next) = next {
                        self.sync_queue_state();
                        self.state.duration_ms = next.duration_ms;
                        self.state.now_playing = Some(next);
                        self.state.from_youtube = false;
                        self.state.format_label.clear();
                    }
                    self.state.playing = false;
                    self.state.paused = true;
                    self.state.position_ms = 0;
                    self.state.finished_serial = self.state.finished_serial.wrapping_add(1);
                    self.publish();
                    self.player = None;
                    return;
                }
                // Repeat-one restarts in place.
                if self.queue.auto_advance && self.queue.repeat == RepeatMode::Track {
                    let _ = player.seek_ms(0);
                    player.resume();
                    self.state.position_ms = 0;
                    self.state.playing = true;
                    self.state.paused = false;
                    self.state.finished_serial = self.state.finished_serial.wrapping_add(1);
                    self.publish();
                    std::thread::sleep(Duration::from_millis(20));
                    continue;
                }
                let next = if self.queue.auto_advance {
                    self.queue.next_track(true)
                } else {
                    None
                };
                let want_autoplay =
                    next.is_none() && self.can_autoplay() && self.autoplay_seed().is_some();
                self.state.playing = false;
                self.state.paused = false;
                self.state.position_ms = duration_ms;
                self.state.duration_ms = duration_ms;
                self.state.finished_serial = self.state.finished_serial.wrapping_add(1);
                if want_autoplay {
                    self.state.audio_loading = true;
                    self.state.format_label = "Finding more music…".into();
                    self.publish();
                    self.player = None;
                    self.maybe_prefetch_autoplay();
                    if let Some(tracks) = self.wait_for_autoplay() {
                        if self.stop_requested || self.pending.is_some() {
                            return;
                        }
                        if self.queue.append_autoplay(tracks) > 0 {
                            if let Some(t) = self.queue.next_track(true) {
                                self.sync_queue_state();
                                self.pending = Some(t);
                                self.pending_auto = true;
                                return;
                            }
                        }
                    }
                    if self.pending.is_some() || self.stop_requested {
                        return;
                    }
                    self.state.audio_loading = false;
                    self.state.format_label.clear();
                    self.publish();
                    return;
                }
                self.publish();
                if let Some(t) = next {
                    self.sync_queue_state();
                    self.pending = Some(t);
                    self.pending_auto = true;
                }
                self.player = None;
                return;
            }
            let changed = self.state.position_ms != pos;
            self.state.position_ms = pos;
            if !self.dj_levels.is_empty() {
                self.state.dj_level = self.dj_levels.get((pos / 25) as usize).copied().unwrap_or_default();
            }
            self.state.duration_ms = duration_ms;
            if changed {
                self.publish();
            }
            if self.state.paused && !self.state.playing {
                if paused_at.get_or_insert_with(Instant::now).elapsed() >= DEVICE_REST {
                    for player in self.player.iter().chain(&self.ending_player) {
                        player.rest();
                    }
                }
                early = self.rx.recv_timeout(PAUSED_LOOK).ok();
            } else {
                paused_at = None;
                std::thread::sleep(Duration::from_millis(25));
            }
        }
    }

    fn run(mut self) {
        loop {
            // Wait for work while idle.
            if self.player.is_none() && self.pending.is_none() {
                match self.rx.recv() {
                    Ok(PlayerCommand::TogglePause) => {
                        if let Some(track) = self.state.now_playing.clone() {
                            self.pending = Some(track);
                        } else if let Some(track) = self.queue.current_track() {
                            self.pending = Some(track);
                        }
                        self.auto_skips = 0;
                        self.pending_auto = false;
                        continue;
                    }
                    Ok(PlayerCommand::SeekMs(ms)) if self.state.paused => {
                        self.state.position_ms = ms.min(self.state.duration_ms);
                        self.pending_seek = Some(self.state.position_ms);
                        self.publish();
                        continue;
                    }
                    Ok(PlayerCommand::SeekMs(ms)) => {
                        // If a track is loaded but currently idle (e.g. finished),
                        // restart it from the requested position.
                        if let Some(track) = self.state.now_playing.clone() {
                            self.pending = Some(track);
                            self.pending_seek = Some(ms);
                        }
                        self.auto_skips = 0;
                        self.pending_auto = false;
                        continue;
                    }
                    Ok(PlayerCommand::Next) => {
                        // Advance the existing queue first; only ask autoplay for
                        // a continuation when the queue is exhausted.
                        let changes = self.apply_meta_command(PlayerCommand::Next);
                        if !changes {
                            let _ = self.next_from_autoplay();
                        }
                        continue;
                    }
                    Ok(cmd) => {
                        let changes = self.apply_meta_command(cmd);
                        if !changes && self.pending.is_none() {
                            continue;
                        }
                    }
                    Err(_) => return,
                }
            }
            // Start pending tracks; commands received during loading can queue
            // another pending track.
            while let Some(track) = self.pending.take() {
                self.stop_requested = false;
                self.start_pending(track);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use moodify_spotify::catalog::Track;

    fn track(id: &str) -> Track {
        Track {
            uri: format!("spotify:track:{id}"),
            title: id.into(),
            artist_names: "Artist".into(),
            playable: true,
            ..Default::default()
        }
    }

    fn artist_track(id: &str, artist: &str) -> Track {
        let mut t = track(id);
        t.artists = vec![moodify_spotify::catalog::ArtistRef {
            uri: format!("spotify:artist:{artist}"),
            name: artist.into(),
        }];
        t
    }

    #[test]
    fn the_app_hears_of_the_next_change_once() {
        let shared = Arc::new(Shared::default());
        let player = Player { eq: Arc::default(), tx: mpsc::channel().0, shared: shared.clone() };
        let (tx, calls) = mpsc::channel();
        let ask = |seen: &Arc<PlayerState>, name: &'static str| {
            let tx = tx.clone();
            player.on_change(seen, move || tx.send(name).unwrap())
        };
        let first = player.snapshot();
        // Asked twice, only the last one is called, and only once.
        assert!(ask(&first, "first") && ask(&first, "second"));
        assert!(calls.try_recv().is_err());
        shared.set(PlayerState { position_ms: 25, ..Default::default() });
        shared.set(PlayerState { position_ms: 50, ..Default::default() });
        assert_eq!(calls.try_iter().collect::<Vec<_>>(), ["second"]);
        // What was seen is old already: ask for a frame at once instead.
        assert!(!ask(&first, "late"));
        shared.set(PlayerState::default());
        assert!(calls.try_recv().is_err());
    }

    /// Waits until the player's state is as asked for, without any error.
    fn wait(player: &Player, what: &str, ok: &dyn Fn(&PlayerState) -> bool) -> Arc<PlayerState> {
        let end = Instant::now() + Duration::from_secs(15);
        loop {
            let s = player.snapshot();
            assert!(s.error.is_none(), "{what}: {:?}", s.error);
            if ok(&s) {
                return s;
            }
            assert!(Instant::now() < end, "{what}: {} at {}", s.format_label, s.position_ms);
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn is(s: &PlayerState, t: &Track) -> bool {
        s.now_playing.as_ref().is_some_and(|n| n.uri == t.uri)
    }

    /// Watches the end of a song until the next one has played for a while:
    /// nothing may stop, load or hang in between.
    fn follows(player: &Player, what: &str, next: &Track) -> Arc<PlayerState> {
        let serial = player.snapshot().finished_serial;
        let end = Instant::now() + Duration::from_secs(15);
        let (mut last, mut waited) = ((0, 0, Instant::now()), 0);
        loop {
            let s = player.snapshot();
            assert!(s.error.is_none(), "{what}: {:?}", s.error);
            assert!(s.playing && !s.audio_loading, "{what}: stopped at {}", s.position_ms);
            let song = s.finished_serial - serial;
            if (song, s.position_ms) != (last.0, last.1) {
                waited = waited.max(last.2.elapsed().as_millis());
                last = (song, s.position_ms, Instant::now());
            }
            if song == 1 && s.position_ms > 700 {
                assert!(is(&s, next), "{what}: {:?}", s.now_playing);
                assert_eq!(s.duration_ms, next.duration_ms);
                assert!(waited < 90, "{what}: nothing happened for {waited} ms");
                return s;
            }
            assert!(song < 2 && Instant::now() < end, "{what}: {song} {}", s.position_ms);
            std::thread::sleep(Duration::from_millis(3));
        }
    }

    /// An empty data folder for one live test. They take turns, because they
    /// share these variables and the sound device.
    fn scratch(name: &str) -> (std::sync::MutexGuard<'static, ()>, std::path::PathBuf) {
        static TURN: Mutex<()> = Mutex::new(());
        let turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("moodify-live-{name}-{}", std::process::id()));
        for var in ["APPDATA", "LOCALAPPDATA", "XDG_CONFIG_HOME", "XDG_CACHE_HOME", "XDG_DATA_HOME", "HOME"] {
            std::env::set_var(var, &dir);
        }
        (turn, dir)
    }

    /// Songs from Spotify's cache through the whole player, silently: without
    /// a gap, with loudness correction, and across a crossfade. MOODIFY_SONGS
    /// lists at least three, separated like PATH; copies of them are played.
    #[test]
    #[ignore = "needs an audio device, ffmpeg and cached songs in MOODIFY_SONGS"]
    fn live_cached_songs() {
        let (_turn, dir) = scratch("songs");
        let cache = AudioCache::new(dir.join("songs"), u64::MAX);
        let files = std::env::var_os("MOODIFY_SONGS").unwrap();
        let songs: Vec<Track> = std::env::split_paths(&files)
            .take(3)
            .enumerate()
            .map(|(i, path)| {
                let format = std::fs::read_to_string(path.with_extension("fmt")).unwrap();
                let uri = format!("spotify:track:{i:022}");
                cache.put(&uri, format.trim().parse().unwrap(), &std::fs::read(&path).unwrap()).unwrap();
                let song = StreamDecoder::cached(std::fs::File::open(&path).unwrap()).unwrap();
                // A song that follows is opened by its path, and has to be
                // the same song at the same place then.
                let copy = cache.path_for_uri(&uri).unwrap();
                let mut direct = song;
                let mut by_path = open_file(&copy, 0, None).unwrap();
                assert!(direct.pkt_duration_ms() > 60_000, "{path:?}");
                assert_eq!(by_path.pkt_duration_ms(), direct.pkt_duration_ms(), "{path:?}");
                for at in [0, 30, 7] {
                    let frame = at * direct.pkt_rate() as u64;
                    direct.pkt_seek(frame).unwrap();
                    by_path.pkt_seek(frame).unwrap();
                    assert_eq!(by_path.pkt_samples(), direct.pkt_samples(), "{path:?} at {at} s");
                }
                Track { uri, duration_ms: direct.pkt_duration_ms(), ..track("song") }
            })
            .collect();
        let [first, second, third] = &songs[..] else { panic!("three songs") };
        let player = Player::spawn_with(AuthSession::guest(), cache);
        player.set_volume(0.);
        player.play_context("Mix".into(), String::new(), songs.clone(), 0);
        wait(&player, "start", &|s| s.playing && s.position_ms > 300);
        player.seek_ms(first.duration_ms - 2500);
        wait(&player, "first seek", &|s| s.position_ms > first.duration_ms - 2500);
        let s = follows(&player, "the second song", second);
        assert!(!s.from_youtube && !s.format_label.is_empty(), "{}", s.format_label);
        // With pitch and loudness, from the start of a song.
        player.set_dsp(Some(-14.), 2., 0);
        player.play_context("Mix".into(), String::new(), songs.clone(), 1);
        wait(&player, "loudness", &|s| is(s, second) && s.playing && s.format_label.contains("48") && s.position_ms > 300);
        player.seek_ms(second.duration_ms - 3500);
        wait(&player, "second seek", &|s| s.position_ms > second.duration_ms - 3500);
        follows(&player, "the third song", third);
        // Five seconds of crossfade, as many people use it.
        player.set_dsp(None, 0., 5000);
        player.play_context("Mix".into(), String::new(), songs.clone(), 0);
        wait(&player, "crossfade", &|s| is(s, first) && s.playing && s.position_ms > 300);
        player.seek_ms(first.duration_ms - 6500);
        wait(&player, "third seek", &|s| s.position_ms > first.duration_ms - 6500);
        let mut last = 0;
        wait(&player, "the crossfade", &|s| !is(s, first) || s.position_ms > first.duration_ms - 5030);
        loop {
            let s = player.snapshot();
            if !is(&s, first) {
                break;
            }
            last = s.position_ms;
            assert!(last < first.duration_ms - 4500, "no crossfade at {last}");
            std::thread::sleep(Duration::from_millis(3));
        }
        assert!(last > first.duration_ms - 5100, "too early at {last}");
        wait(&player, "after the crossfade", &|s| is(s, second) && s.playing && s.position_ms > 5300);
        player.stop();
        std::thread::sleep(Duration::from_millis(300));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Plays a prepared YouTube cache file through the real engine, silently.
    /// Pitch must change without touching playback; loudness reopens the song
    /// in place, also when it is changed while paused.
    #[test]
    #[ignore = "needs an audio device and ffmpeg; uses scratch data folders"]
    fn live_youtube_fallback_and_pitch() {
        let (_turn, dir) = scratch("play");
        let cache = moodify_audio::ytdlp::cache_dir();
        assert!(cache.starts_with(&dir), "{cache:?}");
        std::fs::create_dir_all(&cache).unwrap();
        let ok = std::process::Command::new(moodify_audio_engine::ffmpeg::find_ffmpeg().unwrap())
            .args(["-v", "error", "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=44100:duration=30", "-ac", "2"])
            .arg(cache.join("dQw4w9WgXcQ.q4.m4a"))
            .status()
            .unwrap();
        assert!(ok.success());
        let id = "4uLU6hMCjMI75M1A2tKUQC";
        let matches = moodify_audio::resolver::SpotifyMatcher::default_path();
        assert!(matches.starts_with(&dir), "{matches:?}");
        moodify_audio::resolver::SpotifyMatcher::new(matches).remember_match(
            id,
            &moodify_audio::resolver::SpotifyMatch {
                video_id: "dQw4w9WgXcQ".into(),
                title: "Test".into(),
                duration_sec: 30,
            },
        );
        let song = Track {
            duration_ms: 30_000,
            ..track(id)
        };
        let player = Player::spawn(AuthSession::guest());
        player.set_volume(0.);
        let wait = |what: &str, ok: &dyn Fn(&PlayerState) -> bool| wait(&player, what, ok);
        player.play_track(song);
        let s = wait("start", &|s| s.playing && s.position_ms > 1500);
        assert!(s.format_label.starts_with("YouTube"), "{}", s.format_label);
        assert!(s.format_label.contains("44.1"), "{}", s.format_label);
        assert!(s.from_youtube);
        player.set_dsp(None, 3., 0);
        let started = (Instant::now(), player.snapshot().position_ms);
        while started.0.elapsed() < Duration::from_millis(1500) {
            let s = player.snapshot();
            assert!(s.playing && !s.audio_loading && s.format_label.contains("44.1"), "{}", s.format_label);
            std::thread::sleep(Duration::from_millis(5));
        }
        let moved = player.snapshot().position_ms - started.1;
        assert!((1350..1650).contains(&moved), "the song kept its speed: {moved}");
        player.set_dsp(Some(-14.), 3., 0);
        // ffmpeg delivers 48 kHz, so the label shows which decoder is in use.
        let after = wait("loudness", &|s| s.playing && s.format_label.contains("48"));
        assert!(after.position_ms >= 3000 && after.position_ms < 6500, "{}", after.position_ms);
        wait("keeps playing", &|s| s.position_ms > after.position_ms + 1000);
        player.toggle_pause();
        let paused = wait("pause", &|s| s.paused);
        player.set_dsp(None, 0., 0);
        std::thread::sleep(Duration::from_millis(600));
        assert!(player.snapshot().paused, "a loudness change must not resume a paused song");
        player.toggle_pause();
        let back = wait("back to normal", &|s| s.playing && s.format_label.contains("44.1"));
        assert!(back.position_ms + 200 >= paused.position_ms, "{} {}", back.position_ms, paused.position_ms);

        // Songs that are on this device follow each other without loading.
        // The second one is the Spotify song that comes from YouTube.
        for (name, hz, rate) in [("aaaaaaaaaaa", 300, 44_100), ("bbbbbbbbbbb", 520, 48_000)] {
            let ok = std::process::Command::new(moodify_audio_engine::ffmpeg::find_ffmpeg().unwrap())
                .args(["-v", "error", "-f", "lavfi", "-i"])
                .arg(format!("sine=frequency={hz}:sample_rate={rate}:duration=20"))
                .args(["-ac", "2"])
                .arg(cache.join(format!("{name}.q4.m4a")))
                .status()
                .unwrap();
            assert!(ok.success());
        }
        let tube = |name: &str| Track {
            uri: format!("moodify:yt:{name}"),
            title: name.into(),
            duration_ms: 20_000,
            playable: true,
            ..Default::default()
        };
        let first = tube("aaaaaaaaaaa");
        let second = Track { duration_ms: 30_000, ..track(id) };
        let third = tube("bbbbbbbbbbb");
        let follows = |what: &str, next: &Track| follows(&player, what, next);
        let songs = vec![first.clone(), second.clone(), third.clone()];
        player.play_context("Mix".into(), String::new(), songs, 0);
        wait("first song", &|s| is(s, &first) && s.playing && s.position_ms > 1800);
        player.seek_ms(17_500);
        wait("first seek", &|s| s.position_ms > 17_500);
        let s = follows("to a Spotify song from YouTube", &second);
        assert!(s.from_youtube && s.format_label.starts_with("YouTube · 44.1"), "{}", s.format_label);
        assert_eq!(s.context_index, 1);
        // The queue changes after the next song was prepared.
        player.seek_ms(27_000);
        wait("second seek", &|s| s.position_ms > 28_200);
        player.play_next(first.clone());
        follows("to a song queued late", &first);
        player.seek_ms(17_500);
        wait("third seek", &|s| s.position_ms > 17_500);
        let s = follows("to another sample rate", &third);
        assert!(!s.from_youtube && s.format_label.contains("48.0"), "{}", s.format_label);
        assert_eq!(s.context_index, 2);
        // The output is unplugged: the song goes on where it was.
        let before = wait("before unplugging", &|s| s.position_ms > 2000);
        player.send(PlayerCommand::LoseDevice);
        std::thread::sleep(Duration::from_millis(60));
        let s = wait("after unplugging", &|s| s.playing && !s.audio_loading);
        assert!((before.position_ms..before.position_ms + 900).contains(&s.position_ms));
        let later = wait("going on", &|s| s.position_ms > before.position_ms + 1200);
        assert!(is(&later, &third) && later.finished_serial == before.finished_serial);
        // The same while paused: only when it is resumed.
        player.toggle_pause();
        let paused = wait("second pause", &|s| s.paused);
        player.send(PlayerCommand::LoseDevice);
        std::thread::sleep(Duration::from_millis(300));
        assert!(player.snapshot().paused);
        player.toggle_pause();
        let s = wait("resumed", &|s| s.playing && !s.audio_loading && s.position_ms > paused.position_ms + 300);
        assert!(s.position_ms < paused.position_ms + 1500 && is(&s, &third));
        // A paused song lets the device rest after a while, not at once.
        // Seeking leaves it alone, and playing wakes it at that place.
        let rests = || {
            let (tx, rx) = std::sync::mpsc::channel();
            player.send(PlayerCommand::DeviceRests(tx));
            rx.recv_timeout(Duration::from_secs(5)).unwrap()
        };
        let long = DEVICE_REST + 2 * PAUSED_LOOK;
        player.toggle_pause();
        wait("long pause", &|s| s.paused);
        assert!(!rests(), "it rested at once");
        std::thread::sleep(long);
        assert_eq!(rests(), cfg!(windows));
        player.seek_ms(6000);
        wait("seek while resting", &|s| s.paused && s.position_ms == 6000);
        assert_eq!(rests(), cfg!(windows));
        let pressed = Instant::now();
        player.toggle_pause();
        wait("waking", &|s| s.playing && s.position_ms > 6000);
        assert!(pressed.elapsed() < Duration::from_millis(300), "{:?}", pressed.elapsed());
        assert!(!rests());
        let s = wait("awake", &|s| s.position_ms > 7000);
        assert!(s.playing && is(&s, &third));
        assert!(pressed.elapsed() > Duration::from_millis(900), "too fast");
        // The device goes away while it rests.
        player.toggle_pause();
        std::thread::sleep(long);
        assert_eq!(rests(), cfg!(windows));
        let paused = player.snapshot();
        player.send(PlayerCommand::LoseDevice);
        std::thread::sleep(Duration::from_millis(100));
        assert!(player.snapshot().paused);
        player.toggle_pause();
        let s = wait("another device", &|s| s.playing && !s.audio_loading && s.position_ms > paused.position_ms + 300);
        assert!(s.position_ms < paused.position_ms + 1500 && is(&s, &third));
        assert!(!rests());
        // A device that keeps failing ends in a message, not in a loop.
        // Pressing play goes on from there.
        let before = player.snapshot();
        let end = Instant::now() + Duration::from_secs(10);
        while player.snapshot().error.is_none() {
            assert!(Instant::now() < end, "reopened forever");
            player.send(PlayerCommand::LoseDevice);
            std::thread::sleep(Duration::from_millis(40));
        }
        let failed = player.snapshot();
        assert!(!failed.playing && is(&failed, &third));
        assert!((before.position_ms..before.position_ms + 3000).contains(&failed.position_ms));
        player.toggle_pause();
        std::thread::sleep(Duration::from_millis(150));
        let s = wait("after the failure", &|s| s.playing && !s.audio_loading && s.position_ms > failed.position_ms);
        assert!(s.position_ms < failed.position_ms + 1500 && is(&s, &third));
        // Crossfade: the next song starts early, and pressing Next in the
        // middle of it goes on as usual.
        player.set_dsp(None, 2., 3000);
        player.play_context("Mix".into(), String::new(), vec![first.clone(), third.clone(), second.clone()], 0);
        wait("crossfade on", &|s| is(s, &first) && s.playing && s.position_ms > 1800);
        player.seek_ms(15_500);
        wait("before the crossfade", &|s| s.position_ms > 15_500);
        let mut last = 0;
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            let s = player.snapshot();
            assert!(s.error.is_none() && Instant::now() < end, "{:?} at {}", s.error, s.position_ms);
            if is(&s, &third) {
                break;
            }
            last = s.position_ms;
            std::thread::sleep(Duration::from_millis(3));
        }
        assert!((16_900..17_150).contains(&last), "the next song started at {last}");
        wait("the crossfade is over", &|s| is(s, &third) && s.playing && s.position_ms > 3300);
        player.seek_ms(16_800);
        wait("the second crossfade", &|s| is(s, &second) && s.playing && s.position_ms > 900);
        player.previous();
        wait("back during a crossfade", &|s| is(s, &third) && s.playing && s.position_ms > 900);
        // Asked to stop after a song, it does so at its very end, with the
        // next one ready for when play is pressed.
        player.send(PlayerCommand::StopAfterTrack(true));
        player.play_context("Mix".into(), String::new(), vec![first.clone(), third.clone()], 0);
        wait("the last song", &|s| is(s, &first) && s.playing && s.position_ms > 300);
        player.seek_ms(18_500);
        let serial = player.snapshot().finished_serial;
        wait("its end", &|s| s.finished_serial == serial + 1);
        std::thread::sleep(Duration::from_millis(300));
        let s = player.snapshot();
        assert!(s.paused && !s.playing && !s.audio_loading && is(&s, &third));
        assert_eq!((s.position_ms, s.duration_ms, s.context_index), (0, 20_000, 1));
        player.toggle_pause();
        wait("the next morning", &|s| is(s, &third) && s.playing && s.position_ms > 300);
        // Loudness correction does not bring the gaps back.
        player.set_dsp(Some(-14.), 2., 0);
        player.play_context("Mix".into(), String::new(), vec![first.clone(), third.clone()], 0);
        wait("loudness on", &|s| is(s, &first) && s.playing && s.position_ms > 1800);
        player.seek_ms(16_000);
        wait("fourth seek", &|s| s.position_ms > 16_000);
        follows("with loudness and pitch", &third);
        player.stop();
        std::thread::sleep(Duration::from_millis(300));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The song prepared to follow has to be the one the queue really goes to.
    #[test]
    fn following_is_what_next_track_picks() {
        let mut seed = 99u64;
        let mut random = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        let mut known = 0;
        for _ in 0..400 {
            let mut q = QueueModel::new();
            q.set_blocked_artists(vec!["spotify:artist:b".into()]);
            let mut n = 0;
            let mut any = |random: &mut dyn FnMut(usize) -> usize| {
                n += 1;
                let mut t = artist_track(&format!("t{n}"), ["a", "b", "c"][random(3)]);
                t.playable = random(5) > 0;
                t
            };
            let len = 1 + random(6);
            let songs = (0..len).map(|_| any(&mut random)).collect();
            q.set_context("Mix".into(), "spotify:playlist:1".into(), songs, random(len));
            for _ in 0..30 {
                match random(8) {
                    0 => q.toggle_shuffle(),
                    1 => drop(q.cycle_repeat()),
                    2 => q.add_to_queue(any(&mut random)),
                    3 => q.play_next(any(&mut random)),
                    4 => drop(q.append_autoplay(vec![any(&mut random)])),
                    5 => drop(q.previous_track()),
                    _ => {
                        let expected = q.following();
                        let next = q.next_track(true);
                        if let Some(expected) = expected {
                            known += 1;
                            assert_eq!(next.map(|t| t.uri), Some(expected.uri));
                        }
                    }
                }
            }
        }
        assert!(known > 800, "{known}");
    }

    #[test]
    fn blocked_artists_are_skipped_everywhere() {
        let mut q = QueueModel::new();
        q.set_blocked_artists(vec!["spotify:artist:a".into()]);
        let tracks = vec![
            artist_track("1", "a"),
            artist_track("2", "b"),
            artist_track("3", "a"),
            artist_track("4", "c"),
        ];
        q.set_context("Mix".into(), "spotify:playlist:1".into(), tracks, 1);
        q.add_to_queue(artist_track("q1", "a"));
        q.add_to_queue(artist_track("q2", "c"));
        let up: Vec<_> = q.upcoming(10).into_iter().map(|u| u.track.title).collect();
        assert_eq!(up, ["q2", "4"]);
        assert_eq!(q.next_track(true).unwrap().title, "q2");
        assert_eq!(q.next_track(true).unwrap().title, "4");
        assert!(q.next_track(true).is_none());
        assert_eq!(q.previous_track().unwrap().title, "2");
        assert!(q.previous_track().is_none());
        q.set_single(artist_track("5", "b"));
        assert_eq!(q.append_autoplay(vec![artist_track("x", "a"), artist_track("y", "b")]), 1);
        assert_eq!(q.next_track(true).unwrap().title, "y");
        q.set_blocked_artists(vec![]);
        q.set_context("Mix".into(), "spotify:playlist:1".into(), vec![artist_track("1", "a"), artist_track("2", "b")], 0);
        assert_eq!(q.next_track(true).unwrap().title, "2");
    }

    #[test]
    fn dj_auto_skip_applies_to_start_paging_and_rewind() {
        let mut q = QueueModel::new();
        let mut voice = track("intro");
        voice.narration = Some(moodify_spotify::dj::Clip::from_mp3(vec![], "Hello".into()));
        q.skip_dj_speech = true;
        let set = vec![voice.clone(), voice.clone(), track("a")];
        q.set_context("DJ".into(), moodify_spotify::dj::URI.into(), set.clone(), 0);
        let old = q.revision;
        q.set_context("DJ".into(), moodify_spotify::dj::URI.into(), set, 0);
        q.append_dj(old, vec![track("stale")]);
        assert_eq!(q.current_track().unwrap().title, "a");
        assert!(q.previous_track().is_none());
        q.append_dj(q.revision, vec![voice, track("b")]);
        assert_eq!(q.upcoming(10).len(), 1);
        assert_eq!(q.next_track(true).unwrap().title, "b");
        assert_eq!(q.previous_track().unwrap().title, "a");
        q.skip_dj_speech = false;
        assert_eq!(q.next_track(true).unwrap().title, "intro");
    }

    #[test]
    fn dj_pages_keep_order_and_restore_playback_options() {
        let mut q = QueueModel::new();
        q.repeat = RepeatMode::Track;
        q.set_shuffle(true);
        q.auto_advance = false;
        q.set_context("DJ".into(), moodify_spotify::dj::URI.into(), vec![track("speech"), track("a")], 0);
        assert!(q.auto_advance && !q.shuffle);
        assert_eq!(q.repeat, RepeatMode::Off);
        let revision = q.revision;
        q.append_dj(revision, vec![track("b")]);
        q.append_dj(revision, vec![track("stale")]);
        assert_eq!(q.current_track().unwrap().title, "speech");
        assert_eq!(q.select_upcoming(0).unwrap().title, "a");
        assert_eq!(q.next_track(true).unwrap().title, "b");
        assert!(q.next_track(true).is_none());
        q.set_single(track("other"));
        q.append_dj(q.revision, vec![track("stale")]);
        assert_eq!(q.context_tracks.len(), 1);
        assert!(q.shuffle && !q.auto_advance);
        assert_eq!(q.repeat, RepeatMode::Track);
    }

    #[test]
    fn license_restricted_is_only_403() {
        let status = |code| SpotifyError::Status {
            status: code,
            body: String::new(),
        };
        assert!(license_restricted(&status(403)));
        assert!(!license_restricted(&status(401)));
        assert!(!license_restricted(&status(429)));
        assert!(!license_restricted(&SpotifyError::MissingToken));
    }

    #[test]
    fn context_next_previous_and_repeat() {
        let mut q = QueueModel::new();
        let tracks: Vec<Track> = (0..3).map(|i| track(&i.to_string())).collect();
        q.set_context("ctx".into(), "spotify:playlist:p".into(), tracks, 0);
        assert_eq!(q.next_track(true).unwrap().uri, "spotify:track:1");
        assert_eq!(q.next_track(true).unwrap().uri, "spotify:track:2");
        assert!(q.next_track(true).is_none());
        q.repeat = RepeatMode::Context;
        assert_eq!(q.next_track(true).unwrap().uri, "spotify:track:0");
        assert_eq!(q.previous_track().unwrap().uri, "spotify:track:2");
        assert_eq!(q.previous_track().unwrap().uri, "spotify:track:1");
        let up = q.upcoming(10);
        assert_eq!(up.len(), 3);
        assert_eq!(up[0].track.uri, "spotify:track:2");
        assert_eq!(up[1].track.uri, "spotify:track:0");
        assert_eq!(up[2].track.uri, "spotify:track:1");
    }

    #[test]
    fn user_queue_wins_over_context() {
        let mut q = QueueModel::new();
        q.set_context("ctx".into(), "c".into(), vec![track("a"), track("b")], 0);
        q.play_next(track("q1"));
        q.add_to_queue(track("q2"));
        let up = q.upcoming(10);
        assert_eq!(up[0].track.title, "q1");
        assert_eq!(up[1].track.title, "q2");
        assert_eq!(up[2].track.title, "b");
        assert_eq!(q.next_track(true).unwrap().title, "q1");
        assert_eq!(q.next_track(true).unwrap().title, "q2");
        assert_eq!(q.next_track(true).unwrap().title, "b");
        assert_eq!(q.context_index, 1);
    }

    #[test]
    fn shuffle_visits_every_track_once() {
        let mut q = QueueModel::new();
        q.set_shuffle(true);
        let tracks: Vec<Track> = (0..8).map(|i| track(&i.to_string())).collect();
        q.set_context("ctx".into(), "c".into(), tracks, 3);
        let mut seen = vec![3usize];
        for _ in 0..7 {
            let t = q.next_track(true).unwrap();
            let idx: usize = t.title.parse().unwrap();
            assert!(!seen.contains(&idx), "duplicate {idx}");
            seen.push(idx);
        }
        assert!(q.next_track(true).is_none());
        seen.sort();
        assert_eq!(seen, (0..8).collect::<Vec<_>>());
    }

    #[test]
    fn select_upcoming_user_and_context() {
        let mut q = QueueModel::new();
        q.set_context("ctx".into(), "c".into(), vec![track("a"), track("b"), track("c")], 0);
        q.add_to_queue(track("u"));
        let up = q.upcoming(10);
        assert_eq!(up.len(), 3); // u, b, c (context index 0 => next b)
        let picked = q.select_upcoming(0).unwrap();
        assert_eq!(picked.title, "u");
        assert!(q.up_next.is_empty());
        let picked = q.select_upcoming(1).unwrap(); // after removal upcoming = b, c
        assert_eq!(picked.title, "c");
        assert_eq!(q.context_index, 2);
    }

    #[test]
    fn autoplay_continues_after_context_end() {
        let mut q = QueueModel::new();
        q.set_context("ctx".into(), "spotify:playlist:p".into(), vec![track("a"), track("b")], 0);
        assert_eq!(q.next_track(true).unwrap().title, "b");
        assert!(q.next_track(true).is_none());
        assert_eq!(q.append_autoplay(vec![track("x"), track("y")]), 2);
        assert_eq!(q.append_autoplay(vec![track("x"), track("z")]), 1);
        let up = q.upcoming(10);
        assert_eq!(up.len(), 3);
        assert_eq!(up[0].track.title, "x");
        assert!(matches!(up[0].source, UpcomingSource::Autoplay(0)));
        assert_eq!(q.next_track(true).unwrap().title, "x");
        assert_eq!(q.current_track().unwrap().title, "x");
        assert_eq!(q.next_track(true).unwrap().title, "y");
        assert_eq!(q.previous_track().unwrap().title, "x");
        assert_eq!(q.previous_track().unwrap().title, "b");
        assert_eq!(q.current_track().unwrap().title, "b");
        assert_eq!(q.next_track(true).unwrap().title, "x");
        assert_eq!(q.next_track(true).unwrap().title, "y");
        assert_eq!(q.next_track(true).unwrap().title, "z");
        assert!(q.next_track(true).is_none());
    }

    #[test]
    fn shuffle_then_autoplay_keeps_context_order_intact() {
        let mut q = QueueModel::new();
        q.set_shuffle(true);
        let tracks: Vec<Track> = (0..4).map(|i| track(&i.to_string())).collect();
        q.set_context("ctx".into(), "spotify:playlist:p".into(), tracks, 0);
        for _ in 0..3 {
            assert!(q.next_track(true).is_some());
        }
        assert!(q.next_track(true).is_none());
        assert_eq!(q.append_autoplay(vec![track("x"), track("y")]), 2);
        let up = q.upcoming(10);
        assert_eq!(up.len(), 2);
        assert_eq!(up[0].track.title, "x");
        assert!(matches!(up[0].source, UpcomingSource::Autoplay(0)));
        assert_eq!(q.next_track(true).unwrap().title, "x");
        assert_eq!(q.next_track(true).unwrap().title, "y");
        assert!(q.next_track(true).is_none());
    }

    #[test]
    fn select_upcoming_autoplay_track() {
        let mut q = QueueModel::new();
        q.set_context("ctx".into(), "spotify:playlist:p".into(), vec![track("a")], 0);
        q.append_autoplay(vec![track("x"), track("y"), track("z")]);
        let up = q.upcoming(10);
        assert_eq!(up[0].track.title, "x");
        assert_eq!(up[1].track.title, "y");
        let picked = q.select_upcoming(1).unwrap();
        assert_eq!(picked.title, "y");
        assert_eq!(q.current_track().unwrap().title, "y");
        assert_eq!(q.next_track(true).unwrap().title, "z");
        assert_eq!(q.previous_track().unwrap().title, "y");
    }
}
