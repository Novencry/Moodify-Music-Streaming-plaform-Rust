//! Port of tests/tst_listeningstats.cpp semantics.

use moodify_core::Track;
use moodify_storage::ListeningStats;

fn make_track(title: &str, artist: &str) -> Track {
    Track {
        title: title.into(),
        artist: artist.into(),
        duration_sec: 200,
        ..Default::default()
    }
}

fn stats(tag: &str) -> (ListeningStats, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("moodify-stats-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("listening-stats.db");
    (ListeningStats::open(&path), dir)
}

fn play(stats: &ListeningStats, track: &Track, fraction: f64, completed: bool) {
    stats.record_start(track);
    stats.finalize_current(completed, fraction);
}

#[test]
fn qualified_plays_and_scoring() {
    let (stats, dir) = stats("qualified");
    let song = make_track("Song", "Artist");
    // Three qualified plays (completed).
    for _ in 0..3 {
        play(&stats, &song, 1.0, true);
    }
    // One skipped play (<50% not completed).
    play(&stats, &song, 0.1, false);
    // One short listen (35 s of 200 = 0.175, not skipped? fraction<0.5 and
    // not completed => skipped flag set, but listened 35s qualifies by >=30s).
    play(&stats, &song, 0.175, false);

    let top = stats.top_tracks(10, 0);
    assert_eq!(top.len(), 1);
    assert_eq!(top[0].track.title, "Song");
    // Qualified: 3 completed + 1 with 35s listened = 4. The 0.1-fraction
    // play listened 20s and was skipped => not qualified.
    assert_eq!(top[0].plays, 4);
    assert!(top[0].listened_sec >= 3 * 200);
    assert_eq!(top[0].track.play_count, 4);

    let artists = stats.top_artists(10, 0);
    assert_eq!(artists.len(), 1);
    assert_eq!(artists[0].name, "Artist");
    assert_eq!(artists[0].plays, 4);

    assert_eq!(stats.total_plays(0), 5);
    assert!(stats.total_listened_sec(0) >= 600);

    // Scoring: plays=5 -> min(12, 10)=10; skips=2 (0.1 frac + 0.175 frac
    // both finalized skipped) -> skips*5=10 < plays*3=15, no -15 penalty.
    let bonus = stats.scoring_bonus(&song);
    assert_eq!(bonus, 10, "bonus {bonus}");

    // Batched agrees.
    let batched = stats.scoring_bonuses(&[song.clone(), make_track("Other", "Someone")]);
    assert_eq!(batched[0], bonus);
    assert_eq!(batched[1], 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn record_start_dedupes_current_and_finalize_rules() {
    let (stats, dir) = stats("dedupe");
    let song = make_track("Song", "Artist");
    stats.record_start(&song);
    stats.record_start(&song); // same current key: no second row
    assert_eq!(stats.total_plays(0), 1);
    // In-progress row is not qualified (near-zero listened, excluded by id).
    assert!(stats.top_tracks(10, 0).is_empty());
    // finalize at 95% counts completed even without natural completion.
    stats.finalize_current(false, 0.95);
    let top = stats.top_tracks(10, 0);
    assert_eq!(top.len(), 1);
    assert_eq!(top[0].plays, 1);
    assert_eq!(top[0].listened_sec, 190);
    // New start after finalize inserts a fresh row.
    stats.record_start(&song);
    assert_eq!(stats.total_plays(0), 2);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn skip_heavy_artist_penalty() {
    let (stats, dir) = stats("penalty");
    let song = make_track("Song", "Artist");
    // 4 completed plays then many skips of the same track.
    for _ in 0..4 {
        play(&stats, &song, 1.0, true);
    }
    for _ in 0..6 {
        play(&stats, &make_track("Skippy", "Artist"), 0.05, false);
    }
    // Track bonus for Song: plays=4 -> 8; skips 0. Artist penalty:
    // artistPlays=10, skips=6 -> 60 >= 70? 6*10=60 < 7*10=70 => no penalty.
    // Add more skips to cross 70%: total artist plays needs skips*10 >= plays*7.
    for _ in 0..10 {
        play(&stats, &make_track("Skippy", "Artist"), 0.05, false);
    }
    let bonus = stats.scoring_bonus(&song);
    assert_eq!(bonus, 8 - 10, "artist penalty applies: {bonus}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn since_window_filters_old_plays() {
    let (stats, dir) = stats("window");
    let song = make_track("Song", "Artist");
    play(&stats, &song, 1.0, true);
    // since = far future: nothing qualifies.
    assert!(stats.top_tracks(10, 9_999_999_999).is_empty());
    assert_eq!(stats.total_plays(9_999_999_999), 0);
    let _ = std::fs::remove_dir_all(&dir);
}
