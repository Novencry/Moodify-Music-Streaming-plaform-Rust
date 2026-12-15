//! Podcast RSS parsing. Port of `src/services/PodcastRss.*`: items
//! without an audio enclosure are skipped, guid falls back to the
//! enclosure URL, `itunes:duration` accepts plain seconds or
//! `MM:SS`/`HH:MM:SS`.

use moodify_storage::library::PodcastEpisode;

#[derive(Clone, Debug, Default)]
pub struct PodcastFeed {
    pub title: String,
    pub artwork_url: String,
    pub episodes: Vec<PodcastEpisode>,
}

pub fn parse_duration(text: &str) -> i32 {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return 0;
    }
    if let Ok(seconds) = trimmed.parse::<i32>() {
        return seconds;
    }
    let mut total: i32 = 0;
    for part in trimmed.split(':') {
        let Ok(value) = part.trim().parse::<i32>() else {
            return 0;
        };
        total = total * 60 + value;
    }
    total
}

/// feed-rs parses `itunes:duration` as NPT (H:MM:SS or plain seconds),
/// so `MM:SS` like `32:15` collapses to 32. Extract durations from the
/// raw XML in document order instead, aligned with feed entries.
fn extract_item_durations(xml: &[u8]) -> Vec<i32> {
    let text = String::from_utf8_lossy(xml);
    let lower = text.to_lowercase();
    let mut starts: Vec<usize> = Vec::new();
    let mut search_from = 0usize;
    while let Some(rel) = lower[search_from..].find("<item") {
        let idx = search_from + rel;
        let after = idx + 5;
        let next = lower[after..].chars().next();
        if matches!(
            next,
            Some('>') | Some(' ') | Some('\t') | Some('\r') | Some('\n')
        ) {
            starts.push(idx);
        }
        search_from = after;
    }
    let mut durations = Vec::with_capacity(starts.len());
    for (i, &start) in starts.iter().enumerate() {
        let end = starts.get(i + 1).copied().unwrap_or(lower.len());
        let segment = &lower[start..end];
        let mut value = 0;
        if let Some(pos) = segment.find("duration>") {
            let after_tag = pos + "duration>".len();
            if let Some(end_rel) = segment[after_tag..].find('<') {
                value = parse_duration(segment[after_tag..after_tag + end_rel].trim());
            }
        }
        durations.push(value);
    }
    durations
}

fn extract_item_guids(xml: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(xml);
    let lower = text.to_lowercase();
    let mut starts: Vec<usize> = Vec::new();
    let mut search_from = 0usize;
    while let Some(rel) = lower[search_from..].find("<item") {
        let idx = search_from + rel;
        let after = idx + 5;
        if matches!(
            lower[after..].chars().next(),
            Some('>') | Some(' ') | Some('\t') | Some('\r') | Some('\n')
        ) {
            starts.push(idx);
        }
        search_from = after;
    }
    let mut guids = Vec::with_capacity(starts.len());
    for (i, &start) in starts.iter().enumerate() {
        let end = starts.get(i + 1).copied().unwrap_or(lower.len());
        let segment = &text[start..end];
        let seg_lower = &lower[start..end];
        let mut guid = String::new();
        if let Some(pos) = seg_lower.find("<guid") {
            if let Some(gt_rel) = seg_lower[pos..].find('>') {
                let after_tag = pos + gt_rel + 1;
                if let Some(end_rel) = seg_lower[after_tag..].find('<') {
                    guid = segment[after_tag..after_tag + end_rel].trim().to_string();
                }
            }
        }
        guids.push(guid);
    }
    guids
}

