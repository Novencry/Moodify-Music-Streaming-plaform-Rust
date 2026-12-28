//! Local user data that lives outside Spotify's own directories:
//! an offline/UI cache of Liked Songs and UI/player preferences under
//! `%LOCALAPPDATA%\rustify` on Windows, `~/Library/Application Support/rustify`
//! on macOS and `~/.local/share/rustify` on Linux.
//! The authoritative server-side Liked Songs
//! collection is fetched through `catalog::load_liked_songs_for` and
//! modified through `actions`.

use crate::catalog::Track;
use crate::error::SpotifyError;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub fn data_dir() -> PathBuf {
    #[cfg(windows)]
    {
        let local = std::env::var("LOCALAPPDATA").unwrap_or_else(|_| ".".into());
        PathBuf::from(local).join("rustify")
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(home) = std::env::var("HOME") {
            if !home.is_empty() {
                return PathBuf::from(home)
                    .join("Library")
                    .join("Application Support")
                    .join("rustify");
            }
        }
        PathBuf::from(".rustify")
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
            if !xdg.is_empty() {
                return PathBuf::from(xdg).join("rustify");
            }
        }
        if let Ok(home) = std::env::var("HOME") {
            if !home.is_empty() {
                return PathBuf::from(home).join(".local").join("share").join("rustify");
            }
        }
        PathBuf::from(".rustify")
    }
}

/// Persistent 40-char hex device id shared by client-token and Connect.
pub fn stable_device_id() -> String {
    static ID: OnceLock<String> = OnceLock::new();
    ID.get_or_init(|| {
        let path = data_dir().join("device_id");
        if let Ok(raw) = fs::read_to_string(&path) {
            let id = raw.trim().to_ascii_lowercase();
            if id.len() == 40 && id.bytes().all(|b| b.is_ascii_hexdigit()) {
                return id;
            }
        }
        use ring::rand::{SecureRandom, SystemRandom};
        let mut bytes = [0u8; 20];
        let _ = SystemRandom::new().fill(&mut bytes);
        let id: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        let _ = fs::create_dir_all(data_dir());
        let _ = fs::write(&path, &id);
        id
    })
    .clone()
}

pub fn liked_path() -> PathBuf {
    data_dir().join("liked.json")
}

pub fn load_liked_from(path: &Path) -> Vec<Track> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_default(),
        Err(_) => Vec::new(),
    }
}

/// Loads the locally persisted Liked Songs collection (newest first).
pub fn load_liked() -> Vec<Track> {
    load_liked_from(&liked_path())
}

pub fn save_liked_to(path: &Path, tracks: &[Track]) -> Result<(), SpotifyError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let bytes = serde_json::to_vec_pretty(tracks)?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

pub fn save_liked(tracks: &[Track]) {
    let _ = save_liked_to(&liked_path(), tracks);
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Preferences {
    /// 0.0..=1.0 output volume.
    pub volume: f32,
    pub shuffle: bool,
    /// "off" | "context" | "track"
    pub repeat: String,
    pub auto_advance: bool,
    /// Maximum size of the decrypted audio cache in MiB.
    pub audio_cache_limit_mb: u64,
    pub last_context_uri: String,
    pub last_context_label: String,
    pub last_track_uri: String,
    pub last_position_ms: u64,
    /// Account that owns the saved playback snapshot; empty for older prefs.
    pub last_account: String,
    /// Folders scanned for local audio files.
    #[serde(default)]
    pub local_folders: Vec<String>,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            volume: 0.8,
            shuffle: false,
            repeat: "off".into(),
            auto_advance: true,
            audio_cache_limit_mb: 512,
            last_context_uri: String::new(),
            last_context_label: String::new(),
            last_track_uri: String::new(),
            last_position_ms: 0,
            last_account: String::new(),
            local_folders: Vec::new(),
        }
    }
}

pub fn preferences_path() -> PathBuf {
    data_dir().join("prefs.json")
}

pub fn load_preferences_from(path: &Path) -> Preferences {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_default(),
        Err(_) => Preferences::default(),
    }
}

pub fn load_preferences() -> Preferences {
    load_preferences_from(&preferences_path())
}

pub fn save_preferences_to(path: &Path, prefs: &Preferences) -> Result<(), SpotifyError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let bytes = serde_json::to_vec_pretty(prefs)?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

pub fn save_preferences(prefs: &Preferences) {
    let _ = save_preferences_to(&preferences_path(), prefs);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::Track;

    #[test]
    fn liked_roundtrip_and_missing_file() {
        let dir = std::env::temp_dir().join(format!("rustify-liked-test-{}", std::process::id()));
        let path = dir.join("liked.json");
        let _ = fs::remove_dir_all(&dir);
        assert!(load_liked_from(&path).is_empty());
        let tracks = vec![Track {
            uri: "spotify:track:a".into(),
            title: "A".into(),
            playable: true,
            ..Default::default()
        }];
        save_liked_to(&path, &tracks).unwrap();
        let loaded = load_liked_from(&path);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].uri, "spotify:track:a");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn preferences_roundtrip() {
        let dir = std::env::temp_dir().join(format!("rustify-prefs-test-{}", std::process::id()));
        let path = dir.join("prefs.json");
        let _ = fs::remove_dir_all(&dir);
        let mut p = Preferences::default();
        p.volume = 0.42;
        p.shuffle = true;
        p.repeat = "track".into();
        save_preferences_to(&path, &p).unwrap();
        let loaded = load_preferences_from(&path);
        assert!((loaded.volume - 0.42).abs() < 1e-6);
        assert!(loaded.shuffle);
        assert_eq!(loaded.repeat, "track");
        p.last_account = "listener".into();
        p.last_track_uri = "spotify:track:test".into();
        save_preferences_to(&path, &p).unwrap();
        let loaded = load_preferences_from(&path);
        assert_eq!(loaded.last_account, "listener");
        assert_eq!(loaded.last_track_uri, "spotify:track:test");
        let _ = fs::remove_dir_all(&dir);
    }
}
