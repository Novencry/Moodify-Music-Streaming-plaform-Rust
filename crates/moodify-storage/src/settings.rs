//! QSettings-compatible registry settings.
//!
//! The C++ app stores settings via QSettings, which on Windows is the
//! registry tree `HKCU\Software\MusicPlayer\MusicPlayer` (org/app both
//! `MusicPlayer`). This module reads/writes the **same** tree with the
//! same value types QSettings uses there (verified against the real
//! registry):
//!
//! - QString / bool / double → `REG_SZ` (`"true"`, `"6.5"`, …)
//! - int (QVariant int) → `REG_DWORD`
//! - qint64 → `REG_QWORD`
//! - QStringList → `REG_MULTI_SZ`
//! - QByteArray → `REG_BINARY` (export skips these, like the C++ backup)
//!
//! Keys use QSettings slash paths (`spotify/clientId` = subkey `spotify`,
//! value `clientId`). Non-Windows builds fall back to an in-memory store
//! (the port targets Windows first).

#[derive(Clone, Debug, PartialEq)]
pub enum SettingsValue {
    Str(String),
    Dword(u32),
    Qword(u64),
    MultiString(Vec<String>),
    Binary(Vec<u8>),
}

impl SettingsValue {
    pub fn as_string(&self) -> String {
        match self {
            SettingsValue::Str(s) => s.clone(),
            SettingsValue::Dword(v) => v.to_string(),
            SettingsValue::Qword(v) => v.to_string(),
            SettingsValue::MultiString(list) => list.join("\n"),
            SettingsValue::Binary(b) => String::from_utf8_lossy(b).into_owned(),
        }
    }
    pub fn to_json(&self) -> Option<serde_json::Value> {
        match self {
            SettingsValue::Str(s) => Some(serde_json::Value::String(s.clone())),
            SettingsValue::Dword(v) => Some(serde_json::Value::from(*v)),
            SettingsValue::Qword(v) => Some(serde_json::Value::from(*v)),
            SettingsValue::MultiString(list) => Some(serde_json::Value::Array(
                list.iter().cloned().map(serde_json::Value::from).collect(),
            )),
            SettingsValue::Binary(_) => None,
        }
    }
}

#[derive(Clone)]
pub struct SettingsStore {
    pub root: String,
    #[cfg(not(windows))]
    mem: std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, SettingsValue>>>,
}

/// Non-Windows stores are in-memory; sharing one map per root makes two
/// stores with the same root observe each other's writes (the registry
/// behaviour Windows gets for free), instead of each starting empty.
#[cfg(not(windows))]
static MEM_STORES: std::sync::Mutex<
    std::collections::HashMap<
        String,
        std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, SettingsValue>>>,
    >,
> = std::sync::Mutex::new(std::collections::HashMap::new());

#[cfg(not(windows))]
fn mem_for_root(
    root: &str,
) -> std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, SettingsValue>>> {
    let mut stores = MEM_STORES.lock().unwrap_or_else(|e| e.into_inner());
    stores
        .entry(root.to_string())
        .or_insert_with(|| {
            std::sync::Arc::new(std::sync::Mutex::new(Default::default()))
        })
        .clone()
}

impl Default for SettingsStore {
    fn default() -> Self {
        Self::new()
    }
}

impl SettingsStore {
    pub fn new() -> Self {
        let root = r"Software\MusicPlayer\MusicPlayer".to_string();
        SettingsStore {
            #[cfg(not(windows))]
            mem: mem_for_root(&root),
            root,
        }
    }

    pub fn with_root(root: impl Into<String>) -> Self {
        let root = root.into();
        SettingsStore {
            #[cfg(not(windows))]
            mem: mem_for_root(&root),
            root,
        }
    }

    pub fn root(&self) -> &str {
        &self.root
    }

    fn split_key(&self, key: &str) -> (String, String) {
        // ("spotify/clientId") -> (root\spotify, "clientId")
        match key.rfind('/') {
            Some(pos) => {
                let parent = &key[..pos];
                let name = &key[pos + 1..];
                (
                    format!("{}\\{}", self.root, parent.replace('/', "\\")),
                    name.to_string(),
                )
            }
            None => (self.root.clone(), key.to_string()),
        }
    }

