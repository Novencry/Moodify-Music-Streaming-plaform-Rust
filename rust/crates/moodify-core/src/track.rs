//! Track model + title-variant classification.
//!
//! Port of `src/data/Track.h` / `Track.cpp`. Field-for-field the same model;
//! `Track` equality is artist+title only, exactly like the C++
//! `operator==` (queue lookups depend on it).

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[repr(i32)]
pub enum TrackSource {
    #[default]
    YouTube = 0,
    Spotify = 1,
}

impl TrackSource {
    /// C++ stores this as an int (`static_cast<TrackSource>(toInt())`).
    /// Unknown values collapse to YouTube in Rust (the enum cannot hold
    /// them); every value the C++ app writes is 0 or 1.
    pub fn from_i32(value: i32) -> Self {
        match value {
            1 => TrackSource::Spotify,
            _ => TrackSource::YouTube,
        }
    }
    pub fn as_i32(self) -> i32 {
        self as i32
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum TrackVariant {
    #[default]
    Original,
    MusicVideo,
    LyricVideo,
    Live,
    Cover,
    Remix,
    Acoustic,
    Other,
}

pub type Rgb = [u8; 3];

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Track {
    #[serde(default, deserialize_with = "de_source")]
    pub source: TrackSource,
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default)]
    pub album: String,
    #[serde(default, rename = "albumId")]
    pub album_id: String,
    #[serde(default)]
    pub year: i32,
    #[serde(default)]
    pub genre: String,
    #[serde(default, rename = "durationSec")]
    pub duration_sec: i32,
    #[serde(default, rename = "artworkUrl")]
    pub artwork_url: String,
    #[serde(default, rename = "canvasUrl")]
    pub canvas_url: String,
    #[serde(default, rename = "localFile")]
    pub local_file: String,

    #[serde(default, rename = "coverKey")]
    pub cover_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color1: Option<Rgb>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color2: Option<Rgb>,
    /// JSON key is `explicit` (see PlayHistoryStore).
    #[serde(default, rename = "explicit")]
    pub explicit_flag: bool,
    #[serde(default, skip_serializing)]
    pub variant: TrackVariant,
    #[serde(default, skip_serializing)]
    pub variant_badge: String,
    #[serde(default, skip_serializing)]
    pub variant_computed: bool,
    #[serde(
        default,
        rename = "dateAdded",
        skip_serializing_if = "String::is_empty"
    )]
    pub date_added: String,
    #[serde(default, rename = "playCount", skip_serializing_if = "is_zero_i64")]
    pub play_count: i64,
}

fn is_zero_i64(v: &i64) -> bool {
    *v == 0
}

fn de_source<'de, D>(deserializer: D) -> Result<TrackSource, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = i32::deserialize(deserializer).unwrap_or_default();
    Ok(TrackSource::from_i32(value))
}

impl Default for Track {
    fn default() -> Self {
        Track {
            source: TrackSource::YouTube,
            id: String::new(),
            title: String::new(),
            artist: String::new(),
            album: String::new(),
            album_id: String::new(),
            year: 0,
            genre: String::new(),
            duration_sec: 0,
            artwork_url: String::new(),
            canvas_url: String::new(),
            local_file: String::new(),
            cover_key: String::new(),
            color1: None,
            color2: None,
            explicit_flag: false,
            variant: TrackVariant::Original,
            variant_badge: String::new(),
            variant_computed: false,
            date_added: String::new(),
            play_count: 0,
        }
    }
}

/// C++ `operator==`: artist + title only.
impl PartialEq for Track {
    fn eq(&self, other: &Self) -> bool {
        self.artist == other.artist && self.title == other.title
    }
}
impl Eq for Track {}

impl Track {
    pub fn new(title: impl Into<String>, artist: impl Into<String>) -> Self {
        Track {
            title: title.into(),
            artist: artist.into(),
            ..Default::default()
        }
    }

    pub fn search_query(&self) -> String {
        if self.artist.is_empty() {
            self.title.clone()
        } else {
            format!("{} - {}", self.artist, self.title)
        }
    }

    pub fn track_key(&self) -> String {
        track_key(self)
    }

    pub fn variant_of(&self) -> TrackVariant {
        track_variant_of(self)
    }

    pub fn variant_badge_of(&self) -> String {
        track_variant_badge(self)
    }

