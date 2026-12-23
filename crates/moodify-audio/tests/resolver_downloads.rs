//! Spotify matcher store logic, failure policy, prefetch, and the
//! DownloadManager semantics from tst_downloads (against an in-memory
//! DownloadStore; the rusqlite implementation arrives in Phase 2).

use moodify_audio::downloads::{DownloadManager, DownloadRecord, DownloadStore};
use moodify_audio::resolver::{
    duration_fits, is_spotify_track_id, lookup_match, parse_spotify_page, spotify_search_query,
    with_match, without_match, FailureDecision, FailurePolicy, PrefetchHandle, SpotifyMatch,
    SpotifyMatcher, MAX_REJECTED_IDS,
};
use moodify_audio::ytdlp::YtSearchCandidate;
use moodify_core::{track_key, Track, TrackSource};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

#[test]
fn spotify_page_parsing() {
    let html = br#"<html><head><title>Barbie Girl by Aqua | Spotify</title>
<meta property="og:title" content="Barbie Girl">
<meta property="og:description" content="Barbie Girl &middot; Aqua &middot; 1997 &middot; song">
<meta name="music:duration" content="195"></head></html>"#;
    // note: &middot; is not decoded by the C++ entity decoder (only numeric
    // and quot/lt/gt/amp), so description splitting sees the raw entity;
    // use a numeric entity page for the strict assertions below instead.
    let meta = parse_spotify_page(html);
    assert_eq!(meta.title, "Barbie Girl");
    assert_eq!(meta.duration_sec, 195);

    let html2 = "<meta property=\"og:title\" content=\"Song &amp; More\">\
<meta property=\"og:description\" content=\"Song &amp; More &#183; The Artist &#183; 2020 &#183; song\">\
<meta name=\"music:duration\" content=\"61\">";
    let meta2 = parse_spotify_page(html2.as_bytes());
    assert_eq!(meta2.title, "Song & More");
    assert_eq!(meta2.artist, "The Artist");
    assert_eq!(meta2.duration_sec, 61);
    assert_eq!(
        spotify_search_query(&meta2),
        "The Artist - Song & More audio"
    );

    assert!(is_spotify_track_id("37i9dQZF1DXcBWIGoYBM5M"));
    assert!(!is_spotify_track_id("short"));
    assert!(!is_spotify_track_id("37i9dQZF1DXcBWIGoYBM5!"));
}

#[test]
fn match_store_lookup_purge_and_reject_cap() {
    let mut store = Map::new();
    let m = SpotifyMatch {
        video_id: "vid1".into(),
        title: "Title".into(),
        duration_sec: 210,
    };
    store = with_match(store, "sp1", &m);
    let (found, mismatched) = lookup_match(&store, "sp1", 210);
    assert_eq!(found, Some(m.clone()));
    assert!(!mismatched);

    // Duration mismatch: reported for purge, and cached_match purges it.
    let (found, mismatched) = lookup_match(&store, "sp1", 600);
    assert_eq!(found, None);
    assert!(mismatched);
    assert!(duration_fits(210, 210));
    assert!(!duration_fits(420, 210));

    // Rejection accumulates capped at 5, preserving order (oldest dropped).
    let mut store = with_match(store, "sp1", &m);
    for i in 2..=8 {
        store = with_match(
            store,
            "sp1",
            &SpotifyMatch {
                video_id: format!("vid{i}"),
                title: "T".into(),
                duration_sec: 210,
            },
        );
        store = without_match(store, "sp1", true);
        store = with_match(
            store,
            "sp1",
            &SpotifyMatch {
                video_id: format!("next{i}"),
                title: "T".into(),
                duration_sec: 210,
            },
        );
    }
    let rejected = moodify_audio::resolver::rejected_ids_in(&store, "sp1");
    assert!(rejected.len() <= MAX_REJECTED_IDS);
    assert!(rejected.contains(&"vid1".to_string()) || rejected.len() == MAX_REJECTED_IDS);
}

