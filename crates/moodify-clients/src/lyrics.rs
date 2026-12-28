//! Lyrics: precise candidate matching, YouLyPlus/VTT parsers, the
//! parallel provider race and the disk cache.
//!
//! Ports of `LyricsClient_p.h` (cleaning/scoring helpers),
//! `LyricsClient::matchScore/isPlausibleMatch/allProviders/detectFormat`,
//! `parseYouLyPlusLyrics`, `parseVttToLrc`, and the disk cache format
//! (`lyrics-cache.json`: key → {text, format:int, provider}).

use async_trait::async_trait;
use serde_json::Value;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use unicode_normalization::UnicodeNormalization;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum LyricsFormat {
    Plain = 0,
    Lrc = 1,
    Ttml = 2,
}

#[derive(Clone, Debug, Default)]
pub struct LyricsQuery {
    pub artist: String,
    pub title: String,
    pub album: String,
    pub duration_sec: i32,
    pub video_id: String,
}

#[derive(Clone, Debug)]
pub struct LyricsHit {
    pub text: String,
    pub format: LyricsFormat,
    pub provider: String,
    pub synced: bool,
}

pub fn all_providers() -> Vec<&'static str> {
    vec![
        "lrclib",
        "simpmusic",
        "betterlyrics",
        "unison",
        "paxsenix",
        "binimum",
        "lrcred",
        "kugou",
        "megalobiz",
        "youlyplus",
        "youtube",
        "lyricsovh",
    ]
}

pub fn is_timestamped_lrc(text: &str) -> bool {
    // \[\d{1,2}:\d{2}(?:\.\d+)?\]
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'[' {
            let mut j = i + 1;
            let mut digits = 0;
            while j < bytes.len() && bytes[j].is_ascii_digit() && digits < 3 {
                j += 1;
                digits += 1;
            }
            if (1..=2).contains(&digits) && j < bytes.len() && bytes[j] == b':' {
                let mut k = j + 1;
                let mut d2 = 0;
                while k < bytes.len() && bytes[k].is_ascii_digit() {
                    k += 1;
                    d2 += 1;
                }
                if d2 == 2 {
                    if k < bytes.len() && bytes[k] == b'.' {
                        k += 1;
                        let mut d3 = 0;
                        while k < bytes.len() && bytes[k].is_ascii_digit() {
                            k += 1;
                            d3 += 1;
                        }
                        if d3 == 0 {
                            i += 1;
                            continue;
                        }
                    }
                    if k < bytes.len() && bytes[k] == b']' {
                        return true;
                    }
                }
            }
        }
        i += 1;
    }
    false
}

pub fn detect_format(text: &str) -> LyricsFormat {
    let lower = text.to_lowercase();
    if lower.contains("<tt") && lower.contains("<p") {
        LyricsFormat::Ttml
    } else if is_timestamped_lrc(text) {
        LyricsFormat::Lrc
    } else {
        LyricsFormat::Plain
    }
}

