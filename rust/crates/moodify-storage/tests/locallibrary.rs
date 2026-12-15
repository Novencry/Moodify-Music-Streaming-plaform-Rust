//! Port of tests/tst_locallibrary.cpp.

use moodify_core::{default_cover_key, ensure_display_data, Track, TrackSource};
use moodify_storage::{AudioFeatures, LocalLibrary, TasteFeedbackKind};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

fn make_track(title: &str, artist: &str) -> Track {
    Track {
        source: TrackSource::YouTube,
        id: format!("yt-{title}"),
        title: title.into(),
        artist: artist.into(),
        album: "Album".into(),
        duration_sec: 180,
        artwork_url: "https://example.invalid/a.jpg".into(),
        ..Default::default()
    }
}

fn test_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("moodify-lib-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn positions_of(path: &Path, playlist_id: i32) -> Vec<i32> {
    let conn = rusqlite::Connection::open(path).unwrap();
    let mut stmt = conn
        .prepare("SELECT position FROM playlist_tracks WHERE playlist_id = ? ORDER BY position")
        .unwrap();
    let mut rows = stmt.query(rusqlite::params![playlist_id]).unwrap();
    let mut out = Vec::new();
    while let Ok(Some(row)) = rows.next() {
        out.push(row.get::<_, i32>(0).unwrap());
    }
    out
}

fn quick_check(path: &Path) -> String {
    let conn =
        rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY);
    let Ok(conn) = conn else {
        return "open failed".into();
    };
    conn.query_row("PRAGMA quick_check", [], |r| r.get::<_, String>(0))
        .unwrap_or_else(|e| e.to_string())
}

fn root_page_of(path: &Path, name: &str) -> (i64, i64) {
    let conn = rusqlite::Connection::open(path).unwrap();
    let page_size: i64 = conn
        .query_row("PRAGMA page_size", [], |r| r.get(0))
        .unwrap_or(0);
    let root: i64 = conn
        .query_row(
            "SELECT rootpage FROM sqlite_master WHERE name = ?",
            rusqlite::params![name],
            |r| r.get(0),
        )
        .unwrap_or(-1);
    (root, page_size)
}

fn files_starting_with(dir: &Path, prefix: &str) -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with(prefix) {
                out.push(name);
            }
        }
    }
    out.sort();
    out
}

