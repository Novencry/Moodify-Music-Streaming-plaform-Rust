//! Backup/restore bundle. Port of `src/services/BackupService.cpp`:
//! one stored ZIP holding a VACUUM snapshot of the library, profile +
//! avatar, history/session files and exported settings, plus a
//! manifest.json with per-file SHA-256s verified on restore. Restore is
//! staged into a pending directory and applied at next launch.

use crate::library::{now_secs, LocalLibrary};
use crate::profile::UserProfile;
use crate::settings::SettingsStore;
use crate::zip_archive::{read_stored_zip, write_stored_zip, ZipEntry};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Default)]
pub struct BackupResult {
    pub ok: bool,
    pub error: String,
}

impl BackupResult {
    fn failure(error: impl Into<String>) -> Self {
        BackupResult {
            ok: false,
            error: error.into(),
        }
    }
    fn success() -> Self {
        BackupResult {
            ok: true,
            error: String::new(),
        }
    }
}

fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

fn read_file_bytes(path: &Path) -> Vec<u8> {
    std::fs::read(path).unwrap_or_default()
}

fn vacuum_database_copy(source: &Path, dest: &Path) -> Result<(), String> {
    let conn = rusqlite::Connection::open(source)
        .map_err(|e| format!("Could not open library database: {e}"))?;
    let dest_s = dest.to_string_lossy().replace('\'', "''");
    conn.execute_batch(&format!("VACUUM INTO '{dest_s}'"))
        .map_err(|e| format!("Database snapshot failed: {e}"))
}

fn export_settings_json(settings: &SettingsStore) -> Vec<u8> {
    let mut root = Map::new();
    for (key, value) in settings.all_entries() {
        if let Some(json) = value.to_json() {
            root.insert(key, json);
        }
    }
    serde_json::to_vec(&Value::Object(root)).unwrap_or_default()
}

fn atomic_write_file(path: &Path, bytes: &[u8]) -> bool {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    if std::fs::write(&tmp, bytes).is_err() {
        return false;
    }
    match std::fs::rename(&tmp, path) {
        Ok(()) => true,
        Err(_) => {
            // Windows rename over an existing file can fail on some
            // filesystems; fall back to remove-then-rename.
            let _ = std::fs::remove_file(path);
            std::fs::rename(&tmp, path).is_ok()
        }
    }
}

fn move_file(from: &Path, to: &Path) -> bool {
    if let Some(parent) = to.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::remove_file(to);
    if std::fs::rename(from, to).is_ok() {
        return true;
    }
    if std::fs::copy(from, to).is_ok() {
        let _ = std::fs::remove_file(from);
        true
    } else {
        false
    }
}

pub fn pending_restore_directory(app_data_dir: &Path) -> PathBuf {
    app_data_dir.join("restore-pending")
}

pub fn export_to(
    zip_path: &Path,
    library: &LocalLibrary,
    profile: &UserProfile,
    settings: &SettingsStore,
    app_data_dir: &Path,
) -> BackupResult {
    let staging = std::env::temp_dir().join(format!(
        "moodify-backup-{}-{}",
        std::process::id(),
        now_secs()
    ));
    if std::fs::create_dir_all(&staging).is_err() {
        return BackupResult::failure("Could not create a temporary staging directory");
    }
    let result = export_inner(zip_path, library, profile, settings, app_data_dir, &staging);
    let _ = std::fs::remove_dir_all(&staging);
    result
}

fn export_inner(
    zip_path: &Path,
    library: &LocalLibrary,
    profile: &UserProfile,
    settings: &SettingsStore,
    app_data_dir: &Path,
    staging: &Path,
) -> BackupResult {
    let db_snapshot = staging.join("moodify.db");
    if let Err(error) = vacuum_database_copy(library.database_path(), &db_snapshot) {
        return BackupResult::failure(error);
    }
    let mut entries: Vec<ZipEntry> = vec![ZipEntry {
        name: "moodify.db".into(),
        data: read_file_bytes(&db_snapshot),
    }];

    let append_if_exists = |entries: &mut Vec<ZipEntry>, path: &Path, entry_name: &str| {
        if path.exists() {
            entries.push(ZipEntry {
                name: entry_name.to_string(),
                data: read_file_bytes(path),
            });
        }
    };
    append_if_exists(&mut entries, profile.profile_path(), "profile.json");
    if !profile.avatar_path().is_empty() {
        let avatar = Path::new(profile.avatar_path());
        if avatar.exists() {
            let suffix = avatar
                .extension()
                .map(|e| e.to_string_lossy().into_owned())
                .unwrap_or_default();
            let entry_name = if suffix.is_empty() {
                "avatar".to_string()
            } else {
                format!("avatar.{suffix}")
            };
            entries.push(ZipEntry {
                name: entry_name,
                data: read_file_bytes(avatar),
            });
        }
    }
    append_if_exists(
        &mut entries,
        &app_data_dir.join("play-history.json"),
        "play-history.json",
    );
    append_if_exists(
        &mut entries,
        &app_data_dir.join("playback-session.json"),
        "playback-session.json",
    );
    entries.push(ZipEntry {
        name: "settings.json".into(),
        data: export_settings_json(settings),
    });

    let mut manifest = Map::new();
    manifest.insert("format".into(), Value::from("moodify-backup"));
    manifest.insert("version".into(), Value::from(1));
    manifest.insert("createdSecs".into(), Value::from(now_secs()));
    manifest.insert("appVersion".into(), Value::from(env!("CARGO_PKG_VERSION")));
    let files: Vec<Value> = entries
        .iter()
        .map(|e| {
            let mut info = Map::new();
            info.insert("name".into(), Value::from(e.name.clone()));
            info.insert("sha256".into(), Value::from(sha256_hex(&e.data)));
            Value::Object(info)
        })
        .collect();
    manifest.insert("files".into(), Value::Array(files));
    entries.push(ZipEntry {
        name: "manifest.json".into(),
        data: serde_json::to_vec(&Value::Object(manifest)).unwrap_or_default(),
    });

    let zip_bytes = match write_stored_zip(&entries) {
        Ok(z) => z,
        Err(e) => return BackupResult::failure(e),
    };
    if !atomic_write_file(zip_path, &zip_bytes) {
        return BackupResult::failure(format!("Could not write {}", zip_path.display()));
    }
    BackupResult::success()
}

