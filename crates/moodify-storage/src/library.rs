//! SQLite local library. Port of `src/services/LocalLibrary.*` — same
//! schema (created/migrated in place), same SQL ordering and timestamp
//! semantics, same damaged-database recovery (WAL set-aside → restore
//! from main file, else rebuild + row salvage with a user notice).
//!
//! Qt signals become counters (`change_count`, `liked_change_count`)
//! incremented at exactly the points the C++ emits `libraryChanged` /
//! `likedChanged`.

use moodify_core::track::{ensure_display_data, simplified, Rgb, Track, TrackSource};
use rusqlite::{params, Connection, OptionalExtension, Row};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Civil date from days since epoch (Howard Hinnant's algorithm), UTC.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// Qt `QLocale().toString(date, "d MMM yyyy")` (English month abbreviations).
pub fn format_date_ms(ms: i64) -> String {
    let days = ms.div_euclid(86_400_000);
    let (y, m, d) = civil_from_days(days);
    format!("{d} {} {y}", MONTHS[(m.clamp(1, 12) - 1) as usize])
}

fn format_datetime_secs(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{d} {} {y}, {:02}:{:02}",
        MONTHS[(m.clamp(1, 12) - 1) as usize],
        rem / 3600,
        (rem % 3600) / 60
    )
}

fn timestamp_suffix() -> String {
    let secs = now_secs();
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}{m:02}{d:02}-{:02}{:02}{:02}",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

#[derive(Clone, Debug, Default)]
pub struct LocalPlaylist {
    pub id: i32,
    pub name: String,
    pub track_count: i32,
    pub updated_at: i64,
    pub folder_id: i32,
    pub cover_url: String,
    pub first_artwork_url: String,
    pub first_cover_key: String,
}

#[derive(Clone, Debug, Default)]
pub struct LocalFolder {
    pub id: i32,
    pub name: String,
    pub playlist_count: i32,
}

#[derive(Clone, Debug, Default)]
pub struct DownloadRecord {
    pub track: Track,
    pub playlist_id: i32,
    pub downloaded_at: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TasteFeedbackKind {
    Hide,
    Dislike,
    BanArtist,
}

impl TasteFeedbackKind {
    pub fn name(self) -> &'static str {
        match self {
            TasteFeedbackKind::Hide => "hide",
            TasteFeedbackKind::Dislike => "dislike",
            TasteFeedbackKind::BanArtist => "ban-artist",
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct PodcastSubscription {
    pub feed_url: String,
    pub title: String,
    pub artwork_url: String,
    pub auto_download: bool,
    pub last_checked: i64,
}

#[derive(Clone, Debug, Default)]
pub struct PodcastEpisode {
    pub feed_url: String,
    pub guid: String,
    pub title: String,
    pub audio_url: String,
    pub duration_sec: i32,
    pub published_at: i64,
    pub local_file: String,
    pub resume_ms: i32,
    pub finished: bool,
}

#[derive(Clone, Debug, Default)]
pub struct SmartPlaylist {
    pub id: i32,
    pub name: String,
    pub kind: String,
    pub params: String,
    pub generated_at: i64,
    pub tracks: Vec<Track>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AudioFeatures {
    pub energy: f64,
    pub tempo_bpm: f64,
    pub centroid_hz: f64,
    pub zero_crossing_rate: f64,
}

impl AudioFeatures {
    pub fn is_valid(&self) -> bool {
        self.centroid_hz > 0.0
    }
}

fn color_name(color: &Option<Rgb>) -> String {
    match color {
        Some([r, g, b]) => format!("#{r:02x}{g:02x}{b:02x}"),
        None => "#000000".to_string(),
    }
}

fn color_name_or_empty(color: &Option<Rgb>) -> String {
    match color {
        Some([r, g, b]) => format!("#{r:02x}{g:02x}{b:02x}"),
        None => String::new(),
    }
}

fn parse_color(text: &str) -> Option<Rgb> {
    let hex = text.strip_prefix('#')?;
    let parse_pair = |s: &str| u8::from_str_radix(s, 16).ok();
    if hex.len() == 6 {
        Some([
            parse_pair(&hex[0..2])?,
            parse_pair(&hex[2..4])?,
            parse_pair(&hex[4..6])?,
        ])
    } else if hex.len() == 3 {
        let d = |b: u8| (b as char).to_digit(16).map(|v| (v * 17) as u8);
        let h = hex.as_bytes();
        Some([d(h[0])?, d(h[1])?, d(h[2])?])
    } else {
        None
    }
}

fn row_str(row: &Row, idx: usize) -> String {
    row.get::<_, Option<String>>(idx)
        .ok()
        .flatten()
        .unwrap_or_default()
}
fn row_i32(row: &Row, idx: usize) -> i32 {
    row.get::<_, Option<i64>>(idx).ok().flatten().unwrap_or(0) as i32
}
fn row_i64(row: &Row, idx: usize) -> i64 {
    row.get::<_, Option<i64>>(idx).ok().flatten().unwrap_or(0)
}
fn row_f64(row: &Row, idx: usize) -> f64 {
    row.get::<_, Option<f64>>(idx).ok().flatten().unwrap_or(0.0)
}

fn track_from_stored_row(row: &Row) -> Track {
    Track {
        id: row_str(row, 0),
        title: row_str(row, 1),
        artist: row_str(row, 2),
        album: row_str(row, 3),
        artwork_url: row_str(row, 4),
        cover_key: row_str(row, 5),
        color1: parse_color(&row_str(row, 6)),
        color2: parse_color(&row_str(row, 7)),
        duration_sec: row_i32(row, 8),
        source: TrackSource::from_i32(row_i32(row, 9)),
        local_file: row_str(row, 10),
        ..Default::default()
    }
}

fn dedupe_key(title: &str, artist: &str) -> String {
    format!("{}\u{1f}{}", title.to_lowercase(), artist.to_lowercase())
}

#[derive(PartialEq)]
enum Health {
    Healthy,
    Damaged,
    Unknown,
}

fn is_corruption_error(err: &rusqlite::Error) -> bool {
    // SQLITE_CORRUPT (11) / SQLITE_NOTADB (26), incl. extended codes.
    err.sqlite_error_code()
        .map(|c| {
            let code = c as i32 & 0xFF;
            code == 11 || code == 26
        })
        .unwrap_or(false)
}

fn check_health(path: &Path) -> Health {
    let Ok(conn) = Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) else {
        return Health::Unknown;
    };
    let mut stmt = match conn.prepare("PRAGMA quick_check") {
        Ok(s) => s,
        Err(e) => {
            return if is_corruption_error(&e) {
                Health::Damaged
            } else {
                Health::Unknown
            }
        }
    };
    let rows: Result<Vec<String>, _> = (|| {
        let mut out = Vec::new();
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            out.push(row.get::<_, String>(0)?);
        }
        Ok(out)
    })();
    match rows {
        Ok(problems) => {
            if problems == ["ok"] {
                Health::Healthy
            } else if !problems.is_empty() {
                Health::Damaged
            } else {
                Health::Unknown
            }
        }
        Err(e) => {
            if is_corruption_error(&e) {
                Health::Damaged
            } else {
                Health::Unknown
            }
        }
    }
}

fn table_columns(conn: &Connection, schema: &str, table: &str) -> Vec<String> {
    let sql = format!("PRAGMA {schema}.table_info({table})");
    let Ok(mut stmt) = conn.prepare(&sql) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if let Ok(mut rows) = stmt.query([]) {
        while let Ok(Some(row)) = rows.next() {
            out.push(row_str(row, 1));
        }
    }
    out
}

pub struct LocalLibrary {
    conn: Option<Mutex<Connection>>,
    database_path: PathBuf,
    available: bool,
    recovery_notice: String,
    changed: AtomicU64,
    liked_changed: AtomicU64,
}

impl LocalLibrary {
    pub fn open_default() -> Self {
        Self::open(Self::default_database_path())
    }

