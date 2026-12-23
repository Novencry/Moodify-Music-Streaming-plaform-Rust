//! On-device storage: `moodify.db` / `listening-stats.db` (rusqlite,
//! schema in docs/rust-port/MAPPING.md §3), JSON stores (§4), DPAPI
//! `SecureTokenStore` blobs (§7) and QSettings-compatible settings.
//!
//! Phase 2: the real stores with in-place migrations, damaged-DB
//! self-repair/salvage, registry settings at the C++ QSettings location,
//! ZIP backup/restore, playlist share links and the local profile.
//! `smoke_open_copy` remains for the Phase 0 spike binary.

pub mod b64;
pub mod backup;
pub mod library;
pub mod listening_stats;
pub mod profile;
pub mod secrets;
pub mod settings;
pub mod share;
pub mod zip_archive;

pub use backup::{
    apply_pending_restore_if_any, export_to, pending_restore_directory, stage_restore, BackupResult,
};
pub use library::{
    AudioFeatures, DownloadRecord, LocalFolder, LocalLibrary, LocalPlaylist, PodcastEpisode,
    PodcastSubscription, SmartPlaylist, TasteFeedbackKind,
};
pub use listening_stats::{ListeningStats, TopArtist, TopTrack};
pub use profile::UserProfile;
pub use settings::{SettingsStore, SettingsValue};
pub use share::{
    decode_share_link, encode_share_link, shared_playlist_from_json, shared_playlist_from_tracks,
    shared_playlist_to_json, track_from_shared, SharedPlaylist, SharedPlaylistTrack,
};
pub use zip_archive::ZipEntry;

use rusqlite::Connection;
use std::path::Path;
use std::time::Instant;

#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
}

/// Opens a **copy** of a moodify database read-only and reports its tables,
/// row counts and a timed full-table scan of the largest table. The spike
/// uses this to prove rusqlite handles the real schema (Phase 0 exit test);
/// production code opens the live file in Phase 2.
pub fn smoke_open_copy(path: &Path) -> Result<String, StorageError> {
    let conn = Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    let mut stmt = conn.prepare(
        "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
    )?;
    let tables: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<Result<_, _>>()?;
    drop(stmt);
    let mut report = format!("db={} tables={}\n", path.display(), tables.len());
    let mut largest = (String::new(), 0usize);
    for t in &tables {
        let n: i64 = conn.query_row(&format!("SELECT COUNT(*) FROM \"{t}\""), [], |r| r.get(0))?;
        report.push_str(&format!("  {t}: {n} rows\n"));
        if (n as usize) > largest.1 {
            largest = (t.clone(), n as usize);
        }
    }
    if !largest.0.is_empty() {
        let started = Instant::now();
        let cols: Vec<String> = {
            let s = conn.prepare(&format!("SELECT * FROM \"{}\"", largest.0))?;
            s.column_names().iter().map(|c| c.to_string()).collect()
        };
        let mut s = conn.prepare(&format!("SELECT * FROM \"{}\"", largest.0))?;
        let mut rows = s.query([])?;
        let mut scanned = 0usize;
        while rows.next()?.is_some() {
            scanned += 1;
        }
        report.push_str(&format!(
            "  full scan of {} ({} cols): {} rows in {:?}\n",
            largest.0,
            cols.len(),
            scanned,
            started.elapsed()
        ));
    }
    Ok(report)
}
