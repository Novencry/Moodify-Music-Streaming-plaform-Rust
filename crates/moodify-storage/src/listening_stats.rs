//! Persistent listening history (`listening-stats.db`). Port of
//! `src/services/ListeningStats.*`: every started track gets a plays
//! row, `finalize_current` annotates listened/completed/skipped, and
//! charts count *qualified* plays (completed, ≥30 s listened, or a
//! legacy row with no skip recorded that is not the in-progress row).

use moodify_core::track::{ensure_display_data, Track};
use rusqlite::{params, Connection};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[derive(Clone, Debug, Default)]
pub struct TopTrack {
    pub track: Track,
    pub plays: i32,
    pub listened_sec: i32,
    pub last_played: i64,
}

#[derive(Clone, Debug, Default)]
pub struct TopArtist {
    pub name: String,
    pub plays: i32,
    pub listened_sec: i32,
}

fn stats_key_for(track: &Track) -> String {
    format!(
        "{}|{}",
        track.artist.trim().to_lowercase(),
        track.title.trim().to_lowercase()
    )
}

struct Inner {
    conn: Option<Connection>,
    disabled: bool,
    current_key: String,
    current_row_id: i64,
    current_duration_sec: i32,
}

pub struct ListeningStats {
    inner: Mutex<Inner>,
    database_path: PathBuf,
}

const LISTENED_SEC_SQL: &str =
    "CASE WHEN listened_sec > 0 THEN listened_sec WHEN completed = 1 THEN duration_sec ELSE 0 END";

fn qualified_play_sql(current_row_id: i64) -> String {
    format!(
        "(completed = 1 OR listened_sec >= 30 OR (listened_sec = 0 AND skipped = 0 AND id <> {current_row_id}))"
    )
}

impl ListeningStats {
    pub fn open(path: impl AsRef<Path>) -> Self {
        let path = path.as_ref().to_path_buf();
        let stats = ListeningStats {
            inner: Mutex::new(Inner {
                conn: None,
                disabled: false,
                current_key: String::new(),
                current_row_id: -1,
                current_duration_sec: 0,
            }),
            database_path: path,
        };
        stats.ensure_open();
        stats
    }

    pub fn open_default() -> Self {
        Self::open(Self::default_database_path())
    }

    pub fn default_database_path() -> PathBuf {
        moodify_core::history::app_data_dir().join("listening-stats.db")
    }

    pub fn database_path(&self) -> &Path {
        &self.database_path
    }