fn simplified(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn is_lyrics_noise_segment(segment_lower_collapsed: &str) -> bool {
    let s = segment_lower_collapsed.trim();
    const EXACT: &[&str] = &[
        "mv",
        "audio",
        "visualizer",
        "hd",
        "hq",
        "4k",
        "explicit",
        "lyric",
        "lyrics",
        "music video",
        "official video",
        "official music video",
        "official audio",
        "lyric video",
        "lyrics video",
        "karaoke",
        "instrumental",
        "nightcore",
        "8d",
        "topic",
        "performance video",
        "lofi",
        "lo-fi",
        "remix",
        "acoustic",
        "sped up",
    ];
    if EXACT.contains(&s) {
        return true;
    }
    if s == "cover" || s.starts_with("cover by ") {
        return true;
    }
    if s == "live" || s.starts_with("live ") || s.starts_with("live(") || s.starts_with("live[") {
        return true;
    }
    if s.starts_with("slowed") || s.starts_with("sped up") {
        return true;
    }
    if let Some(rest) = s.strip_prefix("remastered") {
        let rest = rest.trim();
        return rest.is_empty() || rest.chars().all(|c| c.is_ascii_digit());
    }
    false
}

fn is_feat_segment(segment_lower: &str) -> bool {
    let s = segment_lower.trim_start();
    for prefix in ["feat.", "feat", "ft.", "ft", "featuring"] {
        if let Some(rest) = s.strip_prefix(prefix) {
            if rest.is_empty() || rest.starts_with(|c: char| c.is_whitespace() || c == '.') {
                return true;
            }
        }
    }
    false
}

/// Removes noise/feat bracketed segments, cuts at " | ", simplifies.
pub fn clean_title_for_lyrics(title: &str) -> String {
    let chars: Vec<char> = title.chars().collect();
    let mut cleaned = String::new();
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == '[' || chars[i] == '(' {
            let mut j = i + 1;
            while j < chars.len() && chars[j] != ']' && chars[j] != ')' {
                j += 1;
            }
            if j < chars.len() {
                let segment: String = chars[i + 1..j].iter().collect();
                let collapsed = simplified(&segment.to_lowercase());
                if is_lyrics_noise_segment(&collapsed) || is_feat_segment(&collapsed) {
                    // The C++ regex consumes preceding whitespace too.
                    while cleaned.ends_with(' ') {
                        cleaned.pop();
                    }
                    i = j + 1;
                    continue;
                }
            }
        }
        cleaned.push(chars[i]);
        i += 1;
    }
    if let Some(pipe) = cleaned.find(" | ") {
        if pipe > 0 {
            cleaned.truncate(pipe);
        }
    }
    simplified(&cleaned)
}

pub fn clean_artist_for_lyrics(mut artist: String) -> String {
    if artist.ends_with(" - Topic") {
        artist.truncate(artist.len() - 8);
    }
    if artist.to_lowercase().ends_with("vevo") {
        artist.truncate(artist.len() - 4);
    }
    if let Some(comma) = artist.find(',') {
        if comma > 0 {
            artist.truncate(comma);
        }
    }
    simplified(&artist)
}

pub fn split_combined_title(artist: &mut String, title: &mut String) {
    let Some(sep) = title.find(" - ") else {
        return;
    };
    if sep == 0 {
        return;
    }
    let left = title[..sep].trim().to_string();
    let right = title[sep + 3..].trim().to_string();
    if left.is_empty() || right.is_empty() {
        return;
    }
    if artist.is_empty() || !artist.to_lowercase().contains(&left.to_lowercase()) {
        *artist = left;
        *title = right;
    } else if artist.eq_ignore_ascii_case(&left) {
        *title = right;
    }
}

pub fn normalize_for_match(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.nfd() {
        if unicode_normalization::char::canonical_combining_class(ch) != 0 {
            continue; // combining diacritic: "Beyoncé" -> "beyonce"
        }
        if ch.is_alphanumeric() {
            for lower in ch.to_lowercase() {
                out.push(lower);
            }
        } else {
            out.push(' ');
        }
    }
    simplified(&out)
}

fn match_tokens(normalized: &str) -> HashSet<String> {
    normalized
        .split(' ')
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .collect()
}

fn token_dice(a: &HashSet<String>, b: &HashSet<String>) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let common = a.intersection(b).count();
    2.0 * common as f64 / (a.len() + b.len()) as f64
}

#[derive(Clone, Copy, Debug, Default)]
pub struct MatchParts {
    pub total: i32,
    pub title_strong: bool,
    pub artist_contradicted: bool,
}

