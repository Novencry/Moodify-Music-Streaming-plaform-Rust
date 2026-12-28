//! Spotify color-lyrics (time-synced lyrics) loader.

use crate::client::ApiClient;
use crate::error::SpotifyError;
use moodify_proto::endpoints::SPCLIENT_BASE;
use serde_json::Value;

#[derive(Clone, Debug, Default)]
pub struct LyricLine {
    pub start_ms: u64,
    pub end_ms: Option<u64>,
    pub words: String,
    pub syllables: Vec<Syllable>,
}

#[derive(Clone, Debug)]
pub struct Syllable {
    /// Byte offset in LyricLine::words, matching the text shaper.
    pub start: usize,
    pub start_ms: u64,
    pub end_ms: Option<u64>,
}

fn number(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| value.as_str()?.parse().ok())
}

// Reject incomplete timing data as a unit: an incorrect character count
// would shift every subsequent highlight, especially for non-ASCII text.
fn parse_syllables(
    line: &Value,
    words: &str,
    from: u64,
    until: Option<u64>,
) -> Option<Vec<Syllable>> {
    let parts = line.get("syllables")?.as_array()?;
    let mut cues = Vec::with_capacity(parts.len());
    let mut chars = words.chars();
    let mut last = from;
    for (index, part) in parts.iter().enumerate() {
        let start_ms = number(part.get("startTimeMs")?)?;
        if start_ms < last
            || (index > 0 && start_ms == last)
            || until.is_some_and(|t| start_ms >= t)
        {
            return None;
        }
        let end_ms = part
            .get("endTimeMs")
            .and_then(number)
            .filter(|&t| t > start_ms);
        let count = usize::try_from(number(part.get("numChars")?)?).ok()?;
        let start = words.len() - chars.as_str().len();
        chars.nth(count.checked_sub(1)?)?;
        cues.push(Syllable {
            start,
            start_ms,
            end_ms,
        });
        last = start_ms;
    }
    chars.as_str().trim().is_empty().then_some(cues)
}

#[derive(Clone, Debug, Default)]
pub struct Lyrics {
    pub sync_type: String,
    pub lines: Vec<LyricLine>,
    pub provider: Option<String>,
    pub provider_display_name: Option<String>,
    pub language: Option<String>,
    pub is_rtl: bool,
}

pub fn parse_lyrics(v: &Value) -> Option<Lyrics> {
    let l = v.get("lyrics")?;
    let sync_type = l
        .get("syncType")
        .and_then(|s| s.as_str())
        .unwrap_or("UNSYNCED")
        .to_string();
    let mut lines = Vec::new();
    if let Some(arr) = l.get("lines").and_then(|x| x.as_array()) {
        for line in arr {
            let words = line
                .get("words")
                .and_then(|w| w.as_str())
                .unwrap_or("")
                .to_string();
            let start_ms = line.get("startTimeMs").and_then(number).unwrap_or(0);
            let end_ms = line
                .get("endTimeMs")
                .and_then(number)
                .filter(|&x| x > start_ms);
            lines.push(LyricLine {
                start_ms,
                end_ms,
                syllables: parse_syllables(line, &words, start_ms, end_ms).unwrap_or_default(),
                words,
            });
        }
    }
    Some(Lyrics {
        sync_type,
        lines,
        provider: l.get("provider").and_then(|x| x.as_str()).map(String::from),
        provider_display_name: l
            .get("providerDisplayName")
            .and_then(|x| x.as_str())
            .map(String::from),
        language: l.get("language").and_then(|x| x.as_str()).map(String::from),
        is_rtl: l
            .get("isRtlLanguage")
            .and_then(|x| x.as_bool())
            .unwrap_or(false),
    })
}

