//! Pure Moodify core: the Track model and variant classification
//! (`src/data/Track`), queue/shuffle/repeat index logic
//! (`src/player/PlaybackQueue`) and the play-history / playback-session
//! JSON wire formats (`src/player/PlayHistoryStore`,
//! `PlaybackSessionStore`). No UI, no network, no settings access —
//! file paths are passed in by callers (storage layer, Phase 2).

pub mod history;
pub mod queue;
pub mod session;
pub mod track;

pub use history::{
    load_play_history_file, parse_play_history_json, save_play_history_file,
    serialize_play_history_json, DEFAULT_HISTORY_MAX_ITEMS,
};
pub use queue::{PlaybackQueue, RepeatMode};
pub use session::{
    load_playback_session_file, parse_playback_session, save_playback_session_file,
    serialize_playback_session, PlaybackSession,
};
pub use track::{
    default_cover_key, ensure_display_data, format_duration, is_official_label_track,
    original_track_title, track_key, track_variant_badge, track_variant_label, track_variant_of,
    Track, TrackSource, TrackVariant, COVER_KEY_ARTIST_SEPARATOR,
};
