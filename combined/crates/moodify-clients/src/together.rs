//! Together listening-session protocol values. Port of the pure parts of
//! `TogetherSession`: room-state build/parse (track shape, settings,
//! queue hash) and message builders. The host is the playback authority;
//! guests follow `RoomState`.

use moodify_core::Track;
use serde_json::{json, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    None,
    Host,
    Guest,
}

#[derive(Clone, Debug, Default)]
pub struct Participant {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug)]
pub struct RoomSettings {
    pub allow_guests_to_add_tracks: bool,
    pub allow_guests_to_control_playback: bool,
    pub require_host_approval_to_join: bool,
}

impl Default for RoomSettings {
    fn default() -> Self {
        RoomSettings {
            allow_guests_to_add_tracks: true,
            allow_guests_to_control_playback: false,
            require_host_approval_to_join: false,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct RoomState {
    pub session_id: String,
    pub host_id: String,
    pub participants: Vec<Participant>,
    pub settings: RoomSettings,
    pub queue: Vec<Track>,
    pub current_index: i32,
    pub is_playing: bool,
    pub position_ms: i64,
}

pub fn track_to_together(track: &Track) -> Value {
    json!({
        "id": track.id,
        "title": track.title,
        "artists": [track.artist],
        "durationSec": track.duration_sec,
        "thumbnailUrl": track.artwork_url,
    })
}

pub fn track_from_together(value: &Value) -> Option<Track> {
    let obj = value.as_object()?;
    let id = obj.get("id")?.as_str().unwrap_or_default().to_string();
    if id.is_empty() {
        return None;
    }
    let artist = obj
        .get("artists")
        .and_then(|v| v.as_array())
        .and_then(|a| a.first())
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    Some(Track {
        id,
        title: obj
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string(),
        artist,
        duration_sec: obj.get("durationSec").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
        artwork_url: obj
            .get("thumbnailUrl")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string(),
        ..Default::default()
    })
}

fn queue_hash(ids: &[String]) -> String {
    // C++ hashes the joined ids with qHash (hex). Change detection only
    // needs stability within a build; FNV-1a keeps that contract here.
    let joined = ids.join("|");
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in joined.bytes() {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:x}")
}

pub struct RoomStateInput<'a> {
    pub session_id: &'a str,
    pub host_id: &'a str,
    pub participants: &'a [Participant],
    pub settings: &'a RoomSettings,
    pub queue: &'a [Track],
    pub current_index: i32,
    pub is_playing: bool,
    pub position_ms: i64,
}

pub fn build_room_state(input: &RoomStateInput<'_>) -> Value {
    let RoomStateInput {
        session_id,
        host_id,
        participants,
        settings,
        queue,
        current_index,
        is_playing,
        position_ms,
    } = input;
    let participants = *participants;
    let settings = *settings;
    let queue = *queue;
    let current_index = *current_index;
    let is_playing = *is_playing;
    let position_ms = *position_ms;
    let mut ids: Vec<String> = Vec::new();
    let mut queue_json = Vec::new();
    for track in queue {
        if track.id.is_empty() {
            continue;
        }
        ids.push(track.id.clone());
        queue_json.push(track_to_together(track));
    }
    json!({
        "sessionId": session_id,
        "hostId": host_id,
        "participants": participants.iter().map(|p| json!({"id": p.id, "name": p.name})).collect::<Vec<_>>(),
        "settings": {
            "allowGuestsToAddTracks": settings.allow_guests_to_add_tracks,
            "allowGuestsToControlPlayback": settings.allow_guests_to_control_playback,
            "requireHostApprovalToJoin": settings.require_host_approval_to_join,
        },
        "queue": queue_json,
        "queueHash": queue_hash(&ids),
        "currentIndex": current_index,
        "isPlaying": is_playing,
        "positionMs": position_ms,
    })
}

pub fn parse_room_state(value: &Value) -> Option<RoomState> {
    let obj = value.as_object()?;
    let get = |k: &str| obj.get(k).cloned().unwrap_or(Value::Null);
    let participants = get("participants")
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|p| p.as_object())
                .map(|p| Participant {
                    id: p
                        .get("id")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string(),
                    name: p
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string(),
                })
                .collect()
        })
        .unwrap_or_default();
    let settings_obj = get("settings");
    let settings = RoomSettings {
        allow_guests_to_add_tracks: settings_obj
            .get("allowGuestsToAddTracks")
            .and_then(|v| v.as_bool())
            .unwrap_or(true),
        allow_guests_to_control_playback: settings_obj
            .get("allowGuestsToControlPlayback")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        require_host_approval_to_join: settings_obj
            .get("requireHostApprovalToJoin")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
    };
    let queue = get("queue")
        .as_array()
        .map(|arr| arr.iter().filter_map(track_from_together).collect())
        .unwrap_or_default();
    Some(RoomState {
        session_id: get("sessionId").as_str().unwrap_or_default().to_string(),
        host_id: get("hostId").as_str().unwrap_or_default().to_string(),
        participants,
        settings,
        queue,
        current_index: get("currentIndex").as_i64().unwrap_or(-1) as i32,
        is_playing: get("isPlaying").as_bool().unwrap_or(false),
        position_ms: get("positionMs").as_i64().unwrap_or(0),
    })
}

pub fn control_request_message(action: &str, participant_id: &str) -> Value {
    json!({
        "type": "control_request",
        "action": action,
        "participantId": participant_id,
    })
}

pub fn add_track_request_message(participant_id: &str, track: &Track) -> Value {
    json!({
        "type": "add_track_request",
        "participantId": participant_id,
        "track": track_to_together(track),
    })
}

pub fn join_decision_message(participant_id: &str, approved: bool) -> Value {
    json!({
        "type": "join_decision",
        "participantId": participant_id,
        "approved": approved,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn room_state_round_trip() {
        let queue = vec![
            Track {
                id: "v1".into(),
                title: "One".into(),
                artist: "Artist".into(),
                duration_sec: 180,
                artwork_url: "https://x/a.jpg".into(),
                ..Default::default()
            },
            Track {
                id: "".into(),
                title: "SkipEmptyId".into(),
                ..Default::default()
            },
        ];
        let settings = RoomSettings {
            allow_guests_to_add_tracks: true,
            allow_guests_to_control_playback: true,
            require_host_approval_to_join: false,
        };
        let participants = vec![Participant {
            id: "p1".into(),
            name: "Host".into(),
        }];
        let state = build_room_state(&RoomStateInput {
            session_id: "sess",
            host_id: "p1",
            participants: &participants,
            settings: &settings,
            queue: &queue,
            current_index: 0,
            is_playing: true,
            position_ms: 42_000,
        });
        assert_eq!(state["queue"].as_array().unwrap().len(), 1);
        assert!(!state["queueHash"].as_str().unwrap().is_empty());
        let parsed = parse_room_state(&state).expect("parse");
        assert_eq!(parsed.session_id, "sess");
        assert!(parsed.is_playing);
        assert_eq!(parsed.position_ms, 42_000);
        assert_eq!(parsed.queue[0].title, "One");
        assert!(parsed.settings.allow_guests_to_control_playback);
    }
}
