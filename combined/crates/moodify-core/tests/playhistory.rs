//! Port of tests/tst_playhistory.cpp (history + session JSON).

use moodify_core::{
    default_cover_key, load_play_history_file, load_playback_session_file, parse_play_history_json,
    parse_playback_session, save_play_history_file, save_playback_session_file,
    serialize_play_history_json, serialize_playback_session, PlaybackSession, Track, TrackSource,
};

fn make_track() -> Track {
    Track {
        source: TrackSource::Spotify,
        id: "sp-123".into(),
        title: "Song Title".into(),
        artist: "The Artist".into(),
        album: "The Album".into(),
        album_id: "alb-9".into(),
        year: 2021,
        genre: "Indie".into(),
        duration_sec: 213,
        artwork_url: "https://example.invalid/cover.jpg".into(),
        cover_key: "cover-key".into(),
        explicit_flag: true,
        local_file: "/cache/should-not-persist.mp3".into(),
        ..Default::default()
    }
}

#[test]
fn json_round_trip() {
    let history = vec![make_track()];
    let parsed = parse_play_history_json(&serialize_play_history_json(&history), 60);
    assert_eq!(parsed.len(), 1);
    let track = &parsed[0];
    assert_eq!(track.source, TrackSource::Spotify);
    assert_eq!(track.id, "sp-123");
    assert_eq!(track.title, "Song Title");
    assert_eq!(track.artist, "The Artist");
    assert_eq!(track.album, "The Album");
    assert_eq!(track.album_id, "alb-9");
    assert_eq!(track.year, 2021);
    assert_eq!(track.genre, "Indie");
    assert_eq!(track.duration_sec, 213);
    assert_eq!(track.artwork_url, "https://example.invalid/cover.jpg");
    assert_eq!(track.cover_key, "cover-key");
    assert!(track.explicit_flag);
    // Resolved cache paths are deliberately not persisted as history.
    assert!(track.local_file.is_empty());
}

#[test]
fn stream_url_local_file_survives_history() {
    let mut track = make_track();
    track.local_file = "https://stream.example.invalid/x.mp3".into();
    let parsed = parse_play_history_json(&serialize_play_history_json(&[track]), 60);
    assert_eq!(parsed[0].local_file, "https://stream.example.invalid/x.mp3");
}

#[test]
fn parse_skips_empty_titles() {
    let json = br#"[{"title":"One","artist":"A"},{"title":"  ","artist":"B"},{"artist":"no title field"},{"title":"Two","artist":"C"}]"#;
    let parsed = parse_play_history_json(json, 60);
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].title, "One");
    assert_eq!(parsed[1].title, "Two");
    assert_eq!(parsed[0].cover_key, default_cover_key(&parsed[0]));
    assert!(parsed[0].cover_key.starts_with("One"));
}

#[test]
fn parse_caps_at_max_items() {
    let many: Vec<Track> = (0..70)
        .map(|i| {
            let mut t = make_track();
            t.title = format!("Track {i}");
            t
        })
        .collect();
    let parsed = parse_play_history_json(&serialize_play_history_json(&many), 60);
    assert_eq!(parsed.len(), 60);
    assert_eq!(parsed[0].title, "Track 0");
}

#[test]
fn parse_malformed_input() {
    assert!(parse_play_history_json(b"", 60).is_empty());
    assert!(parse_play_history_json(b"not json", 60).is_empty());
    assert!(parse_play_history_json(br#"{"title":"x"}"#, 60).is_empty());
    assert!(parse_play_history_json(b"[]", 60).is_empty());
    assert!(parse_play_history_json(b"[42, null]", 60).is_empty());
}

#[test]
fn session_round_trip() {
    let mut local = make_track();
    local.title = "Local Song".into();
    local.local_file = "C:/music/local.mp3".into();
    let mut remote = make_track();
    remote.title = "Remote Song".into();
    remote.local_file.clear();

    let session = PlaybackSession {
        queue: vec![local, remote],
        current_index: 1,
        position_ms: 123456,
    };
    let parsed = parse_playback_session(&serialize_playback_session(&session)).expect("session");
    assert_eq!(parsed.queue.len(), 2);
    assert_eq!(parsed.current_index, 1);
    assert_eq!(parsed.position_ms, 123456);
    assert_eq!(parsed.queue[0].local_file, "C:/music/local.mp3");
    assert_eq!(parsed.queue[1].title, "Remote Song");
    assert_eq!(
        parsed.queue[1].artwork_url,
        "https://example.invalid/cover.jpg"
    );
}

#[test]
fn session_parse_remaps_index_past_skipped_entries() {
    let json = br#"{"currentIndex":2,"positionMs":500,"queue":[{"title":"One","artist":"A"},{"title":"","artist":"B"},{"title":"Two","artist":"C"}]}"#;
    let parsed = parse_playback_session(json).expect("session");
    assert_eq!(parsed.queue.len(), 2);
    assert_eq!(parsed.current_index, 1);
    assert_eq!(parsed.queue[parsed.current_index as usize].title, "Two");
    assert_eq!(parsed.position_ms, 500);
}

#[test]
fn session_parse_clamps_bad_state() {
    let bad_index = br#"{"currentIndex":99,"positionMs":-5,"queue":[{"title":"One"}]}"#;
    let parsed = parse_playback_session(bad_index).expect("session");
    assert_eq!(parsed.current_index, -1);
    assert_eq!(parsed.position_ms, 0);

    assert!(parse_playback_session(b"").is_none());
    assert!(parse_playback_session(b"not json").is_none());
    assert!(parse_playback_session(b"{}").is_none());
}

#[test]
fn session_file_round_trip() {
    let dir = std::env::temp_dir().join(format!("moodify-core-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("playback-session.json");

    let session = PlaybackSession {
        queue: vec![make_track()],
        current_index: 0,
        position_ms: 42000,
    };
    assert!(load_playback_session_file(&path).is_none());
    assert!(save_playback_session_file(&path, &session));
    let loaded = load_playback_session_file(&path).expect("loaded");
    assert_eq!(loaded.queue.len(), 1);
    assert_eq!(loaded.current_index, 0);
    assert_eq!(loaded.position_ms, 42000);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn file_round_trip() {
    let dir = std::env::temp_dir().join(format!("moodify-core-test-hist-{}", std::process::id()));
    let path = dir.join("nested").join("play-history.json");

    let mut loaded: Vec<Track> = Vec::new();
    assert!(!load_play_history_file(&path, &mut loaded, 60));
    assert!(loaded.is_empty());

    assert!(save_play_history_file(&path, &[make_track()]));
    assert!(load_play_history_file(&path, &mut loaded, 60));
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].title, "Song Title");
    let _ = std::fs::remove_dir_all(&dir);
}
