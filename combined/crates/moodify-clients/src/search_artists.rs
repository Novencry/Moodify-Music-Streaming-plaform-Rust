//! Search-page artist derivation. Port of `src/pages/SearchArtists.h`:
//! catalog tracks (Spotify/Deezer/Jamendo) carry trusted artist
//! metadata; YouTube tracks carry an uploader channel, which only
//! becomes an artist when it is an auto-generated artist channel
//! ("X - Topic", "XVEVO", "X Official"), matches a catalog artist, or
//! is a self-titled "<channel> - <song>" upload.

use moodify_core::Track;
use std::collections::{HashMap, HashSet};
use unicode_normalization::UnicodeNormalization;

#[derive(Clone, Debug, Default)]
pub struct SearchArtist {
    pub name: String,
    pub tracks: Vec<Track>,
}

/// Folds case, diacritics and punctuation so "Beyonce", "BEYONCÉ" and
/// "Taylor Swift" / "TaylorSwift" compare equal.
pub fn artist_dedup_key(name: &str) -> String {
    name.nfkd()
        .filter(|ch| ch.is_alphanumeric())
        .flat_map(|ch| ch.to_lowercase())
        .collect()
}

fn simplified(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn strip_suffix_ci(name: &str, suffix_lower: &str) -> Option<String> {
    let lower = name.to_lowercase();
    if !lower.ends_with(suffix_lower) {
        return None;
    }
    let cut = name.len() - suffix_lower.len();
    let head = name[..cut].trim_end().to_string();
    if head.is_empty() {
        return None;
    }
    Some(head)
}

fn strip_topic_tail(name: &str) -> Option<String> {
    let stripped = strip_suffix_ci(name, "topic")?;
    // Optional separator before "topic": "-", "–", "—" or "|".
    let stripped = stripped
        .trim_end()
        .trim_end_matches(['-', '\u{2013}', '\u{2014}', '|'])
        .trim()
        .to_string();
    (!stripped.is_empty()).then_some(stripped)
}

fn strip_vevo_tail(name: &str) -> Option<String> {
    strip_suffix_ci(name, "vevo")
}

fn strip_official_tail(name: &str) -> Option<String> {
    let lower = name.to_lowercase();
    for suffix in [
        "official artist channel",
        "official youtube channel",
        "official youtube",
        "official channel",
        "official page",
        "official music",
        "official artist",
        "official",
    ] {
        if let Some(mut head) =
            strip_suffix_ci(&lower, suffix).map(|_| name[..name.len() - suffix.len()].to_string())
        {
            head = head
                .trim_end()
                .trim_end_matches(['-', '\u{2013}', '\u{2014}', '|'])
                .trim()
                .to_string();
            if !head.is_empty() {
                // The regex requires a word boundary before "official":
                // start, whitespace, or a separator must precede it.
                let before = &name[..name.len() - suffix.len()];
                let boundary_ok = before.is_empty()
                    || before.ends_with(|c: char| c.is_whitespace())
                    || before.ends_with(['-', '\u{2013}', '\u{2014}', '|']);
                if boundary_ok {
                    return Some(head);
                }
            }
        }
    }
    None
}

fn strip_collab(name: &str) -> String {
    let lower = name.to_lowercase();
    let bytes = lower.as_bytes();
    let mut i = 0;
    while i + 3 < bytes.len() {
        if bytes[i] == b' ' {
            if lower[i..].starts_with(" featuring ") {
                return name[..i].trim().to_string();
            }
            if lower[i..].starts_with(" feat") {
                let after = &lower[i + 5..];
                let rest = after.strip_prefix('.').unwrap_or(after);
                if rest.starts_with(' ') {
                    return name[..i].trim().to_string();
                }
            }
            if lower[i..].starts_with(" ft") {
                let after = &lower[i + 3..];
                let rest = after.strip_prefix('.').unwrap_or(after);
                if rest.starts_with(' ') || rest.is_empty() {
                    return name[..i].trim().to_string();
                }
            }
        }
        i += 1;
    }
    name.to_string()
}

const NOT_ARTIST_WORDS: [&str; 27] = [
    "lyrics",
    "lyrical",
    "karaoke",
    "nightcore",
    "playlists",
    "playlist",
    "records",
    "recordings",
    "entertainment",
    "publishing",
    "channel",
    "network",
    "productions",
    "youtube",
    "tiktok",
    "soundtracks",
    "soundtrack",
    "covers",
    "cover",
    "remixes",
    "hits",
    "music",
    "vevo",
    "topic",
    "official",
    "songs",
    "song",
];

const NOT_ARTIST_EXACT: [&str; 17] = [
    "vevo",
    "topic",
    "official",
    "music",
    "songs",
    "song",
    "audio",
    "video",
    "videos",
    "mix",
    "radio",
    "unknown artist",
    "various artists",
    "music group",
    "music publishing",
    "youtube",
    "tiktok",
];

const LABEL_PREFIXES: [&str; 29] = [
    "sony music",
    "universal music",
    "warner music",
    "emi music",
    "bmg music",
    "atlantic music",
    "columbia music",
    "interscope music",
    "capitol music",
    "def jam music",
    "monstercat",
    "nocopyrightsounds",
    "ncs",
    "trap nation",
    "mrsuicidesheep",
    "t-series",
    "tseries",
    "hybe labels",
    "smtown",
    "the orchard",
    "proximity",
    "ultra music",
    "spinnin' records",
    "zee music",
    "saregama",
    "tips official",
    "tips music",
    "jyp entertainment",
    "cj e&m",
];

fn is_not_an_artist(name: &str) -> bool {
    let lower = name.to_lowercase();
    if NOT_ARTIST_EXACT.contains(&lower.as_str()) {
        return true;
    }
    for label in LABEL_PREFIXES {
        if let Some(rest) = lower.strip_prefix(label) {
            if rest.is_empty() || !rest.starts_with(|c: char| c.is_alphanumeric()) {
                return true;
            }
        }
    }
    let padded = format!(" {lower} ");
    let words: Vec<&str> = lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect();
    if words.iter().any(|word| NOT_ARTIST_WORDS.contains(word)) {
        // "music" alone as a word only rejects in phrases; the C++
        // regex lists plain \bmusic\b only inside the aggregator
        // alternatives (music group/publishing), handled above and by
        // the padded phrase checks below.
        let bad_words: Vec<&str> = words
            .iter()
            .copied()
            .filter(|word| NOT_ARTIST_WORDS.contains(word) && *word != "music")
            .collect();
        if !bad_words.is_empty() {
            // Single-word names made only of a bad word are covered by
            // the exact set; multi-word bad-word hits reject too, as
            // the C++ \b(...)\b alternation matches anywhere.
            return true;
        }
    }
    for phrase in [
        " music group",
        " music publishing",
        " various artists ",
        " unknown artist ",
    ] {
        if padded.contains(phrase) {
            return true;
        }
    }
    // \btv$ — trailing standalone "TV" (the word check above already
    // catches "tv" as a token; kept for parity of intent).
    lower.ends_with(" tv")
}

/// Cleans a raw artist/channel string into a displayable artist name.
/// Returns `None` when the value is not an artist. The returned
/// marker is true when an auto-generated artist-channel marker
/// ("- Topic", "VEVO", "Official …") was stripped.
pub fn clean_artist_name(raw: &str) -> Option<(String, bool)> {
    let mut name = simplified(raw);
    if name.is_empty() {
        return None;
    }
    let mut marked = false;
    loop {
        let mut changed = false;
        for strip in [strip_topic_tail, strip_vevo_tail, strip_official_tail] {
            if let Some(stripped) = strip(&name) {
                name = simplified(&stripped);
                marked = true;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    name = strip_collab(&name);
    // Primary artist of a ", " / ";" list ("Tyler, The Creator" stays whole).
    let chars: Vec<char> = name.chars().collect();
    let mut byte_index = 0usize;
    for ch in &chars {
        if *ch == ';' {
            name.truncate(byte_index);
            break;
        }
        if *ch == ',' {
            let rest: String = chars[byte_index + 1..].iter().collect();
            if !rest.trim_start().to_lowercase().starts_with("the ") {
                name.truncate(byte_index);
                break;
            }
        }
        byte_index += ch.len_utf8();
    }
    name = simplified(&name);

    let char_count = name.chars().count();
    if !(2..=60).contains(&char_count) {
        return None;
    }
    if name.contains(" - ")
        || name.contains('|')
        || name.contains('[')
        || name.contains('(')
        || name.contains('@')
        || name.contains("://")
    {
        return None;
    }
    if name.matches(' ').count() >= 6 {
        return None;
    }
    if is_not_an_artist(&name) {
        return None;
    }
    Some((name, marked))
}

/// Left side of an "Artist - Title" style video title, cleaned.
pub fn artist_from_title(title: &str) -> Option<String> {
    for sep in [" - ", " \u{2013} ", " \u{2014} "] {
        if let Some(pos) = title.find(sep) {
            let left = &title[..pos];
            let right = &title[pos + sep.len()..];
            if !left.trim().is_empty()
                && !right.is_empty()
                && !right.starts_with(char::is_whitespace)
            {
                return clean_artist_name(left).map(|(name, _)| name);
            }
        }
    }
    None
}

/// Builds the ordered, de-duplicated artist list (catalog first).
pub fn derive_search_artists(
    catalog_tracks: &[Track],
    youtube_tracks: &[Track],
) -> Vec<SearchArtist> {
    let mut artists: Vec<SearchArtist> = Vec::new();
    let mut index_by_key: HashMap<String, usize> = HashMap::new();

    let add = |artists: &mut Vec<SearchArtist>,
               index_by_key: &mut HashMap<String, usize>,
               name: &str,
               track: &Track| {
        let key = artist_dedup_key(name);
        if key.is_empty() {
            return;
        }
        let mut entry = track.clone();
        entry.artist = name.to_string();
        match index_by_key.get(&key) {
            Some(&index) => artists[index].tracks.push(entry),
            None => {
                index_by_key.insert(key, artists.len());
                artists.push(SearchArtist {
                    name: name.to_string(),
                    tracks: vec![entry],
                });
            }
        }
    };

    let mut catalog_keys: HashSet<String> = HashSet::new();
    for track in catalog_tracks {
        if let Some((name, _marked)) = clean_artist_name(&track.artist) {
            catalog_keys.insert(artist_dedup_key(&name));
            add(&mut artists, &mut index_by_key, &name, track);
        }
    }

    for track in youtube_tracks {
        let cleaned = clean_artist_name(&track.artist);
        let title_artist = artist_from_title(&track.title);
        let title_key = title_artist
            .as_deref()
            .map(artist_dedup_key)
            .unwrap_or_default();
        if let Some((name, marked)) = cleaned {
            let key = artist_dedup_key(&name);
            if marked || key == title_key || catalog_keys.contains(&key) {
                add(&mut artists, &mut index_by_key, &name, track);
                continue;
            }
        }
        if catalog_keys.contains(&title_key) {
            if let Some(name) = title_artist {
                add(&mut artists, &mut index_by_key, &name, track);
            }
        }
    }
    artists
}

#[cfg(test)]
mod tests {
    use super::*;

    fn youtube_track(title: &str, channel: &str) -> Track {
        Track {
            title: title.into(),
            artist: channel.into(),
            id: "vid".into(),
            ..Default::default()
        }
    }

    #[test]
    fn clean_strips_channel_markers() {
        assert_eq!(
            clean_artist_name("Adele - Topic"),
            Some(("Adele".into(), true))
        );
        assert_eq!(clean_artist_name("AdeleVEVO"), Some(("Adele".into(), true)));
        assert_eq!(
            clean_artist_name("Adele Official Channel"),
            Some(("Adele".into(), true))
        );
        assert_eq!(
            clean_artist_name("Nova Lane feat. Guest"),
            Some(("Nova Lane".into(), false))
        );
        assert_eq!(
            clean_artist_name("Plain Artist"),
            Some(("Plain Artist".into(), false))
        );
    }

    #[test]
    fn clean_drops_non_artist_channels() {
        // Rows mirror tst_searchartists cleanDropsNonArtistChannels_data.
        for raw in [
            "",
            "Sony Music Entertainment",
            "Sony Music India",
            "Universal Music Group",
            "Atlantic Records",
            "Vevo",
            "Topic",
            "Lyrics Lounge",
            "Lyrical Lemons Official",
            "Sing King Karaoke",
            "Nightcore Reality",
            "Trap Nation",
            "Monstercat",
            "T-Series",
            "YouTube Music",
            "Zee TV",
            "Shape of You - Ed Sheeran",
            "Best Songs Of All Time Collection Hits Daily",
            "Lofi Girl [24/7]",
        ] {
            assert_eq!(clean_artist_name(raw), None, "raw: {raw}");
        }
    }

    #[test]
    fn clean_strips_channel_markers_data_rows() {
        // Rows mirror tst_searchartists cleanStripsChannelMarkers_data.
        let cases: [(&str, &str, bool); 11] = [
            ("Taylor Swift - Topic", "Taylor Swift", true),
            ("Rosal\u{00ed}a \u{2014} Topic", "Rosal\u{00ed}a", true),
            ("EminemVEVO", "Eminem", true),
            ("Ed Sheeran VEVO", "Ed Sheeran", true),
            ("Dua Lipa Official", "Dua Lipa", true),
            ("Adele - Official Channel", "Adele", true),
            ("The Weeknd Official Artist Channel", "The Weeknd", true),
            ("Billie Eilish", "Billie Eilish", false),
            ("Drake, Rihanna", "Drake", false),
            ("Calvin Harris feat. Rihanna", "Calvin Harris", false),
            ("Tyler, The Creator", "Tyler, The Creator", false),
        ];
        for (raw, expected, marked) in cases {
            assert_eq!(
                clean_artist_name(raw),
                Some((expected.to_string(), marked)),
                "raw: {raw}"
            );
        }
        assert_eq!(
            clean_artist_name("TV Girl"),
            Some(("TV Girl".to_string(), false))
        );
        assert_eq!(
            clean_artist_name("Little Mix"),
            Some(("Little Mix".to_string(), false))
        );
    }

    #[test]
    fn dedup_key_folds_case_accents_and_spacing() {
        assert_eq!(artist_dedup_key("Beyoncé"), artist_dedup_key("BEYONCE"));
        assert_eq!(
            artist_dedup_key("Taylor Swift"),
            artist_dedup_key("TaylorSwift")
        );
        assert_ne!(artist_dedup_key("Adele"), artist_dedup_key("Adele L"));
    }

    #[test]
    fn title_artist_parsing() {
        assert_eq!(
            artist_from_title("Adele - Hello (Official Video)").as_deref(),
            Some("Adele")
        );
        assert_eq!(
            artist_from_title("Hello - Adele"),
            Some("Hello".to_string())
        );
        assert_eq!(artist_from_title("No separator here"), None);
    }

    #[test]
    fn topic_and_vevo_channels_become_artists() {
        let tracks = vec![
            youtube_track("Hello", "Adele - Topic"),
            youtube_track("Chasing Pavements", "AdeleVEVO"),
        ];
        let artists = derive_search_artists(&[], &tracks);
        assert_eq!(artists.len(), 1);
        assert_eq!(artists[0].name, "Adele");
        assert_eq!(artists[0].tracks.len(), 2);
    }

    #[test]
    fn non_artist_channels_are_dropped() {
        let tracks = vec![
            youtube_track("Hello", "LyricHub"),
            youtube_track("Song", "Karaoke Kings"),
            youtube_track("Track", "Sony Music"),
        ];
        assert!(derive_search_artists(&[], &tracks).is_empty());
    }

    #[test]
    fn plain_channel_accepted_only_when_it_is_the_artist() {
        // Plain channel, title not "<channel> - <song>": dropped.
        let plain = vec![youtube_track("Hello", "Adele")];
        assert!(derive_search_artists(&[], &plain).is_empty());
        // Self-titled channel upload: accepted.
        let self_titled = vec![youtube_track("Adele - Hello", "Adele")];
        let artists = derive_search_artists(&[], &self_titled);
        assert_eq!(artists.len(), 1);
        assert_eq!(artists[0].name, "Adele");
    }

    #[test]
    fn title_artist_recovered_when_catalog_knows_it() {
        let catalog = vec![Track {
            title: "Hello".into(),
            artist: "Adele".into(),
            source: moodify_core::TrackSource::Spotify,
            ..Default::default()
        }];
        let youtube = vec![youtube_track("Adele - Hello (Live)", "RandomUploader")];
        let artists = derive_search_artists(&catalog, &youtube);
        assert_eq!(artists.len(), 1);
        assert_eq!(artists[0].tracks.len(), 2);
        // Representative track is the catalog one (catalog first).
        assert_eq!(
            artists[0].tracks[0].source,
            moodify_core::TrackSource::Spotify
        );
    }

    #[test]
    fn dedupes_case_insensitively_across_sources() {
        let catalog = vec![Track {
            title: "One".into(),
            artist: "Beyoncé".into(),
            ..Default::default()
        }];
        let youtube = vec![youtube_track("Beyonce - Halo", "BEYONCE - Topic")];
        let artists = derive_search_artists(&catalog, &youtube);
        assert_eq!(artists.len(), 1);
        assert_eq!(artists[0].tracks.len(), 2);
    }

    #[test]
    fn catalog_order_comes_first_and_primary_artist_is_used() {
        let catalog = vec![
            Track {
                title: "Song".into(),
                artist: "Tyler, The Creator".into(),
                ..Default::default()
            },
            Track {
                title: "Other".into(),
                artist: "Alpha, Beta".into(),
                ..Default::default()
            },
        ];
        let artists = derive_search_artists(&catalog, &[]);
        assert_eq!(artists.len(), 2);
        assert_eq!(artists[0].name, "Tyler, The Creator");
        assert_eq!(artists[1].name, "Alpha");
    }
}
