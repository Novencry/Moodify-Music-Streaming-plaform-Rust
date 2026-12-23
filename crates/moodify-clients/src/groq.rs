//! Groq (BYOK) AI client shapes. Port of `AiClient` request building:
//! cloud-only OpenAI-compatible endpoints; every feature falls back to
//! local logic when unconfigured (callers in DjSession/PersonalMixes).

use moodify_core::Track;
use serde_json::{json, Value};

pub const ENDPOINT_URL: &str = "https://api.groq.com/openai/v1/chat/completions";
pub const SPEECH_ENDPOINT_URL: &str = "https://api.groq.com/openai/v1/audio/speech";
pub const DEFAULT_MODEL: &str = "openai/gpt-oss-120b";
pub const DEFAULT_TTS_MODEL: &str = "canopylabs/orpheus-v1-english";
pub const DEFAULT_TTS_VOICE: &str = "autumn";

#[derive(Clone, Debug, Default)]
pub struct GroqConfig {
    pub enabled: bool,
    pub api_key: String,
    pub model: String,
}

impl GroqConfig {
    pub fn is_configured(&self) -> bool {
        self.enabled && !self.api_key.trim().is_empty()
    }
    pub fn effective_model(&self) -> &str {
        if self.model.trim().is_empty() {
            DEFAULT_MODEL
        } else {
            self.model.trim()
        }
    }
}

pub fn build_speech_request_body(text: &str, model: &str, voice: &str) -> Value {
    json!({
        "model": model,
        "voice": voice,
        "response_format": "wav",
        "input": text.split_whitespace().collect::<Vec<_>>().join(" "),
    })
}

pub fn build_request_body(
    model: &str,
    system: &str,
    user: &str,
    max_tokens: i64,
    temperature: f64,
) -> Value {
    json!({
        "model": model,
        "temperature": temperature,
        "max_tokens": max_tokens,
        "messages": [
            {"role": "system", "content": system},
            {"role": "user", "content": user},
        ],
    })
}

pub fn build_chat_request(model: &str, system: &str, user: &str) -> Value {
    build_request_body(model, system, user, 2048, 0.7)
}

/// `greetingForHour` in AiClient.cpp.
pub fn greeting_for_hour(hour_of_day: i32) -> &'static str {
    if (5..12).contains(&hour_of_day) {
        "Good morning"
    } else if (12..17).contains(&hour_of_day) {
        "Good afternoon"
    } else if (17..22).contains(&hour_of_day) {
        "Good evening"
    } else {
        "Up late tonight"
    }
}

pub fn dj_lines_catalogue(tracks: &[Track]) -> Vec<String> {
    tracks
        .iter()
        .enumerate()
        .map(|(index, track)| {
            format!(
                "{index}. \"{}\" by {} (genre: {}, {}, {})",
                track.title,
                track.artist,
                if track.genre.is_empty() {
                    "unknown"
                } else {
                    &track.genre
                },
                if track.album.is_empty() {
                    "unknown"
                } else {
                    &track.album
                },
                if track.year > 0 {
                    track.year.to_string()
                } else {
                    "unknown year".to_string()
                }
            )
        })
        .collect()
}

pub fn dj_lines_system_prompt(hour_of_day: i32) -> String {
    format!(
        "You are a radio DJ. Reply with JSON only, no markdown fences, in exactly this shape: {{\"lines\":[{{\"index\":0,\"line\":\"...\"}}]}}. Write one short spoken intro line (under 20 words) per track, mentioning the song title and artist. Vary the wording; do not repeat the same template. The time of day is: {}",
        greeting_for_hour(hour_of_day)
    )
}

pub fn dj_lines_user_prompt(tracks: &[Track], hour_of_day: i32) -> String {
    let _ = hour_of_day;
    format!("Tracks:\n{}", dj_lines_catalogue(tracks).join("\n"))
}

pub fn rerank_catalogue(candidates: &[Track]) -> Vec<String> {
    candidates
        .iter()
        .enumerate()
        .map(|(index, track)| {
            format!(
                "{index}. \"{}\" by {} (genre: {})",
                track.title,
                track.artist,
                if track.genre.is_empty() {
                    "unknown"
                } else {
                    &track.genre
                }
            )
        })
        .collect()
}

