//! Notification items + persistence. Port of the item store in
//! `NotificationService` (the bell popover's data layer): items are
//! persisted in QSettings under `moodify/notifications/items` as one
//! compact JSON array with short keys (id/cat/title/sub/target/
//! artist/art/ts/read), newest first, capped at 30. The chart/release
//! network refresh that feeds the store in C++ is not ported; items
//! arrive from the update checker and toast activations.

use moodify_storage::SettingsStore;
use serde_json::{json, Value};

pub const ITEMS_KEY: &str = "moodify/notifications/items";
pub const SEEN_CHART_KEY: &str = "moodify/notifications/seenChart";
pub const SEEN_NUMBER_ONES_KEY: &str = "moodify/notifications/seenNumberOnes";
pub const SEEN_RELEASES_KEY: &str = "moodify/notifications/seenReleases";
pub const CHART_NUMBER_ONE_KEY: &str = "moodify/notifications/chartNumberOne";
pub const MAX_ITEMS: usize = 30;
pub const MAX_SEEN: usize = 500;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NotificationCategory {
    NewRelease,
    #[default]
    TopChart,
    AppUpdate,
}

impl NotificationCategory {
    pub fn name(self) -> &'static str {
        match self {
            NotificationCategory::NewRelease => "release",
            NotificationCategory::TopChart => "chart",
            NotificationCategory::AppUpdate => "update",
        }
    }

    pub fn from_name(name: &str) -> Self {
        match name {
            "release" => NotificationCategory::NewRelease,
            "update" => NotificationCategory::AppUpdate,
            _ => NotificationCategory::TopChart,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            NotificationCategory::NewRelease => "New releases",
            NotificationCategory::TopChart => "Top charts",
            NotificationCategory::AppUpdate => "App updates",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct NotificationItem {
    pub id: String,
    pub category: NotificationCategory,
    pub title: String,
    pub subtitle: String,
    pub target: String,
    pub artist: String,
    pub artwork_url: String,
    pub created_secs: i64,
    pub read: bool,
}

/// Launch-argument codec for Windows toast activation (ids travel as
/// base64url because the launch string is split on whitespace).
pub fn notification_launch_argument(id: &str) -> String {
    format!(
        "--notification-id={}",
        moodify_storage::b64::encode_url_no_pad(id.as_bytes())
    )
}

pub fn notification_id_from_launch_argument(argument: &str) -> Option<String> {
    let payload = argument.strip_prefix("--notification-id=")?;
    let decoded = moodify_storage::b64::decode_url_no_pad(payload)?;
    String::from_utf8(decoded).ok()
}

pub struct NotificationStore {
    settings: SettingsStore,
    items: Vec<NotificationItem>,
}

impl NotificationStore {
    pub fn new(settings: SettingsStore) -> Self {
        let mut store = NotificationStore {
            settings,
            items: Vec::new(),
        };
        store.load_items();
        store
    }

    pub fn items(&self) -> &[NotificationItem] {
        &self.items
    }

    pub fn unread_count(&self) -> i32 {
        self.items.iter().filter(|item| !item.read).count() as i32
    }

    /// Adds an item unless its id is empty or already present.
    /// Returns true when the item was newly added.
    pub fn add_notification(&mut self, item: NotificationItem) -> bool {
        if item.id.is_empty() || self.items.iter().any(|existing| existing.id == item.id) {
            return false;
        }
        let mut copy = item;
        if copy.created_secs <= 0 {
            copy.created_secs = moodify_storage::library::now_secs();
        }
        self.items.insert(0, copy);
        self.items.truncate(MAX_ITEMS);
        self.persist_items();
        true
    }

    pub fn add_update_notification(&mut self, version: &str) -> bool {
        let version = version.trim();
        if version.is_empty() {
            return false;
        }
        self.add_notification(NotificationItem {
            id: format!("update:{version}"),
            category: NotificationCategory::AppUpdate,
            title: format!("Moodify {version} is available"),
            subtitle: "Tap to download and install the update".into(),
            ..Default::default()
        })
    }

    pub fn mark_read(&mut self, id: &str) {
        let mut changed = false;
        for item in self.items.iter_mut() {
            if item.id == id && !item.read {
                item.read = true;
                changed = true;
            }
        }
        if changed {
            self.persist_items();
        }
    }

    pub fn mark_all_read(&mut self) {
        let mut changed = false;
        for item in self.items.iter_mut() {
            if !item.read {
                item.read = true;
                changed = true;
            }
        }
        if changed {
            self.persist_items();
        }
    }

    fn load_items(&mut self) {
        self.items.clear();
        let raw = self.settings.get_string(ITEMS_KEY).unwrap_or_default();
        if raw.is_empty() {
            return;
        }
        let Ok(Value::Array(array)) = serde_json::from_str::<Value>(&raw) else {
            return;
        };
        for value in &array {
            let Some(object) = value.as_object() else {
                continue;
            };
            let get_str = |key: &str| {
                object
                    .get(key)
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string()
            };
            let id = get_str("id");
            if id.is_empty() {
                continue;
            }
            self.items.push(NotificationItem {
                id,
                category: NotificationCategory::from_name(&get_str("cat")),
                title: get_str("title"),
                subtitle: get_str("sub"),
                target: get_str("target"),
                artist: get_str("artist"),
                artwork_url: get_str("art"),
                created_secs: object.get("ts").and_then(|v| v.as_i64()).unwrap_or(0),
                read: object
                    .get("read")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
            });
        }
    }

    fn persist_items(&self) {
        let array: Vec<Value> = self
            .items
            .iter()
            .map(|item| {
                json!({
                    "id": item.id,
                    "cat": item.category.name(),
                    "title": item.title,
                    "sub": item.subtitle,
                    "target": item.target,
                    "artist": item.artist,
                    "art": item.artwork_url,
                    "ts": item.created_secs,
                    "read": item.read,
                })
            })
            .collect();
        let compact = serde_json::to_string(&Value::Array(array)).unwrap_or_default();
        self.settings.set_string(ITEMS_KEY, &compact);
    }

    /// Seen-key sets persisted as a compact JSON string array,
    /// capped at `MAX_SEEN` entries (oldest dropped).
    pub fn load_seen(&self, key: &str) -> Vec<String> {
        let raw = self.settings.get_string(key).unwrap_or_default();
        if raw.is_empty() {
            return Vec::new();
        }
        match serde_json::from_str::<Value>(&raw) {
            Ok(Value::Array(array)) => array
                .iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect(),
            _ => Vec::new(),
        }
    }

    pub fn save_seen(&self, key: &str, seen: &[String]) {
        let start = seen.len().saturating_sub(MAX_SEEN);
        let array: Vec<Value> = seen[start..]
            .iter()
            .map(|entry| Value::String(entry.clone()))
            .collect();
        let compact = serde_json::to_string(&Value::Array(array)).unwrap_or_default();
        self.settings.set_string(key, &compact);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_store(tag: &str) -> (NotificationStore, String) {
        let root = format!(
            r"Software\MoodifyRustPortTest\Notif{tag}{}",
            std::process::id()
        );
        let settings = SettingsStore::with_root(root.clone());
        settings.remove(ITEMS_KEY);
        (NotificationStore::new(settings), root)
    }

    fn item(id: &str) -> NotificationItem {
        NotificationItem {
            id: id.into(),
            title: format!("Title {id}"),
            subtitle: "sub".into(),
            ..Default::default()
        }
    }

    #[test]
    fn add_and_count_unread() {
        let (mut store, _root) = test_store("add");
        assert!(store.add_notification(item("a")));
        assert!(store.add_notification(item("b")));
        assert_eq!(store.unread_count(), 2);
        // Newest first.
        assert_eq!(store.items()[0].id, "b");
    }

    #[test]
    fn duplicate_ids_are_ignored() {
        let (mut store, _root) = test_store("dup");
        assert!(store.add_notification(item("x")));
        assert!(!store.add_notification(item("x")));
        assert_eq!(store.items().len(), 1);
        assert!(!store.add_notification(item("")));
    }

    #[test]
    fn mark_read_and_all_read() {
        let (mut store, _root) = test_store("read");
        store.add_notification(item("a"));
        store.add_notification(item("b"));
        store.mark_read("a");
        assert_eq!(store.unread_count(), 1);
        store.mark_read("missing");
        assert_eq!(store.unread_count(), 1);
        store.mark_all_read();
        assert_eq!(store.unread_count(), 0);
    }

    #[test]
    fn update_notification_dedupes_by_version() {
        let (mut store, _root) = test_store("upd");
        assert!(store.add_update_notification("3.8.0"));
        assert!(!store.add_update_notification("3.8.0"));
        assert!(store.add_update_notification(" 3.9.0 "));
        assert_eq!(store.items().len(), 2);
        assert_eq!(store.items()[0].id, "update:3.9.0");
        assert_eq!(store.items()[0].category, NotificationCategory::AppUpdate);
        assert!(!store.add_update_notification("  "));
    }

    #[test]
    fn items_persist_across_instances() {
        let (mut store, root) = test_store("persist");
        store.add_notification(NotificationItem {
            id: "release:abc".into(),
            category: NotificationCategory::NewRelease,
            title: "New album".into(),
            subtitle: "Album sub".into(),
            target: "Album".into(),
            artist: "Nova Lane".into(),
            artwork_url: "https://x/a.jpg".into(),
            created_secs: 42,
            read: false,
        });
        store.mark_read("release:abc");
        let reloaded = NotificationStore::new(SettingsStore::with_root(root));
        assert_eq!(reloaded.items().len(), 1);
        let loaded = &reloaded.items()[0];
        assert_eq!(loaded.category, NotificationCategory::NewRelease);
        assert_eq!(loaded.artwork_url, "https://x/a.jpg");
        assert_eq!(loaded.created_secs, 42);
        assert!(loaded.read);
    }

    #[test]
    fn category_titles() {
        assert_eq!(NotificationCategory::NewRelease.title(), "New releases");
        assert_eq!(NotificationCategory::TopChart.title(), "Top charts");
        assert_eq!(NotificationCategory::AppUpdate.title(), "App updates");
        assert_eq!(
            NotificationCategory::from_name("release"),
            NotificationCategory::NewRelease
        );
        assert_eq!(
            NotificationCategory::from_name("bogus"),
            NotificationCategory::TopChart
        );
    }

    #[test]
    fn launch_argument_survives_splitting() {
        let arg = notification_launch_argument("chart 1|Some Song|Some Artist");
        assert!(!arg.contains(' '));
        assert_eq!(
            notification_id_from_launch_argument(&arg).as_deref(),
            Some("chart 1|Some Song|Some Artist")
        );
        assert_eq!(
            notification_id_from_launch_argument("--notification-id=!!!"),
            None
        );
        assert_eq!(notification_id_from_launch_argument("plain"), None);
    }

    #[test]
    fn seen_sets_round_trip_capped() {
        let (store, _root) = test_store("seen");
        let many: Vec<String> = (0..600).map(|i| format!("k{i}")).collect();
        store.save_seen(SEEN_RELEASES_KEY, &many);
        let loaded = store.load_seen(SEEN_RELEASES_KEY);
        assert_eq!(loaded.len(), MAX_SEEN);
        assert_eq!(loaded[0], "k100");
    }
}