pub fn parse_podcast_rss(xml: &[u8]) -> Result<PodcastFeed, String> {
    let raw_durations = extract_item_durations(xml);
    let raw_guids = extract_item_guids(xml);
    let feed = feed_rs::parser::parse(xml).map_err(|e| format!("invalid podcast feed: {e}"))?;
    let title = feed
        .title
        .as_ref()
        .map(|t| t.content.trim().to_string())
        .unwrap_or_default();
    let artwork_url = feed
        .logo
        .as_ref()
        .or(feed.icon.as_ref())
        .map(|i| i.uri.to_string())
        .unwrap_or_default();
    let mut episodes = Vec::new();
    for (entry_idx, entry) in feed.entries.iter().enumerate() {
        let audio_url = entry
            .links
            .iter()
            .find(|l| {
                l.rel.as_deref() == Some("enclosure")
                    || l.media_type
                        .as_deref()
                        .map(|m| m.starts_with("audio/"))
                        .unwrap_or(false)
            })
            .map(|l| l.href.to_string())
            .or_else(|| {
                // feed-rs may surface enclosures as media content instead.
                entry.media.iter().find_map(|m| {
                    m.content
                        .iter()
                        .find_map(|c| c.url.as_ref().map(|u| u.to_string()))
                })
            })
            .or_else(|| {
                // Last resort: first link that looks like an audio file.
                entry.links.iter().find_map(|l| {
                    let href = l.href.to_string();
                    let path = href.split('?').next().unwrap_or(&href).to_lowercase();
                    if [".mp3", ".m4a", ".ogg", ".wav", ".flac", ".aac", ".opus"]
                        .iter()
                        .any(|ext| path.ends_with(ext))
                    {
                        Some(href)
                    } else {
                        None
                    }
                })
            })
            .unwrap_or_default();
        if audio_url.is_empty() {
            continue;
        }
        let guid = match raw_guids.get(entry_idx) {
            // RSS item segment present: raw <guid> wins, else enclosure URL
            // (feed-rs synthesizes a random UUID id when <guid> is absent).
            Some(g) if !g.trim().is_empty() => g.trim().to_string(),
            Some(_) => audio_url.clone(),
            None if entry.id.trim().is_empty() => audio_url.clone(),
            None => entry.id.clone(),
        };
        let ep_title = entry
            .title
            .as_ref()
            .map(|t| t.content.trim().to_string())
            .unwrap_or_default();
        let published_at = entry.published.map(|d| d.timestamp()).unwrap_or(0);
        let duration_sec = raw_durations
            .get(entry_idx)
            .copied()
            .filter(|d| *d > 0)
            .unwrap_or_else(|| entry_duration(entry));
        episodes.push(PodcastEpisode {
            feed_url: String::new(),
            guid,
            title: ep_title,
            audio_url,
            duration_sec,
            published_at,
            local_file: String::new(),
            resume_ms: 0,
            finished: false,
        });
    }
    Ok(PodcastFeed {
        title,
        artwork_url,
        episodes,
    })
}

fn entry_duration(entry: &feed_rs::model::Entry) -> i32 {
    // feed-rs surfaces itunes:duration onto the entry's media objects.
    for media in &entry.media {
        if let Some(d) = media.duration {
            return d.as_secs() as i32;
        }
    }
    0
}

pub async fn fetch_feed(client: &reqwest::Client, url: &str) -> Result<PodcastFeed, String> {
    let bytes = client
        .get(url)
        .header("User-Agent", "Moodify/0.2")
        .send()
        .await
        .map_err(|e| e.to_string())?
        .bytes()
        .await
        .map_err(|e| e.to_string())?;
    parse_podcast_rss(&bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RSS: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:itunes="http://www.itunes.com/dtds/podcast-1.0.dtd">
<channel>
<title>Test Cast</title>
<image><url>https://example.invalid/art.jpg</url></image>
<item>
<title>Episode One</title>
<guid>ep-1</guid>
<pubDate>Mon, 01 Dec 2025 10:00:00 GMT</pubDate>
<itunes:duration>32:15</itunes:duration>
<enclosure url="https://example.invalid/ep1.mp3" type="audio/mpeg" length="123"/>
</item>
<item>
<title>Episode Two</title>
<itunes:duration>3600</itunes:duration>
<enclosure url="https://example.invalid/ep2.mp3" type="audio/mpeg"/>
</item>
<item>
<title>No Audio</title>
<guid>ep-3</guid>
</item>
</channel>
</rss>"#;

    #[test]
    fn parses_feed_skipping_items_without_enclosure() {
        let feed = parse_podcast_rss(RSS.as_bytes()).expect("rss parses");
        assert_eq!(feed.title, "Test Cast");
        assert_eq!(feed.episodes.len(), 2);
        let ep = &feed.episodes[0];
        assert_eq!(ep.guid, "ep-1");
        assert_eq!(ep.title, "Episode One");
        assert_eq!(ep.audio_url, "https://example.invalid/ep1.mp3");
        assert_eq!(ep.duration_sec, 32 * 60 + 15);
        assert!(ep.published_at > 0);
        // Guid falls back to the enclosure URL.
        assert_eq!(feed.episodes[1].guid, "https://example.invalid/ep2.mp3");
        assert_eq!(feed.episodes[1].duration_sec, 3600);
    }

    #[test]
    fn duration_formats() {
        assert_eq!(parse_duration("90"), 90);
        assert_eq!(parse_duration("02:30"), 150);
        assert_eq!(parse_duration("1:02:03"), 3723);
        assert_eq!(parse_duration(""), 0);
        assert_eq!(parse_duration("abc"), 0);
        assert_eq!(parse_duration("1:xx:3"), 0);
    }

    #[test]
    fn malformed_xml_errors() {
        assert!(parse_podcast_rss(b"not xml at all").is_err());
    }
}
