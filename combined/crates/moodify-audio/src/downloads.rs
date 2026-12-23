//! Download manager: local files record synchronously; everything else
//! downloads through the resolver on a worker thread, one at a time.
//! Port of `src/services/DownloadManager.cpp` against a storage trait
//! (the rusqlite `LocalLibrary` implementation lands in Phase 2).
//!
//! Removal deletes the backing file only when it lives inside the yt-dlp
//! cache directory — a user's own local files are never deleted.

use crate::resolver::Resolver;
use moodify_core::{track_key, Track};
use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::mpsc;

#[derive(Clone, Debug)]
pub struct DownloadRecord {
    pub track: Track,
    pub playlist_id: i32,
}

/// Storage surface the manager needs (implemented by LocalLibrary in
/// Phase 2; tests use an in-memory store).
pub trait DownloadStore: Send {
    fn record_download(&mut self, track: &Track, local_file: &str, playlist_id: i32) -> bool;
    fn is_downloaded(&self, track: &Track) -> bool;
    fn downloads(&self) -> Vec<DownloadRecord>;
    fn remove_download(&mut self, track: &Track) -> bool;
    fn remove_downloads_for_playlist(&mut self, playlist_id: i32) -> usize;
    fn downloaded_keys(&self) -> HashSet<String>;
}

enum JobDone {
    Ok {
        track: Box<Track>,
        playlist_id: i32,
        path: PathBuf,
    },
    Failed {
        title: String,
        error: String,
    },
}

/// Deletes `local_file` only when it is inside `cache_dir` (cleaned,
/// case-insensitive prefix on Windows semantics — paths here are
/// Windows paths in practice).
pub fn delete_if_in_cache(local_file: &str, cache_dir: &Path) -> bool {
    if local_file.is_empty() {
        return false;
    }
    let path = clean_path(Path::new(local_file));
    let cache = clean_path(cache_dir);
    if !path.is_file() {
        return false;
    }
    let path_s = path.to_string_lossy().replace('\\', "/").to_lowercase();
    let cache_s = cache.to_string_lossy().replace('\\', "/").to_lowercase();
    if !path_s.starts_with(&format!("{cache_s}/")) {
        return false;
    }
    std::fs::remove_file(&path).is_ok()
}

