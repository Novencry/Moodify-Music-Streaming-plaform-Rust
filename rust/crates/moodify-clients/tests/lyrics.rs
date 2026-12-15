//! Port of tests/tst_lyrics.cpp matcher + parser cases, plus the
//! parallel-race semantics with stub providers (the C++ race tests use
//! fake network replies with deterministic delays).

use async_trait::async_trait;
use moodify_clients::lyrics::{
    clean_artist_for_lyrics, clean_title_for_lyrics, detect_format, is_plausible_match,
    match_score, parse_vtt_to_lrc, parse_youlyplus_lyrics, race_lyrics, split_combined_title,
    LyricsFormat, LyricsHit, LyricsProvider, LyricsQuery,
};
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

#[test]
fn exact_match_scores_high() {
    assert!(is_plausible_match(
        "Adele", "Hello", "Adele", "Hello", 295, 295, true
    ));
    assert!(match_score("Adele", "Hello", "Adele", "Hello", 295, 295, true) > 80);
}

#[test]
fn same_title_different_artist_rejected() {
    assert!(!is_plausible_match(
        "Adele",
        "Hello",
        "Lionel Richie",
        "Hello",
        295,
        295,
        true
    ));
}

#[test]
fn synced_bonus_cannot_outweigh_correct_song() {
    let wrong = match_score("Adele", "Hello", "Lionel Richie", "Hello", 295, 295, true);
    let correct = match_score("Adele", "Hello", "Adele", "Hello", 295, 295, false);
    assert!(
        correct > wrong,
        "correct {correct} must beat wrong synced {wrong}"
    );
}

#[test]
fn wrong_title_rejected() {
    assert!(!is_plausible_match(
        "Adele", "Hello", "Adele", "Goodbye", 295, 295, true
    ));
}

#[test]
fn noise_suffixes_still_match() {
    assert!(is_plausible_match(
        "Adele",
        "Hello",
        "Adele",
        "Hello (Official Music Video)",
        295,
        300,
        false
    ));
    assert_eq!(
        clean_title_for_lyrics("Hello (Official Music Video)"),
        "Hello"
    );
}

#[test]
fn diacritics_and_case_match() {
    assert!(is_plausible_match(
        "Beyonce", "Halo", "Beyoncé", "HALO", 261, 262, false
    ));
}

#[test]
fn featuring_stripped() {
    assert!(is_plausible_match(
        "Artist",
        "Song (feat. Guest)",
        "Artist feat. Guest",
        "Song",
        200,
        201,
        false
    ));
    assert_eq!(clean_title_for_lyrics("Song (feat. Guest)"), "Song");
}

#[test]
fn unknown_candidate_artist_matches_on_title() {
    assert!(is_plausible_match(
        "Adele", "Hello", "", "Hello", 295, 295, true
    ));
}

#[test]
fn live_duration_drift_still_matches() {
    assert!(is_plausible_match(
        "Adele", "Hello", "Adele", "Hello", 295, 385, true
    ));
}

#[test]
fn empty_title_never_matches() {
    assert!(!is_plausible_match(
        "Adele", "Hello", "Adele", "", 295, 295, true
    ));
}

#[test]
fn cleaning_helpers() {
    assert_eq!(clean_artist_for_lyrics("Adele - Topic".into()), "Adele");
    assert_eq!(clean_artist_for_lyrics("AdeleVEVO".into()), "Adele");
    assert_eq!(clean_artist_for_lyrics("Adele, Guest".into()), "Adele");
    let mut artist = String::new();
    let mut title = "Nova Lane - Electric Blue".to_string();
    split_combined_title(&mut artist, &mut title);
    assert_eq!(artist, "Nova Lane");
    assert_eq!(title, "Electric Blue");
    assert_eq!(detect_format("[00:01.00]hi"), LyricsFormat::Lrc);
    assert_eq!(
        detect_format("<tt xmlns=\"http://www.w3.org/ns/ttml\"><body><p>hi</p>"),
        LyricsFormat::Ttml
    );
    assert_eq!(detect_format("plain words"), LyricsFormat::Plain);
}

#[test]
fn youlyplus_word_timed_becomes_enhanced_lrc() {
    let json = br#"{"type":"Word","lyrics":[{"time":1000,"text":"ignored","syllabus":[{"time":1000,"text":"Hel"},{"time":1400,"text":"lo"}]},{"time":3000,"text":"Second line"}]}"#;
    let out = parse_youlyplus_lyrics(json);
    assert_eq!(
        out,
        "[00:01.000]<00:01.000>Hel<00:01.400>lo\n[00:03.000]Second line"
    );
}