    pub fn default_database_path() -> PathBuf {
        moodify_core::history::app_data_dir().join("moodify.db")
    }

    pub fn open(path: impl AsRef<Path>) -> Self {
        let path = path.as_ref().to_path_buf();
        match Self::try_open(&path) {
            Ok(mut lib) => {
                lib.available = true;
                lib
            }
            Err(_) => LocalLibrary {
                conn: None,
                database_path: path,
                available: false,
                recovery_notice: String::new(),
                changed: AtomicU64::new(0),
                liked_changed: AtomicU64::new(0),
            },
        }
    }

    fn try_open(path: &Path) -> Result<Self, rusqlite::Error> {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let mut recovery_notice = String::new();
        let mut salvage_source: Option<PathBuf> = None;
        if path.exists() {
            if let Health::Damaged = check_health(path) {
                let (notice, salvage) = recover_if_damaged(path);
                recovery_notice = notice;
                salvage_source = salvage;
            }
        }
        let mut conn = Connection::open(path)?;
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;")?;
        for statement in SCHEMA_STATEMENTS {
            conn.execute_batch(statement)?;
        }
        // Migrations (column-checked ALTERs, like the C++).
        let playlist_cols = table_columns(&conn, "main", "playlists");
        if !playlist_cols.iter().any(|c| c == "folder_id") {
            conn.execute_batch(
                "ALTER TABLE playlists ADD COLUMN folder_id INTEGER NOT NULL DEFAULT 0",
            )?;
        }
        if !playlist_cols.iter().any(|c| c == "cover_url") {
            conn.execute_batch(
                "ALTER TABLE playlists ADD COLUMN cover_url TEXT NOT NULL DEFAULT ''",
            )?;
        }
        let track_cols = table_columns(&conn, "main", "playlist_tracks");
        if !track_cols.iter().any(|c| c == "added_at") {
            conn.execute_batch(
                "ALTER TABLE playlist_tracks ADD COLUMN added_at INTEGER NOT NULL DEFAULT 0",
            )?;
        }
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_playlists_folder ON playlists(folder_id)",
        )?;

        if let Some(source) = salvage_source {
            let recovered = salvage_from(&mut conn, &source);
            recovery_notice = format!(
                "Your library database was damaged, so Moodify rebuilt it and recovered {recovered} item(s) from it. Some playlists or songs may be missing. The damaged file was kept as {}.",
                source.display()
            );
        }

        Ok(LocalLibrary {
            conn: Some(Mutex::new(conn)),
            database_path: path.to_path_buf(),
            available: true,
            recovery_notice,
            changed: AtomicU64::new(0),
            liked_changed: AtomicU64::new(0),
        })
    }

    pub fn available(&self) -> bool {
        self.available
    }
    pub fn database_path(&self) -> &Path {
        &self.database_path
    }
    pub fn recovery_notice(&self) -> &str {
        &self.recovery_notice
    }
    pub fn change_count(&self) -> u64 {
        self.changed.load(Ordering::Relaxed)
    }
    pub fn liked_change_count(&self) -> u64 {
        self.liked_changed.load(Ordering::Relaxed)
    }
    fn bump_changed(&self) {
        self.changed.fetch_add(1, Ordering::Relaxed);
    }
    fn bump_liked(&self) {
        self.liked_changed.fetch_add(1, Ordering::Relaxed);
    }

    fn lock(&self) -> Option<std::sync::MutexGuard<'_, Connection>> {
        self.conn
            .as_ref()
            .map(|m| m.lock().unwrap_or_else(|poison| poison.into_inner()))
    }

    fn touch_playlist(conn: &Connection, playlist_id: i32) -> bool {
        conn.execute(
            "UPDATE playlists SET updated_at = ? WHERE id = ?",
            params![now_ms(), playlist_id],
        )
        .is_ok()
    }

    pub fn playlists(&self) -> Vec<LocalPlaylist> {
        let mut result = Vec::new();
        let Some(conn) = self.lock() else {
            return result;
        };
        let Ok(mut stmt) = conn.prepare(
            "SELECT p.id, p.name, p.updated_at, p.folder_id, p.cover_url,\
             COUNT(t.playlist_id), fa.artwork_url, fa.cover_key \
             FROM playlists p \
             LEFT JOIN playlist_tracks t ON t.playlist_id = p.id \
             LEFT JOIN playlist_tracks fa ON fa.playlist_id = p.id \
               AND fa.position = (SELECT MIN(position) FROM playlist_tracks \
                                  WHERE playlist_id = p.id) \
             GROUP BY p.id ORDER BY p.created_at ASC, p.id ASC",
        ) else {
            return result;
        };
        let Ok(mut rows) = stmt.query([]) else {
            return result;
        };
        while let Ok(Some(row)) = rows.next() {
            result.push(LocalPlaylist {
                id: row_i32(row, 0),
                name: row_str(row, 1),
                updated_at: row_i64(row, 2),
                folder_id: row_i32(row, 3),
                cover_url: row_str(row, 4),
                track_count: row_i32(row, 5),
                first_artwork_url: row_str(row, 6),
                first_cover_key: row_str(row, 7),
            });
        }
        result
    }

    pub fn playlist_cover_url(&self, playlist_id: i32) -> String {
        let Some(conn) = self.lock() else {
            return String::new();
        };
        conn.query_row(
            "SELECT cover_url FROM playlists WHERE id = ?",
            params![playlist_id],
            |row| Ok(row_str(row, 0)),
        )
        .unwrap_or_default()
    }