pub fn score_lyrics_match(
    query_artist: &str,
    query_title: &str,
    cand_artist: &str,
    cand_title: &str,
    query_duration_sec: i32,
    cand_duration_sec: i32,
    synced: bool,
) -> MatchParts {
    let q_title = normalize_for_match(&clean_title_for_lyrics(query_title));
    let c_title = normalize_for_match(&clean_title_for_lyrics(cand_title));
    let q_artist = normalize_for_match(&clean_artist_for_lyrics(query_artist.to_string()));
    let c_artist = normalize_for_match(&clean_artist_for_lyrics(cand_artist.to_string()));

    let (title_score, strong) = if !q_title.is_empty() && q_title == c_title {
        (60, true)
    } else if !q_title.is_empty()
        && !c_title.is_empty()
        && (c_title.contains(&q_title) || q_title.contains(&c_title))
    {
        (45, true)
    } else {
        let dice = token_dice(&match_tokens(&q_title), &match_tokens(&c_title));
        ((dice * 45.0) as i32, dice >= 0.6)
    };

    let (artist_score, artist_contradicted) = if !q_artist.is_empty() && !c_artist.is_empty() {
        if q_artist == c_artist {
            (40, false)
        } else if c_artist.contains(&q_artist) || q_artist.contains(&c_artist) {
            (28, false)
        } else {
            let dice = token_dice(&match_tokens(&q_artist), &match_tokens(&c_artist));
            let contradicted = dice == 0.0;
            (
                if dice > 0.0 {
                    (dice * 25.0) as i32
                } else {
                    -30
                },
                contradicted,
            )
        }
    } else {
        (0, false)
    };

    let mut duration_score = 0;
    if query_duration_sec > 0 && cand_duration_sec > 0 {
        let diff = (cand_duration_sec - query_duration_sec).abs();
        if diff <= 2 {
            duration_score = 20;
        } else if diff <= 5 {
            duration_score = 14;
        } else if diff <= 10 {
            duration_score = 8;
        } else if diff > 20 {
            duration_score = -std::cmp::min(15, 5 + (diff - 20) / 10);
        }
    }

    MatchParts {
        total: title_score + artist_score + duration_score + i32::from(synced) * 10,
        title_strong: strong,
        artist_contradicted,
    }
}

pub fn match_score(
    query_artist: &str,
    query_title: &str,
    cand_artist: &str,
    cand_title: &str,
    query_duration_sec: i32,
    cand_duration_sec: i32,
    synced: bool,
) -> i32 {
    score_lyrics_match(
        query_artist,
        query_title,
        cand_artist,
        cand_title,
        query_duration_sec,
        cand_duration_sec,
        synced,
    )
    .total
}

pub fn is_plausible_match(
    query_artist: &str,
    query_title: &str,
    cand_artist: &str,
    cand_title: &str,
    query_duration_sec: i32,
    cand_duration_sec: i32,
    synced: bool,
) -> bool {
    let parts = score_lyrics_match(
        query_artist,
        query_title,
        cand_artist,
        cand_title,
        query_duration_sec,
        cand_duration_sec,
        synced,
    );
    parts.title_strong && !parts.artist_contradicted && parts.total >= 55
}

pub fn lrc_stamp(time_ms: i64, bracketed: bool, millis: bool) -> String {
    let safe = time_ms.max(0);
    let minutes = safe / 60_000;
    let seconds = (safe % 60_000) / 1000;
    let frac = if millis {
        safe % 1000
    } else {
        (safe % 1000) / 10
    };
    let body = if millis {
        format!("{minutes:02}:{seconds:02}.{frac:03}")
    } else {
        format!("{minutes:02}:{seconds:02}.{frac:02}")
    };
    if bracketed {
        format!("[{body}]")
    } else {
        format!("<{body}>")
    }
}

pub fn parse_youlyplus_lyrics(json: &[u8]) -> String {
    let Ok(value) = serde_json::from_slice::<Value>(json) else {
        return String::new();
    };
    let Some(root) = value.as_object() else {
        return String::new();
    };
    let Some(lines) = root.get("lyrics").and_then(|v| v.as_array()) else {
        return String::new();
    };
    if lines.is_empty() {
        return String::new();
    }
    let word_timed = root
        .get("type")
        .and_then(|v| v.as_str())
        .map(|t| t.eq_ignore_ascii_case("Word"))
        .unwrap_or(false);
    let mut out: Vec<String> = Vec::new();
    let mut any_timed = false;
    for entry in lines {
        let Some(line) = entry.as_object() else {
            continue;
        };
        if !line.contains_key("time") {
            continue;
        }
        any_timed = true;
        let time_ms = line.get("time").and_then(|v| v.as_i64()).unwrap_or(0);
        let mut text = lrc_stamp(time_ms, true, true);
        let mut used_syllabus = false;
        if word_timed {
            if let Some(syllabus) = line.get("syllabus").and_then(|v| v.as_array()) {
                if !syllabus.is_empty() {
                    for s in syllabus {
                        let Some(syllable) = s.as_object() else {
                            continue;
                        };
                        let stext = syllable
                            .get("text")
                            .and_then(|v| v.as_str())
                            .unwrap_or_default();
                        if stext.is_empty() || !syllable.contains_key("time") {
                            continue;
                        }
                        let st = syllable.get("time").and_then(|v| v.as_i64()).unwrap_or(0);
                        text.push_str(&lrc_stamp(st, false, true));
                        text.push_str(stext);
                        used_syllabus = true;
                    }
                }
            }
        }
        if !used_syllabus {
            text.push_str(
                line.get("text")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default(),
            );
        }
        out.push(text);
    }
    if any_timed {
        let joined = out.join("\n");
        let trimmed = joined.trim();
        return if trimmed.is_empty() {
            String::new()
        } else {
            joined
        };
    }
    let plain: Vec<String> = lines
        .iter()
        .filter_map(|e| e.as_object())
        .filter_map(|o| o.get("text").and_then(|v| v.as_str()))
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .collect();
    plain.join("\n")
}

