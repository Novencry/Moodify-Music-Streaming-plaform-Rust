//! On-disk cache for decrypted Ogg audio files.

use crate::error::SpotifyError;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const DEFAULT_MAX_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Clone, Debug)]
pub struct AudioCache {
    dir: PathBuf,
    max_bytes: u64,
}

impl AudioCache {
    /// Default cache directory: `%LOCALAPPDATA%\moodify\cache\audio`
    /// (or `$MOODIFY_CACHE/audio` when set).
    pub fn default_dir() -> Self {
        let base = if let Ok(p) = std::env::var("MOODIFY_CACHE") {
            PathBuf::from(p)
        } else {
            crate::user_data::data_dir().join("cache")
        };
        Self {
            dir: base.join("audio"),
            max_bytes: DEFAULT_MAX_BYTES,
        }
    }

    pub fn new(dir: impl Into<PathBuf>, max_bytes: u64) -> Self {
        Self {
            dir: dir.into(),
            max_bytes,
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn max_bytes(&self) -> u64 {
        self.max_bytes
    }

    fn key(uri: &str) -> String {
        let raw = uri.strip_prefix("spotify:track:").unwrap_or(uri);
        raw.chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
            .collect()
    }

    fn data_path(&self, uri: &str) -> PathBuf {
        self.dir.join(format!("{}.ogg", Self::key(uri)))
    }

    fn format_path(&self, uri: &str) -> PathBuf {
        self.dir.join(format!("{}.fmt", Self::key(uri)))
    }

    /// Keep a handle to the same file even if the cache is pruned during playback.
    pub fn open(&self, uri: &str) -> Option<(u32, fs::File)> {
        let file = fs::File::open(self.data_path(uri)).ok()?;
        if file.metadata().ok()?.len() < 64 {
            return None;
        }
        let format = fs::read_to_string(self.format_path(uri))
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .unwrap_or(1);
        Some((format, file))
    }

    /// Path of the decrypted cached file, if present. Used by the
    /// combined app's ffmpeg loudnorm/pitch decode path, which needs a
    /// filesystem path rather than an open handle.
    pub fn path_for_uri(&self, uri: &str) -> Option<PathBuf> {
        let path = self.data_path(uri);
        path.is_file().then_some(path)
    }

    pub fn get(&self, uri: &str) -> Option<(u32, Vec<u8>)> {
        use std::io::Read;
        let (format, mut file) = self.open(uri)?;
        let mut data = Vec::new();
        file.read_to_end(&mut data).ok()?;
        Some((format, data))
    }

    /// Writes the decrypted file atomically and prunes old entries above the
    /// configured cache limit.
    pub fn put(&self, uri: &str, format: u32, data: &[u8]) -> Result<(), SpotifyError> {
        if data.len() < 64 {
            return Ok(());
        }
        fs::create_dir_all(&self.dir)?;
        let data_path = self.data_path(uri);
        let fmt_path = self.format_path(uri);
        let tmp = data_path.with_extension("ogg.tmp");
        fs::write(&tmp, data)?;
        fs::rename(&tmp, &data_path)?;
        let fmt_tmp = fmt_path.with_extension("fmt.tmp");
        fs::write(&fmt_tmp, format.to_string())?;
        fs::rename(&fmt_tmp, &fmt_path)?;
        self.prune();
        Ok(())
    }

    pub fn remove(&self, uri: &str) {
        let _ = fs::remove_file(self.data_path(uri));
        let _ = fs::remove_file(self.format_path(uri));
    }

    fn prune(&self) {
        let mut entries: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
        let Ok(read) = fs::read_dir(&self.dir) else {
            return;
        };
        let mut total = 0u64;
        for entry in read.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("ogg") {
                continue;
            }
            let Ok(meta) = entry.metadata() else { continue };
            let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            total = total.saturating_add(meta.len());
            entries.push((modified, meta.len(), path));
        }
        if total <= self.max_bytes {
            return;
        }
        entries.sort_by_key(|(t, _, _)| *t);
        for (_, len, path) in entries {
            if total <= self.max_bytes {
                break;
            }
            if fs::remove_file(&path).is_ok() {
                total = total.saturating_sub(len);
                let fmt = path.with_extension("fmt");
                let _ = fs::remove_file(fmt);
            }
        }
    }
}

#[allow(dead_code)]
pub fn cache_age(path: &Path) -> Option<Duration> {
    let modified = fs::metadata(path).ok()?.modified().ok()?;
    modified.elapsed().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_prune() {
        let dir = std::env::temp_dir().join(format!(
            "moodify-cache-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let cache = AudioCache::new(&dir, 1024);
        let uri = "spotify:track:abc123";
        let data = vec![7u8; 512];
        cache.put(uri, 1, &data).unwrap();
        assert_eq!(cache.get(uri).map(|(f, d)| (f, d.len())), Some((1, 512)));
        let (_, mut reader) = cache.open(uri).unwrap();
        cache.remove(uri);
        assert!(cache.open(uri).is_none());
        let mut read = Vec::new();
        std::io::Read::read_to_end(&mut reader, &mut read).unwrap();
        assert_eq!(read, data);
        drop(reader);
        let _ = fs::remove_dir_all(&dir);
    }
}