    pub fn value(&self, key: &str) -> Option<SettingsValue> {
        self.raw_get(key)
    }

    pub fn contains(&self, key: &str) -> bool {
        self.value(key).is_some()
    }

    pub fn get_string(&self, key: &str) -> Option<String> {
        self.value(key).map(|v| v.as_string())
    }

    pub fn set_string(&self, key: &str, value: &str) {
        self.raw_set(key, SettingsValue::Str(value.to_string()));
    }

    pub fn get_bool(&self, key: &str) -> Option<bool> {
        self.get_string(key).map(|s| s == "true" || s == "1")
    }

    pub fn set_bool(&self, key: &str, value: bool) {
        self.set_string(key, if value { "true" } else { "false" });
    }

    pub fn get_i32(&self, key: &str) -> Option<i32> {
        match self.value(key) {
            Some(SettingsValue::Dword(v)) => Some(v as i32),
            Some(SettingsValue::Qword(v)) => Some(v as i32),
            Some(other) => other.as_string().trim().parse::<i32>().ok(),
            None => None,
        }
    }

    pub fn set_i32(&self, key: &str, value: i32) {
        self.raw_set(key, SettingsValue::Dword(value as u32));
    }

    pub fn get_i64(&self, key: &str) -> Option<i64> {
        match self.value(key) {
            Some(SettingsValue::Qword(v)) => Some(v as i64),
            Some(SettingsValue::Dword(v)) => Some(v as i64),
            Some(other) => other.as_string().trim().parse::<i64>().ok(),
            None => None,
        }
    }

    pub fn set_i64(&self, key: &str, value: i64) {
        self.raw_set(key, SettingsValue::Qword(value as u64));
    }

    pub fn get_f64(&self, key: &str) -> Option<f64> {
        self.get_string(key)
            .and_then(|s| s.trim().parse::<f64>().ok())
    }

    pub fn set_f64(&self, key: &str, value: f64) {
        self.set_string(key, &format_f64(value));
    }

    pub fn get_string_list(&self, key: &str) -> Vec<String> {
        match self.value(key) {
            Some(SettingsValue::MultiString(list)) => list,
            Some(other) => {
                let s = other.as_string();
                if s.is_empty() {
                    Vec::new()
                } else {
                    vec![s]
                }
            }
            None => Vec::new(),
        }
    }

    pub fn set_string_list(&self, key: &str, values: &[String]) {
        self.raw_set(key, SettingsValue::MultiString(values.to_vec()));
    }

    pub fn remove(&self, key: &str) {
        self.raw_remove(key);
    }

    /// All keys with values, as slash paths (backup export).
    pub fn all_entries(&self) -> Vec<(String, SettingsValue)> {
        self.raw_all_entries()
    }

    /// Deletes the whole settings tree (tests).
    pub fn clear_tree(&self) {
        self.raw_clear_tree();
    }
}

pub fn format_f64(value: f64) -> String {
    if value == value.trunc() && value.abs() < 1e15 {
        format!("{}", value as i64)
    } else {
        format!("{value}")
    }
}

// ---------------------------------------------------------------------------
// Windows registry implementation
// ---------------------------------------------------------------------------

#[cfg(windows)]
mod win {
    use super::SettingsValue;
    use windows::core::HSTRING;
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::*;

    pub struct Key(pub HKEY);
    impl Drop for Key {
        fn drop(&mut self) {
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }

    pub fn open(root: &str, create: bool) -> Option<Key> {
        unsafe {
            let path = HSTRING::from(root);
            let mut hkey = HKEY::default();
            let result = if create {
                RegCreateKeyExW(
                    HKEY_CURRENT_USER,
                    &path,
                    None,
                    windows::core::PCWSTR::null(),
                    REG_OPTION_NON_VOLATILE,
                    KEY_SET_VALUE | KEY_QUERY_VALUE | KEY_ENUMERATE_SUB_KEYS,
                    None,
                    &mut hkey,
                    None,
                )
            } else {
                RegOpenKeyExW(
                    HKEY_CURRENT_USER,
                    &path,
                    None,
                    KEY_SET_VALUE | KEY_QUERY_VALUE | KEY_ENUMERATE_SUB_KEYS,
                    &mut hkey,
                )
            };
            if result == ERROR_SUCCESS {
                Some(Key(hkey))
            } else {
                None
            }
        }
    }

