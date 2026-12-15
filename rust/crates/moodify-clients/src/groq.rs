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

pub fn build_chat_request(model: &str, system: &str, user: &str) -> Value {
    json!({
        "model": model,
        "messages": [
            {"role": "system", "content": system},
            {"role": "user", "content": user},
        ],
    })
}

pub fn dj_lines_user_prompt(tracks: &[Track], hour_of_day: i32) -> String {
    let mut list = String::new();
    for t in tracks.iter().take(8) {
        list.push_str(&format!("- {} — {}\n", t.artist, t.title));
    }
    format!(
        "Hour of day: {hour_of_day}. Write one short spoken DJ line introducing the next track from this queue:\n{list}"
    )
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
    let value: Value = client
        .post(ENDPOINT_URL)
        .bearer_auth(&config.api_key)
        .header("Content-Type", "application/json")
        .json(&build_chat_request(config.effective_model(), system, user))
        .send()
        .await
        .map_err(|e| e.to_string())?
        .json()
        .await
        .map_err(|e| e.to_string())?;
    Ok(value
        .get("choices")
        .and_then(|c| c.as_array())
        .and_then(|a| a.first())
        .and_then(|c| c.get("message"))
        .and_then(|m| m.get("content"))
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string())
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
}
