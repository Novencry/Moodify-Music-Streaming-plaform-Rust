//! Ports of tst_backup (zip/share/export-stage-apply), tst_securetokenstore
//! and tst_userprofile. Settings/secrets tests use a dedicated registry
//! root so the real Moodify tree is never touched.

use moodify_core::Track;
use moodify_storage::backup::{
    apply_pending_restore_if_any, export_to, pending_restore_directory, stage_restore,
};
use moodify_storage::library::LocalLibrary;
use moodify_storage::profile::UserProfile;
use moodify_storage::secrets;
use moodify_storage::settings::SettingsStore;
use moodify_storage::share::{
    decode_share_link, encode_share_link, shared_playlist_from_json, shared_playlist_from_tracks,
    shared_playlist_to_json, track_from_shared,
};
use moodify_storage::zip_archive::{read_stored_zip, write_stored_zip, ZipEntry};
use std::path::PathBuf;

fn test_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("moodify-backup-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn make_track(title: &str, artist: &str) -> Track {
    Track {
        id: format!("yt-{title}"),
        title: title.into(),
        artist: artist.into(),
        album: "Album".into(),
        duration_sec: 180,
        ..Default::default()
    }
}

fn test_settings(tag: &str) -> SettingsStore {
    let store = SettingsStore::with_root(format!(
        r"Software\MoodifyRustPortTest\{tag}-{}",
        std::process::id()
    ));
    store.clear_tree();
    store
}

#[test]
fn zip_round_trip_and_corruption() {
    let entries = vec![
        ZipEntry {
            name: "a.txt".into(),
            data: b"hello".to_vec(),
        },
        ZipEntry {
            name: "nested/b.bin".into(),
            data: vec![0x00, 0x01, 0x02, 0xFF],
        },
        ZipEntry {
            name: "empty".into(),
            data: Vec::new(),
        },
    ];
    let zip = write_stored_zip(&entries).expect("write zip");
    let read_back = read_stored_zip(&zip).expect("read zip");
    assert_eq!(read_back.len(), 3);
    assert_eq!(read_back[0].data, b"hello");
    assert_eq!(read_back[1].name, "nested/b.bin");
    assert_eq!(read_back[1].data, vec![0x00, 0x01, 0x02, 0xFF]);

    let mut corrupted = zip.clone();
    let at = corrupted
        .windows(5)
        .position(|w| w == b"hello")
        .expect("hello in zip");
    corrupted[at] = b'H';
    let err = read_stored_zip(&corrupted).expect_err("CRC must reject");
    assert!(err.contains("CRC"), "error was: {err}");

    assert!(write_stored_zip(&[ZipEntry {
        name: "../evil.txt".into(),
        data: b"x".to_vec(),
    }])
    .is_err());
}

#[test]
fn share_codec_round_trip() {
    let playlist = shared_playlist_from_tracks(
        "Rainy Drive",
        &[
            make_track("One", "Nova Lane"),
            make_track("Two", "Echo Harbor"),
        ],
    );
    let link = encode_share_link(&playlist);
    assert!(link.starts_with("moodify://playlist/"));
    let decoded = decode_share_link(&link).expect("decode share link");
    assert_eq!(decoded.title, playlist.title);
    assert_eq!(decoded.tracks.len(), 2);
    assert_eq!(decoded.tracks[1].artist, "Echo Harbor");
    assert_eq!(track_from_shared(&decoded.tracks[0]).title, "One");

    let from_json =
        shared_playlist_from_json(&shared_playlist_to_json(&playlist)).expect("json round trip");
    assert_eq!(from_json.tracks.len(), 2);

    // Legacy v1 link: base64url of the plain JSON file format.
    let v1 = format!(
        "moodify://playlist/{}",
        moodify_storage::b64::encode_url_no_pad(&shared_playlist_to_json(&playlist))
    );
    let legacy = decode_share_link(&v1).expect("legacy v1 link");
    assert_eq!(legacy.tracks.len(), 2);

    assert!(decode_share_link("https://example.com/list").is_err());
    assert!(decode_share_link("moodify://playlist/!!!notbase64!!!").is_err());
    assert!(shared_playlist_from_json(b"{}").is_err());
}