#[test]
fn matcher_file_roundtrip_reject_and_forget() {
    let dir = std::env::temp_dir().join(format!("moodify-matcher-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let matcher = SpotifyMatcher::new(dir.join("spotify-matches.json"));
    assert_eq!(matcher.cached_match("sp1", 210), None);
    matcher.remember_match(
        "sp1",
        &SpotifyMatch {
            video_id: "vid1".into(),
            title: "Title".into(),
            duration_sec: 210,
        },
    );
    assert_eq!(
        matcher.cached_match("sp1", 210).map(|m| m.video_id),
        Some("vid1".to_string())
    );
    // Mismatched expected length purges the entry into the rejected list.
    assert_eq!(matcher.cached_match("sp1", 900), None);
    assert_eq!(matcher.rejected_ids("sp1"), vec!["vid1".to_string()]);
    let forgotten = matcher.reject_match("sp1");
    assert_eq!(forgotten, "");
    matcher.forget_match("sp1");
    assert_eq!(matcher.rejected_ids("sp1"), vec!["vid1".to_string()]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn without_rejected_filters_candidates() {
    let cands = vec![
        YtSearchCandidate::new("bad", 200.0),
        YtSearchCandidate::new("good", 205.0),
    ];
    let kept = moodify_audio::resolver::without_rejected(&cands, &["bad".to_string()]);
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].video_id, "good");
}

#[test]
fn failure_policy_skip_and_stop_rules() {
    let mut policy = FailurePolicy::new();
    // Paused: retry load, never fake playback.
    assert_eq!(
        policy.on_failure(false, false, true),
        FailureDecision::RetryLoad
    );
    policy.on_success();
    assert_eq!(policy.consecutive(), 0);
    // Playing: skip failures 1..4 while an upcoming track exists.
    for expected in 1..5 {
        assert_eq!(
            policy.on_failure(true, false, true),
            FailureDecision::SkipNext,
            "failure #{expected} should skip"
        );
    }
    // 5th consecutive failure stops.
    assert_eq!(policy.on_failure(true, false, true), FailureDecision::Stop);
    // Repeat-one never loops a broken track: stop immediately.
    let mut one = FailurePolicy::new();
    assert_eq!(one.on_failure(true, true, true), FailureDecision::Stop);
    // End of queue: stop.
    let mut tail = FailurePolicy::new();
    assert_eq!(tail.on_failure(true, false, false), FailureDecision::Stop);
}

#[test]
fn prefetch_downloads_exactly_the_upcoming_tracks() {
    use moodify_core::PlaybackQueue;
    let mut q = PlaybackQueue::new();
    *q.queue_mut() = (0..6)
        .map(|i| Track::new(format!("t{i}"), format!("A{i}")))
        .collect();
    q.set_current_index(1);
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let seen2 = seen.clone();
    let handle: PrefetchHandle =
        moodify_audio::resolver::prefetch_upcoming(&q, false, false, 3, move |track: &Track| {
            seen2.lock().unwrap().push(track.title.clone());
            Ok(PathBuf::from(format!("/cache/{}.m4a", track.title)))
        });
    let results = handle.join();
    assert_eq!(results.len(), 3);
    let mut downloaded = seen.lock().unwrap().clone();
    downloaded.sort();
    assert_eq!(
        downloaded,
        vec!["t2".to_string(), "t3".to_string(), "t4".to_string()]
    );
}

// --- DownloadManager (tst_downloads) ---------------------------------------

#[derive(Default)]
struct MemoryStore {
    records: HashMap<String, DownloadRecord>,
}

impl DownloadStore for MemoryStore {
    fn record_download(&mut self, track: &Track, local_file: &str, playlist_id: i32) -> bool {
        // Match the C++ upsert: latest localFile wins.
        let mut stored = track.clone();
        stored.local_file = local_file.to_string();
        self.records.insert(
            track_key(&stored),
            DownloadRecord {
                track: stored,
                playlist_id,
            },
        );
        true
    }
    fn is_downloaded(&self, track: &Track) -> bool {
        self.records.contains_key(&track_key(track))
    }
    fn downloads(&self) -> Vec<DownloadRecord> {
        let mut v: Vec<DownloadRecord> = self.records.values().cloned().collect();
        v.sort_by_key(|r| r.track.title.clone());
        v
    }
    fn remove_download(&mut self, track: &Track) -> bool {
        self.records.remove(&track_key(track)).is_some()
    }
    fn remove_downloads_for_playlist(&mut self, playlist_id: i32) -> usize {
        let before = self.records.len();
        self.records.retain(|_, r| r.playlist_id != playlist_id);
        before - self.records.len()
    }
    fn downloaded_keys(&self) -> HashSet<String> {
        self.records.keys().cloned().collect()
    }
}

fn make_track(title: &str, artist: &str, local_file: &str) -> Track {
    Track {
        source: TrackSource::YouTube,
        id: format!("yt-{title}"),
        title: title.into(),
        artist: artist.into(),
        album: "Album".into(),
        duration_sec: 180,
        local_file: local_file.into(),
        ..Default::default()
    }
}

fn write_temp_audio(dir: &Path, name: &str) -> String {
    let path = dir.join(name);
    std::fs::write(&path, "fake-audio-bytes").unwrap();
    path.to_string_lossy().into_owned()
}

fn test_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("moodify-dl-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn manager(dir: &Path) -> DownloadManager<MemoryStore> {
    let resolver = moodify_audio::resolver::Resolver {
        cache_dir: dir.join("cache"),
        ..Default::default()
    };
    DownloadManager::new(MemoryStore::default(), resolver)
}

#[test]
fn local_files_record_synchronously() {
    let dir = test_dir("local");
    let mut mgr = manager(&dir);
    let one = make_track("One", "A", &write_temp_audio(&dir, "one.mp3"));
    let two = make_track("Two", "B", &write_temp_audio(&dir, "two.mp3"));
    mgr.download_tracks(&[one.clone(), two.clone()], 7);
    assert_eq!(mgr.pending_count(), 0);
    assert!(mgr.store().is_downloaded(&one));
    assert!(mgr.store().is_downloaded(&two));
    assert_eq!(mgr.store().downloads().len(), 2);
    assert!(mgr.store().downloads().iter().any(|r| r.playlist_id == 7));
    assert!(mgr.changed_count() >= 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn remove_downloads_deletes_records_but_not_foreign_files() {
    let dir = test_dir("remove");
    let mut mgr = manager(&dir);
    let path = write_temp_audio(&dir, "keep.mp3");
    let track = make_track("Keep", "A", &path);
    mgr.download_track(&track, 3);
    assert!(mgr.store().is_downloaded(&track));
    assert_eq!(mgr.remove_downloads(std::slice::from_ref(&track)), 1);
    assert!(!mgr.store().is_downloaded(&track));
    // The file lives outside the cache dir: removal must not delete it.
    assert!(Path::new(&path).exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn remove_by_playlist_and_all() {
    let dir = test_dir("playlist");
    let mut mgr = manager(&dir);
    mgr.download_track(
        &make_track("P1", "A", &write_temp_audio(&dir, "p1.mp3")),
        11,
    );
    mgr.download_track(
        &make_track("P2", "A", &write_temp_audio(&dir, "p2.mp3")),
        11,
    );
    mgr.download_track(
        &make_track("Free", "B", &write_temp_audio(&dir, "f.mp3")),
        0,
    );
    assert_eq!(mgr.store().downloads().len(), 3);
    assert_eq!(mgr.store_mut().remove_downloads_for_playlist(11), 2);
    assert_eq!(mgr.store().downloads().len(), 1);
    assert!(mgr.remove_all_downloads());
    assert!(mgr.store().downloads().is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn record_download_upserts() {
    let dir = test_dir("upsert");
    let mut mgr = manager(&dir);
    let track = make_track("Song", "Artist", "");
    assert!(mgr
        .store_mut()
        .record_download(&track, "/cache/song.opus", 0));
    assert!(mgr
        .store_mut()
        .record_download(&track, "/cache/song2.opus", 0));
    assert_eq!(mgr.store().downloads().len(), 1);
    assert_eq!(
        mgr.store().downloads()[0].track.local_file,
        "/cache/song2.opus"
    );
    assert!(mgr.store().downloaded_keys().contains(&track_key(&track)));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn empty_title_download_is_ignored() {
    let dir = test_dir("empty");
    let mut mgr = manager(&dir);
    let mut track = make_track("Song", "Artist", "");
    track.title = "   ".into();
    mgr.download_track(&track, 0);
    assert_eq!(mgr.pending_count(), 0);
    assert_eq!(mgr.progress().1, 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[allow(dead_code)]
fn _unused_value(v: &Value) -> bool {
    v.is_null()
}