pub fn stage_restore(zip_path: &Path, pending_dir: &Path) -> BackupResult {
    let zip_bytes = read_file_bytes(zip_path);
    if zip_bytes.is_empty() {
        return BackupResult::failure(format!("Could not read {}", zip_path.display()));
    }
    let entries = match read_stored_zip(&zip_bytes) {
        Ok(e) => e,
        Err(e) => return BackupResult::failure(e),
    };
    let Some(manifest_entry) = entries.iter().find(|e| e.name == "manifest.json") else {
        return BackupResult::failure("Not a Moodify backup (no manifest.json)");
    };
    let Ok(manifest_value) = serde_json::from_slice::<Value>(&manifest_entry.data) else {
        return BackupResult::failure("Not a Moodify backup (bad manifest)");
    };
    let Some(manifest) = manifest_value.as_object() else {
        return BackupResult::failure("Not a Moodify backup (bad manifest)");
    };
    if manifest.get("format").and_then(|v| v.as_str()) != Some("moodify-backup") {
        return BackupResult::failure("Not a Moodify backup (bad manifest)");
    }
    if manifest
        .get("version")
        .and_then(|v| v.as_i64())
        .unwrap_or(0)
        != 1
    {
        return BackupResult::failure("Unsupported backup version");
    }
    if let Some(files) = manifest.get("files").and_then(|v| v.as_array()) {
        for file_value in files {
            let Some(info) = file_value.as_object() else {
                continue;
            };
            let name = info
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            let expected = info
                .get("sha256")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            let Some(found) = entries.iter().find(|e| e.name == name) else {
                return BackupResult::failure(format!("Backup is missing {name}"));
            };
            if !expected.is_empty() && sha256_hex(&found.data) != expected {
                return BackupResult::failure(format!(
                    "Checksum mismatch for {name} — backup is corrupt"
                ));
            }
        }
    }

    let _ = std::fs::remove_dir_all(pending_dir);
    if std::fs::create_dir_all(pending_dir).is_err() {
        return BackupResult::failure("Could not create staging directory");
    }
    for entry in &entries {
        if entry.name == "manifest.json" {
            continue;
        }
        let target = pending_dir.join(&entry.name);
        if !atomic_write_file(&target, &entry.data) {
            return BackupResult::failure(format!("Could not stage {}", entry.name));
        }
    }
    let mut pending = Map::new();
    pending.insert("stagedSecs".into(), Value::from(now_secs()));
    let _ = atomic_write_file(
        &pending_dir.join("pending.json"),
        &serde_json::to_vec(&Value::Object(pending)).unwrap_or_default(),
    );
    BackupResult::success()
}

pub fn apply_pending_restore_if_any(
    pending_dir: &Path,
    app_data_dir: &Path,
    settings: &SettingsStore,
) -> bool {
    let marker = pending_dir.join("pending.json");
    if !marker.exists() {
        return false;
    }
    if std::fs::create_dir_all(app_data_dir).is_err() {
        return false;
    }
    let move_if_staged = |entry_name: &str, target: &Path| {
        let staged = pending_dir.join(entry_name);
        if staged.exists() {
            move_file(&staged, target);
        }
    };

    let db_target = app_data_dir.join("moodify.db");
    move_if_staged("moodify.db", &db_target);
    let _ = std::fs::remove_file(PathBuf::from(format!("{}-wal", db_target.display())));
    let _ = std::fs::remove_file(PathBuf::from(format!("{}-shm", db_target.display())));
    move_if_staged("profile.json", &app_data_dir.join("profile.json"));
    move_if_staged("play-history.json", &app_data_dir.join("play-history.json"));
    move_if_staged(
        "playback-session.json",
        &app_data_dir.join("playback-session.json"),
    );

    if let Ok(entries) = std::fs::read_dir(pending_dir) {
        let names: Vec<String> = entries
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        for name in names {
            if name.starts_with("avatar.") {
                move_if_staged(&name, &app_data_dir.join(&name));
            }
        }
    }

    let settings_path = pending_dir.join("settings.json");
    if settings_path.exists() {
        if let Ok(value) = serde_json::from_slice::<Value>(&read_file_bytes(&settings_path)) {
            if let Some(obj) = value.as_object() {
                for (key, json_value) in obj {
                    apply_json_setting(settings, key, json_value);
                }
            }
        }
    }

    let _ = std::fs::remove_dir_all(pending_dir);
    true
}

fn apply_json_setting(settings: &SettingsStore, key: &str, value: &Value) {
    match value {
        Value::String(s) => settings.set_string(key, s),
        Value::Bool(b) => settings.set_bool(key, *b),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                if i >= i32::MIN as i64 && i <= i32::MAX as i64 {
                    settings.set_i32(key, i as i32);
                } else {
                    settings.set_i64(key, i);
                }
            } else if let Some(f) = n.as_f64() {
                settings.set_f64(key, f);
            }
        }
        Value::Array(items) => {
            let strings: Vec<String> = items
                .iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect();
            if strings.len() == items.len() {
                settings.set_string_list(key, &strings);
            }
        }
        _ => {}
    }
}