    pub fn query(key: &HKEY, name: &str) -> Option<SettingsValue> {
        unsafe {
            let value_name = HSTRING::from(name);
            let mut ty = REG_NONE;
            let mut size: u32 = 0;
            let r = RegQueryValueExW(
                *key,
                &value_name,
                None,
                Some(&mut ty),
                None,
                Some(&mut size),
            );
            if r != ERROR_SUCCESS || size == 0 && ty == REG_NONE {
                // size==0 with a real type is an empty value; distinguish
                // "missing" (ERROR_FILE_NOT_FOUND) from empty.
                if r != ERROR_SUCCESS {
                    return None;
                }
            }
            let mut buf = vec![0u8; size.max(1) as usize];
            let mut size2 = size;
            let r2 = RegQueryValueExW(
                *key,
                &value_name,
                None,
                Some(&mut ty),
                Some(buf.as_mut_ptr()),
                Some(&mut size2),
            );
            if r2 != ERROR_SUCCESS {
                return None;
            }
            buf.truncate(size2 as usize);
            Some(decode_value(ty, &buf))
        }
    }

    fn decode_value(ty: REG_VALUE_TYPE, buf: &[u8]) -> SettingsValue {
        match ty {
            x if x == REG_DWORD => {
                let v = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
                SettingsValue::Dword(v)
            }
            x if x == REG_QWORD => {
                let mut b = [0u8; 8];
                b.copy_from_slice(&buf[..8.min(buf.len())]);
                SettingsValue::Qword(u64::from_le_bytes(b))
            }
            x if x == REG_MULTI_SZ => {
                let text = decode_utf16(buf);
                let list: Vec<String> = text
                    .split('\0')
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string())
                    .collect();
                SettingsValue::MultiString(list)
            }
            x if x == REG_SZ || x == REG_EXPAND_SZ => SettingsValue::Str(decode_utf16(buf)),
            _ => SettingsValue::Binary(buf.to_vec()),
        }
    }

    fn decode_utf16(buf: &[u8]) -> String {
        let units: Vec<u16> = buf
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .take_while(|u| *u != 0)
            .collect();
        String::from_utf16_lossy(&units)
    }

    fn encode_utf16_nul(text: &str) -> Vec<u8> {
        let mut out = Vec::new();
        for u in text.encode_utf16().chain(std::iter::once(0)) {
            out.extend_from_slice(&u.to_le_bytes());
        }
        out
    }

    pub fn set(key: &HKEY, name: &str, value: &SettingsValue) {
        unsafe {
            let value_name = HSTRING::from(name);
            match value {
                SettingsValue::Str(s) => {
                    let bytes = encode_utf16_nul(s);
                    let _ = RegSetValueExW(*key, &value_name, None, REG_SZ, Some(&bytes[..]));
                }
                SettingsValue::Dword(v) => {
                    let bytes = v.to_ne_bytes();
                    let _ = RegSetValueExW(*key, &value_name, None, REG_DWORD, Some(&bytes[..]));
                }
                SettingsValue::Qword(v) => {
                    let bytes = v.to_ne_bytes();
                    let _ = RegSetValueExW(*key, &value_name, None, REG_QWORD, Some(&bytes[..]));
                }
                SettingsValue::MultiString(list) => {
                    let mut text = String::new();
                    for item in list {
                        text.push_str(item);
                        text.push('\0');
                    }
                    text.push('\0');
                    let bytes = if list.is_empty() {
                        vec![0u8, 0]
                    } else {
                        encode_utf16_nul(&text)
                    };
                    let _ = RegSetValueExW(*key, &value_name, None, REG_MULTI_SZ, Some(&bytes[..]));
                }
                SettingsValue::Binary(b) => {
                    let _ = RegSetValueExW(*key, &value_name, None, REG_BINARY, Some(&b[..]));
                }
            }
        }
    }

    pub fn delete_value(key: &HKEY, name: &str) {
        unsafe {
            let value_name = HSTRING::from(name);
            let _ = RegDeleteValueW(*key, &value_name);
        }
    }