fn clean_path(path: &Path) -> PathBuf {
    // Lexical cleanup approximating QDir::cleanPath for our inputs:
    // resolve `.`/`..` components without touching the filesystem where
    // possible; fall back to canonicalize for existing paths.
    if let Ok(canon) = path.canonicalize() {
        return canon;
    }
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

pub struct DownloadManager<S: DownloadStore> {
    store: S,
    resolver: Resolver,
    cache_dir: PathBuf,
    queue: VecDeque<(Track, i32)>,
    active: Option<(Track, i32)>,
    completed: u64,
    total: u64,
    changed_count: u64,
    failed: Vec<(String, String)>,
    done_rx: Option<mpsc::Receiver<JobDone>>,
}

impl<S: DownloadStore> DownloadManager<S> {
    pub fn new(store: S, resolver: Resolver) -> Self {
        let cache_dir = resolver.cache_dir.clone();
        DownloadManager {
            store,
            resolver,
            cache_dir,
            queue: VecDeque::new(),
            active: None,
            completed: 0,
            total: 0,
            changed_count: 0,
            failed: Vec::new(),
            done_rx: None,
        }
    }

    pub fn store(&self) -> &S {
        &self.store
    }
    pub fn store_mut(&mut self) -> &mut S {
        &mut self.store
    }
    pub fn pending_count(&self) -> usize {
        self.queue.len() + usize::from(self.active.is_some())
    }
    pub fn progress(&self) -> (u64, u64) {
        (self.completed, self.total)
    }
    pub fn changed_count(&self) -> u64 {
        self.changed_count
    }
    pub fn failures(&self) -> &[(String, String)] {
        &self.failed
    }

    pub fn download_tracks(&mut self, tracks: &[Track], playlist_id: i32) {
        self.completed = 0;
        self.total = 0;
        for track in tracks {
            self.download_track(track, playlist_id);
        }
    }

    pub fn download_track(&mut self, track: &Track, playlist_id: i32) {
        if track.title.trim().is_empty() {
            return;
        }
        self.total += 1;
        // Already on disk locally: recording it is the whole job.
        if !track.local_file.is_empty() && Path::new(&track.local_file).is_file() {
            self.store
                .record_download(track, &track.local_file, playlist_id);
            self.completed += 1;
            self.changed_count += 1;
            return;
        }
        let key = track_key(track);
        let queued = self
            .active
            .as_ref()
            .map(|(t, _)| track_key(t) == key)
            .unwrap_or(false)
            || self.queue.iter().any(|(t, _)| track_key(t) == key);
        if queued {
            self.total -= 1;
            return;
        }
        self.queue.push_back((track.clone(), playlist_id));
        self.pump();
    }

    fn pump(&mut self) {
        if self.active.is_some() {
            return;
        }
        let Some((track, playlist_id)) = self.queue.pop_front() else {
            return;
        };
        let (tx, rx) = mpsc::channel();
        self.done_rx = Some(rx);
        self.active = Some((track.clone(), playlist_id));
        // Spawn with a Resolver clone-by-value stand-in: Resolver is not
        // Clone; build a fresh one from the same configuration.
        let resolver = Resolver {
            cache_dir: self.resolver.cache_dir.clone(),
            quality_index: self.resolver.quality_index,
            offline_only: self.resolver.offline_only,
            sponsor_block_remove: self.resolver.sponsor_block_remove,
            arch: self.resolver.arch.clone(),
            matcher: self.resolver.matcher.clone(),
            yt_dlp_exe: self.resolver.yt_dlp_exe.clone(),
        };
        std::thread::spawn(move || {
            let result = resolver.download_for_cache(&track);
            let done = match result {
                Ok(path) => JobDone::Ok {
                    track: Box::new(track.clone()),
                    playlist_id,
                    path,
                },
                Err(e) => JobDone::Failed {
                    title: track.title.clone(),
                    error: e.to_string(),
                },
            };
            let _ = tx.send(done);
        });
    }

    /// Polls for finished downloads; call from the owner's event loop
    /// (and from tests until `pending_count() == 0`).
    pub fn poll_complete(&mut self) {
        let Some(rx) = self.done_rx.as_ref() else {
            return;
        };
        let done = match rx.try_recv() {
            Ok(d) => d,
            Err(_) => return,
        };
        self.done_rx = None;
        self.active = None;
        match done {
            JobDone::Ok {
                track,
                playlist_id,
                path,
            } => {
                let mut stored = track.clone();
                if stored.local_file.is_empty() {
                    stored.local_file = path.to_string_lossy().into_owned();
                }
                let path_s = path.to_string_lossy().into_owned();
                let local = if stored.local_file.is_empty() {
                    path_s.as_str()
                } else {
                    stored.local_file.as_str()
                };
                self.store.record_download(&stored, local, playlist_id);
                self.changed_count += 1;
                self.completed += 1;
            }
            JobDone::Failed { title, error } => {
                self.failed.push((title, error));
                self.completed += 1;
            }
        }
        self.pump();
    }

    pub fn is_busy(&self) -> bool {
        self.pending_count() > 0
    }

    /// Waits (polling `poll_complete`) until the queue drains or the
    /// timeout elapses. Used by tests and shutdown paths.
    pub fn wait_idle(&mut self, timeout: std::time::Duration) -> bool {
        let started = std::time::Instant::now();
        while self.is_busy() {
            self.poll_complete();
            if started.elapsed() > timeout {
                return false;
            }
            if self.active.is_some() {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
        true
    }

    pub fn remove_download(&mut self, track: &Track) -> bool {
        let key = track_key(track);
        let records = self.store.downloads();
        let mut found = false;
        for record in &records {
            if track_key(&record.track) == key {
                found = true;
                delete_if_in_cache(&record.track.local_file, &self.cache_dir);
                break;
            }
        }
        if !found {
            found = self.store.is_downloaded(track);
        }
        let removed = self.store.remove_download(track);
        if removed {
            self.changed_count += 1;
        }
        removed || found
    }

    pub fn remove_downloads(&mut self, tracks: &[Track]) -> usize {
        let mut removed = 0;
        for track in tracks {
            if self.remove_download(track) {
                removed += 1;
            }
        }
        removed
    }

    pub fn remove_all_downloads(&mut self) -> bool {
        let records = self.store.downloads();
        for record in &records {
            delete_if_in_cache(&record.track.local_file, &self.cache_dir);
        }
        let mut ok = true;
        for record in &records {
            ok &= self.store.remove_download(&record.track);
        }
        if ok && !records.is_empty() {
            self.changed_count += 1;
        }
        ok
    }
}

impl<S: DownloadStore> DownloadManager<S> {
    pub fn resolver(&self) -> &Resolver {
        &self.resolver
    }
    pub fn cache_dir(&self) -> &Path {
        &self.cache_dir
    }
}
