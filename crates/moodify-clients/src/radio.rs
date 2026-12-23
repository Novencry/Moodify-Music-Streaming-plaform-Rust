//! Pure radio-queue builders. Port of `src/player/RadioBuilder.*`:
//! taste filtering, candidate scoring against a seed, and greedy
//! selection with the same artist-diversity penalties autoplay uses.

use moodify_core::track::{ensure_display_data, simplified, Track};
use moodify_core::track_key;
use std::collections::{HashMap, HashSet};

#[derive(Clone, Debug, Default)]
pub struct RadioPreferences {
    pub hidden_track_keys: HashSet<String>,
    pub disliked_track_keys: HashSet<String>,
    pub banned_artist_keys: HashSet<String>,
    pub liked_track_keys: HashSet<String>,
    pub bonus_by_key: HashMap<String, i32>,
    pub offline_only: bool,
}

fn norm(text: &str) -> String {
    simplified(text).to_lowercase()
}

fn taste_eligible_inner(candidate: &Track, prefs: &RadioPreferences) -> bool {
    let key = track_key(candidate);
    if prefs.hidden_track_keys.contains(&key) || prefs.disliked_track_keys.contains(&key) {
        return false;
    }
    let artist = norm(&candidate.artist);
    artist.is_empty() || !prefs.banned_artist_keys.contains(&artist)
}

pub fn taste_eligible(candidate: &Track, prefs: &RadioPreferences) -> bool {
    taste_eligible_inner(candidate, prefs)
}

fn eligible(candidate: &Track, prefs: &RadioPreferences) -> bool {
    if candidate.title.trim().is_empty() {
        return false;
    }
    if !taste_eligible_inner(candidate, prefs) {
        return false;
    }
    if prefs.offline_only && candidate.local_file.is_empty() {
        return false;
    }
    if candidate.duration_sec > 0 && (candidate.duration_sec < 45 || candidate.duration_sec > 900) {
        return false;
    }
    true
}

struct ScoredCandidate {
    track: Track,
    score: i32,
    order: usize,
}

fn pick_greedy(
    pool: &mut Vec<ScoredCandidate>,
    result: &mut Vec<Track>,
    limit: usize,
    previous_artist: &str,
) {
    let mut artist_counts: HashMap<String, i32> = HashMap::new();
    let mut previous = previous_artist.to_string();
    while !pool.is_empty() && result.len() < limit {
        let mut best_index: Option<usize> = None;
        let mut best_score = -1_000_000i32;
        for (i, cand) in pool.iter().enumerate() {
            let mut adjusted = cand.score;
            let artist = norm(&cand.track.artist);
            if !artist.is_empty() && artist == previous {
                adjusted -= 30;
            }
            if artist_counts.get(&artist).copied().unwrap_or(0) >= 2 {
                adjusted -= 20;
            }
            if adjusted > best_score
                || (adjusted == best_score
                    && matches!(best_index, Some(bi) if cand.order < pool[bi].order))
            {
                best_score = adjusted;
                best_index = Some(i);
            }
        }
        let Some(index) = best_index else { break };
        let chosen = pool.remove(index);
        previous = norm(&chosen.track.artist);
        *artist_counts.entry(previous.clone()).or_insert(0) += 1;
        result.push(chosen.track);
    }
}