fn parse_vtt_timestamp(text: &str) -> Option<i64> {
    let trimmed = text.trim();
    let (hours, rest) = match trimmed.split_once(':') {
        Some((h, r)) if trimmed.matches(':').count() == 2 => (h.parse::<i64>().ok()?, r),
        _ => (0, trimmed),
    };
    let (minutes, rest) = rest.split_once(':')?;
    let (seconds, frac) = rest.split_once('.')?;
    let minutes: i64 = minutes.parse().ok()?;
    let seconds: i64 = seconds.parse().ok()?;
    if minutes > 99
        || seconds > 99
        || frac.is_empty()
        || frac.len() > 3
        || !frac.chars().all(|c| c.is_ascii_digit())
    {
        return None;
    }
    let millis: i64 = format!("{frac:0<3}").parse().ok()?;
    Some(((hours * 60 + minutes) * 60 + seconds) * 1000 + millis)
}

pub fn parse_vtt_to_lrc(vtt: &[u8]) -> String {
    let text = String::from_utf8_lossy(vtt);
    let raw_lines: Vec<&str> = text.split('\n').collect();
    let mut out: Vec<String> = Vec::new();
    let mut previous = String::new();
    let mut i = 0usize;
    while i < raw_lines.len() {
        let line = raw_lines[i].trim();
        let Some(arrow) = line.find(" --> ") else {
            i += 1;
            continue;
        };
        let Some(start_ms) = parse_vtt_timestamp(&line[..arrow]) else {
            i += 1;
            continue;
        };
        i += 1;
        let mut cue: Vec<String> = Vec::new();
        while i < raw_lines.len() {
            let cue_line = raw_lines[i].trim();
            if cue_line.is_empty() {
                break;
            }
            // Strip <...> tags.
            let mut stripped = String::new();
            let mut in_tag = false;
            for ch in cue_line.chars() {
                match ch {
                    '<' => in_tag = true,
                    '>' => in_tag = false,
                    _ if !in_tag => stripped.push(ch),
                    _ => {}
                }
            }
            let stripped = simplified(&stripped);
            if !stripped.is_empty() {
                cue.push(stripped);
            }
            i += 1;
        }
        let mut text = cue.join(" ");
        if text.is_empty() {
            continue;
        }
        if !previous.is_empty() && text.starts_with(&previous) {
            text = text[previous.len()..].trim().to_string();
            if text.is_empty() {
                continue;
            }
        }
        out.push(format!("{}{text}", lrc_stamp(start_ms, true, false)));
        previous = cue.join(" ");
    }
    out.join("\n")
}

// ---------------------------------------------------------------------------
// Providers + parallel race
// ---------------------------------------------------------------------------

#[async_trait]
pub trait LyricsProvider: Send + Sync {
    fn id(&self) -> &str;
    async fn fetch(&self, query: &LyricsQuery) -> Option<LyricsHit>;
}

pub const USER_AGENT: &str = concat!(
    "Moodify/",
    env!("CARGO_PKG_VERSION"),
    " (https://github.com/Novencry/Moodify-Music-Streaming-plaform-Rust)"
);

fn pct_encode(segment: &str) -> String {
    let mut out = String::new();
    for b in segment.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .unwrap_or_default()
}

