//! Local user profile (`profile.json`). Port of
//! `src/services/UserProfile.*` (avatar pixmap handling becomes raw PNG
//! bytes in/out — the UI layer owns image encoding).

use serde_json::{Map, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub struct UserProfile {
    profile_path: PathBuf,
    display_name: String,
    spotify_name: String,
    bio: String,
    avatar_path: String,
    created_at: i64,
    changed: AtomicU64,
}

impl UserProfile {
    pub fn new(path: impl AsRef<Path>) -> Self {
        let mut profile = UserProfile {
            profile_path: path.as_ref().to_path_buf(),
            display_name: String::new(),
            spotify_name: String::new(),
            bio: String::new(),
            avatar_path: String::new(),
            created_at: 0,
            changed: AtomicU64::new(0),
        };
        profile.load();
        profile
    }

    pub fn open_default() -> Self {
        Self::new(moodify_core::history::app_data_dir().join("profile.json"))
    }

    pub fn profile_path(&self) -> &Path {
        &self.profile_path
    }

    /// Explicit local name, else Spotify name, else "You".
    pub fn display_name(&self) -> String {
        if !self.display_name.is_empty() {
            self.display_name.clone()
        } else if !self.spotify_name.is_empty() {
            self.spotify_name.clone()
        } else {
            "You".to_string()
        }
    }

    pub fn local_name(&self) -> &str {
        &self.display_name
    }
    pub fn spotify_name(&self) -> &str {
        &self.spotify_name
    }
    pub fn bio(&self) -> &str {
        &self.bio
    }
    pub fn avatar_path(&self) -> &str {
        &self.avatar_path
    }
    pub fn created_at(&self) -> i64 {
        self.created_at
    }
    pub fn change_count(&self) -> u64 {
        self.changed.load(Ordering::Relaxed)
    }

    fn load(&mut self) {
        let Ok(bytes) = std::fs::read(&self.profile_path) else {
            return;
        };
        let Ok(value) = serde_json::from_slice::<Value>(&bytes) else {
            return;
        };
        let Some(root) = value.as_object() else {
            return;
        };
        let get = |k: &str| {
            root.get(k)
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .trim()
                .to_string()
        };
        self.display_name = get("displayName");
        self.spotify_name = get("spotifyName");
        self.bio = get("bio");
        self.avatar_path = get("avatarPath");
        self.created_at = root.get("createdAt").and_then(|v| v.as_i64()).unwrap_or(0);
    }

    fn save(&self) {
        let mut root = Map::new();
        root.insert("displayName".into(), Value::from(self.display_name.clone()));
        root.insert("spotifyName".into(), Value::from(self.spotify_name.clone()));
        root.insert("bio".into(), Value::from(self.bio.clone()));
        root.insert("avatarPath".into(), Value::from(self.avatar_path.clone()));
        root.insert("createdAt".into(), Value::from(self.created_at));
        let bytes = serde_json::to_vec_pretty(&Value::Object(root)).unwrap_or_default();
        if let Some(parent) = self.profile_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let tmp = self
            .profile_path
            .with_extension(format!("tmp-{}", std::process::id()));
        if std::fs::write(&tmp, &bytes).is_ok() {
            let _ = std::fs::rename(&tmp, &self.profile_path);
        }
    }

    fn stamp_created(&mut self) {
        if self.created_at == 0 {
            self.created_at = crate::library::now_secs();
        }
    }

    pub fn set_display_name(&mut self, name: &str) {
        let clean = name.trim().to_string();
        if clean == self.display_name {
            return;
        }
        self.display_name = clean;
        self.stamp_created();
        self.save();
        self.changed.fetch_add(1, Ordering::Relaxed);
    }

    pub fn set_spotify_name(&mut self, name: &str) {
        let clean = name.trim().to_string();
        if clean == self.spotify_name {
            return;
        }
        self.spotify_name = clean;
        self.save();
        self.changed.fetch_add(1, Ordering::Relaxed);
    }

    pub fn clear_spotify_name(&mut self) {
        self.set_spotify_name("");
    }

    pub fn set_bio(&mut self, bio: &str) {
        let clean = bio.trim().to_string();
        if clean == self.bio {
            return;
        }
        self.bio = clean;
        self.stamp_created();
        self.save();
        self.changed.fetch_add(1, Ordering::Relaxed);
    }

    /// Stores PNG bytes as `profile-avatar.png` beside profile.json.
    pub fn set_avatar_png(&mut self, png_bytes: &[u8]) {
        if png_bytes.is_empty() {
            return;
        }
        let Some(parent) = self.profile_path.parent() else {
            return;
        };
        let _ = std::fs::create_dir_all(parent);
        let path = parent.join("profile-avatar.png");
        if std::fs::write(&path, png_bytes).is_err() {
            return;
        }
        let path_s = path.to_string_lossy().into_owned();
        if path_s == self.avatar_path {
            self.changed.fetch_add(1, Ordering::Relaxed);
            return;
        }
        self.avatar_path = path_s;
        self.stamp_created();
        self.save();
        self.changed.fetch_add(1, Ordering::Relaxed);
    }

    pub fn clear_avatar(&mut self) {
        if self.avatar_path.is_empty() {
            return;
        }
        let _ = std::fs::remove_file(&self.avatar_path);
        self.avatar_path.clear();
        self.save();
        self.changed.fetch_add(1, Ordering::Relaxed);
    }

    pub fn avatar_bytes(&self) -> Option<Vec<u8>> {
        if self.avatar_path.is_empty() {
            return None;
        }
        std::fs::read(&self.avatar_path).ok()
    }
}