    pub fn tracks(&self, playlist_id: i32) -> Vec<Track> {
        let mut result = Vec::new();
        let Some(conn) = self.lock() else {
            return result;
        };
        let Ok(mut stmt) = conn.prepare(
            "SELECT external_id, title, artist, album, artwork_url, cover_key,\
             color1, color2, duration_sec, source, local_file, added_at \
             FROM playlist_tracks WHERE playlist_id = ? ORDER BY position ASC",
        ) else {
            return result;
        };
        let Ok(mut rows) = stmt.query(params![playlist_id]) else {
            return result;
        };
        while let Ok(Some(row)) = rows.next() {
            let mut track = track_from_stored_row(row);
            let added_at = row_i64(row, 11);
            if added_at > 0 {
                track.date_added = format_date_ms(added_at);
            }
            ensure_display_data(&mut track);
            result.push(track);
        }
        result
    }

    pub fn create_playlist(&self, name: &str, cover_url: &str) -> i32 {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return -1;
        }
        let Some(conn) = self.lock() else { return -1 };
        let now = now_ms();
        match conn.execute(
            "INSERT INTO playlists (name, created_at, updated_at, cover_url) VALUES (?, ?, ?, ?)",
            params![trimmed, now, now, cover_url],
        ) {
            Ok(_) => {
                self.bump_changed();
                conn.last_insert_rowid() as i32
            }
            Err(_) => -1,
        }
    }

    pub fn rename_playlist(&self, playlist_id: i32, name: &str) -> bool {
        if playlist_id <= 0 || name.trim().is_empty() {
            return false;
        }
        let Some(conn) = self.lock() else {
            return false;
        };
        match conn.execute(
            "UPDATE playlists SET name = ?, updated_at = ? WHERE id = ?",
            params![name.trim(), now_ms(), playlist_id],
        ) {
            Ok(0) | Err(_) => false,
            Ok(_) => {
                self.bump_changed();
                true
            }
        }
    }

    pub fn delete_playlist(&self, playlist_id: i32) -> bool {
        if playlist_id <= 0 {
            return false;
        }
        let Some(mut conn) = self.lock() else {
            return false;
        };
        let tx = match conn.transaction() {
            Ok(tx) => tx,
            Err(_) => return false,
        };
        let step1 = tx.execute(
            "DELETE FROM playlist_tracks WHERE playlist_id = ?",
            params![playlist_id],
        );
        let ok = step1.is_ok()
            && matches!(
                tx.execute("DELETE FROM playlists WHERE id = ?", params![playlist_id]),
                Ok(n) if n > 0
            );
        if ok {
            let _ = tx.commit();
            self.bump_changed();
        }
        ok
    }

    pub fn set_playlist_folder(&self, playlist_id: i32, folder_id: i32) -> bool {
        if playlist_id <= 0 {
            return false;
        }
        let Some(conn) = self.lock() else {
            return false;
        };
        match conn.execute(
            "UPDATE playlists SET folder_id = ?, updated_at = ? WHERE id = ?",
            params![folder_id, now_ms(), playlist_id],
        ) {
            Ok(0) | Err(_) => false,
            Ok(_) => {
                self.bump_changed();
                true
            }
        }
    }

    pub fn folders(&self) -> Vec<LocalFolder> {
        let mut result = Vec::new();
        let Some(conn) = self.lock() else {
            return result;
        };
        let Ok(mut stmt) = conn.prepare(
            "SELECT f.id, f.name, (SELECT COUNT(*) FROM playlists p WHERE p.folder_id = f.id) \
             FROM folders f ORDER BY f.created_at ASC, f.id ASC",
        ) else {
            return result;
        };
        let Ok(mut rows) = stmt.query([]) else {
            return result;
        };
        while let Ok(Some(row)) = rows.next() {
            result.push(LocalFolder {
                id: row_i32(row, 0),
                name: row_str(row, 1),
                playlist_count: row_i32(row, 2),
            });
        }
        result
    }

    pub fn create_folder(&self, name: &str) -> i32 {
        if name.trim().is_empty() {
            return -1;
        }
        let Some(conn) = self.lock() else { return -1 };
        match conn.execute(
            "INSERT INTO folders (name, created_at) VALUES (?, ?)",
            params![name.trim(), now_ms()],
        ) {
            Ok(_) => {
                self.bump_changed();
                conn.last_insert_rowid() as i32
            }
            Err(_) => -1,
        }
    }

    pub fn rename_folder(&self, folder_id: i32, name: &str) -> bool {
        if folder_id <= 0 || name.trim().is_empty() {
            return false;
        }
        let Some(conn) = self.lock() else {
            return false;
        };
        match conn.execute(
            "UPDATE folders SET name = ? WHERE id = ?",
            params![name.trim(), folder_id],
        ) {
            Ok(0) | Err(_) => false,
            Ok(_) => {
                self.bump_changed();
                true
            }
        }
    }

    pub fn delete_folder(&self, folder_id: i32) -> bool {
        if folder_id <= 0 {
            return false;
        }
        let Some(mut conn) = self.lock() else {
            return false;
        };
        let Ok(tx) = conn.transaction() else {
            return false;
        };
        let ok = tx
            .execute(
                "UPDATE playlists SET folder_id = 0 WHERE folder_id = ?",
                params![folder_id],
            )
            .is_ok()
            && matches!(
                tx.execute("DELETE FROM folders WHERE id = ?", params![folder_id]),
                Ok(n) if n > 0
            );
        if ok {
            let _ = tx.commit();
            self.bump_changed();
        }
        ok
    }

    fn bind_insert_track(
        stmt: &mut rusqlite::Statement<'_>,
        playlist_id: i32,
        position: i32,
        track: &Track,
    ) -> Result<usize, rusqlite::Error> {
        let mut stored = track.clone();
        ensure_display_data(&mut stored);
        stmt.execute(params![
            playlist_id,
            position,
            stored.id,
            stored.title,
            stored.artist,
            stored.album,
            stored.artwork_url,
            stored.cover_key,
            color_name_or_empty(&stored.color1),
            color_name_or_empty(&stored.color2),
            stored.duration_sec,
            stored.source.as_i32(),
            stored.local_file,
            now_ms()
        ])
    }

    pub fn add_track(&self, playlist_id: i32, track: &Track) -> bool {
        self.add_tracks(playlist_id, std::slice::from_ref(track)) > 0
    }

    pub fn add_tracks(&self, playlist_id: i32, tracks: &[Track]) -> i32 {
        if playlist_id <= 0 || tracks.is_empty() {
            return 0;
        }
        let Some(mut conn) = self.lock() else {
            return 0;
        };
        let mut seen: HashSet<String> = HashSet::new();
        let mut position: i32 = 0;
        {
            let Ok(mut stmt) = conn.prepare(
                "SELECT title, artist, position FROM playlist_tracks WHERE playlist_id = ?",
            ) else {
                return 0;
            };
            let Ok(mut rows) = stmt.query(params![playlist_id]) else {
                return 0;
            };
            while let Ok(Some(row)) = rows.next() {
                seen.insert(dedupe_key(&row_str(row, 0), &row_str(row, 1)));
                position = position.max(row_i32(row, 2) + 1);
            }
        }
        let tx = match conn.transaction() {
            Ok(tx) => tx,
            Err(_) => return 0,
        };
        let mut added = 0i32;
        let mut ok = true;
        {
            let mut insert = match tx.prepare(INSERT_TRACK_SQL) {
                Ok(s) => s,
                Err(_) => return 0,
            };
            for track in tracks {
                if track.title.trim().is_empty() {
                    continue;
                }
                let key = dedupe_key(&track.title, &track.artist);
                if seen.contains(&key) {
                    continue;
                }
                seen.insert(key);
                match Self::bind_insert_track(&mut insert, playlist_id, position, track) {
                    Ok(_) => {
                        position += 1;
                        added += 1;
                    }
                    Err(_) => {
                        ok = false;
                        break;
                    }
                }
            }
        }
        if ok && added > 0 {
            ok = Self::touch_playlist(&tx, playlist_id);
        }
        if !ok {
            let _ = tx.rollback();
            return 0;
        }
        if tx.commit().is_err() {
            return 0;
        }
        if added > 0 {
            self.bump_changed();
        }
        added
    }

    pub fn set_track_artwork(
        &self,
        playlist_id: i32,
        url_by_external_id: &HashMap<String, String>,
    ) -> i32 {
        if playlist_id <= 0 || url_by_external_id.is_empty() {
            return 0;
        }
        let Some(mut conn) = self.lock() else {
            return 0;
        };
        let Ok(tx) = conn.transaction() else { return 0 };
        let mut updated = 0i64;
        let mut ok = true;
        {
            let mut stmt = match tx.prepare(
                "UPDATE playlist_tracks SET artwork_url = ? \
                 WHERE playlist_id = ? AND external_id = ? AND COALESCE(artwork_url, '') = ''",
            ) {
                Ok(s) => s,
                Err(_) => return 0,
            };
            for (external_id, url) in url_by_external_id {
                match stmt.execute(params![url, playlist_id, external_id]) {
                    Ok(n) => updated += n as i64,
                    Err(_) => {
                        ok = false;
                        break;
                    }
                }
            }
        }
        if !ok || tx.commit().is_err() {
            return 0;
        }
        if updated > 0 {
            self.bump_changed();
        }
        updated as i32
    }

    pub fn remove_track(&self, playlist_id: i32, track: &Track) -> bool {
        if playlist_id <= 0 {
            return false;
        }
        let Some(mut conn) = self.lock() else {
            return false;
        };
        let position: Option<i32> = conn
            .query_row(
                "SELECT position FROM playlist_tracks WHERE playlist_id = ? \
                 AND title = ? COLLATE NOCASE AND artist = ? COLLATE NOCASE \
                 ORDER BY position ASC LIMIT 1",
                params![playlist_id, track.title, track.artist],
                |row| Ok(row_i32(row, 0)),
            )
            .optional()
            .ok()
            .flatten();
        let Some(position) = position else {
            return false;
        };
        let Ok(tx) = conn.transaction() else {
            return false;
        };
        let mut ok = tx
            .execute(
                "DELETE FROM playlist_tracks WHERE playlist_id = ? AND position = ?",
                params![playlist_id, position],
            )
            .is_ok();
        if ok {
            ok = tx
                .execute(
                    "UPDATE playlist_tracks SET position = position - 1 \
                     WHERE playlist_id = ? AND position > ?",
                    params![playlist_id, position],
                )
                .is_ok();
        }
        if ok {
            ok = Self::touch_playlist(&tx, playlist_id);
        }
        if !ok {
            let _ = tx.rollback();
            return false;
        }
        if tx.commit().is_err() {
            return false;
        }
        self.bump_changed();
        true
    }

    pub fn liked_tracks(&self) -> Vec<Track> {
        let mut result = Vec::new();
        let Some(conn) = self.lock() else {
            return result;
        };
        let Ok(mut stmt) = conn.prepare(
            "SELECT external_id, title, artist, album, artwork_url, cover_key,\
             color1, color2, duration_sec, source, local_file \
             FROM liked_tracks ORDER BY liked_at DESC",
        ) else {
            return result;
        };
        let Ok(mut rows) = stmt.query([]) else {
            return result;
        };
        while let Ok(Some(row)) = rows.next() {
            let mut track = track_from_stored_row(row);
            ensure_display_data(&mut track);
            result.push(track);
        }
        result
    }

    pub fn is_liked(&self, track: &Track) -> bool {
        if track.title.trim().is_empty() {
            return false;
        }
        let Some(conn) = self.lock() else {
            return false;
        };
        conn.query_row(
            "SELECT COUNT(*) FROM liked_tracks WHERE title = ? COLLATE NOCASE AND artist = ? COLLATE NOCASE",
            params![track.title, track.artist],
            |row| Ok(row_i32(row, 0) > 0),
        )
        .unwrap_or(false)
    }

    pub fn set_liked(&self, track: &Track, liked: bool) -> bool {
        if track.title.trim().is_empty() {
            return false;
        }
        let Some(mut conn) = self.lock() else {
            return false;
        };
        if !liked {
            let removed = conn
                .execute(
                    "DELETE FROM liked_tracks WHERE title = ? COLLATE NOCASE AND artist = ? COLLATE NOCASE",
                    params![track.title, track.artist],
                )
                .unwrap_or(0);
            if removed > 0 {
                self.bump_liked();
                self.bump_changed();
            }
            return true;
        }
        if self.is_liked_locked(&conn, track) {
            return true;
        }
        let tx = match conn.transaction() {
            Ok(tx) => tx,
            Err(_) => return false,
        };
        let mut stored = track.clone();
        ensure_display_data(&mut stored);
        let inserted = tx.execute(
            "INSERT INTO liked_tracks (external_id, title, artist, album, artwork_url,\
             cover_key, color1, color2, duration_sec, source, local_file, liked_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            params![
                stored.id,
                stored.title,
                stored.artist,
                stored.album,
                stored.artwork_url,
                stored.cover_key,
                color_name_or_empty(&stored.color1),
                color_name_or_empty(&stored.color2),
                stored.duration_sec,
                stored.source.as_i32(),
                stored.local_file,
                now_ms()
            ],
        );
        match inserted {
            Ok(_) => {
                if tx.commit().is_ok() {
                    self.bump_liked();
                    self.bump_changed();
                    true
                } else {
                    false
                }
            }
            Err(_) => {
                let _ = tx.rollback();
                false
            }
        }
    }

    fn is_liked_locked(&self, conn: &Connection, track: &Track) -> bool {
        conn.query_row(
            "SELECT COUNT(*) FROM liked_tracks WHERE title = ? COLLATE NOCASE AND artist = ? COLLATE NOCASE",
            params![track.title, track.artist],
            |row| Ok(row_i32(row, 0) > 0),
        )
        .unwrap_or(false)
    }

    pub fn record_download(&self, track: &Track, local_file: &str, playlist_id: i32) -> bool {
        if track.title.is_empty() {
            return false;
        }
        let Some(conn) = self.lock() else {
            return false;
        };
        let mut stored = track.clone();
        stored.local_file = local_file.to_string();
        let ok = conn
            .execute(
                "INSERT OR REPLACE INTO downloads (track_key, external_id, title, artist,\
                 album, artwork_url, cover_key, color1, color2, duration_sec, source,\
                 local_file, playlist_id, downloaded_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![
                    track.track_key(),
                    stored.id,
                    stored.title,
                    stored.artist,
                    stored.album,
                    stored.artwork_url,
                    stored.cover_key,
                    color_name(&stored.color1),
                    color_name(&stored.color2),
                    stored.duration_sec,
                    stored.source.as_i32(),
                    stored.local_file,
                    playlist_id,
                    now_secs()
                ],
            )
            .is_ok();
        if ok {
            self.bump_changed();
        }
        ok
    }

    pub fn remove_download(&self, track: &Track) -> bool {
        let Some(conn) = self.lock() else {
            return false;
        };
        let removed = conn
            .execute(
                "DELETE FROM downloads WHERE track_key = ?",
                params![track.track_key()],
            )
            .unwrap_or(0);
        if removed > 0 {
            self.bump_changed();
            true
        } else {
            false
        }
    }

    pub fn remove_downloads_for_playlist(&self, playlist_id: i32) -> i32 {
        if playlist_id <= 0 {
            return 0;
        }
        let Some(conn) = self.lock() else { return 0 };
        let removed = conn
            .execute(
                "DELETE FROM downloads WHERE playlist_id = ?",
                params![playlist_id],
            )
            .unwrap_or(0) as i32;
        if removed > 0 {
            self.bump_changed();
        }
        removed
    }

    pub fn remove_all_downloads(&self) {
        let Some(conn) = self.lock() else { return };
        if conn.execute("DELETE FROM downloads", []).is_ok() {
            self.bump_changed();
        }
    }

    pub fn is_downloaded(&self, track: &Track) -> bool {
        let Some(conn) = self.lock() else {
            return false;
        };
        conn.query_row(
            "SELECT 1 FROM downloads WHERE track_key = ?",
            params![track.track_key()],
            |_| Ok(()),
        )
        .optional()
        .ok()
        .flatten()
        .is_some()
    }

    pub fn downloads(&self) -> Vec<DownloadRecord> {
        let mut result = Vec::new();
        let Some(conn) = self.lock() else {
            return result;
        };
        let Ok(mut stmt) = conn.prepare(
            "SELECT external_id, title, artist, album, artwork_url, cover_key,\
             color1, color2, duration_sec, source, local_file, playlist_id, downloaded_at \
             FROM downloads ORDER BY downloaded_at DESC",
        ) else {
            return result;
        };
        let Ok(mut rows) = stmt.query([]) else {
            return result;
        };
        while let Ok(Some(row)) = rows.next() {
            result.push(DownloadRecord {
                track: track_from_stored_row(row),
                playlist_id: row_i32(row, 11),
                downloaded_at: row_i64(row, 12),
            });
        }
        result
    }

    pub fn downloaded_keys(&self) -> HashSet<String> {
        let mut result = HashSet::new();
        let Some(conn) = self.lock() else {
            return result;
        };
        let Ok(mut stmt) = conn.prepare("SELECT track_key FROM downloads") else {
            return result;
        };
        let Ok(mut rows) = stmt.query([]) else {
            return result;
        };
        while let Ok(Some(row)) = rows.next() {
            result.insert(row_str(row, 0));
        }
        result
    }

    pub fn set_taste_feedback(&self, kind: TasteFeedbackKind, key: &str, on: bool) -> bool {
        if key.is_empty() {
            return false;
        }
        let Some(conn) = self.lock() else {
            return false;
        };
        let ok = if on {
            conn.execute(
                "INSERT OR IGNORE INTO taste_feedback (kind, key, created_at) VALUES (?, ?, ?)",
                params![kind.name(), key, now_secs()],
            )
            .is_ok()
        } else {
            conn.execute(
                "DELETE FROM taste_feedback WHERE kind = ? AND key = ?",
                params![kind.name(), key],
            )
            .is_ok()
        };
        if ok {
            self.bump_changed();
        }
        ok
    }

    pub fn has_taste_feedback(&self, kind: TasteFeedbackKind, key: &str) -> bool {
        let Some(conn) = self.lock() else {
            return false;
        };
        conn.query_row(
            "SELECT 1 FROM taste_feedback WHERE kind = ? AND key = ?",
            params![kind.name(), key],
            |_| Ok(()),
        )
        .optional()
        .ok()
        .flatten()
        .is_some()
    }

    pub fn taste_feedback_keys(&self, kind: TasteFeedbackKind) -> Vec<String> {
        let mut result = Vec::new();
        let Some(conn) = self.lock() else {
            return result;
        };
        let Ok(mut stmt) =
            conn.prepare("SELECT key FROM taste_feedback WHERE kind = ? ORDER BY created_at")
        else {
            return result;
        };
        let Ok(mut rows) = stmt.query(params![kind.name()]) else {
            return result;
        };
        while let Ok(Some(row)) = rows.next() {
            result.push(row_str(row, 0));
        }
        result
    }

    pub fn taste_feedback_key_set(&self, kind: TasteFeedbackKind) -> HashSet<String> {
        self.taste_feedback_keys(kind).into_iter().collect()
    }

    pub fn set_audio_features(&self, key: &str, features: &AudioFeatures) -> bool {
        if key.is_empty() || !features.is_valid() {
            return false;
        }
        let Some(conn) = self.lock() else {
            return false;
        };
        conn.execute(
            "INSERT INTO audio_features (track_key, energy, tempo_bpm, centroid_hz,\
             zero_crossing_rate, analyzed_at) VALUES (?, ?, ?, ?, ?, ?) \
             ON CONFLICT(track_key) DO UPDATE SET energy = excluded.energy,\
             tempo_bpm = excluded.tempo_bpm, centroid_hz = excluded.centroid_hz,\
             zero_crossing_rate = excluded.zero_crossing_rate,\
             analyzed_at = excluded.analyzed_at",
            params![
                key,
                features.energy,
                features.tempo_bpm,
                features.centroid_hz,
                features.zero_crossing_rate,
                now_secs()
            ],
        )
        .is_ok()
    }

    pub fn audio_features(&self, key: &str) -> AudioFeatures {
        let mut features = AudioFeatures::default();
        if key.is_empty() {
            return features;
        }
        let Some(conn) = self.lock() else {
            return features;
        };
        let _ = conn
            .query_row(
                "SELECT energy, tempo_bpm, centroid_hz, zero_crossing_rate \
                 FROM audio_features WHERE track_key = ?",
                params![key],
                |row| {
                    features = AudioFeatures {
                        energy: row_f64(row, 0),
                        tempo_bpm: row_f64(row, 1),
                        centroid_hz: row_f64(row, 2),
                        zero_crossing_rate: row_f64(row, 3),
                    };
                    Ok(())
                },
            )
            .optional();
        features
    }

    pub fn all_audio_features(&self) -> HashMap<String, AudioFeatures> {
        let mut result = HashMap::new();
        let Some(conn) = self.lock() else {
            return result;
        };
        let Ok(mut stmt) = conn.prepare(
            "SELECT track_key, energy, tempo_bpm, centroid_hz, zero_crossing_rate \
             FROM audio_features WHERE centroid_hz > 0",
        ) else {
            return result;
        };
        let Ok(mut rows) = stmt.query([]) else {
            return result;
        };
        while let Ok(Some(row)) = rows.next() {
            result.insert(
                row_str(row, 0),
                AudioFeatures {
                    energy: row_f64(row, 1),
                    tempo_bpm: row_f64(row, 2),
                    centroid_hz: row_f64(row, 3),
                    zero_crossing_rate: row_f64(row, 4),
                },
            );
        }
        result
    }

    pub fn podcast_subscriptions(&self) -> Vec<PodcastSubscription> {
        let mut result = Vec::new();
        let Some(conn) = self.lock() else {
            return result;
        };
        let Ok(mut stmt) = conn.prepare(
            "SELECT feed_url, title, artwork_url, auto_download, last_checked \
             FROM podcast_subscriptions ORDER BY created_at, title",
        ) else {
            return result;
        };
        let Ok(mut rows) = stmt.query([]) else {
            return result;
        };
        while let Ok(Some(row)) = rows.next() {
            result.push(PodcastSubscription {
                feed_url: row_str(row, 0),
                title: row_str(row, 1),
                artwork_url: row_str(row, 2),
                auto_download: row_i32(row, 3) != 0,
                last_checked: row_i64(row, 4),
            });
        }
        result
    }

    pub fn add_podcast_subscription(&self, feed_url: &str, title: &str, artwork_url: &str) -> bool {
        if feed_url.is_empty() {
            return false;
        }
        let Some(conn) = self.lock() else {
            return false;
        };
        let ok = conn
            .execute(
                "INSERT INTO podcast_subscriptions (feed_url, title, artwork_url, auto_download, last_checked, created_at) \
                 VALUES (?, ?, ?, 0, 0, ?) \
                 ON CONFLICT(feed_url) DO UPDATE SET title = excluded.title, artwork_url = excluded.artwork_url",
                params![feed_url, title, artwork_url, now_secs()],
            )
            .is_ok();
        if ok {
            self.bump_changed();
        }
        ok
    }

    pub fn remove_podcast_subscription(&self, feed_url: &str) -> bool {
        let Some(conn) = self.lock() else {
            return false;
        };
        let mut ok = conn
            .execute(
                "DELETE FROM podcast_subscriptions WHERE feed_url = ?",
                params![feed_url],
            )
            .is_ok();
        if ok {
            ok = conn
                .execute(
                    "DELETE FROM podcast_episodes WHERE feed_url = ?",
                    params![feed_url],
                )
                .is_ok();
        }
        if ok {
            self.bump_changed();
        }
        ok
    }

    pub fn set_podcast_auto_download(&self, feed_url: &str, on: bool) -> bool {
        let Some(conn) = self.lock() else {
            return false;
        };
        matches!(
            conn.execute(
                "UPDATE podcast_subscriptions SET auto_download = ? WHERE feed_url = ?",
                params![i32::from(on), feed_url],
            ),
            Ok(n) if n > 0
        )
    }

    pub fn touch_podcast_checked(&self, feed_url: &str, checked_secs: i64) -> bool {
        let Some(conn) = self.lock() else {
            return false;
        };
        conn.execute(
            "UPDATE podcast_subscriptions SET last_checked = ? WHERE feed_url = ?",
            params![checked_secs, feed_url],
        )
        .is_ok()
    }

    pub fn upsert_podcast_episodes(&self, feed_url: &str, episodes: &[PodcastEpisode]) -> i32 {
        if episodes.is_empty() {
            return 0;
        }
        let Some(mut conn) = self.lock() else {
            return 0;
        };
        let Ok(tx) = conn.transaction() else {
            return 0;
        };
        let mut stored = 0i32;
        for ep in episodes {
            if ep.guid.is_empty() || ep.audio_url.is_empty() {
                continue;
            }
            let r = tx.execute(
                "INSERT INTO podcast_episodes (feed_url, guid, title, audio_url, duration_sec,\
                 published_at, local_file, resume_ms, finished) VALUES (?, ?, ?, ?, ?, ?, '', 0, 0) \
                 ON CONFLICT(feed_url, guid) DO UPDATE SET title = excluded.title,\
                 audio_url = excluded.audio_url, duration_sec = excluded.duration_sec,\
                 published_at = excluded.published_at",
                params![
                    feed_url,
                    ep.guid,
                    ep.title,
                    ep.audio_url,
                    ep.duration_sec,
                    ep.published_at
                ],
            );
            if r.is_ok() {
                stored += 1;
            }
        }
        let _ = tx.commit();
        if stored > 0 {
            self.bump_changed();
        }
        stored
    }

    pub fn podcast_episodes(&self, feed_url: &str) -> Vec<PodcastEpisode> {
        let mut result = Vec::new();
        let Some(conn) = self.lock() else {
            return result;
        };
        let Ok(mut stmt) = conn.prepare(
            "SELECT guid, title, audio_url, duration_sec, published_at, local_file,\
             resume_ms, finished FROM podcast_episodes WHERE feed_url = ? \
             ORDER BY published_at DESC, guid",
        ) else {
            return result;
        };
        let Ok(mut rows) = stmt.query(params![feed_url]) else {
            return result;
        };
        while let Ok(Some(row)) = rows.next() {
            result.push(PodcastEpisode {
                feed_url: feed_url.to_string(),
                guid: row_str(row, 0),
                title: row_str(row, 1),
                audio_url: row_str(row, 2),
                duration_sec: row_i32(row, 3),
                published_at: row_i64(row, 4),
                local_file: row_str(row, 5),
                resume_ms: row_i32(row, 6),
                finished: row_i32(row, 7) != 0,
            });
        }
        result
    }

    pub fn set_episode_resume(
        &self,
        feed_url: &str,
        guid: &str,
        resume_ms: i32,
        finished: bool,
    ) -> bool {
        let Some(conn) = self.lock() else {
            return false;
        };
        matches!(
            conn.execute(
                "UPDATE podcast_episodes SET resume_ms = ?, finished = ? WHERE feed_url = ? AND guid = ?",
                params![resume_ms, i32::from(finished), feed_url, guid],
            ),
            Ok(n) if n > 0
        )
    }

    pub fn set_episode_local_file(&self, feed_url: &str, guid: &str, local_file: &str) -> bool {
        let Some(conn) = self.lock() else {
            return false;
        };
        matches!(
            conn.execute(
                "UPDATE podcast_episodes SET local_file = ? WHERE feed_url = ? AND guid = ?",
                params![local_file, feed_url, guid],
            ),
            Ok(n) if n > 0
        )
    }

    pub fn save_smart_playlist(
        &self,
        name: &str,
        kind: &str,
        params_json: &str,
        tracks: &[Track],
        generated_at: i64,
    ) -> i32 {
        if name.is_empty() || kind.is_empty() {
            return -1;
        }
        let Some(mut conn) = self.lock() else {
            return -1;
        };
        let tx = match conn.transaction() {
            Ok(tx) => tx,
            Err(_) => return -1,
        };
        if tx
            .execute(
                "INSERT INTO smart_playlists (name, kind, params, generated_at) VALUES (?, ?, ?, ?) \
                 ON CONFLICT(name, kind) DO UPDATE SET params = excluded.params, generated_at = excluded.generated_at",
                params![name, kind, params_json, generated_at],
            )
            .is_err()
        {
            return -1;
        }
        let id: i32 = match tx.query_row(
            "SELECT id FROM smart_playlists WHERE name = ? AND kind = ?",
            params![name, kind],
            |row| Ok(row_i32(row, 0)),
        ) {
            Ok(id) => id,
            Err(_) => return -1,
        };
        if tx
            .execute("DELETE FROM smart_tracks WHERE smart_id = ?", params![id])
            .is_err()
        {
            return -1;
        }
        for (position, track) in tracks.iter().enumerate() {
            let r = tx.execute(
                "INSERT INTO smart_tracks (smart_id, position, external_id, title, artist, album,\
                 artwork_url, cover_key, color1, color2, duration_sec, source, local_file) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![
                    id,
                    position as i32,
                    track.id,
                    track.title,
                    track.artist,
                    track.album,
                    track.artwork_url,
                    track.cover_key,
                    color_name(&track.color1),
                    color_name(&track.color2),
                    track.duration_sec,
                    track.source.as_i32(),
                    track.local_file
                ],
            );
            if r.is_err() {
                return -1;
            }
        }
        if tx.commit().is_err() {
            return -1;
        }
        self.bump_changed();
        id
    }

    pub fn smart_playlists(&self) -> Vec<SmartPlaylist> {
        let Some(conn) = self.lock() else {
            return Vec::new();
        };
        let Ok(mut stmt) = conn.prepare(
            "SELECT id, name, kind, params, generated_at FROM smart_playlists ORDER BY name, kind",
        ) else {
            return Vec::new();
        };
        let Ok(mut rows) = stmt.query([]) else {
            return Vec::new();
        };
        let mut playlists = Vec::new();
        while let Ok(Some(row)) = rows.next() {
            playlists.push(SmartPlaylist {
                id: row_i32(row, 0),
                name: row_str(row, 1),
                kind: row_str(row, 2),
                params: row_str(row, 3),
                generated_at: row_i64(row, 4),
                tracks: Vec::new(),
            });
        }
        drop(rows);
        drop(stmt);
        for playlist in playlists.iter_mut() {
            if let Ok(mut stmt) = conn.prepare(
                "SELECT external_id, title, artist, album, artwork_url, cover_key,\
                 color1, color2, duration_sec, source, local_file \
                 FROM smart_tracks WHERE smart_id = ? ORDER BY position",
            ) {
                if let Ok(mut trows) = stmt.query(params![playlist.id]) {
                    while let Ok(Some(row)) = trows.next() {
                        playlist.tracks.push(track_from_stored_row(row));
                    }
                }
            }
        }
        playlists
    }

    pub fn delete_smart_playlist(&self, id: i32) -> bool {
        if id <= 0 {
            return false;
        }
        let Some(conn) = self.lock() else {
            return false;
        };
        let mut ok = conn
            .execute("DELETE FROM smart_tracks WHERE smart_id = ?", params![id])
            .is_ok();
        if ok {
            ok = matches!(
                conn.execute("DELETE FROM smart_playlists WHERE id = ?", params![id]),
                Ok(n) if n > 0
            );
        }
        if ok {
            self.bump_changed();
        }
        ok
    }

    pub fn update_local_track_metadata(
        &self,
        local_file: &str,
        title: &str,
        artist: &str,
        album: &str,
    ) -> i32 {
        if local_file.is_empty() {
            return 0;
        }
        let Some(conn) = self.lock() else { return 0 };
        let mut updated = 0i32;
        for table in [
            "playlist_tracks",
            "liked_tracks",
            "downloads",
            "smart_tracks",
        ] {
            let sql =
                format!("UPDATE {table} SET title = ?, artist = ?, album = ? WHERE local_file = ?");
            if let Ok(n) = conn.execute(&sql, params![title, artist, album, local_file]) {
                updated += n as i32;
            }
        }
        if updated > 0 {
            self.bump_changed();
        }
        updated
    }
}

