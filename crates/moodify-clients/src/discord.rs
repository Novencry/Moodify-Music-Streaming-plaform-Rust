//! Discord rich presence: OAuth builders, IPC framing and activity
//! payloads. Port of `DiscordRichPresence` protocol pieces (the live
//! pipe loop is exercised in-app; framing/builders are unit-tested).

use serde_json::{json, Map, Value};
use std::io::{Read, Write};

pub const DEFAULT_APPLICATION_ID: &str = "1471077862894207160";
pub const AUTHORIZE_URL: &str = "https://discord.com/oauth2/authorize";
pub const TOKEN_URL: &str = "https://discord.com/api/oauth2/token";
pub const USER_URL: &str = "https://discord.com/api/v10/users/@me";
pub const AUTH_SCOPE: &str = "openid identify sdk.social_layer_presence";
pub const MAX_IMAGE_URL_CHARS: usize = 256;
const MAX_FIELD_CHARS: usize = 128;
const MIN_FIELD_CHARS: usize = 2;
pub const PIPE_COUNT: usize = 10;

pub fn redirect_uri_for(application_id: &str) -> String {
    format!("discord-{application_id}:/authorize/callback")
}

pub fn authorize_url(application_id: &str, state: &str, code_challenge: &str) -> String {
    let mut url = reqwest::Url::parse(AUTHORIZE_URL).unwrap();
    {
        let mut pairs = url.query_pairs_mut();
        pairs
            .append_pair("response_type", "code")
            .append_pair("client_id", application_id)
            .append_pair("redirect_uri", &redirect_uri_for(application_id))
            .append_pair("scope", AUTH_SCOPE)
            .append_pair("state", state)
            .append_pair("code_challenge", code_challenge)
            .append_pair("code_challenge_method", "S256");
    }
    url.to_string()
}

/// The C++ `fitField`: simplified whitespace, fallback when empty,
/// ellipsis-truncate at 128 chars, pad-right with spaces below 2 chars.
pub fn fit_field(raw: &str, fallback: &str) -> String {
    let mut text = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.is_empty() {
        text = fallback.to_string();
    }
    if text.is_empty() {
        return text;
    }
    if text.chars().count() > MAX_FIELD_CHARS {
        let keep = MAX_FIELD_CHARS - 1;
        text = text.chars().take(keep).collect::<String>() + "…";
    }
    while text.chars().count() < MIN_FIELD_CHARS {
        text.push(' ');
    }
    text
}

pub fn build_activity(
    title: &str,
    artist: &str,
    album: &str,
    started_epoch_sec: i64,
    artwork_url: &str,
    duration_sec: i32,
) -> Value {
    let mut activity = Map::new();
    activity.insert("type".into(), Value::from(2)); // Listening
    activity.insert("name".into(), Value::from("Moodify"));
    activity.insert(
        "details".into(),
        Value::from(fit_field(title, "Unknown title")),
    );
    let state = if artist.trim().is_empty() {
        "Unknown artist".to_string()
    } else {
        format!("by {artist}")
    };
    activity.insert("state".into(), Value::from(fit_field(&state, "")));

    let mut assets = Map::new();
    if (artwork_url.starts_with("http://") || artwork_url.starts_with("https://"))
        && artwork_url.chars().count() <= MAX_IMAGE_URL_CHARS
    {
        assets.insert("large_image".into(), Value::from(artwork_url));
    }
    if !album.trim().is_empty() {
        assets.insert(
            "large_text".into(),
            Value::from(fit_field(&format!("on {album}"), "")),
        );
    }
    if !assets.is_empty() {
        activity.insert("assets".into(), Value::Object(assets));
    }
    if started_epoch_sec > 0 && duration_sec > 0 {
        let mut timestamps = Map::new();
        timestamps.insert("start".into(), Value::from(started_epoch_sec));
        timestamps.insert(
            "end".into(),
            Value::from(started_epoch_sec + duration_sec as i64),
        );
        activity.insert("timestamps".into(), Value::Object(timestamps));
    }
    Value::Object(activity)
}

