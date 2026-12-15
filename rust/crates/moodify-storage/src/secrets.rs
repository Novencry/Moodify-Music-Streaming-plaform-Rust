//! DPAPI-protected secrets in QSettings. Port of
//! `src/services/SecureTokenStore.*`.
//!
//! Stored forms (registry REG_SZ values):
//! - `"dpapi1:<base64>"` — `CryptProtectData` (description `"Moodify"`,
//!   `CRYPTPROTECT_UI_FORBIDDEN`), bound to user+machine.
//! - `"plain1:<base64>"` — fallback when DPAPI fails off Windows; same
//!   wire shape, not encrypted (a token is never lost to a crypto error).
//! - no prefix — legacy plaintext, migrated to protected on first read.
//!
//! A prefixed value that fails to decode/decrypt reads back empty with
//! `ok=false`, never ciphertext.

use crate::b64;
use crate::settings::SettingsStore;

pub const DPAPI_PREFIX: &str = "dpapi1:";
pub const PLAIN_PREFIX: &str = "plain1:";

pub fn is_available() -> bool {
    cfg!(windows)
}

#[cfg(windows)]
fn dpapi_protect(plain: &[u8]) -> Option<Vec<u8>> {
    use windows::core::w;
    use windows::Win32::Foundation::LocalFree;
    use windows::Win32::Security::Cryptography::{
        CryptProtectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };
    unsafe {
        let input = CRYPT_INTEGER_BLOB {
            cbData: plain.len() as u32,
            pbData: if plain.is_empty() {
                std::ptr::null_mut()
            } else {
                plain.as_ptr() as *mut u8
            },
        };
        let mut output = CRYPT_INTEGER_BLOB::default();
        let result = CryptProtectData(
            &input,
            w!("Moodify"),
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        );
        if result.is_err() {
            return None;
        }
        let slice = std::slice::from_raw_parts(output.pbData, output.cbData as usize);
        let owned = slice.to_vec();
        let _ = LocalFree(Some(windows::Win32::Foundation::HLOCAL(
            output.pbData as *mut _,
        )));
        Some(owned)
    }
}

#[cfg(windows)]
fn dpapi_unprotect(cipher: &[u8]) -> Option<Vec<u8>> {
    use windows::Win32::Foundation::LocalFree;
    use windows::Win32::Security::Cryptography::{
        CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };
    unsafe {
        let input = CRYPT_INTEGER_BLOB {
            cbData: cipher.len() as u32,
            pbData: if cipher.is_empty() {
                std::ptr::null_mut()
            } else {
                cipher.as_ptr() as *mut u8
            },
        };
        let mut output = CRYPT_INTEGER_BLOB::default();
        let result = CryptUnprotectData(
            &input,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        );
        if result.is_err() {
            return None;
        }
        let slice = std::slice::from_raw_parts(output.pbData, output.cbData as usize);
        let owned = slice.to_vec();
        let _ = LocalFree(Some(windows::Win32::Foundation::HLOCAL(
            output.pbData as *mut _,
        )));
        Some(owned)
    }
}

pub fn protect(plain: &str) -> String {
    if plain.is_empty() {
        return String::new();
    }
    #[cfg(windows)]
    if let Some(cipher) = dpapi_protect(plain.as_bytes()) {
        return format!("{DPAPI_PREFIX}{}", b64::encode_std(&cipher));
    }
    format!("{PLAIN_PREFIX}{}", b64::encode_std(plain.as_bytes()))
}

/// Returns (value, ok). `ok` is false only when a prefixed value cannot
/// be decoded/decrypted.
pub fn unprotect(stored: &str) -> (String, bool) {
    if let Some(rest) = stored.strip_prefix(DPAPI_PREFIX) {
        #[cfg(windows)]
        {
            let Some(cipher) = b64::decode_std(rest) else {
                return (String::new(), false);
            };
            return match dpapi_unprotect(&cipher) {
                Some(plain) => (String::from_utf8_lossy(&plain).into_owned(), true),
                None => (String::new(), false),
            };
        }
        #[cfg(not(windows))]
        {
            let _ = rest;
            return (String::new(), false);
        }
    }
    if let Some(rest) = stored.strip_prefix(PLAIN_PREFIX) {
        return match b64::decode_std(rest) {
            Some(bytes) => (String::from_utf8_lossy(&bytes).into_owned(), true),
            None => (String::new(), false),
        };
    }
    (stored.to_string(), true)
}

pub fn read_secret(store: &SettingsStore, key: &str) -> String {
    let Some(stored) = store.get_string(key) else {
        return String::new();
    };
    if stored.is_empty() {
        return String::new();
    }
    let is_current = stored.starts_with(DPAPI_PREFIX) || stored.starts_with(PLAIN_PREFIX);
    let (value, _ok) = unprotect(&stored);
    if !is_current && !value.is_empty() {
        // One-time migration of a plaintext secret from an older build.
        write_secret(store, key, &value);
    }
    value
}

pub fn write_secret(store: &SettingsStore, key: &str, value: &str) {
    if value.is_empty() {
        store.remove(key);
        return;
    }
    store.set_string(key, &protect(value));
}

pub fn remove_secret(store: &SettingsStore, key: &str) {
    store.remove(key);
}