const INSERT_TRACK_SQL: &str = "INSERT INTO playlist_tracks (playlist_id, position, external_id,\
 title, artist, album, artwork_url, cover_key, color1, color2, duration_sec, source,\
 local_file, added_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)";

const SCHEMA_STATEMENTS: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS folders (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL, created_at INTEGER NOT NULL)",
    "CREATE TABLE IF NOT EXISTS playlists (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, folder_id INTEGER NOT NULL DEFAULT 0, cover_url TEXT NOT NULL DEFAULT '')",
    "CREATE TABLE IF NOT EXISTS playlist_tracks (playlist_id INTEGER NOT NULL, position INTEGER NOT NULL, external_id TEXT, title TEXT, artist TEXT, album TEXT, artwork_url TEXT, cover_key TEXT, color1 TEXT, color2 TEXT, duration_sec INTEGER, source INTEGER, local_file TEXT, added_at INTEGER NOT NULL DEFAULT 0, PRIMARY KEY (playlist_id, position))",
    "CREATE TABLE IF NOT EXISTS liked_tracks (external_id TEXT, title TEXT, artist TEXT, album TEXT, artwork_url TEXT, cover_key TEXT, color1 TEXT, color2 TEXT, duration_sec INTEGER, source INTEGER, local_file TEXT, liked_at INTEGER NOT NULL)",
    "CREATE INDEX IF NOT EXISTS idx_liked_title_artist ON liked_tracks(title COLLATE NOCASE, artist COLLATE NOCASE)",
    "CREATE TABLE IF NOT EXISTS downloads (track_key TEXT PRIMARY KEY, external_id TEXT, title TEXT, artist TEXT, album TEXT, artwork_url TEXT, cover_key TEXT, color1 TEXT, color2 TEXT, duration_sec INTEGER, source INTEGER, local_file TEXT, playlist_id INTEGER NOT NULL DEFAULT 0, downloaded_at INTEGER NOT NULL)",
    "CREATE TABLE IF NOT EXISTS taste_feedback (kind TEXT NOT NULL, key TEXT NOT NULL, created_at INTEGER NOT NULL, PRIMARY KEY (kind, key))",
    "CREATE TABLE IF NOT EXISTS audio_features (track_key TEXT PRIMARY KEY, energy REAL NOT NULL DEFAULT 0, tempo_bpm REAL NOT NULL DEFAULT 0, centroid_hz REAL NOT NULL DEFAULT 0, zero_crossing_rate REAL NOT NULL DEFAULT 0, analyzed_at INTEGER NOT NULL DEFAULT 0)",
    "CREATE TABLE IF NOT EXISTS podcast_subscriptions (feed_url TEXT PRIMARY KEY, title TEXT, artwork_url TEXT, auto_download INTEGER NOT NULL DEFAULT 0, last_checked INTEGER NOT NULL DEFAULT 0, created_at INTEGER NOT NULL)",
    "CREATE TABLE IF NOT EXISTS podcast_episodes (feed_url TEXT NOT NULL, guid TEXT NOT NULL, title TEXT, audio_url TEXT, duration_sec INTEGER NOT NULL DEFAULT 0, published_at INTEGER NOT NULL DEFAULT 0, local_file TEXT, resume_ms INTEGER NOT NULL DEFAULT 0, finished INTEGER NOT NULL DEFAULT 0, PRIMARY KEY (feed_url, guid))",
    "CREATE TABLE IF NOT EXISTS smart_playlists (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL, kind TEXT NOT NULL, params TEXT, generated_at INTEGER NOT NULL, UNIQUE (name, kind))",
    "CREATE TABLE IF NOT EXISTS smart_tracks (smart_id INTEGER NOT NULL, position INTEGER NOT NULL, external_id TEXT, title TEXT, artist TEXT, album TEXT, artwork_url TEXT, cover_key TEXT, color1 TEXT, color2 TEXT, duration_sec INTEGER, source INTEGER, local_file TEXT, PRIMARY KEY (smart_id, position))",
];