pub fn set_activity_frame(
    pid: u32,
    activity: &Value,
    nonce: &str,
    join_secret: Option<&str>,
    party_id: Option<&str>,
    party_size: i32,
) -> Value {
    let mut activity = activity.clone();
    if let Some(secret) = join_secret {
        if !secret.is_empty() {
            if let Some(obj) = activity.as_object_mut() {
                let mut secrets = Map::new();
                secrets.insert("join".into(), Value::from(secret));
                obj.insert("secrets".into(), Value::Object(secrets));
                if let Some(party) = party_id {
                    if !party.is_empty() {
                        let mut p = Map::new();
                        p.insert("id".into(), Value::from(party));
                        p.insert("size".into(), json!([party_size, 8]));
                        obj.insert("party".into(), Value::Object(p));
                    }
                }
            }
        }
    }
    json!({
        "cmd": "SET_ACTIVITY",
        "args": {"pid": pid, "activity": activity},
        "evt": Value::Null,
        "nonce": nonce,
    })
}

/// IPC frame: opcode u32 LE + length u32 LE + JSON payload.
pub fn encode_frame(opcode: u32, payload_json: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + payload_json.len());
    out.extend_from_slice(&opcode.to_le_bytes());
    out.extend_from_slice(&(payload_json.len() as u32).to_le_bytes());
    out.extend_from_slice(payload_json.as_bytes());
    out
}

pub fn decode_frame(bytes: &[u8]) -> Option<(u32, Value)> {
    if bytes.len() < 8 {
        return None;
    }
    let opcode = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    let len = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as usize;
    if bytes.len() < 8 + len {
        return None;
    }
    let value: Value = serde_json::from_slice(&bytes[8..8 + len]).ok()?;
    Some((opcode, value))
}

pub fn handshake_frame(client_id: &str) -> Vec<u8> {
    let payload = json!({"v": 1, "client_id": client_id}).to_string();
    encode_frame(0, &payload)
}

#[cfg(windows)]
pub fn connect_first_pipe() -> Option<std::fs::File> {
    for i in 0..PIPE_COUNT {
        let path = format!(r"\\.\pipe\discord-ipc-{i}");
        if let Ok(file) = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
        {
            return Some(file);
        }
    }
    None
}

#[cfg(windows)]
pub fn write_frame(file: &mut std::fs::File, frame: &[u8]) -> std::io::Result<()> {
    file.write_all(frame)?;
    file.flush()
}

#[cfg(windows)]
pub fn read_frame(file: &mut std::fs::File) -> Option<(u32, Value)> {
    let mut header = [0u8; 8];
    file.read_exact(&mut header).ok()?;
    let opcode = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
    let len = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
    let mut payload = vec![0u8; len];
    file.read_exact(&mut payload).ok()?;
    let value: Value = serde_json::from_slice(&payload).ok()?;
    Some((opcode, value))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_field_rules() {
        assert_eq!(fit_field("", "Unknown title"), "Unknown title");
        assert_eq!(fit_field("a", ""), "a ");
        let long = "x".repeat(200);
        let fitted = fit_field(&long, "");
        assert_eq!(fitted.chars().count(), 128);
        assert!(fitted.ends_with('…'));
    }

    #[test]
    fn activity_shape() {
        let act = build_activity("Song", "Artist", "Album", 1000, "https://x/cover.jpg", 200);
        assert_eq!(act["type"], 2);
        assert_eq!(act["details"], "Song");
        assert_eq!(act["state"], "by Artist");
        assert_eq!(act["assets"]["large_image"], "https://x/cover.jpg");
        assert_eq!(act["timestamps"]["end"], 1200);
        let frame = set_activity_frame(42, &act, "nonce-1", Some("secret"), Some("party1"), 2);
        assert_eq!(frame["cmd"], "SET_ACTIVITY");
        assert_eq!(frame["args"]["activity"]["secrets"]["join"], "secret");
    }

    #[test]
    fn frame_round_trip() {
        let bytes = encode_frame(1, r#"{"cmd":"SET_ACTIVITY"}"#);
        let (op, value) = decode_frame(&bytes).expect("frame decodes");
        assert_eq!(op, 1);
        assert_eq!(value["cmd"], "SET_ACTIVITY");
        assert!(decode_frame(b"\x01\x02").is_none());
        assert_eq!(redirect_uri_for("123"), "discord-123:/authorize/callback");
        let url = authorize_url("123", "state1", "challenge1");
        assert!(url.contains("client_id=123"));
        assert!(url.contains("code_challenge_method=S256"));
    }
}