impl Lyrics {
    /// Reads LRC text; text without timestamps becomes unsynced lyrics.
    /// `None` when nothing is left to show.
    pub fn parse_lrc(text: &str, provider: &str) -> Option<Self> {
        let mut lines = Vec::new();
        let mut offset = 0i64;
        for raw in text.lines() {
            let mut rest = raw.trim();
            let mut stamps = Vec::new();
            while let Some((tag, after)) = rest.strip_prefix('[').and_then(|r| r.split_once(']')) {
                if let Some(ms) = timestamp(tag) {
                    stamps.push(ms);
                } else if let Some(ms) = tag.strip_prefix("offset:") {
                    offset = ms.trim().parse().unwrap_or(0);
                } else {
                    break;
                }
                rest = after.trim_start();
            }
            for start_ms in stamps {
                let (words, syllables) = word_times(rest);
                lines.push(LyricLine {
                    start_ms,
                    end_ms: None,
                    words,
                    syllables,
                });
            }
        }
        let synced = !lines.is_empty();
        if synced {
            // A positive offset shows the lyrics earlier.
            let shift = |ms: &mut u64| *ms = (*ms as i64).saturating_sub(offset).max(0) as u64;
            for line in &mut lines {
                shift(&mut line.start_ms);
                line.syllables.iter_mut().for_each(|s| shift(&mut s.start_ms));
            }
            lines.sort_by_key(|l| l.start_ms);
        } else {
            lines = text
                .trim()
                .lines()
                .map(|l| LyricLine {
                    words: l.trim().to_owned(),
                    ..Default::default()
                })
                .collect();
        }
        if lines.iter().all(|l| l.words.is_empty()) {
            return None;
        }
        let is_rtl = lines.iter().flat_map(|l| l.words.chars()).find_map(|c| {
            let rtl = matches!(c, '\u{590}'..='\u{8ff}' | '\u{fb1d}'..='\u{fdff}' | '\u{fe70}'..='\u{feff}');
            (rtl || c.is_alphabetic()).then_some(rtl)
        });
        Some(Self {
            sync_type: if synced { "LINE_SYNCED" } else { "UNSYNCED" }.into(),
            lines,
            provider: Some(provider.to_owned()),
            provider_display_name: None,
            language: None,
            is_rtl: is_rtl.unwrap_or(false),
        })
    }
}

/// `mm:ss`, `mm:ss.xx` or `mm:ss.xxx` in milliseconds.
fn timestamp(tag: &str) -> Option<u64> {
    let (min, sec) = tag.trim().split_once(':')?;
    let (sec, frac) = sec.split_once(['.', ':']).unwrap_or((sec, "0"));
    let digits = |s: &str| !s.is_empty() && s.len() <= 4 && s.bytes().all(|b| b.is_ascii_digit());
    if !digits(min) || !digits(sec) || !digits(frac) {
        return None;
    }
    let frac: u64 = format!("{frac:0<3}")[..3].parse().ok()?;
    Some(min.parse::<u64>().ok()? * 60_000 + sec.parse::<u64>().ok()? * 1000 + frac)
}

/// Splits enhanced LRC (`<00:12.30>word <00:12.80>word`) into text and times.
fn word_times(text: &str) -> (String, Vec<Syllable>) {
    let mut words = String::new();
    let mut times = Vec::new();
    let mut rest = text;
    while let Some(i) = rest.find('<') {
        words.push_str(&rest[..i]);
        let tag = &rest[i + 1..];
        match tag.split_once('>').and_then(|(t, after)| Some((timestamp(t)?, after))) {
            Some((start_ms, after)) => {
                times.push(Syllable {
                    start: words.len(),
                    start_ms,
                    end_ms: None,
                });
                rest = after;
            }
            None => {
                words.push('<');
                rest = tag;
            }
        }
    }
    words.push_str(rest);
    words.truncate(words.trim_end().len());
    // A closing time after the last word ends the line; it starts nothing.
    if let Some(end) = times.pop_if(|t| t.start >= words.len()) {
        if let Some(last) = times.last_mut() {
            last.end_ms = Some(end.start_ms);
        }
    }
    if times.windows(2).any(|w| w[0].start_ms >= w[1].start_ms || w[0].start >= w[1].start) {
        times.clear();
    }
    (words, times)
}