fn score_candidates(
    seed: &Track,
    candidates: &[Track],
    prefs: &RadioPreferences,
    exclude_keys: &HashSet<String>,
) -> Vec<ScoredCandidate> {
    let seed_artist = norm(&seed.artist);
    let seed_album = norm(&seed.album);
    let seed_genre = norm(&seed.genre);
    let mut pool = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for (rank, source) in candidates.iter().enumerate() {
        let mut candidate = source.clone();
        if candidate.title.trim().is_empty() {
            continue;
        }
        let key = track_key(&candidate);
        if seen.contains(&key) || exclude_keys.contains(&key) {
            continue;
        }
        seen.insert(key.clone());
        if !eligible(&candidate, prefs) {
            continue;
        }
        ensure_display_data(&mut candidate);

        let mut score = std::cmp::max(0, 15 - rank as i32);
        let candidate_artist = norm(&candidate.artist);
        if !seed_artist.is_empty() && !candidate_artist.is_empty() {
            if candidate_artist == seed_artist {
                score += 40;
            } else if candidate_artist.contains(&seed_artist)
                || seed_artist.contains(&candidate_artist)
            {
                score += 25;
            }
        }
        if !seed_album.is_empty() && norm(&candidate.album) == seed_album {
            score += 30;
        }
        if !seed_genre.is_empty() && norm(&candidate.genre) == seed_genre {
            score += 15;
        }
        if prefs.liked_track_keys.contains(&key) {
            score += 10;
        }
        score += prefs.bonus_by_key.get(&key).copied().unwrap_or(0);
        if (150..=300).contains(&candidate.duration_sec) {
            score += 12;
        } else if (120..=420).contains(&candidate.duration_sec) {
            score += 6;
        }
        pool.push(ScoredCandidate {
            track: candidate,
            score,
            order: rank,
        });
    }
    pool
}

pub fn build_track_radio(
    seed: &Track,
    candidates: &[Track],
    prefs: &RadioPreferences,
    limit: usize,
) -> Vec<Track> {
    let mut result = Vec::new();
    let mut exclude = HashSet::new();
    exclude.insert(track_key(seed));
    let mut pool = score_candidates(seed, candidates, prefs, &exclude);
    pick_greedy(&mut pool, &mut result, limit, &norm(&seed.artist));
    result
}

pub fn build_artist_radio(
    artist: &str,
    candidates: &[Track],
    prefs: &RadioPreferences,
    limit: usize,
) -> Vec<Track> {
    let seed = Track {
        artist: artist.to_string(),
        ..Default::default()
    };
    let mut result = Vec::new();
    let mut pool = score_candidates(&seed, candidates, prefs, &HashSet::new());
    pick_greedy(&mut pool, &mut result, limit, &norm(artist));
    result
}