    fn ensure_open(&self) -> bool {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if guard.conn.is_some() {
            return !guard.disabled;
        }
        if guard.disabled {
            return false;
        }
        if let Some(parent) = self.database_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let conn = match Connection::open(&self.database_path) {
            Ok(c) => c,
            Err(_) => {
                guard.disabled = true;
                return false;
            }
        };
        let _ = conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;");
        let created = conn
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS plays (\
                 id INTEGER PRIMARY KEY AUTOINCREMENT, \
                 track_key TEXT NOT NULL, title TEXT, artist TEXT, album TEXT, \
                 started_at INTEGER NOT NULL, duration_sec INTEGER NOT NULL DEFAULT 0, \
                 completed INTEGER NOT NULL DEFAULT 0, skipped INTEGER NOT NULL DEFAULT 0, \
                 listened_sec INTEGER NOT NULL DEFAULT 0, artwork_url TEXT, cover_key TEXT)",
            )
            .is_ok();
        if !created {
            guard.disabled = true;
            return false;
        }
        // Migrations for databases created before these columns existed.
        let columns: Vec<String> = {
            let mut cols = Vec::new();
            if let Ok(mut stmt) = conn.prepare("PRAGMA table_info(plays)") {
                if let Ok(mut rows) = stmt.query([]) {
                    while let Ok(Some(row)) = rows.next() {
                        if let Ok(name) = row.get::<_, String>(1) {
                            cols.push(name);
                        }
                    }
                }
            }
            cols
        };
        if !columns.iter().any(|c| c == "listened_sec") {
            let _ = conn.execute_batch(
                "ALTER TABLE plays ADD COLUMN listened_sec INTEGER NOT NULL DEFAULT 0",
            );
        }
        if !columns.iter().any(|c| c == "artwork_url") {
            let _ = conn.execute_batch("ALTER TABLE plays ADD COLUMN artwork_url TEXT");
        }
        if !columns.iter().any(|c| c == "cover_key") {
            let _ = conn.execute_batch("ALTER TABLE plays ADD COLUMN cover_key TEXT");
        }
        let _ = conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_plays_track_key ON plays(track_key);\
             CREATE INDEX IF NOT EXISTS idx_plays_artist ON plays(artist);\
             CREATE INDEX IF NOT EXISTS idx_plays_artist_lower ON plays(lower(artist));",
        );
        guard.conn = Some(conn);
        true
    }

    pub fn record_start(&self, track: &Track) {
        if track.title.trim().is_empty() || !self.ensure_open() {
            return;
        }
        let key = stats_key_for(track);
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if guard.current_key == key && guard.current_row_id > 0 {
            return;
        }
        guard.current_key = key.clone();
        guard.current_duration_sec = track.duration_sec;
        let Some(conn) = guard.conn.as_ref() else {
            return;
        };
        let inserted = conn.execute(
            "INSERT INTO plays (track_key, title, artist, album, started_at, duration_sec, artwork_url, cover_key) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            params![
                key,
                track.title,
                track.artist,
                track.album,
                crate::library::now_secs(),
                track.duration_sec,
                track.artwork_url,
                track.cover_key
            ],
        );
        if inserted.is_ok() {
            guard.current_row_id = conn.last_insert_rowid();
        }
    }

    pub fn finalize_current(&self, completed_naturally: bool, fraction_played: f64) {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if guard.current_row_id <= 0 || guard.disabled {
            return;
        }
        let completed = completed_naturally || fraction_played >= 0.9;
        let skipped = !completed && guard.current_duration_sec > 0 && fraction_played < 0.5;
        let listened_sec = if guard.current_duration_sec > 0 {
            (fraction_played.clamp(0.0, 1.0) * guard.current_duration_sec as f64) as i32
        } else {
            0
        };
        if let Some(conn) = guard.conn.as_ref() {
            let _ = conn.execute(
                "UPDATE plays SET completed = ?, skipped = ?, listened_sec = ? WHERE id = ?",
                params![
                    i32::from(completed),
                    i32::from(skipped),
                    listened_sec,
                    guard.current_row_id
                ],
            );
        }
        guard.current_row_id = -1;
        guard.current_key.clear();
        guard.current_duration_sec = 0;
    }

    pub fn scoring_bonus(&self, track: &Track) -> i32 {
        if !self.ensure_open() {
            return 0;
        }
        let key = stats_key_for(track);
        if key.trim_matches('|').is_empty() {
            return 0;
        }
        let artist = track.artist.trim().to_lowercase();
        let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let Some(conn) = guard.conn.as_ref() else {
            return 0;
        };
        let mut bonus = 0i32;
        let row: Result<(i64, i64), _> = conn.query_row(
            "SELECT COUNT(*), COALESCE(SUM(skipped), 0) FROM plays WHERE track_key = ?",
            params![key],
            |r| Ok((r.get(0)?, r.get(1)?)),
        );
        if let Ok((plays, skips)) = row {
            bonus += std::cmp::min(12, (plays * 2) as i32);
            if plays >= 3 && skips * 5 >= plays * 3 {
                bonus -= 15;
            }
        }
        if !artist.is_empty() {
            let row: Result<(i64, i64), _> = conn.query_row(
                "SELECT COUNT(*), COALESCE(SUM(skipped), 0) FROM plays WHERE lower(artist) = ?",
                params![artist],
                |r| Ok((r.get(0)?, r.get(1)?)),
            );
            if let Ok((artist_plays, artist_skips)) = row {
                if artist_plays >= 5 && artist_skips * 10 >= artist_plays * 7 {
                    bonus -= 10;
                }
            }
        }
        bonus
    }

    pub fn scoring_bonuses(&self, tracks: &[Track]) -> Vec<i32> {
        let mut result = vec![0i32; tracks.len()];
        if tracks.is_empty() || !self.ensure_open() {
            return result;
        }
        let track_keys: Vec<String> = tracks.iter().map(stats_key_for).collect();
        let artists: Vec<String> = tracks
            .iter()
            .map(|t| t.artist.trim().to_lowercase())
            .collect();
        let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let Some(conn) = guard.conn.as_ref() else {
            return result;
        };
        let placeholders = |n: usize| vec!["?"; n].join(",");
        let mut track_bonus: std::collections::HashMap<String, i32> = Default::default();
        let sql = format!(
            "SELECT track_key, COUNT(*), COALESCE(SUM(skipped), 0) FROM plays \
             WHERE track_key IN ({}) GROUP BY track_key",
            placeholders(track_keys.len())
        );
        if let Ok(mut stmt) = conn.prepare(&sql) {
            if let Ok(mut rows) = stmt.query(rusqlite::params_from_iter(track_keys.iter())) {
                while let Ok(Some(row)) = rows.next() {
                    let plays: i64 = row.get(1).unwrap_or(0);
                    let skips: i64 = row.get(2).unwrap_or(0);
                    let mut bonus = std::cmp::min(12, (plays * 2) as i32);
                    if plays >= 3 && skips * 5 >= plays * 3 {
                        bonus -= 15;
                    }
                    track_bonus.insert(row.get::<_, String>(0).unwrap_or_default(), bonus);
                }
            }
        }
        let mut artist_penalty: std::collections::HashMap<String, i32> = Default::default();
        let sql = format!(
            "SELECT lower(artist) AS a, COUNT(*), COALESCE(SUM(skipped), 0) FROM plays \
             WHERE lower(artist) IN ({}) GROUP BY a",
            placeholders(artists.len())
        );
        if let Ok(mut stmt) = conn.prepare(&sql) {
            if let Ok(mut rows) = stmt.query(rusqlite::params_from_iter(artists.iter())) {
                while let Ok(Some(row)) = rows.next() {
                    let artist_plays: i64 = row.get(1).unwrap_or(0);
                    let artist_skips: i64 = row.get(2).unwrap_or(0);
                    let penalty = if artist_plays >= 5 && artist_skips * 10 >= artist_plays * 7 {
                        -10
                    } else {
                        0
                    };
                    artist_penalty.insert(row.get::<_, String>(0).unwrap_or_default(), penalty);
                }
            }
        }
        for (i, track) in tracks.iter().enumerate() {
            result[i] = track_bonus.get(&track_keys[i]).copied().unwrap_or(0)
                + artist_penalty.get(&artists[i]).copied().unwrap_or(0);
            let _ = track;
        }
        result
    }

    pub fn top_tracks(&self, limit: i32, since_secs: i64) -> Vec<TopTrack> {
        let mut result = Vec::new();
        if limit <= 0 || !self.ensure_open() {
            return result;
        }
        let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let Some(conn) = guard.conn.as_ref() else {
            return result;
        };
        let sql = format!(
            "SELECT title, artist, album, artwork_url, cover_key, \
             MAX(duration_sec), MAX(started_at), COUNT(*), COALESCE(SUM({LISTENED_SEC_SQL}), 0) \
             FROM plays WHERE started_at >= ? AND {} \
             GROUP BY track_key \
             ORDER BY COUNT(*) DESC, COALESCE(SUM({LISTENED_SEC_SQL}), 0) DESC, MAX(started_at) DESC \
             LIMIT ?",
            qualified_play_sql(guard.current_row_id)
        );
        let Ok(mut stmt) = conn.prepare(&sql) else {
            return result;
        };
        let Ok(mut rows) = stmt.query(params![since_secs, limit]) else {
            return result;
        };
        while let Ok(Some(row)) = rows.next() {
            let get_str = |idx: usize| {
                row.get::<_, Option<String>>(idx)
                    .ok()
                    .flatten()
                    .unwrap_or_default()
            };
            let get_i64 = |idx: usize| row.get::<_, Option<i64>>(idx).ok().flatten().unwrap_or(0);
            let mut track = Track {
                title: get_str(0),
                artist: get_str(1),
                album: get_str(2),
                artwork_url: get_str(3),
                cover_key: get_str(4),
                duration_sec: get_i64(5) as i32,
                ..Default::default()
            };
            if track.title.trim().is_empty() {
                continue;
            }
            ensure_display_data(&mut track);
            let plays = get_i64(7) as i32;
            track.play_count = plays as i64;
            result.push(TopTrack {
                track,
                plays,
                listened_sec: get_i64(8) as i32,
                last_played: get_i64(6),
            });
        }
        result
    }

    pub fn top_artists(&self, limit: i32, since_secs: i64) -> Vec<TopArtist> {
        let mut result = Vec::new();
        if limit <= 0 || !self.ensure_open() {
            return result;
        }
        let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let Some(conn) = guard.conn.as_ref() else {
            return result;
        };
        let sql = format!(
            "SELECT MAX(artist), COUNT(*), COALESCE(SUM({LISTENED_SEC_SQL}), 0) \
             FROM plays WHERE started_at >= ? AND {} \
             AND artist IS NOT NULL AND TRIM(artist) <> '' \
             GROUP BY lower(artist) \
             ORDER BY COUNT(*) DESC, COALESCE(SUM({LISTENED_SEC_SQL}), 0) DESC LIMIT ?",
            qualified_play_sql(guard.current_row_id)
        );
        let Ok(mut stmt) = conn.prepare(&sql) else {
            return result;
        };
        let Ok(mut rows) = stmt.query(params![since_secs, limit]) else {
            return result;
        };
        while let Ok(Some(row)) = rows.next() {
            let name = row
                .get::<_, Option<String>>(0)
                .ok()
                .flatten()
                .unwrap_or_default()
                .trim()
                .to_string();
            if !name.is_empty() {
                result.push(TopArtist {
                    name,
                    plays: row.get::<_, Option<i64>>(1).ok().flatten().unwrap_or(0) as i32,
                    listened_sec: row.get::<_, Option<i64>>(2).ok().flatten().unwrap_or(0) as i32,
                });
            }
        }
        result
    }

    pub fn total_plays(&self, since_secs: i64) -> i32 {
        if !self.ensure_open() {
            return 0;
        }
        let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let Some(conn) = guard.conn.as_ref() else {
            return 0;
        };
        conn.query_row(
            "SELECT COUNT(*) FROM plays WHERE started_at >= ?",
            params![since_secs],
            |r| r.get::<_, i64>(0),
        )
        .unwrap_or(0) as i32
    }

    pub fn total_listened_sec(&self, since_secs: i64) -> i32 {
        if !self.ensure_open() {
            return 0;
        }
        let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let Some(conn) = guard.conn.as_ref() else {
            return 0;
        };
        let sql =
            format!("SELECT COALESCE(SUM({LISTENED_SEC_SQL}), 0) FROM plays WHERE started_at >= ?");
        conn.query_row(&sql, params![since_secs], |r| r.get::<_, i64>(0))
            .unwrap_or(0) as i32
    }
}