#[test]
fn youlyplus_line_timed_and_plain() {
    let timed = br#"{"lyrics":[{"time":1500,"text":"Line one"},{"text":"no time"}]}"#;
    assert_eq!(parse_youlyplus_lyrics(timed), "[00:01.500]Line one");
    let plain = br#"{"lyrics":[{"text":"  words  "},{"text":""},{"text":"more"}]}"#;
    assert_eq!(parse_youlyplus_lyrics(plain), "words\nmore");
    assert_eq!(parse_youlyplus_lyrics(b"not json"), "");
    assert_eq!(parse_youlyplus_lyrics(br#"{"lyrics":[]}"#), "");
}

#[test]
fn vtt_rolling_cues_become_lrc() {
    let vtt = "WEBVTT\n\n00:00:01.000 --> 00:00:03.000\nHello\n\n00:00:03.500 --> 00:00:05.500\nHello <b>brave</b> new\n\n00:00:06.000 --> 00:00:08.000\nHello brave new world\n";
    let out = parse_vtt_to_lrc(vtt.as_bytes());
    assert_eq!(out, "[00:01.00]Hello\n[00:03.50]brave new\n[00:06.00]world");
}

struct StubProvider {
    id: &'static str,
    hit: Option<LyricsHit>,
    delay_ms: u64,
}

#[async_trait]
impl LyricsProvider for StubProvider {
    fn id(&self) -> &str {
        self.id
    }
    async fn fetch(&self, _query: &LyricsQuery) -> Option<LyricsHit> {
        if self.delay_ms > 0 {
            tokio::time::sleep(Duration::from_millis(self.delay_ms)).await;
        }
        self.hit.clone()
    }
}

fn hit(text: &str, synced: bool, provider: &str) -> Option<LyricsHit> {
    Some(LyricsHit {
        text: text.into(),
        format: if synced {
            LyricsFormat::Lrc
        } else {
            LyricsFormat::Plain
        },
        provider: provider.into(),
        synced,
    })
}

#[tokio::test]
async fn parallel_synced_beats_plain() {
    let providers: Vec<Arc<dyn LyricsProvider>> = vec![
        Arc::new(StubProvider {
            id: "lrclib",
            hit: hit("plain words", false, "LRCLIB"),
            delay_ms: 80,
        }),
        Arc::new(StubProvider {
            id: "simpmusic",
            hit: hit("[00:01.00]synced words", true, "SimpMusic"),
            delay_ms: 5,
        }),
    ];
    let enabled: HashSet<String> = ["lrclib".into(), "simpmusic".into()].into_iter().collect();
    let won = race_lyrics(
        providers,
        LyricsQuery {
            artist: "ParallelRaceArtist1".into(),
            title: "ParallelRaceSong1".into(),
            ..Default::default()
        },
        &enabled,
    )
    .await
    .expect("a hit");
    assert_eq!(won.provider, "SimpMusic");
    assert_eq!(won.format, LyricsFormat::Lrc);
}

#[tokio::test]
async fn parallel_plain_fallback_after_all_settle() {
    let providers: Vec<Arc<dyn LyricsProvider>> = vec![
        Arc::new(StubProvider {
            id: "lrclib",
            hit: hit("plain words", false, "LRCLIB"),
            delay_ms: 20,
        }),
        Arc::new(StubProvider {
            id: "simpmusic",
            hit: None,
            delay_ms: 5,
        }),
    ];
    let enabled: HashSet<String> = ["lrclib".into(), "simpmusic".into()].into_iter().collect();
    let won = race_lyrics(providers, LyricsQuery::default(), &enabled)
        .await
        .expect("plain fallback");
    assert_eq!(won.provider, "LRCLIB");
    assert!(!won.synced);
}

#[tokio::test]
async fn race_disabled_providers_skipped_and_none_when_all_miss() {
    let providers: Vec<Arc<dyn LyricsProvider>> = vec![Arc::new(StubProvider {
        id: "lrclib",
        hit: hit("plain", false, "LRCLIB"),
        delay_ms: 0,
    })];
    let enabled: HashSet<String> = ["simpmusic".into()].into_iter().collect();
    assert!(race_lyrics(providers, LyricsQuery::default(), &enabled)
        .await
        .is_none());
}