pub struct LrclibProvider {
    pub client: reqwest::Client,
}

impl Default for LrclibProvider {
    fn default() -> Self {
        LrclibProvider {
            client: http_client(),
        }
    }
}

#[async_trait]
impl LyricsProvider for LrclibProvider {
    fn id(&self) -> &str {
        "lrclib"
    }
    async fn fetch(&self, query: &LyricsQuery) -> Option<LyricsHit> {
        let mut url = reqwest::Url::parse("https://lrclib.net/api/get").ok()?;
        {
            let mut pairs = url.query_pairs_mut();
            pairs
                .append_pair("track_name", &query.title)
                .append_pair("artist_name", &query.artist)
                .append_pair("album_name", &query.album)
                .append_pair("duration", &query.duration_sec.max(0).to_string());
        }
        let value: Value = self.client.get(url).send().await.ok()?.json().await.ok()?;
        let synced = value
            .get("syncedLyrics")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .trim()
            .to_string();
        if !synced.is_empty() {
            return Some(LyricsHit {
                text: synced,
                format: LyricsFormat::Lrc,
                provider: "LRCLIB".into(),
                synced: true,
            });
        }
        let plain = value
            .get("plainLyrics")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .trim()
            .to_string();
        if !plain.is_empty() {
            return Some(LyricsHit {
                text: plain,
                format: LyricsFormat::Plain,
                provider: "LRCLIB".into(),
                synced: false,
            });
        }
        None
    }
}

pub struct SimpMusicProvider {
    pub client: reqwest::Client,
}

impl Default for SimpMusicProvider {
    fn default() -> Self {
        SimpMusicProvider {
            client: http_client(),
        }
    }
}

#[async_trait]
impl LyricsProvider for SimpMusicProvider {
    fn id(&self) -> &str {
        "simpmusic"
    }
    async fn fetch(&self, query: &LyricsQuery) -> Option<LyricsHit> {
        let url = format!(
            "https://api-lyrics.simpmusic.org/v1/{}/{}",
            pct_encode(&query.artist),
            pct_encode(&query.title)
        );
        let value: Value = self.client.get(&url).send().await.ok()?.json().await.ok()?;
        let first = value
            .get("data")
            .and_then(|v| v.as_array())
            .and_then(|a| a.first())
            .cloned()
            .unwrap_or(Value::Null);
        let get = |k: &str| {
            first
                .get(k)
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .trim()
                .to_string()
        };
        let synced = get("syncedLyrics");
        if !synced.is_empty() {
            return Some(LyricsHit {
                text: synced,
                format: LyricsFormat::Lrc,
                provider: "SimpMusic".into(),
                synced: true,
            });
        }
        let plain = get("plainLyrics");
        if !plain.is_empty() {
            return Some(LyricsHit {
                text: plain,
                format: LyricsFormat::Plain,
                provider: "SimpMusic".into(),
                synced: false,
            });
        }
        None
    }
}

pub struct LyricsOvhProvider {
    pub client: reqwest::Client,
}

impl Default for LyricsOvhProvider {
    fn default() -> Self {
        LyricsOvhProvider {
            client: http_client(),
        }
    }
}

#[async_trait]
impl LyricsProvider for LyricsOvhProvider {
    fn id(&self) -> &str {
        "lyricsovh"
    }
    async fn fetch(&self, query: &LyricsQuery) -> Option<LyricsHit> {
        let url = format!(
            "https://api.lyrics.ovh/v1/{}/{}",
            pct_encode(&query.artist),
            pct_encode(&query.title)
        );
        let value: Value = self.client.get(&url).send().await.ok()?.json().await.ok()?;
        let plain = value
            .get("lyrics")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .trim()
            .to_string();
        if !plain.is_empty() {
            Some(LyricsHit {
                text: plain,
                format: LyricsFormat::Plain,
                provider: "lyrics.ovh".into(),
                synced: false,
            })
        } else {
            None
        }
    }
}

pub fn default_providers() -> Vec<std::sync::Arc<dyn LyricsProvider>> {
    vec![
        std::sync::Arc::new(LrclibProvider::default()),
        std::sync::Arc::new(SimpMusicProvider::default()),
        std::sync::Arc::new(LyricsOvhProvider::default()),
    ]
}

