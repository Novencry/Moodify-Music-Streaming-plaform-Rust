//! Release Radar feed building. Port of `src/services/ReleaseRadar.*`:
//! candidates by followed (saved) artists, excluding albums the user
//! already saved, newest first year, then artist/title A–Z, capped.

use std::collections::HashSet;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReleaseCandidate {
    pub title: String,
    pub artist: String,
    pub artwork_url: String,
    pub year: i32,
}

/// `(artist, title)` pair identifying a saved album.
pub type SavedAlbumKey = (String, String);

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReleaseRadarItem {
    pub title: String,
    pub artist: String,
    pub artwork_url: String,
    pub year: i32,
}

fn norm(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

pub fn build_release_radar(
    followed_artists: &[String],
    saved_albums: &[SavedAlbumKey],
    candidates: &[ReleaseCandidate],
    limit: usize,
) -> Vec<ReleaseRadarItem> {
    let followed: HashSet<String> = followed_artists
        .iter()
        .map(|artist| norm(artist))
        .filter(|key| !key.is_empty())
        .collect();
    let saved: HashSet<String> = saved_albums
        .iter()
        .map(|(artist, title)| format!("{}|{}", norm(artist), norm(title)))
        .collect();

    let mut result: Vec<ReleaseRadarItem> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for candidate in candidates {
        if candidate.title.trim().is_empty() || candidate.artist.trim().is_empty() {
            continue;
        }
        if !followed.contains(&norm(&candidate.artist)) {
            continue;
        }
        let key = format!("{}|{}", norm(&candidate.artist), norm(&candidate.title));
        if saved.contains(&key) || !seen.insert(key) {
            continue;
        }
        result.push(ReleaseRadarItem {
            title: candidate.title.clone(),
            artist: candidate.artist.clone(),
            artwork_url: candidate.artwork_url.clone(),
            year: candidate.year,
        });
    }

    result.sort_by(|a, b| {
        b.year
            .cmp(&a.year)
            .then_with(|| a.artist.to_lowercase().cmp(&b.artist.to_lowercase()))
            .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
    });
    result.truncate(limit);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(title: &str, artist: &str, year: i32) -> ReleaseCandidate {
        ReleaseCandidate {
            title: title.into(),
            artist: artist.into(),
            year,
            ..Default::default()
        }
    }

    #[test]
    fn filters_to_followed_artists_newest_first() {
        let followed = vec!["Nova Lane".to_string(), "Echo Harbor".to_string()];
        let saved = vec![("Nova Lane".to_string(), "Already Saved".to_string())];
        let candidates = vec![
            candidate("Older", "Nova Lane", 2023),
            candidate("Newest", "Echo Harbor", 2025),
            candidate("Random", "Someone Else", 2026),
            candidate("Already Saved", "nova lane", 2025),
            candidate("Middle", "Nova Lane", 2024),
            candidate("Newest", "Echo Harbor", 2025), // duplicate
            candidate("", "Nova Lane", 2025),
        ];
        let radar = build_release_radar(&followed, &saved, &candidates, 12);
        let titles: Vec<&str> = radar.iter().map(|item| item.title.as_str()).collect();
        assert_eq!(titles, vec!["Newest", "Middle", "Older"]);
    }

    #[test]
    fn limit_and_empty_inputs() {
        assert!(build_release_radar(&[], &[], &[], 12).is_empty());
        let followed = vec!["A".to_string()];
        let candidates: Vec<ReleaseCandidate> = (0..20)
            .map(|i| candidate(&format!("T{i:02}"), "A", 2020))
            .collect();
        let radar = build_release_radar(&followed, &[], &candidates, 5);
        assert_eq!(radar.len(), 5);
        // Same year falls back to artist then title A–Z.
        assert_eq!(radar[0].title, "T00");
        assert_eq!(radar[4].title, "T04");
    }
}