pub fn build_album_radio(
    seed: &Track,
    candidates: &[Track],
    prefs: &RadioPreferences,
    limit: usize,
) -> Vec<Track> {
    let mut result: Vec<Track> = Vec::new();
    let seed_album = norm(&seed.album);
    let seed_artist = norm(&seed.artist);
    let mut seen: HashSet<String> = HashSet::new();
    for candidate in candidates {
        if result.len() >= limit {
            break;
        }
        if seed_album.is_empty() || norm(&candidate.album) != seed_album {
            continue;
        }
        if !seed_artist.is_empty()
            && !norm(&candidate.artist).is_empty()
            && norm(&candidate.artist) != seed_artist
        {
            continue;
        }
        if !eligible(candidate, prefs) {
            continue;
        }
        let key = track_key(candidate);
        if seen.contains(&key) {
            continue;
        }
        seen.insert(key);
        let mut track = candidate.clone();
        ensure_display_data(&mut track);
        result.push(track);
    }
    if result.len() < limit {
        let exclude = seen;
        let mut pool = score_candidates(seed, candidates, prefs, &exclude);
        let previous = if let Some(last) = result.last() {
            norm(&last.artist)
        } else {
            seed_artist.clone()
        };
        pick_greedy(&mut pool, &mut result, limit, &previous);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_track(title: &str, artist: &str, album: &str, duration_sec: i32) -> Track {
        Track {
            id: format!("yt-{title}"),
            title: title.into(),
            artist: artist.into(),
            album: album.into(),
            duration_sec,
            ..Default::default()
        }
    }

    fn contains_key(tracks: &[Track], key: &str) -> bool {
        tracks.iter().any(|t| track_key(t) == key)
    }

    #[test]
    fn track_radio_ranks_same_artist_first_and_excludes_seed() {
        let seed = make_track("Seed Song", "Nova Lane", "Neon Tide", 200);
        let candidates = vec![
            make_track("Other Hit", "Someone Else", "Elsewhere", 200),
            make_track("Deep Cut", "Nova Lane", "Neon Tide", 200),
            make_track("Seed Song", "Nova Lane", "Neon Tide", 200),
            make_track("Another Nova", "Nova Lane", "Glow", 200),
        ];
        let radio = build_track_radio(&seed, &candidates, &RadioPreferences::default(), 25);
        assert!(!radio.is_empty());
        assert_eq!(radio[0].title, "Deep Cut");
        assert!(!contains_key(&radio, &track_key(&seed)));
    }

    #[test]
    fn radio_respects_taste_preferences() {
        let seed = make_track("Seed", "Nova Lane", "", 200);
        let hidden = make_track("Hidden Gem", "Nova Lane", "", 200);
        let disliked = make_track("Disliked", "Nova Lane", "", 200);
        let banned = make_track("Banned Song", "Banned Band", "", 200);
        let mut local = make_track("Local One", "Nova Lane", "", 200);
        local.local_file = "C:/music/local.mp3".into();
        let candidates = vec![
            hidden.clone(),
            disliked.clone(),
            banned.clone(),
            local.clone(),
            make_track("Streamed", "Nova Lane", "", 200),
        ];
        let mut prefs = RadioPreferences::default();
        prefs.hidden_track_keys.insert(track_key(&hidden));
        prefs.disliked_track_keys.insert(track_key(&disliked));
        prefs.banned_artist_keys.insert("banned band".into());

        let radio = build_track_radio(&seed, &candidates, &prefs, 25);
        assert!(!contains_key(&radio, &track_key(&hidden)));
        assert!(!contains_key(&radio, &track_key(&disliked)));
        assert!(!contains_key(&radio, &track_key(&banned)));
        assert!(contains_key(&radio, &track_key(&local)));

        prefs.offline_only = true;
        let offline = build_track_radio(&seed, &candidates, &prefs, 25);
        assert_eq!(offline.len(), 1);
        assert_eq!(offline[0].title, "Local One");
    }

    #[test]
    fn artist_radio_and_album_radio() {
        let candidates = vec![
            make_track("Other", "Someone Else", "", 200),
            make_track("Nova One", "Nova Lane", "Glow", 200),
            make_track("Nova Two", "Nova Lane", "Glow", 200),
            make_track("Nova Three", "Nova Lane", "Glow", 200),
        ];
        let artist_radio =
            build_artist_radio("Nova Lane", &candidates, &RadioPreferences::default(), 25);
        assert_eq!(artist_radio.len(), 4);
        assert_eq!(artist_radio[0].artist, "Nova Lane");

        let seed = make_track("Seed", "Nova Lane", "Glow", 200);
        let album_radio = build_album_radio(&seed, &candidates, &RadioPreferences::default(), 25);
        // Album tracks first in candidate order, then similar fill.
        assert_eq!(album_radio.len(), 4);
        assert_eq!(album_radio[0].title, "Nova One");
        assert!(album_radio[..3].iter().all(|t| t.album == "Glow"));
        assert_eq!(album_radio[3].title, "Other");
    }

    #[test]
    fn eligibility_duration_window() {
        let seed = make_track("Seed", "Nova Lane", "", 200);
        let too_short = make_track("Short", "Nova Lane", "", 30);
        let too_long = make_track("Long", "Nova Lane", "", 1200);
        let unknown_len = make_track("UnknownLen", "Nova Lane", "", 0);
        let radio = build_track_radio(
            &seed,
            &[too_short, too_long, unknown_len],
            &RadioPreferences::default(),
            25,
        );
        assert_eq!(radio.len(), 1);
        assert_eq!(radio[0].title, "UnknownLen");
    }
}