    pub fn enum_values(key: &HKEY) -> Vec<(String, SettingsValue)> {
        let mut out = Vec::new();
        unsafe {
            let mut index = 0u32;
            loop {
                let mut name_buf = vec![0u16; 1024];
                let mut name_len = name_buf.len() as u32;
                let mut ty_raw: u32 = 0;
                let mut size: u32 = 0;
                let r = RegEnumValueW(
                    *key,
                    index,
                    Some(windows::core::PWSTR(name_buf.as_mut_ptr())),
                    &mut name_len,
                    None,
                    Some(std::ptr::addr_of_mut!(ty_raw)),
                    None,
                    Some(&mut size),
                );
                if r != ERROR_SUCCESS {
                    break;
                }
                let name = String::from_utf16_lossy(&name_buf[..name_len as usize]);
                if let Some(v) = query(key, &name) {
                    out.push((name, v));
                }
                index += 1;
            }
        }
        out
    }

    pub fn enum_subkeys(key: &HKEY) -> Vec<String> {
        let mut out = Vec::new();
        unsafe {
            let mut index = 0u32;
            loop {
                let mut name_buf = vec![0u16; 1024];
                let mut name_len = name_buf.len() as u32;
                let r = RegEnumKeyExW(
                    *key,
                    index,
                    Some(windows::core::PWSTR(name_buf.as_mut_ptr())),
                    &mut name_len,
                    None,
                    None,
                    None,
                    None,
                );
                if r != ERROR_SUCCESS {
                    break;
                }
                out.push(String::from_utf16_lossy(&name_buf[..name_len as usize]));
                index += 1;
            }
        }
        out
    }

    pub fn delete_tree(path: &str) {
        unsafe {
            let p = HSTRING::from(path);
            let _ = RegDeleteTreeW(HKEY_CURRENT_USER, &p);
        }
    }
}

#[cfg(windows)]
impl SettingsStore {
    fn raw_get(&self, key: &str) -> Option<SettingsValue> {
        let (subkey, name) = self.split_key(key);
        let opened = win::open(&subkey, false)?;
        win::query(&opened.0, &name)
    }

    fn raw_set(&self, key: &str, value: SettingsValue) {
        let (subkey, name) = self.split_key(key);
        if let Some(opened) = win::open(&subkey, true) {
            win::set(&opened.0, &name, &value);
        }
    }

    fn raw_remove(&self, key: &str) {
        let (subkey, name) = self.split_key(key);
        if let Some(opened) = win::open(&subkey, false) {
            win::delete_value(&opened.0, &name);
        }
    }

    fn raw_all_entries(&self) -> Vec<(String, SettingsValue)> {
        fn walk(path: &str, prefix: &str, out: &mut Vec<(String, SettingsValue)>) {
            let Some(key) = win::open(path, false) else {
                return;
            };
            for (name, value) in win::enum_values(&key.0) {
                let full = if prefix.is_empty() {
                    name
                } else {
                    format!("{prefix}/{name}")
                };
                out.push((full, value));
            }
            for sub in win::enum_subkeys(&key.0) {
                let child_path = format!("{path}\\{sub}");
                let child_prefix = if prefix.is_empty() {
                    sub.clone()
                } else {
                    format!("{prefix}/{sub}")
                };
                walk(&child_path, &child_prefix, out);
            }
        }
        let mut out = Vec::new();
        walk(&self.root.clone(), "", &mut out);
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    fn raw_clear_tree(&self) {
        win::delete_tree(&self.root.clone());
    }
}

#[cfg(not(windows))]
impl SettingsStore {
    fn raw_get(&self, key: &str) -> Option<SettingsValue> {
        self.mem.lock().ok()?.get(key).cloned()
    }
    fn raw_set(&self, key: &str, value: SettingsValue) {
        if let Ok(mut m) = self.mem.lock() {
            m.insert(key.to_string(), value);
        }
    }
    fn raw_remove(&self, key: &str) {
        if let Ok(mut m) = self.mem.lock() {
            m.remove(key);
        }
    }
    fn raw_all_entries(&self) -> Vec<(String, SettingsValue)> {
        let mut out: Vec<(String, SettingsValue)> = self
            .mem
            .lock()
            .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
            .unwrap_or_default();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }
    fn raw_clear_tree(&self) {
        if let Ok(mut m) = self.mem.lock() {
            m.clear();
        }
    }
}