fn recover_if_damaged(path: &Path) -> (String, Option<PathBuf>) {
    let aside = PathBuf::from(format!("{}.damaged-{}", path.display(), timestamp_suffix()));
    let wal_path = PathBuf::from(format!("{}-wal", path.display()));
    let had_wal = wal_path.exists();
    for suffix in ["-wal", "-shm"] {
        let journal = PathBuf::from(format!("{}{suffix}", path.display()));
        if journal.exists() {
            let target = PathBuf::from(format!("{}.{}", aside.display(), &suffix[1..]));
            if std::fs::rename(&journal, &target).is_err() {
                return (String::new(), None);
            }
        }
    }
    if had_wal && check_health(path) == Health::Healthy {
        let saved_at = std::fs::metadata(path)
            .and_then(|m| m.modified())
            .map(|t| {
                let secs = t
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_secs() as i64)
                    .unwrap_or(0);
                format_datetime_secs(secs)
            })
            .unwrap_or_default();
        let notice = format!(
            "Your library database was damaged, so Moodify restored it from its last saved state ({saved_at}). Changes made after that may be missing. The damaged journal was kept as {}.",
            PathBuf::from(format!("{}.wal", aside.display())).display()
        );
        return (notice, None);
    }
    if std::fs::rename(path, &aside).is_err() {
        return (String::new(), None);
    }
    (String::new(), Some(aside))
}