pub fn rerank_system_prompt(mix_name: &str) -> String {
    format!(
        "You sequence a \"{mix_name}\" playlist. Reply with JSON only, no markdown fences, in exactly this shape: {{\"ids\":[0,2,1]}} using only the numbers from the list. Order the tracks from best to weakest fit for a listener who liked the local ranking that produced this list, favouring variety of artists and a natural listening flow. Include every number exactly once."
    )
}

/// `contentFromResponse` in AiClient.cpp: extracts the assistant text
/// (message.content, falling back to delta.content) or the provider
/// error message.
pub fn content_from_response(payload: &[u8]) -> Result<String, String> {
    let value: Value =
        serde_json::from_slice(payload).map_err(|_| "Invalid response from Groq.".to_string())?;
    let Some(object) = value.as_object() else {
        return Err("Invalid response from Groq.".into());
    };
    if let Some(error) = object.get("error") {
        let message = error
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        let message = if !message.trim().is_empty() {
            message
        } else if let Some(text) = error.as_str() {
            text.to_string()
        } else {
            String::new()
        };
        return Err(if message.trim().is_empty() {
            "Groq returned an error.".into()
        } else {
            message
        });
    }
    let choices = object
        .get("choices")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    if choices.is_empty() {
        return Err("Groq returned no choices.".into());
    }
    let first = &choices[0];
    let content = first
        .get("message")
        .and_then(|m| m.get("content"))
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    if !content.is_empty() {
        return Ok(content);
    }
    Ok(first
        .get("delta")
        .and_then(|m| m.get("content"))
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string())
}

/// `jsonObjectFromContent` in AiClient.cpp: strips markdown fences and
/// extracts the outermost JSON object from model output.
pub fn json_object_from_content(content: &str) -> Option<serde_json::Map<String, Value>> {
    let mut text = content.trim();
    if let Some(rest) = text.strip_prefix("```") {
        text = match rest.find('\n') {
            Some(newline) => &rest[newline + 1..],
            None => rest,
        };
        let trimmed = text.trim();
        if let Some(stripped) = trimmed.strip_suffix("```") {
            text = stripped;
        }
    }
    let begin = text.find('{')?;
    let end = text.rfind('}')?;
    if end <= begin {
        return None;
    }
    let value: Value = serde_json::from_str(&text[begin..=end]).ok()?;
    value.as_object().cloned()
}