/// Loads time-synced lyrics for a track URI (`spotify:track:<id>`).
pub async fn load_lyrics(api: &ApiClient, track_uri: &str) -> Result<Lyrics, SpotifyError> {
    let id = track_uri
        .strip_prefix("spotify:track:")
        .unwrap_or(track_uri);
    let url = format!(
        "{SPCLIENT_BASE}/color-lyrics/v2/track/{id}?format=json&vocalRemoval=false&market=from_token"
    );
    let v = api.get_json(&url).await?;
    parse_lyrics(&v).ok_or_else(|| SpotifyError::Status {
        status: 200,
        body: "lyrics response has no `lyrics` field".into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn synced_lines_are_sorted_and_repeats_expanded() {
        let l = Lyrics::parse_lrc(
            "[ar:Someone]\n[00:12.5]Second\n[00:01.25][01:00.123]Chorus\n[00:20]\n",
            "LRCLIB",
        )
        .unwrap();
        assert!((l.sync_type != "UNSYNCED") && !l.is_rtl);
        let got: Vec<_> = l.lines.iter().map(|l| (l.start_ms, l.words.as_str())).collect();
        assert_eq!(got, [(1250, "Chorus"), (12_500, "Second"), (20_000, ""), (60_123, "Chorus")]);
        let shifted = Lyrics::parse_lrc("[offset:+500]\n[00:01.00]A", "").unwrap();
        assert_eq!(shifted.lines[0].start_ms, 500);
    }

    #[test]
    fn word_times_keep_byte_offsets() {
        let l = Lyrics::parse_lrc("[00:01.00]<00:01.00>Привет <00:01.50>мир<00:02.00>", "").unwrap();
        let line = &l.lines[0];
        assert_eq!(line.words, "Привет мир");
        assert_eq!(line.syllables.len(), 2);
        assert_eq!(&line.words[line.syllables[1].start..], "мир");
        assert_eq!(line.syllables[1].end_ms, Some(2000));
        // Times that go backwards are dropped; the text stays.
        let l = Lyrics::parse_lrc("[00:01.00]<00:02.00>a <00:01.00>b", "").unwrap();
        assert_eq!((l.lines[0].words.as_str(), l.lines[0].syllables.len()), ("a b", 0));
    }

    #[test]
    fn plain_text_empty_text_and_direction() {
        let l = Lyrics::parse_lrc("One\r\n\r\n[Chorus]\nTwo <3\n", "").unwrap();
        assert!(!(l.sync_type != "UNSYNCED"));
        assert_eq!(l.lines.len(), 4);
        assert_eq!(l.lines[2].words, "[Chorus]");
        assert_eq!(l.lines[3].words, "Two <3");
        assert!(Lyrics::parse_lrc(" \n[00:01.00]\n", "").is_none());
        assert!(Lyrics::parse_lrc("שלום world", "").unwrap().is_rtl);
    }

    #[test]
    fn parses_synced_lyrics() {
        let v = json!({"lyrics": {
            "syncType": "LINE_SYNCED",
            "provider": "musixmatch",
            "providerDisplayName": "Musixmatch",
            "language": "en",
            "isRtlLanguage": false,
            "lines": [
                {"startTimeMs": "1000", "words": "Hello", "endTimeMs": "0"},
                {"startTimeMs": "2500", "words": "World", "endTimeMs": "4000"}
            ]
        }});
        let l = parse_lyrics(&v).unwrap();
        assert_eq!(l.sync_type, "LINE_SYNCED");
        assert_eq!(l.lines.len(), 2);
        assert_eq!(l.lines[0].start_ms, 1000);
        assert_eq!(l.lines[0].end_ms, None);
        assert_eq!(l.lines[1].words, "World");
        assert_eq!(l.lines[1].end_ms, Some(4000));
        assert_eq!(l.provider.as_deref(), Some("musixmatch"));
    }

    #[test]
    fn syllable_offsets_are_utf8_and_bad_cues_fall_back_to_lines() {
        let mut line = json!({"syllables": [
            {"startTimeMs":"1000", "numChars":2},
            {"startTimeMs":1300, "numChars":"2", "endTimeMs":1700}
        ]});
        let parts = parse_syllables(&line, "тест", 1000, None).unwrap();
        assert_eq!(parts[1].start, "те".len());
        assert_eq!(parts[1].end_ms, Some(1700));
        assert!(parse_syllables(&line, "тесто", 1000, None).is_none());
        line["syllables"][1]["startTimeMs"] = json!(999);
        assert!(parse_syllables(&line, "тест", 1000, None).is_none());
    }

    #[test]
    fn missing_lyrics_field_returns_none() {
        assert!(parse_lyrics(&json!({"error": "not found"})).is_none());
    }
}