fn salvage_from(conn: &mut Connection, damaged_path: &Path) -> usize {
    if conn
        .execute(
            "ATTACH DATABASE ? AS damaged",
            params![damaged_path.to_string_lossy().into_owned()],
        )
        .is_err()
    {
        return 0;
    }
    let mut recovered = 0usize;
    if let Ok(tx) = conn.transaction() {
        {
            for table in ["folders", "playlists", "playlist_tracks", "liked_tracks"] {
                let damaged_cols = table_columns(&tx, "damaged", table);
                let columns: Vec<String> = table_columns(&tx, "main", table)
                    .into_iter()
                    .filter(|c| damaged_cols.contains(c))
                    .collect();
                if columns.is_empty() {
                    continue;
                }
                let list = columns.join(", ");
                let copy_sql = format!(
                "INSERT OR IGNORE INTO main.{table} ({list}) SELECT {list} FROM damaged.{table}"
            );
                if let Ok(n) = tx.execute(&copy_sql, []) {
                    recovered += n;
                    continue;
                }
                let row_sql = format!("{copy_sql} WHERE rowid = ?");
                let mut gap = 0;
                let mut rowid: i64 = 1;
                while gap < 1000 {
                    match tx.execute(&row_sql, params![rowid]) {
                        Ok(1..) => {
                            recovered += 1;
                            gap = 0;
                        }
                        _ => gap += 1,
                    }
                    rowid += 1;
                }
            }
            let _ = tx.commit();
        }
    }
    let _ = conn.execute("DETACH DATABASE damaged", []);
    recovered
}