#[test]
fn export_stage_and_apply_round_trip() {
    let dir = test_dir("export");
    let app_data = dir.join("appdata");
    std::fs::create_dir_all(&app_data).unwrap();
    let settings = test_settings("backup");
    let db_path = dir.join("moodify.db");
    let profile_path = dir.join("profile.json");

    {
        let library = LocalLibrary::open(&db_path);
        let playlist_id = library.create_playlist("Backup Mix", "");
        assert!(playlist_id > 0);
        assert!(library.add_track(playlist_id, &make_track("Kept", "Nova Lane")));
        assert!(library.set_liked(&make_track("Loved", "Echo Harbor"), true));
        let mut profile = UserProfile::new(&profile_path);
        profile.set_display_name("Backup Tester");
    }
    settings.set_string("moodify/testBackupKey", "present");

    let zip_path = dir.join("backup.zip");
    {
        let library = LocalLibrary::open(&db_path);
        let profile = UserProfile::new(&profile_path);
        let exported = export_to(&zip_path, &library, &profile, &settings, &app_data);
        assert!(exported.ok, "export failed: {}", exported.error);
    }
    assert!(zip_path.exists());

    // Tampered archive must fail staging (manifest SHA-256 check).
    {
        let bytes = std::fs::read(&zip_path).unwrap();
        let mut entries = read_stored_zip(&bytes).unwrap();
        for entry in entries.iter_mut() {
            if entry.name == "moodify.db" {
                entry.data.extend_from_slice(b"tamper");
            }
        }
        let tampered = write_stored_zip(&entries).unwrap();
        let bad = dir.join("bad.zip");
        std::fs::write(&bad, &tampered).unwrap();
        assert!(!stage_restore(&bad, &pending_restore_directory(&app_data)).ok);
    }

    let pending = pending_restore_directory(&app_data);
    let staged = stage_restore(&zip_path, &pending);
    assert!(staged.ok, "stage failed: {}", staged.error);
    assert!(pending.join("pending.json").exists());

    settings.remove("moodify/testBackupKey");
    assert_eq!(settings.get_string("moodify/testBackupKey"), None);

    assert!(apply_pending_restore_if_any(&pending, &app_data, &settings));
    assert!(!pending.join("pending.json").exists());

    let restored_db = app_data.join("moodify.db");
    assert!(
        restored_db.exists(),
        "restored db at {}",
        restored_db.display()
    );
    let restored = LocalLibrary::open(&restored_db);
    assert_eq!(restored.playlists().len(), 1);
    assert_eq!(restored.playlists()[0].track_count, 1);
    assert_eq!(restored.liked_tracks().len(), 1);
    assert_eq!(
        settings.get_string("moodify/testBackupKey").as_deref(),
        Some("present")
    );
    settings.clear_tree();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn secret_round_trip_unicode_and_empty() {
    let settings = test_settings("secrets");
    assert!(!secrets::is_available() || cfg!(windows));
    secrets::remove_secret(&settings, "test/secret");

    let secret = "refresh-token-AbC_123-xyz";
    secrets::write_secret(&settings, "test/secret", secret);
    let stored = settings.get_string("test/secret").expect("stored");
    assert!(!stored.is_empty());
    assert!(!stored.contains(secret));
    if cfg!(windows) {
        assert!(
            stored.starts_with("dpapi1:"),
            "windows must DPAPI-protect: {stored:.40}…"
        );
        assert!(secrets::is_available());
    }
    assert_eq!(secrets::read_secret(&settings, "test/secret"), secret);

    let unicode = "tökén-üñïçødé-🎵";
    secrets::write_secret(&settings, "test/secret", unicode);
    assert_eq!(secrets::read_secret(&settings, "test/secret"), unicode);

    secrets::write_secret(&settings, "test/secret", "");
    assert!(!settings.contains("test/secret"));
    assert_eq!(secrets::read_secret(&settings, "test/secret"), "");
    settings.clear_tree();
}

#[test]
fn legacy_plaintext_is_migrated() {
    let settings = test_settings("secrets-legacy");
    settings.set_string("test/secret", "legacy-plain");
    assert_eq!(
        secrets::read_secret(&settings, "test/secret"),
        "legacy-plain"
    );
    let stored = settings.get_string("test/secret").unwrap();
    assert_ne!(stored, "legacy-plain");
    assert!(!stored.contains("legacy-plain"));
    assert_eq!(
        secrets::read_secret(&settings, "test/secret"),
        "legacy-plain"
    );
    settings.clear_tree();
}

#[test]
fn undecodable_value_reads_empty() {
    let (value, ok) = secrets::unprotect("dpapi1:!!!not-base64!!!");
    assert!(value.is_empty());
    assert!(!ok);

    let garbage_b64 = moodify_storage::b64::encode_std(b"garbage");
    let (value, ok) = secrets::unprotect(&format!("dpapi1:{garbage_b64}"));
    if cfg!(windows) {
        assert!(value.is_empty());
        assert!(!ok);
    } else {
        assert!(!ok);
    }
}

#[test]
fn remove_secret_deletes() {
    let settings = test_settings("secrets-remove");
    secrets::write_secret(&settings, "test/secret", "x");
    assert!(settings.contains("test/secret"));
    secrets::remove_secret(&settings, "test/secret");
    assert!(!settings.contains("test/secret"));
    assert_eq!(secrets::read_secret(&settings, "test/secret"), "");
    settings.clear_tree();
}

#[test]
fn profile_defaults_and_persistence() {
    let dir = test_dir("profile");
    let path = dir.join("profile.json");
    {
        let profile = UserProfile::new(&path);
        assert_eq!(profile.display_name(), "You");
        assert!(profile.local_name().is_empty());
        assert!(profile.bio().is_empty());
        assert!(profile.avatar_path().is_empty());
        assert_eq!(profile.created_at(), 0);
    }
    {
        let mut profile = UserProfile::new(&path);
        profile.set_spotify_name("Sam Spotify");
        assert_eq!(profile.display_name(), "Sam Spotify");
        profile.set_display_name("  Sam  ");
        assert_eq!(profile.display_name(), "Sam");
        assert_eq!(profile.local_name(), "Sam");
        profile.set_bio("listens a lot");
        assert!(profile.created_at() > 0);
        profile.set_display_name("");
        assert_eq!(profile.display_name(), "Sam Spotify");
        profile.clear_spotify_name();
        assert_eq!(profile.display_name(), "You");
    }
    {
        let reloaded = UserProfile::new(&path);
        assert_eq!(reloaded.bio(), "listens a lot");
        assert_eq!(reloaded.display_name(), "You");
        assert!(reloaded.created_at() > 0);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn profile_avatar_round_trips_to_disk() {
    let dir = test_dir("profile-avatar");
    let path = dir.join("profile.json");
    {
        let mut profile = UserProfile::new(&path);
        profile.set_avatar_png(b"\x89PNG\r\n\x1a\nfake-png-bytes");
        assert!(!profile.avatar_path().is_empty());
        assert!(profile.avatar_bytes().is_some());
    }
    {
        let mut reloaded = UserProfile::new(&path);
        assert!(reloaded.avatar_bytes().is_some());
        reloaded.clear_avatar();
        assert!(reloaded.avatar_path().is_empty());
        assert!(reloaded.avatar_bytes().is_none());
    }
    let _ = std::fs::remove_dir_all(&dir);
}
