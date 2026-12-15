//! Reqwest service clients, landed in dependency order (Phase 4):
//! lyrics race + matcher, radio builders + Radio Browser, podcast RSS,
//! metadata/charts parsers, diagnostics, updates, tag editor, Spotify
//! embed import, and the Groq/Discord/Together protocol builders.
//! Pure parsers are unit-tested offline; live network calls are thin
//! reqwest wrappers whose request shapes mirror the C++ clients.

pub mod arch;
pub mod charts;
pub mod diagnostics;
pub mod discord;
pub mod groq;
pub mod localimport;
pub mod lyrics;
pub mod metadata;
pub mod notifications;
pub mod podcasts;
pub mod radio;
pub mod radiobrowser;
pub mod release_radar;
pub mod search_artists;
pub mod spotify_import;
pub mod tags;
pub mod together;
pub mod updates;
pub mod youtube;

pub use arch::{ArchModuleInfo, ArchModuleManager};

pub use lyrics::{
    clean_artist_for_lyrics, clean_title_for_lyrics, detect_format, is_plausible_match,
    match_score, normalize_for_match, parse_vtt_to_lrc, parse_youlyplus_lyrics,
    split_combined_title, LyricsCache, LyricsFormat, LyricsHit, LyricsProvider, LyricsQuery,
};
pub use radio::{
    build_album_radio, build_artist_radio, build_track_radio, taste_eligible, RadioPreferences,
};
