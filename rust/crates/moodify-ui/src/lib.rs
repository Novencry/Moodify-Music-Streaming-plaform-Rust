//! rust-glass presentation layer.
//!
//! Phase 5 builds the real shell/pages/panels/widgets/theme here.
//! Phase 0 ships only `spike`: a throwaway surface proving every
//! load-bearing widget and the audio threading model before feature code.
//! The product surface is `app::MoodifyApp` (shell + Home/Search/Library/
//! Playlist/Liked/Settings/NowPlaying), driven from the composition root.

pub mod app;
pub mod discord_loop;
pub mod i18n;
pub mod platform;
pub mod render;
pub mod spike;

pub use app::{AppOptions, MoodifyApp};