/// Parallel race: first synced hit wins immediately; the first plain hit is
/// kept as fallback and only returned once every provider has settled.
pub async fn race_lyrics(
    providers: Vec<std::sync::Arc<dyn LyricsProvider>>,
    query: LyricsQuery,
    enabled: &HashSet<String>,
) -> Option<LyricsHit> {
    let active: Vec<_> = providers
        .into_iter()
        .filter(|p| enabled.is_empty() || enabled.contains(p.id()))
        .collect();
    if active.is_empty() {
        return None;
    }
    let (tx, mut rx) = tokio::sync::mpsc::channel::<Option<LyricsHit>>(active.len());
    for provider in active {
        let tx2 = tx.clone();
        let q2 = query.clone();
        tokio::spawn(async move {
            let hit = provider.fetch(&q2).await;
            let _ = tx2.send(hit).await;
        });
    }
    drop(tx);
    let mut fallback: Option<LyricsHit> = None;
    while let Some(hit) = rx.recv().await {
        if let Some(hit) = hit {
            if hit.synced {
                return Some(hit);
            }
            if fallback.is_none() {
                fallback = Some(hit);
            }
        }
    }
    fallback
}

// ---------------------------------------------------------------------------
// Disk cache (lyrics-cache.json)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct CacheEntry {
    pub text: String,
    pub format: LyricsFormat,
    pub provider: String,
}

pub struct LyricsCache {
    map: HashMap<String, CacheEntry>,
    order: VecDeque<String>,
    pub path: PathBuf,
}

impl LyricsCache {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        let mut cache = LyricsCache {
            map: HashMap::new(),
            order: VecDeque::new(),
            path: path.into(),
        };
        cache.load();
        cache
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub fn cache_key_for(artist: &str, title: &str) -> String {
        format!(
            "{}|{}",
            artist.trim().to_lowercase(),
            title.trim().to_lowercase()
        )
    }

    pub fn get(&self, artist: &str, title: &str) -> Option<&CacheEntry> {
        self.map.get(&Self::cache_key_for(artist, title))
    }

    pub fn insert(&mut self, artist: &str, title: &str, entry: CacheEntry) {
        while self.map.len() > 256 {
            if let Some(oldest) = self.order.pop_front() {
                self.map.remove(&oldest);
            } else {
                break;
            }
        }
        let key = Self::cache_key_for(artist, title);
        if !self.map.contains_key(&key) {
            self.order.push_back(key.clone());
        }
        self.map.insert(key, entry);
    }

    pub fn load(&mut self) {
        let Ok(bytes) = std::fs::read(&self.path) else {
            return;
        };
        let Ok(value) = serde_json::from_slice::<Value>(&bytes) else {
            return;
        };
        let Some(root) = value.as_object() else {
            return;
        };
        for (key, entry) in root {
            let Some(obj) = entry.as_object() else {
                continue;
            };
            let text = obj
                .get("text")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            if text.is_empty() {
                continue;
            }
            let format = match obj.get("format").and_then(|v| v.as_i64()).unwrap_or(0) {
                1 => LyricsFormat::Lrc,
                2 => LyricsFormat::Ttml,
                _ => LyricsFormat::Plain,
            };
            let provider = obj
                .get("provider")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            self.order.push_back(key.clone());
            self.map.insert(
                key.clone(),
                CacheEntry {
                    text,
                    format,
                    provider,
                },
            );
        }
    }

    pub fn save(&self) {
        let mut root = serde_json::Map::new();
        for (key, entry) in &self.map {
            let mut obj = serde_json::Map::new();
            obj.insert("text".into(), Value::from(entry.text.clone()));
            obj.insert("format".into(), Value::from(entry.format as i32));
            obj.insert("provider".into(), Value::from(entry.provider.clone()));
            root.insert(key.clone(), Value::Object(obj));
        }
        let bytes = serde_json::to_vec(&Value::Object(root)).unwrap_or_default();
        if let Some(parent) = self.path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let tmp = self
            .path
            .with_extension(format!("tmp-{}", std::process::id()));
        if std::fs::write(&tmp, &bytes).is_ok() {
            let _ = std::fs::rename(&tmp, &self.path);
        }
    }
}