    pub fn ensure_display_data(&mut self) {
        ensure_display_data(self)
    }

    /// Full-field equality for tests/dedup diagnostics (the C++ `==` is
    /// deliberately narrower; this is the strict counterpart).
    pub fn same_track_data(&self, other: &Track) -> bool {
        self.source == other.source
            && self.id == other.id
            && self.title == other.title
            && self.artist == other.artist
            && self.album == other.album
            && self.album_id == other.album_id
            && self.year == other.year
            && self.genre == other.genre
            && self.duration_sec == other.duration_sec
            && self.artwork_url == other.artwork_url
            && self.local_file == other.local_file
            && self.cover_key == other.cover_key
            && self.explicit_flag == other.explicit_flag
    }
}

pub fn track_key(track: &Track) -> String {
    format!("{}|{}", track.artist, track.title)
}

pub fn format_duration(seconds: i32) -> String {
    let seconds = seconds.max(0);
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

/// Qt `QString::simplified()`: trim and collapse whitespace runs to one space.
pub fn simplified(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub const COVER_KEY_ARTIST_SEPARATOR: char = '\u{1f}';

pub fn default_cover_key(track: &Track) -> String {
    let base = if track.album.is_empty() {
        track.title.as_str()
    } else {
        track.album.as_str()
    };
    let artist = simplified(&track.artist).to_lowercase();
    if artist.is_empty() {
        base.to_string()
    } else {
        format!("{base}{COVER_KEY_ARTIST_SEPARATOR}{artist}")
    }
}

fn hsv_to_rgb(h: u32, s: u32, v: u32) -> Rgb {
    let h = (h % 360) as f32;
    let s = s as f32 / 255.0;
    let v = v as f32 / 255.0;
    let c = v * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = v - c;
    let (r, g, b) = if h < 60.0 {
        (c, x, 0.0)
    } else if h < 120.0 {
        (x, c, 0.0)
    } else if h < 180.0 {
        (0.0, c, x)
    } else if h < 240.0 {
        (0.0, x, c)
    } else if h < 300.0 {
        (x, 0.0, c)
    } else {
        (c, 0.0, x)
    };
    [
        ((r + m) * 255.0).round() as u8,
        ((g + m) * 255.0).round() as u8,
        ((b + m) * 255.0).round() as u8,
    ]
}

fn stable_hash(text: &str) -> u32 {
    // FNV-1a over UTF-8 bytes. The C++ uses qHash(coverKey) for placeholder
    // colours; exact parity with Qt's hash is not required (colours are
    // display-only fallbacks and were never persisted), but the value must
    // be stable within and across runs.
    let mut hash: u32 = 0x811c_9dc5;
    for b in text.as_bytes() {
        hash ^= *b as u32;
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}

pub fn ensure_display_data(track: &mut Track) {
    let album_only_key = if track.album.is_empty() {
        track.title.clone()
    } else {
        track.album.clone()
    };
    if track.cover_key.is_empty() || track.cover_key == album_only_key {
        track.cover_key = default_cover_key(track);
    }
    if track.color1.is_none() || track.color2.is_none() {
        let seed = stable_hash(&track.cover_key);
        track.color1 = Some(hsv_to_rgb(seed % 360, 150, 190));
        track.color2 = Some(hsv_to_rgb((seed / 7) % 360, 170, 110));
    }
    if !track.variant_computed {
        let (variant, badge) = compute_variant(&track.title);
        track.variant = variant;
        track.variant_badge = badge;
        track.variant_computed = true;
    }
}

// --- variant classification (regex-free port of Track.cpp) ----------------

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Finds `word` (already lowercase) in `lower` at a word boundary;
/// returns the char index of the first hit at or after `from_char`.
fn find_word(lower: &[char], word: &str, from_char: usize) -> Option<usize> {
    let w: Vec<char> = word.chars().collect();
    if w.is_empty() || lower.len() < w.len() {
        return None;
    }
    let mut i = from_char;
    while i + w.len() <= lower.len() {
        if lower[i..i + w.len()] == w[..]
            && (i == 0 || !is_word_char(lower[i - 1]))
            && (i + w.len() >= lower.len() || !is_word_char(lower[i + w.len()]))
        {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// "sped up" / "sped\s*up" style phrase: two words with any whitespace run.
fn find_phrase(lower: &[char], first: &str, second: &str) -> Option<(usize, usize)> {
    let mut from = 0usize;
    while let Some(start) = find_word(lower, first, from) {
        let after_first = start + first.chars().count();
        let mut j = after_first;
        if j < lower.len() && lower[j].is_whitespace() {
            while j < lower.len() && lower[j].is_whitespace() {
                j += 1;
            }
            if let Some(second_start) = find_word(lower, second, j) {
                if second_start == j {
                    return Some((start, j + second.chars().count()));
                }
            }
        }
        from = start + 1;
    }
    None
}

fn find_other(title: &str) -> Option<String> {
    let chars: Vec<char> = title.chars().collect();
    let lower: Vec<char> = title.to_lowercase().chars().collect();
    // (start_char, pattern_order, end_char_exclusive)
    let mut candidates: Vec<(usize, usize, usize)> = Vec::new();
    let slice = |start: usize, end: usize| -> String {
        chars[start..end]
            .iter()
            .collect::<String>()
            .trim()
            .to_string()
    };
    for (order, word) in [
        "karaoke",
        "instrumental",
        "nightcore",
        "reverb",
        "lofi",
        "lo-fi",
        "8d",
    ]
    .iter()
    .enumerate()
    {
        if let Some(start) = find_word(&lower, word, 0) {
            candidates.push((start, order, start + word.chars().count()));
        }
    }
    if let Some((s, e)) = find_phrase(&lower, "sped", "up") {
        candidates.push((s, 3, e));
    }
    if let Some((s, e)) = find_phrase(&lower, "slowed", "reverb") {
        // `slowed\s*\+\s*reverb` in the C++ regex
        let mut j = s + "slowed".len();
        let mut k = j;
        while k < lower.len() && lower[k].is_whitespace() {
            k += 1;
        }
        if k < lower.len() && lower[k] == '+' {
            k += 1;
            while k < lower.len() && lower[k].is_whitespace() {
                k += 1;
            }
            if find_word(&lower, "reverb", k) == Some(k) {
                candidates.push((s, 4, k + "reverb".len()));
                j = k;
            }
        }
        let _ = j;
        if !candidates.iter().any(|c| c.0 == s && c.1 == 4) {
            candidates.push((s, 4, e));
        }
    } else if let Some(start) = find_word(&lower, "slowed", 0) {
        candidates.push((start, 4, start + "slowed".len()));
    }
    candidates.sort_by_key(|c| (c.0, c.1));
    candidates.first().map(|c| slice(c.0, c.2))
}

pub fn compute_variant(title: &str) -> (TrackVariant, String) {
    let lower = title.to_lowercase();
    let chars: Vec<char> = lower.chars().collect();
    for needle in [
        "official music video",
        "music video",
        "official video",
        "(mv)",
        "[mv]",
        "music vid",
    ] {
        if lower.contains(needle) {
            return (TrackVariant::MusicVideo, "Music Video".into());
        }
    }
    for needle in ["lyric video", "lyrics video", "official lyric"] {
        if lower.contains(needle) {
            return (TrackVariant::LyricVideo, "Lyric Video".into());
        }
    }
    if let Some(start) = find_word(&chars, "live", 0) {
        if start > 0 {
            return (TrackVariant::Live, "Live".into());
        }
    }
    if find_word(&chars, "remix", 0).is_some() {
        return (TrackVariant::Remix, "Remix".into());
    }
    if find_word(&chars, "cover", 0).is_some() {
        return (TrackVariant::Cover, "Cover".into());
    }
    if find_word(&chars, "acoustic", 0).is_some() {
        return (TrackVariant::Acoustic, "Acoustic".into());
    }
    if let Some(badge) = find_other(title) {
        return (TrackVariant::Other, badge);
    }
    (TrackVariant::Original, String::new())
}

pub fn track_variant_of(track: &Track) -> TrackVariant {
    if track.variant_computed {
        track.variant
    } else {
        compute_variant(&track.title).0
    }
}

pub fn track_variant_badge(track: &Track) -> String {
    if track.variant_computed {
        track.variant_badge.clone()
    } else {
        compute_variant(&track.title).1
    }
}

pub fn track_variant_label(track: &Track) -> String {
    track_variant_badge(track)
}

const NOISE_WORDS: &[&str] = &[
    "official",
    "lyric",
    "video",
    "audio",
    "visualizer",
    "live",
    "cover",
    "remix",
    "acoustic",
    "karaoke",
    "instrumental",
    "hd",
    "hq",
    "4k",
    "explicit",
    "remaster",
    "performance",
    "nightcore",
    "sped",
    "slowed",
    "reverb",
    "8d",
    "mv",
    "topic",
];

fn contains_noise_word(segment_lower: &[char]) -> bool {
    for word in NOISE_WORDS {
        if find_word(segment_lower, word, 0).is_some() {
            return true;
        }
    }
    find_phrase(segment_lower, "music", "video").is_some()
        || find_word(segment_lower, "lofi", 0).is_some()
        || find_word(segment_lower, "lo-fi", 0).is_some()
}

pub fn original_track_title(track: &Track) -> String {
    let chars: Vec<char> = track.title.chars().collect();
    let mut cleaned: Vec<char> = Vec::with_capacity(chars.len());
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == '[' || chars[i] == '(' {
            // [\[(][^\]\)]*[\]\)] — find the next ']' or ')'.
            let mut j = i + 1;
            while j < chars.len() && chars[j] != ']' && chars[j] != ')' {
                j += 1;
            }
            if j < chars.len() {
                let segment: Vec<char> = chars[i..=j].to_vec();
                let seg_lower: Vec<char> = segment
                    .iter()
                    .collect::<String>()
                    .to_lowercase()
                    .chars()
                    .collect();
                if contains_noise_word(&seg_lower) {
                    i = j + 1;
                    continue;
                }
            }
        }
        cleaned.push(chars[i]);
        i += 1;
    }
    let mut title: String = cleaned.into_iter().collect();

    // \s*-\s*official\b.*$ (case-insensitive)
    {
        let lower = title.to_lowercase();
        let lchars: Vec<char> = lower.chars().collect();
        if let Some(start) = find_word(&lchars, "official", 0) {
            // walk back over whitespace then expect '-'
            let mut k = start;
            while k > 0 && lchars[k - 1].is_whitespace() {
                k -= 1;
            }
            if k > 0 && lchars[k - 1] == '-' {
                // Truncate at the whitespace run before the '-': the C++
                // regex is `\s*-\s*official\b.*$`.
                let mut cut = k - 1;
                while cut > 0 && lchars[cut - 1].is_whitespace() {
                    cut -= 1;
                }
                let byte_cut = title
                    .char_indices()
                    .nth(cut)
                    .map(|(b, _)| b)
                    .unwrap_or(title.len());
                title.truncate(byte_cut);
            }
        }
    }
    // \s+cover\s+by\s+.*$ (case-insensitive)
    {
        let lower = title.to_lowercase();
        let lchars: Vec<char> = lower.chars().collect();
        if let Some(start) = find_word(&lchars, "cover", 0) {
            // must be preceded by whitespace and followed by ws+by+ws
            let preceded = start > 0 && lchars[start - 1].is_whitespace();
            let mut j = start + "cover".len();
            let ws_start = j;
            while j < lchars.len() && lchars[j].is_whitespace() {
                j += 1;
            }
            let followed = j > ws_start
                && find_word(&lchars, "by", j) == Some(j)
                && lchars
                    .get(j + 2)
                    .map(|c| c.is_whitespace())
                    .unwrap_or(false);
            if preceded && followed {
                let mut cut = start;
                while cut > 0 && lchars[cut - 1].is_whitespace() {
                    cut -= 1;
                }
                let byte_cut = title
                    .char_indices()
                    .nth(cut)
                    .map(|(b, _)| b)
                    .unwrap_or(title.len());
                title.truncate(byte_cut);
            }
        }
    }
    if let Some(pipe) = title.find(" | ") {
        if pipe > 0 {
            title.truncate(pipe);
        }
    }
    simplified(&title)
}

pub fn is_official_label_track(track: &Track) -> bool {
    let artist = simplified(&track.artist).to_lowercase();
    if artist.ends_with("- topic") || artist.ends_with(" topic") {
        return true;
    }
    if artist.contains("vevo") {
        return true;
    }
    const LABELS: &[&str] = &[
        "polyeast records",
        "sony music",
        "universal music",
        "star music",
        "mca music",
        "ivory music",
        "warner music",
        "himig ng kabataan",
    ];
    LABELS.iter().any(|label| artist.contains(label))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(title: &str) -> Track {
        Track::new(title, "Artist")
    }

    #[test]
    fn variant_classification_matches_cpp_order() {
        assert_eq!(
            track_variant_of(&t("Song (Official Music Video)")),
            TrackVariant::MusicVideo
        );
        assert_eq!(
            track_variant_badge(&t("Song (Official Music Video)")),
            "Music Video"
        );
        assert_eq!(track_variant_of(&t("Song [MV]")), TrackVariant::MusicVideo);
        assert_eq!(
            track_variant_of(&t("Song Lyric Video")),
            TrackVariant::LyricVideo
        );
        assert_eq!(track_variant_of(&t("Song (Live)")), TrackVariant::Live);
        // \blive\b at position 0 does not count (C++ capturedStart() > 0)
        assert_eq!(track_variant_of(&t("Live Forever")), TrackVariant::Original);
        assert_eq!(track_variant_of(&t("Song (Remix)")), TrackVariant::Remix);
        assert_eq!(track_variant_of(&t("Song (Cover)")), TrackVariant::Cover);
        assert_eq!(
            track_variant_of(&t("Song Acoustic Version")),
            TrackVariant::Acoustic
        );
        assert_eq!(track_variant_of(&t("Song (Karaoke)")), TrackVariant::Other);
        assert_eq!(track_variant_badge(&t("Song (Karaoke)")), "Karaoke");
        assert_eq!(track_variant_of(&t("Song Sped Up")), TrackVariant::Other);
        assert_eq!(track_variant_badge(&t("Song Sped Up")), "Sped Up");
        assert_eq!(track_variant_of(&t("Plain Song")), TrackVariant::Original);
        // music video wins over lyric words by check order
        assert_eq!(
            track_variant_of(&t("Song Official Lyric Music Video")),
            TrackVariant::MusicVideo
        );
    }

    #[test]
    fn original_title_strips_noise_brackets_and_tails() {
        assert_eq!(
            original_track_title(&t("Song (Official Music Video)")),
            "Song"
        );
        assert_eq!(original_track_title(&t("Song [Remaster]")), "Song");
        // \bremaster\b does not match "Remastered" — the C++ keeps it too.
        assert_eq!(
            original_track_title(&t("Song [Remastered 2020]")),
            "Song [Remastered 2020]"
        );
        assert_eq!(original_track_title(&t("Song - Official Audio")), "Song");
        assert_eq!(original_track_title(&t("Song Cover by Someone")), "Song");
        assert_eq!(original_track_title(&t("Song (Live) | Vevo")), "Song");
        assert_eq!(
            original_track_title(&t("Song (Bonus Track)")),
            "Song (Bonus Track)"
        );
        assert_eq!(
            original_track_title(&t("  Spaced   Out  Title ")),
            "Spaced Out Title"
        );
    }

    #[test]
    fn cover_key_and_display_data() {
        let mut track = Track {
            title: "Blue".into(),
            artist: "  Miles   Davis ".into(),
            album: "Kind of Blue".into(),
            ..Default::default()
        };
        assert_eq!(default_cover_key(&track), "Kind of Blue\u{1f}miles davis");
        track.cover_key = "Kind of Blue".into();
        track.ensure_display_data();
        assert_eq!(track.cover_key, "Kind of Blue\u{1f}miles davis");
        assert!(track.color1.is_some() && track.color2.is_some());
        assert!(track.variant_computed);
        let mut no_artist = Track::new("Solo", "");
        no_artist.ensure_display_data();
        assert_eq!(no_artist.cover_key, "Solo");
    }

    #[test]
    fn official_label_detection() {
        let mut track = Track::new("Song", "Aqua - Topic");
        assert!(is_official_label_track(&track));
        track.artist = "Some VEVO".into();
        assert!(is_official_label_track(&track));
        track.artist = "Sony Music Entertainment".into();
        assert!(is_official_label_track(&track));
        track.artist = "Indie Artist".into();
        assert!(!is_official_label_track(&track));
    }

    #[test]
    fn format_duration_matches_cpp() {
        assert_eq!(format_duration(0), "0:00");
        assert_eq!(format_duration(65), "1:05");
        assert_eq!(format_duration(-5), "0:00");
        assert_eq!(format_duration(600), "10:00");
    }
}