// DownloadStore trait (moodify-audio) over the real DB.
impl moodify_audio::downloads::DownloadStore for LocalLibrary {
    fn record_download(&mut self, track: &Track, local_file: &str, playlist_id: i32) -> bool {
        LocalLibrary::record_download(self, track, local_file, playlist_id)
    }
    fn is_downloaded(&self, track: &Track) -> bool {
        LocalLibrary::is_downloaded(self, track)
    }
    fn downloads(&self) -> Vec<moodify_audio::downloads::DownloadRecord> {
        LocalLibrary::downloads(self)
            .into_iter()
            .map(|r| moodify_audio::downloads::DownloadRecord {
                track: r.track,
                playlist_id: r.playlist_id,
            })
            .collect()
    }
    fn remove_download(&mut self, track: &Track) -> bool {
        LocalLibrary::remove_download(self, track)
    }
    fn remove_downloads_for_playlist(&mut self, playlist_id: i32) -> usize {
        LocalLibrary::remove_downloads_for_playlist(self, playlist_id) as usize
    }
    fn downloaded_keys(&self) -> HashSet<String> {
        LocalLibrary::downloaded_keys(self)
    }
}

// Keep `simplified` referenced by the artist-normalisation helper below.
#[allow(dead_code)]
fn _artist_key(artist: &str) -> String {
    simplified(artist).to_lowercase()
}