fn normalized_token(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// `parseDjLines` in AiClient.cpp: maps returned lines to tracks by
/// index (preferred) or by normalized "artist|title" key.
pub fn parse_dj_lines(
    content: &str,
    tracks: &[Track],
) -> std::collections::HashMap<String, String> {
    let mut lines: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let Some(object) = json_object_from_content(content) else {
        return lines;
    };
    let mut by_normalized_key: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();
    for track in tracks {
        let key = moodify_core::track_key(track);
        by_normalized_key.insert(normalized_token(&key), key);
    }
    let accept = |lines: &mut std::collections::HashMap<String, String>, key: &str, raw: &str| {
        let line = raw.split_whitespace().collect::<Vec<_>>().join(" ");
        if key.is_empty() || line.is_empty() || line.chars().count() > 200 {
            return;
        }
        lines.insert(key.to_string(), line);
    };
    let entries = object
        .get("lines")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    for entry in entries {
        let Some(entry_obj) = entry.as_object() else {
            continue;
        };
        let line = entry_obj
            .get("line")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        if entry_obj.contains_key("index") {
            let index = match entry_obj.get("index") {
                Some(Value::Number(number)) => number.as_i64().unwrap_or(0),
                Some(Value::String(text)) => text.parse::<i64>().unwrap_or(0),
                _ => 0,
            };
            if index >= 0 && (index as usize) < tracks.len() {
                let key = moodify_core::track_key(&tracks[index as usize]);
                accept(&mut lines, &key, line);
            }
            continue;
        }
        let key = entry_obj
            .get("key")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .trim();
        if let Some(canonical) = by_normalized_key.get(&normalized_token(key)) {
            accept(&mut lines, canonical, line);
        }
    }
    lines
}

/// `parseRerankIndices` in AiClient.cpp.
pub fn parse_rerank_indices(content: &str, candidate_count: i32) -> Vec<i32> {
    let mut indices = Vec::new();
    if candidate_count <= 0 {
        return indices;
    }
    let Some(object) = json_object_from_content(content) else {
        return indices;
    };
    let array = ["ids", "indices", "order"]
        .iter()
        .filter_map(|key| object.get(*key).and_then(|v| v.as_array()))
        .find(|values| !values.is_empty())
        .cloned()
        .unwrap_or_default();
    for value in array {
        let parsed: Option<i64> = match &value {
            Value::Number(number) => number.as_i64(),
            Value::String(text) => text.parse::<i64>().ok(),
            _ => None,
        };
        let Some(index) = parsed else { continue };
        if index < 0 || index >= candidate_count as i64 || indices.contains(&(index as i32)) {
            continue;
        }
        indices.push(index as i32);
        if indices.len() >= candidate_count as usize {
            break;
        }
    }
    indices
}

/// `parseDjSetDataset` in AiClient.cpp.
pub fn parse_dj_set_dataset(content: &str) -> Vec<Track> {
    let mut tracks = Vec::new();
    let Some(object) = json_object_from_content(content) else {
        return tracks;
    };
    let mut seen = std::collections::HashSet::new();
    let entries = object
        .get("tracks")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    for entry in entries {
        if tracks.len() >= 24 {
            break;
        }
        let Some(item) = entry.as_object() else {
            continue;
        };
        let title = item
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .trim()
            .to_string();
        let artist = item
            .get("artist")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .trim()
            .to_string();
        if title.is_empty() || artist.is_empty() {
            continue;
        }
        let key = format!("{}|{}", artist.to_lowercase(), title.to_lowercase());
        if !seen.insert(key) {
            continue;
        }
        tracks.push(Track {
            title,
            artist,
            ..Default::default()
        });
    }
    tracks
}

pub async fn request_speech(
    client: &reqwest::Client,
    config: &GroqConfig,
    text: &str,
    tts_model: &str,
    voice: &str,
) -> Result<Vec<u8>, String> {
    if !config.is_configured() || text.trim().is_empty() {
        return Err("AI speech is not configured".into());
    }
    let bytes = client
        .post(SPEECH_ENDPOINT_URL)
        .bearer_auth(&config.api_key)
        .header("Content-Type", "application/json")
        .json(&build_speech_request_body(text, tts_model, voice))
        .send()
        .await
        .map_err(|e| e.to_string())?
        .bytes()
        .await
        .map_err(|e| e.to_string())?;
    Ok(bytes.to_vec())
}

pub async fn request_chat(
    client: &reqwest::Client,
    config: &GroqConfig,
    system: &str,
    user: &str,
) -> Result<String, String> {
    if !config.is_configured() {
        return Err("AI is not configured".into());
    }
    let response = client
        .post(ENDPOINT_URL)
        .bearer_auth(config.api_key.trim())
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .header("User-Agent", "Moodify/1.0 (Windows)")
        .json(&build_request_body(
            config.effective_model(),
            system,
            user,
            2048,
            0.7,
        ))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = response.status().as_u16();
    let bytes = response.bytes().await.map_err(|e| e.to_string())?;
    let (content, parse_error) = match content_from_response(&bytes) {
        Ok(content) => (content, String::new()),
        Err(error) => (String::new(), error),
    };
    if status >= 400 || content.is_empty() {
        let mut message = parse_error;
        if status == 429 {
            message = format!("Groq free-tier rate limit reached (429). {message}");
        } else if status >= 400 {
            message = format!("Groq request failed (HTTP {status}). {message}");
        }
        if message.trim().is_empty() {
            message = "Groq request failed.".to_string();
        }
        return Err(message.trim().to_string());
    }
    Ok(content)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speech_body_matches_cpp_shape() {
        let body =
            build_speech_request_body("  hello   world  ", DEFAULT_TTS_MODEL, DEFAULT_TTS_VOICE);
        assert_eq!(body["model"], DEFAULT_TTS_MODEL);
        assert_eq!(body["response_format"], "wav");
        assert_eq!(body["input"], "hello world");
        assert_eq!(DEFAULT_MODEL, "openai/gpt-oss-120b");
        assert!(!GroqConfig::default().is_configured());
    }

    fn track(title: &str, artist: &str) -> Track {
        Track {
            title: title.into(),
            artist: artist.into(),
            ..Default::default()
        }
    }

    #[test]
    fn cloud_response_parsing() {
        let ok = br#"{"choices":[{"message":{"content":"hello"}}]}"#;
        assert_eq!(content_from_response(ok).unwrap(), "hello");
        let delta = br#"{"choices":[{"delta":{"content":"streamed"}}]}"#;
        assert_eq!(content_from_response(delta).unwrap(), "streamed");
        let err = br#"{"error":{"message":"rate limited hard"}}"#;
        assert_eq!(content_from_response(err).unwrap_err(), "rate limited hard");
        assert_eq!(
            content_from_response(b"not json").unwrap_err(),
            "Invalid response from Groq."
        );
        assert_eq!(
            content_from_response(br#"{"choices":[]}"#).unwrap_err(),
            "Groq returned no choices."
        );
    }

    #[test]
    fn dj_lines_parse_by_index_and_key() {
        let tracks = vec![track("One", "Nova Lane"), track("Two", "Echo Harbor")];
        let content = "```json\n{\"lines\":[{\"index\":1,\"line\":\"  Second   song line \"},{\"key\":\"nova lane|one\",\"line\":\"First by key\"},{\"index\":9,\"line\":\"out of range\"},{\"index\":0,\"line\":\"\"}]}```";
        let lines = parse_dj_lines(content, &tracks);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines["Echo Harbor|Two"], "Second song line");
        assert_eq!(lines["Nova Lane|One"], "First by key");
        // Over-long lines are dropped (C++ >200 chars guard).
        let long = format!(
            "{{\"lines\":[{{\"index\":0,\"line\":\"{}\"}}]}}",
            "x".repeat(201)
        );
        assert!(parse_dj_lines(&long, &tracks).is_empty());
    }

    #[test]
    fn rerank_is_validated_and_applied() {
        let indices = parse_rerank_indices(r#"{"ids":[2,"0",2,9,-1,"x",1]}"#, 3);
        assert_eq!(indices, vec![2, 0, 1]);
        assert!(parse_rerank_indices("no json here", 3).is_empty());
        assert!(parse_rerank_indices(r#"{"ids":[0]}"#, 0).is_empty());
        let via_order = parse_rerank_indices(r#"{"order":[1,0]}"#, 2);
        assert_eq!(via_order, vec![1, 0]);
    }

    #[test]
    fn dj_dataset_parsing_dedupes_and_caps() {
        let content = r#"{"tracks":[{"title":" A ","artist":" X "},{"title":"a","artist":"x"},{"title":"","artist":"Y"},{"title":"B","artist":"Z"}]}"#;
        let tracks = parse_dj_set_dataset(content);
        assert_eq!(tracks.len(), 2);
        assert_eq!(tracks[0].title, "A");
        assert_eq!(tracks[1].title, "B");
    }

    #[test]
    fn cloud_request_body_shape() {
        let body = build_request_body("model-x", "sys", "usr", 1024, 0.3);
        assert_eq!(body["model"], "model-x");
        assert_eq!(body["max_tokens"], 1024);
        assert_eq!(body["temperature"], 0.3);
        assert_eq!(body["messages"][0]["role"], "system");
        assert_eq!(body["messages"][1]["content"], "usr");
        assert_eq!(greeting_for_hour(3), "Up late tonight");
        assert_eq!(greeting_for_hour(9), "Good morning");
        assert_eq!(greeting_for_hour(13), "Good afternoon");
        assert_eq!(greeting_for_hour(19), "Good evening");
        let catalogue = dj_lines_catalogue(&[track("One", "Nova Lane")]);
        assert!(catalogue[0].contains("\"One\" by Nova Lane"));
        assert!(dj_lines_system_prompt(9).contains("Good morning"));
        assert!(rerank_system_prompt("Mix").contains("\"Mix\""));
    }
}
