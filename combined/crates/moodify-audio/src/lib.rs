//! Moodify audio *resolution* (combined-tree trim).
//!
//! In the combined app, playback/output is Moodify's job
//! (`moodify-audio-engine`: Symphonia `StreamDecoder` -> `cpal` -> EQ), so
//! Moodify's own playback engine from the standalone Rust port
//! (`engine.rs`, `dsp.rs`, and the Phase-0 spike `play_file` in the
//! original `lib.rs`) is intentionally **not** included here. Keeping it
//! also forced a second `cpal` version (0.16 vs Moodify's 0.18), which
//! Cargo rejects (`links = "alsa"` may only appear once in a graph).
//!
//! What remains is the part Moodify doesn't have: the resolver chain
//! (local/cached file -> .arch providers -> yt-dlp stream -> yt-dlp
//! download), yt-dlp discovery/search/quality tiers, and the download
//! manager. The originals are untouched in `D:\Moodify\rust\`.

pub mod downloads;
pub mod resolver;
pub mod ytdlp;