#[test]
fn create_list_rename_playlists() {
    let dir = test_dir("create");
    let library = LocalLibrary::open(dir.join("moodify.db"));
    assert!(library.available());
    assert_eq!(library.create_playlist("", ""), -1);
    assert_eq!(library.create_playlist("   ", ""), -1);
    let id = library.create_playlist("Favourites", "");
    assert!(id > 0);
    assert_eq!(library.playlists().len(), 1);
    assert_eq!(library.playlists()[0].name, "Favourites");
    assert_eq!(library.playlists()[0].track_count, 0);
    assert!(library.rename_playlist(id, "Chill"));
    assert_eq!(library.playlists()[0].name, "Chill");
    assert!(!library.rename_playlist(id, "  "));
    assert!(!library.rename_playlist(id + 1000, "Nope"));
    assert!(!library.delete_playlist(id + 1000));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn add_remove_tracks_with_dedup() {
    let dir = test_dir("dedup");
    let library = LocalLibrary::open(dir.join("moodify.db"));
    let id = library.create_playlist("Mix", "");
    let first = make_track("First", "A");
    let second = make_track("Second", "B");
    assert!(library.add_track(id, &first));
    assert!(library.add_track(id, &second));
    assert!(!library.add_track(id, &first));
    assert!(!library.add_track(id, &make_track("", "X")));
    assert_eq!(library.tracks(id).len(), 2);
    assert_eq!(library.tracks(id)[0].title, "First");
    assert_eq!(library.playlists()[0].track_count, 2);
    assert!(library.remove_track(id, &first));
    assert_eq!(library.tracks(id).len(), 1);
    assert_eq!(library.tracks(id)[0].title, "Second");
    assert!(!library.remove_track(id, &first));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn folders_hold_playlists() {
    let dir = test_dir("folders");
    let library = LocalLibrary::open(dir.join("moodify.db"));
    assert_eq!(library.create_folder(""), -1);
    let folder_id = library.create_folder("Chill");
    assert!(folder_id > 0);
    let playlist_id = library.create_playlist("Rainy", "");
    assert!(playlist_id > 0);
    assert!(library.set_playlist_folder(playlist_id, folder_id));
    assert_eq!(library.folders().len(), 1);
    assert_eq!(library.folders()[0].playlist_count, 1);
    assert_eq!(library.playlists()[0].folder_id, folder_id);
    assert!(library.delete_folder(folder_id));
    assert!(library.folders().is_empty());
    assert_eq!(library.playlists()[0].folder_id, 0);
    assert_eq!(library.playlists().len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn liked_tracks_lifecycle() {
    let dir = test_dir("liked");
    let library = LocalLibrary::open(dir.join("moodify.db"));
    let track = make_track("Liked", "Artist");
    assert!(!library.is_liked(&track));
    assert!(!library.set_liked(&make_track("", "X"), true));
    assert!(library.set_liked(&track, true));
    assert!(library.is_liked(&track));
    assert!(library.set_liked(&track, true));
    assert_eq!(library.liked_tracks().len(), 1);
    assert_eq!(library.liked_tracks()[0].title, "Liked");
    assert!(library.set_liked(&track, false));
    assert!(!library.is_liked(&track));
    assert!(library.liked_tracks().is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn same_album_name_different_artists_get_distinct_cover_keys() {
    let dir = test_dir("coverkeys");
    let library = LocalLibrary::open(dir.join("moodify.db"));
    assert!(library.set_liked(&make_track("One", "Weezer"), true));
    assert!(library.set_liked(&make_track("Two", "Kanye"), true));
    let liked = library.liked_tracks();
    assert_eq!(liked.len(), 2);
    assert_ne!(liked[0].cover_key, liked[1].cover_key);

    let mut legacy = make_track("Three", "Weezer");
    legacy.cover_key = legacy.album.clone();
    ensure_display_data(&mut legacy);
    assert_eq!(legacy.cover_key, default_cover_key(&legacy));
    assert_ne!(legacy.cover_key, legacy.album);

    let mut chart = make_track("Four", "Weezer");
    chart.cover_key = "chart:#1  Four".into();
    ensure_display_data(&mut chart);
    assert_eq!(chart.cover_key, "chart:#1  Four");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn delete_playlist_removes_tracks() {
    let dir = test_dir("delete");
    let library = LocalLibrary::open(dir.join("moodify.db"));
    let id = library.create_playlist("Temp", "");
    assert!(library.add_track(id, &make_track("t", "a")));
    assert!(library.delete_playlist(id));
    assert!(library.playlists().is_empty());
    assert!(library.tracks(id).is_empty());
    assert!(!library.delete_playlist(id));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn add_tracks_dedupes_and_assigns_positions() {
    let dir = test_dir("bulk");
    let path = dir.join("moodify.db");
    let library = LocalLibrary::open(&path);
    let id = library.create_playlist("Bulk", "");
    assert_eq!(library.add_tracks(id, &[]), 0);
    assert_eq!(library.add_tracks(0, &[make_track("A", "X")]), 0);
    assert_eq!(library.change_count(), 1); // createPlaylist only

    let added = library.add_tracks(
        id,
        &[
            make_track("A", "X"),
            make_track("B", "Y"),
            make_track("a", "x"),
            make_track("", "Z"),
            make_track("C", "Y"),
        ],
    );
    assert_eq!(added, 3);
    assert_eq!(library.change_count(), 2); // one batch signal
    assert_eq!(library.tracks(id).len(), 3);
    assert_eq!(library.tracks(id)[0].title, "A");
    assert_eq!(library.tracks(id)[2].title, "C");
    assert_eq!(positions_of(&path, id), vec![0, 1, 2]);

    assert_eq!(
        library.add_tracks(id, &[make_track("B", "Y"), make_track("D", "Y")]),
        1
    );
    assert_eq!(positions_of(&path, id), vec![0, 1, 2, 3]);
    assert_eq!(library.tracks(id).last().unwrap().title, "D");

    let before = library.change_count();
    assert_eq!(library.add_tracks(id, &[make_track("D", "Y")]), 0);
    assert_eq!(library.change_count(), before);

    assert!(library.remove_track(id, &make_track("B", "Y")));
    assert_eq!(positions_of(&path, id), vec![0, 1, 2]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn set_track_artwork_only_fills_empty() {
    let dir = test_dir("artwork");
    let library = LocalLibrary::open(dir.join("moodify.db"));
    let id = library.create_playlist("Art", "");
    let mut bare = make_track("Bare", "A");
    bare.artwork_url.clear();
    let covered = make_track("Covered", "A");
    assert_eq!(library.add_tracks(id, &[bare.clone(), covered.clone()]), 2);
    assert_eq!(library.set_track_artwork(id, &HashMap::new()), 0);
    assert_eq!(
        library.set_track_artwork(
            0,
            &HashMap::from([(bare.id.clone(), "https://x/bare.jpg".into())])
        ),
        0
    );
    let before = library.change_count();
    let updated = library.set_track_artwork(
        id,
        &HashMap::from([
            (bare.id.clone(), "https://x/bare.jpg".into()),
            (covered.id.clone(), "https://x/other.jpg".into()),
            ("unknown".into(), "https://x/none.jpg".into()),
        ]),
    );
    assert_eq!(updated, 1);
    assert_eq!(library.change_count(), before + 1);
    assert_eq!(library.tracks(id)[0].artwork_url, "https://x/bare.jpg");
    assert_eq!(library.tracks(id)[1].artwork_url, covered.artwork_url);
    let before = library.change_count();
    assert_eq!(
        library.set_track_artwork(
            id,
            &HashMap::from([(bare.id.clone(), "https://x/new.jpg".into())])
        ),
        0
    );
    assert_eq!(library.change_count(), before);
    assert_eq!(library.tracks(id)[0].artwork_url, "https://x/bare.jpg");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn playlist_cover_url_round_trip() {
    let dir = test_dir("coverurl");
    let library = LocalLibrary::open(dir.join("moodify.db"));
    let with_cover = library.create_playlist("Covered", "https://x/cover.jpg");
    let without = library.create_playlist("Plain", "");
    assert_eq!(
        library.playlist_cover_url(with_cover),
        "https://x/cover.jpg"
    );
    assert_eq!(library.playlist_cover_url(without), "");
    assert_eq!(library.playlist_cover_url(with_cover + 1000), "");
    assert_eq!(library.playlist_cover_url(0), "");
    let all = library.playlists();
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].cover_url, "https://x/cover.jpg");
    assert_eq!(all[1].cover_url, "");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn migrates_legacy_playlists_without_cover_url() {
    let dir = test_dir("legacy");
    let path = dir.join("moodify.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE playlists (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL);\
             INSERT INTO playlists (name, created_at, updated_at) VALUES ('Old', 1, 1);",
        )
        .unwrap();
    }
    let library = LocalLibrary::open(&path);
    assert!(library.available());
    let all = library.playlists();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].name, "Old");
    assert_eq!(all[0].folder_id, 0);
    assert_eq!(all[0].cover_url, "");
    assert_eq!(library.playlist_cover_url(all[0].id), "");
    let fresh = library.create_playlist("New", "https://x/c.jpg");
    assert_eq!(library.playlist_cover_url(fresh), "https://x/c.jpg");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn migrates_legacy_tracks_without_date_added() {
    let dir = test_dir("legacy-tracks");
    let path = dir.join("moodify.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE playlists (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL);\
             INSERT INTO playlists (name, created_at, updated_at) VALUES ('Old', 1, 1);\
             CREATE TABLE playlist_tracks (playlist_id INTEGER NOT NULL, position INTEGER NOT NULL, external_id TEXT, title TEXT, artist TEXT, album TEXT, artwork_url TEXT, cover_key TEXT, color1 TEXT, color2 TEXT, duration_sec INTEGER, source INTEGER, local_file TEXT, PRIMARY KEY (playlist_id, position));\
             INSERT INTO playlist_tracks (playlist_id, position, title, artist) VALUES (1, 0, 'Before', 'Them');",
        )
        .unwrap();
    }
    let library = LocalLibrary::open(&path);
    assert!(library.available());
    let tracks = library.tracks(1);
    assert_eq!(tracks.len(), 1);
    assert_eq!(tracks[0].date_added, "");
    assert!(library.add_track(1, &make_track("After", "Them")));
    let tracks = library.tracks(1);
    assert_eq!(tracks.len(), 2);
    assert!(!tracks.last().unwrap().date_added.is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn persists_across_instances() {
    let dir = test_dir("persist");
    let path = dir.join("moodify.db");
    {
        let library = LocalLibrary::open(&path);
        assert!(library.available());
        let id = library.create_playlist("Kept", "");
        assert!(id > 0);
        assert!(library.add_track(id, &make_track("Stay", "Song")));
        assert!(library.set_liked(&make_track("Stay", "Song"), true));
    }
    {
        let reopened = LocalLibrary::open(&path);
        assert!(reopened.available());
        assert_eq!(reopened.playlists().len(), 1);
        assert_eq!(reopened.playlists()[0].name, "Kept");
        assert_eq!(reopened.tracks(reopened.playlists()[0].id).len(), 1);
        assert!(reopened.is_liked(&make_track("Stay", "Song")));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn damaged_wal_falls_back_to_main_file() {
    let dir = test_dir("wal");
    let path = dir.join("moodify.db");
    let other = dir.join("other.db");
    let stray_wal = dir.join("stray-wal");
    {
        let library = LocalLibrary::open(&other);
        let base = library.create_playlist("Base", "");
        for i in 0..40 {
            library.add_track(base, &make_track(&format!("Base {i}"), "Artist"));
        }
    }
    {
        let library = LocalLibrary::open(&other);
        let later = library.create_playlist("Later", "");
        let tracks: Vec<Track> = (0..60)
            .map(|i| make_track(&format!("Later {i}"), "Artist"))
            .collect();
        assert_eq!(library.add_tracks(later, &tracks), 60);
        // Copy the live WAL before the connection closes and checkpoints
        // it away — exactly like the C++ fixture.
        let wal = PathBuf::from(format!("{}-wal", other.display()));
        std::fs::copy(&wal, &stray_wal).unwrap();
    }
    {
        let library = LocalLibrary::open(&path);
        for p in 0..3 {
            let id = library.create_playlist(&format!("Mine {p}"), "");
            let tracks: Vec<Track> = (0..25)
                .map(|i| make_track(&format!("Mine {p}-{i}"), "Me"))
                .collect();
            assert_eq!(library.add_tracks(id, &tracks), 25);
        }
        assert!(library.set_liked(&make_track("Loved", "Me"), true));
    }
    // Checkpoint-on-close may have removed path-wal; graft the stray one.
    assert!(stray_wal.exists());
    std::fs::copy(&stray_wal, format!("{}-wal", path.display())).unwrap();
    assert_ne!(quick_check(&path), "ok", "fixture should be damaged");

    let library = LocalLibrary::open(&path);
    assert!(library.available());
    assert!(
        !library.recovery_notice().is_empty(),
        "expected a recovery notice"
    );
    let playlists = library.playlists();
    assert_eq!(playlists.len(), 3);
    for playlist in &playlists {
        assert_eq!(library.tracks(playlist.id).len(), 25);
    }
    assert_eq!(library.liked_tracks().len(), 1);
    assert!(!files_starting_with(&dir, "moodify.db.damaged-").is_empty());
    let added = library.create_playlist("After repair", "");
    assert!(added > 0);
    assert!(library.add_track(added, &make_track("New", "Me")));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn damaged_main_file_is_rebuilt_from_readable_rows() {
    let dir = test_dir("damaged-main");
    let path = dir.join("moodify.db");
    {
        let library = LocalLibrary::open(&path);
        for p in 0..2 {
            let id = library.create_playlist(&format!("List {p}"), "");
            let tracks: Vec<Track> = (0..30)
                .map(|i| make_track(&format!("Song {p}-{i}"), "Band"))
                .collect();
            assert_eq!(library.add_tracks(id, &tracks), 30);
        }
        assert!(library.set_liked(&make_track("Fav", "Band"), true));
    }
    let (index_root, page_size) = root_page_of(&path, "sqlite_autoindex_playlist_tracks_1");
    assert!(index_root > 1 && page_size > 0);
    {
        use std::io::{Seek, SeekFrom, Write};
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        file.seek(SeekFrom::Start(((index_root - 1) * page_size) as u64))
            .unwrap();
        file.write_all(&[0xFFu8; 64]).unwrap();
    }
    assert_ne!(quick_check(&path), "ok", "fixture should be damaged");

    let library = LocalLibrary::open(&path);
    assert!(library.available());
    assert!(!library.recovery_notice().is_empty());
    let playlists = library.playlists();
    assert_eq!(playlists.len(), 2);
    for playlist in &playlists {
        assert_eq!(library.tracks(playlist.id).len(), 30);
    }
    assert_eq!(library.liked_tracks().len(), 1);
    assert_eq!(quick_check(&path), "ok");
    assert!(!files_starting_with(&dir, "moodify.db.damaged-").is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn tracks_carry_date_added() {
    let dir = test_dir("dated");
    let library = LocalLibrary::open(dir.join("moodify.db"));
    let id = library.create_playlist("Dated", "");
    assert!(library.add_track(id, &make_track("Now", "Me")));
    let tracks = library.tracks(id);
    assert_eq!(tracks.len(), 1);
    assert_eq!(
        tracks[0].date_added,
        moodify_storage::library::format_date_ms(moodify_storage::library::now_ms())
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn taste_feedback_key_set_round_trip() {
    let dir = test_dir("taste");
    let library = LocalLibrary::open(dir.join("moodify.db"));
    assert!(library.available());
    assert!(library
        .taste_feedback_key_set(TasteFeedbackKind::Hide)
        .is_empty());
    assert!(library.set_taste_feedback(TasteFeedbackKind::Hide, "Nova Lane|Electric Blue", true));
    assert!(library.set_taste_feedback(TasteFeedbackKind::BanArtist, "nova lane", true));
    assert_eq!(
        library.taste_feedback_key_set(TasteFeedbackKind::Hide),
        HashSet::from(["Nova Lane|Electric Blue".to_string()])
    );
    assert_eq!(
        library.taste_feedback_key_set(TasteFeedbackKind::BanArtist),
        HashSet::from(["nova lane".to_string()])
    );
    assert!(library
        .taste_feedback_key_set(TasteFeedbackKind::Dislike)
        .is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn audio_features_round_trip() {
    let dir = test_dir("features");
    let library = LocalLibrary::open(dir.join("moodify.db"));
    assert!(library.available());
    let key = "Nova Lane|Rainy Window";
    assert!(!library.audio_features(key).is_valid());

    let mut features = AudioFeatures {
        energy: 0.62,
        tempo_bpm: 118.5,
        centroid_hz: 2340.0,
        zero_crossing_rate: 0.084,
    };
    assert!(library.set_audio_features(key, &features));

    let stored = library.audio_features(key);
    assert!(stored.is_valid());
    assert!((stored.energy - 0.62).abs() < 1e-9);
    assert!((stored.tempo_bpm - 118.5).abs() < 1e-9);
    assert!((stored.centroid_hz - 2340.0).abs() < 1e-9);
    assert!((stored.zero_crossing_rate - 0.084).abs() < 1e-9);

    features.tempo_bpm = 121.0;
    assert!(library.set_audio_features(key, &features));
    assert_eq!(library.all_audio_features().len(), 1);
    assert!((library.audio_features(key).tempo_bpm - 121.0).abs() < 1e-9);

    assert!(!library.set_audio_features("Nobody|Nothing", &AudioFeatures::default()));
    assert_eq!(library.all_audio_features().len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn healthy_database_is_left_alone() {
    let dir = test_dir("healthy");
    let path = dir.join("moodify.db");
    {
        let library = LocalLibrary::open(&path);
        assert!(library.create_playlist("Fine", "") > 0);
    }
    let library = LocalLibrary::open(&path);
    assert_eq!(library.recovery_notice(), "");
    assert_eq!(library.playlists().len(), 1);
    assert!(files_starting_with(&dir, "moodify.db.damaged-").is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}
