//! Always-on anonymous diagnostics. Port of
//! `src/services/DiagnosticsReporter.*` (payload shape, log scrubbing,
//! outbox queueing). There is deliberately no on/off setting; reports
//! queue in `<app-data>/diagnostics-outbox` until an endpoint appears
//! (`MOODIFY_DIAGNOSTICS_ENDPOINT` env or `moodify/diagnostics/endpoint`
//! setting). Never includes history, file contents or secrets.

use serde_json::{Map, Value};
use std::path::{Path, PathBuf};

pub const CLEAN_EXIT_KEY: &str = "moodify/diagnostics/cleanExit";
pub const ENDPOINT_KEY: &str = "moodify/diagnostics/endpoint";
pub const INSTALL_ID_KEY: &str = "moodify/diagnostics/installId";

#[derive(Clone, Debug, Default)]
pub struct DeviceInfo {
    pub primary_screen_width: i32,
    pub primary_screen_height: i32,
    pub screens: i32,
    pub audio_output: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct SnapshotCounts {
    pub playlists: usize,
    pub liked_tracks: usize,
    pub downloads: usize,
    pub podcast_subscriptions: usize,
}

pub fn diagnostics_endpoint(settings: &moodify_storage::SettingsStore) -> String {
    if let Ok(env) = std::env::var("MOODIFY_DIAGNOSTICS_ENDPOINT") {
        if !env.trim().is_empty() {
            return env;
        }
    }
    settings.get_string(ENDPOINT_KEY).unwrap_or_default()
}

/// Scrubber: home path → `~`, app-data path → `<appdata>`, URL query
/// strings stripped (signed URLs must not leave the device).
pub fn scrub_log_text(text: &str, home: &str, app_data: &str) -> String {
    let mut scrubbed = text.to_string();
    if !home.is_empty() {
        scrubbed = scrubbed.replace(home, "~");
    }
    if !app_data.is_empty() {
        scrubbed = scrubbed.replace(app_data, "<appdata>");
    }
    // (https?://[^\s?'"]+)\?[^\s'"]*  ->  $1
    let mut out = String::with_capacity(scrubbed.len());
    let bytes: Vec<char> = scrubbed.chars().collect();
    let mut i = 0usize;
    while i < bytes.len() {
        if starts_with_at(&bytes, i, "http://") || starts_with_at(&bytes, i, "https://") {
            let mut j = i;
            while j < bytes.len()
                && !bytes[j].is_whitespace()
                && bytes[j] != '?'
                && bytes[j] != '\''
                && bytes[j] != '"'
            {
                j += 1;
            }
            out.extend(&bytes[i..j]);
            if j < bytes.len() && bytes[j] == '?' {
                while j < bytes.len() && !bytes[j].is_whitespace() {
                    j += 1;
                }
            }
            i = j;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    out
}

fn starts_with_at(chars: &[char], at: usize, needle: &str) -> bool {
    let n: Vec<char> = needle.chars().collect();
    at + n.len() <= chars.len() && chars[at..at + n.len()] == n[..]
}

pub struct SnapshotInput<'a> {
    pub install_id: &'a str,
    pub crashed_last_session: bool,
    pub device: &'a DeviceInfo,
    pub counts: &'a SnapshotCounts,
    pub offline_only: bool,
    pub font_scale: f64,
    pub log_tail: &'a str,
    pub home: &'a str,
    pub app_data: &'a str,
}

pub fn collect_snapshot(input: &SnapshotInput<'_>) -> Value {
    let SnapshotInput {
        install_id,
        crashed_last_session,
        device,
        counts,
        offline_only,
        font_scale,
        log_tail,
        home,
        app_data,
    } = input;
    let install_id = *install_id;
    let crashed_last_session = *crashed_last_session;
    let offline_only = *offline_only;
    let font_scale = *font_scale;
    let log_tail = *log_tail;
    let home = *home;
    let app_data = *app_data;
    let mut snapshot = Map::new();
    snapshot.insert("appVersion".into(), Value::from(env!("CARGO_PKG_VERSION")));
    snapshot.insert("qtVersion".into(), Value::from("rust-glass-0.4.0"));
    snapshot.insert("os".into(), Value::from(std::env::consts::OS));
    snapshot.insert("kernelType".into(), Value::from(std::env::consts::OS));
    snapshot.insert(
        "cpuArchitecture".into(),
        Value::from(std::env::consts::ARCH),
    );
    snapshot.insert("installId".into(), Value::from(install_id));
    snapshot.insert(
        "collectedSecs".into(),
        Value::from(moodify_storage::library::now_secs()),
    );
    snapshot.insert(
        "crashedLastSession".into(),
        Value::from(crashed_last_session),
    );

    let mut device_obj = Map::new();
    if device.primary_screen_width > 0 {
        device_obj.insert(
            "primaryScreenWidth".into(),
            Value::from(device.primary_screen_width),
        );
        device_obj.insert(
            "primaryScreenHeight".into(),
            Value::from(device.primary_screen_height),
        );
    }
    device_obj.insert("screens".into(), Value::from(device.screens));
    if let Some(audio) = &device.audio_output {
        device_obj.insert("audioOutput".into(), Value::from(audio.clone()));
    }
    snapshot.insert("device".into(), Value::Object(device_obj));

    let mut counts_obj = Map::new();
    counts_obj.insert("playlists".into(), Value::from(counts.playlists));
    counts_obj.insert("likedTracks".into(), Value::from(counts.liked_tracks));
    counts_obj.insert("downloads".into(), Value::from(counts.downloads));
    counts_obj.insert(
        "podcastSubscriptions".into(),
        Value::from(counts.podcast_subscriptions),
    );
    snapshot.insert("counts".into(), Value::Object(counts_obj));

    let mut settings_obj = Map::new();
    settings_obj.insert("offlineOnly".into(), Value::from(offline_only));
    if let Some(f) = serde_json::Number::from_f64(font_scale) {
        settings_obj.insert("fontScale".into(), Value::Number(f));
    }
    snapshot.insert("settings".into(), Value::Object(settings_obj));

    if !log_tail.is_empty() {
        snapshot.insert(
            "logTail".into(),
            Value::from(scrub_log_text(log_tail, home, app_data)),
        );
    }
    Value::Object(snapshot)
}

pub fn outbox_directory(app_data_dir: &Path) -> PathBuf {
    app_data_dir.join("diagnostics-outbox")
}

pub fn queue_report(outbox: &Path, snapshot: &Value) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(outbox)?;
    let stamp = moodify_storage::library::now_ms();
    let name = format!("diag-{stamp}-{}.json", std::process::id());
    let path = outbox.join(name);
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    std::fs::write(&tmp, serde_json::to_vec(snapshot).unwrap_or_default())?;
    std::fs::rename(&tmp, &path)?;
    Ok(path)
}

/// Startup bookkeeping mirroring the C++ constructor: returns
/// (install_id, crashed_last_session) and marks this session unclean
/// until `mark_clean_exit` runs at quit.
pub fn begin_session(settings: &moodify_storage::SettingsStore) -> (String, bool) {
    let had_install_id = settings.contains(INSTALL_ID_KEY);
    let install_id = match settings.get_string(INSTALL_ID_KEY) {
        Some(id) if !id.is_empty() => id,
        _ => {
            let generated = format!(
                "{:016x}-{:04x}-4{:03x}-{:04x}-{:012x}",
                moodify_storage::library::now_ms() as u64,
                std::process::id() as u32 & 0xFFFF,
                (moodify_storage::library::now_ms() as u32) & 0xFFF,
                (std::process::id() as u32).wrapping_mul(2654435761) & 0xFFFF,
                (moodify_storage::library::now_ms() as u64).wrapping_mul(0x9E3779B97F4A7C15)
                    & 0xFFFFFFFFFFFF
            );
            settings.set_string(INSTALL_ID_KEY, &generated);
            generated
        }
    };
    let crashed = had_install_id && !settings.get_bool(CLEAN_EXIT_KEY).unwrap_or(true);
    settings.set_bool(CLEAN_EXIT_KEY, false);
    (install_id, crashed)
}

pub fn mark_clean_exit(settings: &moodify_storage::SettingsStore) {
    settings.set_bool(CLEAN_EXIT_KEY, true);
}

/// Posts every queued report; deletes files the endpoint accepted.
pub async fn flush_outbox(
    client: &reqwest::Client,
    endpoint: &str,
    outbox: &Path,
) -> std::io::Result<usize> {
    if endpoint.trim().is_empty() {
        return Ok(0);
    }
    let mut sent = 0usize;
    let Ok(entries) = std::fs::read_dir(outbox) else {
        return Ok(0);
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().map(|e| e == "json").unwrap_or(false) {
            let bytes = std::fs::read(&path).unwrap_or_default();
            let ok = client
                .post(endpoint)
                .header("Content-Type", "application/json")
                .body(bytes)
                .send()
                .await
                .map(|r| r.status().is_success())
                .unwrap_or(false);
            if ok {
                let _ = std::fs::remove_file(&path);
                sent += 1;
            }
        }
    }
    Ok(sent)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrub_removes_home_appdata_and_queries() {
        let text = "failed at C:\\Users\\alex\\Music\\x.mp3 url=https://cdn.example/a.m4a?sig=secret&exp=1 done";
        let out = scrub_log_text(
            text,
            r"C:\Users\alex",
            r"C:\Users\alex\AppData\Roaming\MusicPlayer",
        );
        assert!(!out.contains("alex"), "home scrubbed: {out}");
        assert!(
            out.contains("https://cdn.example/a.m4a done"),
            "query stripped: {out}"
        );
        assert!(!out.contains("sig=secret"));
    }

    #[test]
    fn snapshot_shape_has_no_titles_or_paths() {
        let snap = collect_snapshot(&SnapshotInput {
            install_id: "install-1",
            crashed_last_session: true,
            device: &DeviceInfo {
                primary_screen_width: 1920,
                primary_screen_height: 1080,
                screens: 1,
                audio_output: Some("Speakers".into()),
            },
            counts: &SnapshotCounts {
                playlists: 3,
                liked_tracks: 10,
                downloads: 2,
                podcast_subscriptions: 1,
            },
            offline_only: false,
            font_scale: 1.0,
            log_tail: "log line from C:\\Users\\alex\\x.log",
            home: r"C:\Users\alex",
            app_data: r"C:\Users\alex\AppData\Roaming\MusicPlayer",
        });
        let obj = snap.as_object().unwrap();
        assert_eq!(obj.get("crashedLastSession"), Some(&Value::Bool(true)));
        assert_eq!(obj["counts"]["playlists"], Value::from(3));
        let tail = obj
            .get("logTail")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        assert!(!tail.contains("alex"));
        assert!(tail.contains("~"));
    }

    #[test]
    fn outbox_queue_round_trip() {
        let dir = std::env::temp_dir().join(format!("moodify-diag-test-{}", std::process::id()));
        let outbox = outbox_directory(&dir);
        let snap = serde_json::json!({"appVersion": "0.1.0"});
        let path = queue_report(&outbox, &snap).expect("queue");
        assert!(path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
