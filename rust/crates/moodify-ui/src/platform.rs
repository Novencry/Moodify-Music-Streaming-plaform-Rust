//! Windows platform integration (Phase 6): single-instance named pipe,
//! SMTC media controls, toast notifications, Start Menu shortcut
//! registration (AppUserModelID), SAPI text-to-speech and the Discord
//! OAuth protocol-handler registration.
//!
//! Ports of `src/app/main.cpp` (single-instance forwarder), `MediaControls`,
//! `WindowsToastNotifier`, `DjNarration`'s OS-voice fallback and
//! `DiscordRichPresence::registerDiscordProtocolHandler`. Everything is
//! best-effort: failures degrade to no-ops (the C++ logs and carries on),
//! and non-Windows builds get inert stubs.

use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

use moodify_storage::SettingsStore;

pub const APP_USER_MODEL_ID: &str = "Novencry.Moodify";
pub const NOTIFICATION_LAUNCH_PREFIX: &str = "--notification-id=";

/// Sanitized profile name, mirroring `dataProfile()` in main.cpp:
/// `MOODIFY_PROFILE` (invalid chars stripped), else `agent` when
/// `CLAUDECODE` is set, else empty.
pub fn data_profile() -> String {
    let profile = std::env::var("MOODIFY_PROFILE").unwrap_or_default();
    let profile = if profile.is_empty() && std::env::var_os("CLAUDECODE").is_some() {
        "agent".to_string()
    } else {
        profile
    };
    profile
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect()
}

/// Pipe name from `singleInstanceServerName()`: username with non-alnum
/// replaced by `_`, plus `-<profile>` when a profile is active.
pub fn single_instance_pipe_name() -> String {
    let user_raw = std::env::var("USERNAME").unwrap_or_else(|_| "user".to_string());
    let user: String = user_raw
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    let profile = data_profile();
    if profile.is_empty() {
        format!("moodify-musicplayer-{user}")
    } else {
        format!("moodify-musicplayer-{user}-{profile}")
    }
}

pub fn allow_multiple_instances() -> bool {
    std::env::var_os("MOODIFY_ALLOW_MULTIPLE_INSTANCES").is_some()
        || std::env::var_os("SPOTIFYCLONE_SCREENSHOT").is_some()
}

pub fn notification_launch_argument(id: &str) -> String {
    format!(
        "{NOTIFICATION_LAUNCH_PREFIX}{}",
        moodify_storage::b64::encode_url_no_pad(id.as_bytes())
    )
}

pub fn notification_id_from_launch_argument(argument: &str) -> Option<String> {
    let payload = argument.strip_prefix(NOTIFICATION_LAUNCH_PREFIX)?;
    let decoded = moodify_storage::b64::decode_url_no_pad(payload)?;
    String::from_utf8(decoded).ok()
}

/// Escapes text for toast XML (port of `xmlEscape` in
/// WindowsToastNotifier.cpp, including newline → space).
pub fn xml_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\n' | '\r' => out.push(' '),
            other => out.push(other),
        }
    }
    out
}

/// Builds the toast XML payload (mirrors `showNow` in the C++ notifier).
pub fn toast_xml(
    title: &str,
    subtitle: &str,
    launch_arg: &str,
    art_path: Option<&Path>,
    silent: bool,
) -> String {
    let mut xml = format!(
        "<toast launch=\"{}\"><visual><binding template=\"ToastGeneric\"><text>{}</text><text>{}</text>",
        xml_escape(launch_arg),
        xml_escape(title),
        xml_escape(subtitle)
    );
    if let Some(path) = art_path {
        let uri = format!("file:///{}", path.to_string_lossy().replace('\\', "/"));
        xml.push_str(&format!(
            "<image placement=\"appLogoOverride\" src=\"{}\"/>",
            xml_escape(&uri)
        ));
    }
    xml.push_str("</binding></visual>");
    if silent {
        xml.push_str("<audio silent=\"true\"/>");
    }
    xml.push_str("</toast>");
    xml
}

/// Random auth string over the DiscordRichPresence alphabet, filled from
/// BCryptGenRandom on Windows (xorshift fallback elsewhere).
pub fn random_auth_string(length: usize) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-._~";
    let mut bytes = vec![0u8; length];
    fill_random(&mut bytes);
    bytes
        .iter()
        .map(|b| ALPHABET[(*b as usize) % (ALPHABET.len() - 1)] as char)
        .collect()
}

fn fill_random(bytes: &mut [u8]) {
    #[cfg(windows)]
    {
        use windows::Win32::Security::Cryptography::BCryptGenRandom;
        use windows::Win32::Security::Cryptography::BCRYPT_USE_SYSTEM_PREFERRED_RNG;
        let status = unsafe { BCryptGenRandom(None, bytes, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
        if status.0 == 0 {
            return;
        }
    }
    // Fallback (non-Windows or BCrypt failure): time/pid xorshift stream.
    let mut state = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x9E37_79B9_7F4A_7C15)
        ^ ((std::process::id() as u64) << 32)
        ^ 0x2545_F491_4F6C_DD1D;
    for byte in bytes.iter_mut() {
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        *byte = (state.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 56) as u8;
    }
}

// ---------------------------------------------------------------------------
// Single-instance named pipe (Windows), inert elsewhere.
// ---------------------------------------------------------------------------

#[cfg(windows)]
pub fn probe_and_forward(args: &[String]) -> bool {
    probe_and_forward_inner(&single_instance_pipe_name(), args)
}

#[cfg(not(windows))]
pub fn probe_and_forward(_args: &[String]) -> bool {
    false
}

#[cfg(windows)]
fn probe_and_forward_inner(pipe_name: &str, args: &[String]) -> bool {
    use std::io::Write;
    // Connect on a helper thread so a wedged stale pipe cannot stall
    // startup beyond the C++ 250 ms probe budget.
    let name = pipe_name.to_string();
    let payload = if args.is_empty() {
        "\n".to_string()
    } else {
        args.join("\n")
    };
    let (tx, rx) = std::sync::mpsc::channel::<bool>();
    std::thread::spawn(move || {
        let path = format!(r"\\.\pipe\{name}");
        let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        let handle = unsafe {
            windows::Win32::Storage::FileSystem::CreateFileW(
                windows::core::PCWSTR(wide.as_ptr()),
                windows::Win32::Foundation::GENERIC_WRITE.0,
                windows::Win32::Storage::FileSystem::FILE_SHARE_READ,
                None,
                windows::Win32::Storage::FileSystem::OPEN_EXISTING,
                windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL,
                None,
            )
        };
        let ok = match handle {
            Ok(h) if !h.is_invalid() => {
                let mut file = unsafe {
                    <std::fs::File as std::os::windows::io::FromRawHandle>::from_raw_handle(h.0)
                };
                let written = file.write_all(payload.as_bytes()).is_ok() && file.flush().is_ok();
                drop(file);
                written
            }
            _ => false,
        };
        let _ = tx.send(ok);
    });
    matches!(
        rx.recv_timeout(std::time::Duration::from_millis(250)),
        Ok(true)
    )
}

/// Starts the single-instance pipe server loop. Each completed launch
/// payload (one arg per line, like the C++ forwarder) is delivered as
/// `lines` through `on_payload`, which should also wake the UI.
pub fn start_single_instance_server(on_payload: impl Fn(Vec<String>) + Send + 'static) {
    #[cfg(windows)]
    {
        let name = single_instance_pipe_name();
        std::thread::spawn(move || {
            server_loop(&name, &on_payload);
        });
    }
    #[cfg(not(windows))]
    {
        let _ = on_payload;
    }
}

#[cfg(windows)]
fn server_loop(pipe_name: &str, on_payload: &dyn Fn(Vec<String>)) {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Storage::FileSystem::{ReadFile, PIPE_ACCESS_DUPLEX};
    use windows::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
        PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES,
    };

    let path: Vec<u16> = format!(r"\\.\pipe\{pipe_name}")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    loop {
        let handle: HANDLE = unsafe {
            CreateNamedPipeW(
                PCWSTR(path.as_ptr()),
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | windows::Win32::System::Pipes::PIPE_WAIT,
                PIPE_UNLIMITED_INSTANCES,
                4096,
                4096,
                0,
                None,
            )
        };
        if handle.is_invalid() {
            std::thread::sleep(std::time::Duration::from_millis(500));
            continue;
        }
        let connected = unsafe { ConnectNamedPipe(handle, None) };
        // ERROR_PIPE_CONNECTED (535) also means a client is attached.
        let is_connected = connected.is_ok()
            || connected
                .err()
                .map(|e| e.code().0 as u32 == 535)
                .unwrap_or(false);
        if !is_connected {
            unsafe {
                let _ = CloseHandle(handle);
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
            continue;
        }
        let mut payload = String::new();
        let mut buffer = [0u8; 4096];
        loop {
            let mut read: u32 = 0;
            let result = unsafe { ReadFile(handle, Some(&mut buffer), Some(&mut read), None) };
            match result {
                Ok(()) if read > 0 => {
                    payload.push_str(&String::from_utf8_lossy(&buffer[..read as usize]));
                }
                _ => break,
            }
        }
        unsafe {
            let _ = DisconnectNamedPipe(handle);
            let _ = CloseHandle(handle);
        }
        let lines: Vec<String> = payload
            .split('\n')
            .map(|line| line.trim_end_matches('\r').to_string())
            .collect();
        on_payload(lines);
    }
}

// ---------------------------------------------------------------------------
// Start Menu shortcut + AppUserModelID (shared by SMTC and toasts).
// ---------------------------------------------------------------------------

pub fn start_menu_shortcut_candidates() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(appdata) = std::env::var_os("APPDATA") {
        candidates.push(
            PathBuf::from(appdata)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs")
                .join("Moodify.lnk"),
        );
    }
    if let Some(program_data) = std::env::var_os("ProgramData") {
        let common = PathBuf::from(program_data)
            .join("Microsoft")
            .join("Windows")
            .join("Start Menu")
            .join("Programs");
        candidates.push(common.join("Moodify").join("Moodify.lnk"));
        candidates.push(common.join("Moodify.lnk"));
    }
    candidates
}

/// Ensures a Start Menu shortcut for this exe carrying our
/// AppUserModelID exists (stamping an existing shortcut in place, or
/// creating the per-user one once — a user deletion is respected via
/// the `moodify/shell/shortcutTarget` setting, like the C++).
/// Returns true when a registered shortcut is in place.
pub fn ensure_start_menu_shortcut(settings: &SettingsStore) -> bool {
    #[cfg(windows)]
    {
        ensure_start_menu_shortcut_windows(settings)
    }
    #[cfg(not(windows))]
    {
        let _ = settings;
        false
    }
}

#[cfg(windows)]
fn ensure_start_menu_shortcut_windows(settings: &SettingsStore) -> bool {
    let Ok(exe_path) = std::env::current_exe() else {
        return false;
    };
    let exe_string = exe_path.to_string_lossy().into_owned();
    let candidates = start_menu_shortcut_candidates();
    for candidate in &candidates {
        if candidate.exists() {
            if stamp_shortcut(candidate, &exe_path) {
                return true;
            }
            break; // found one but could not stamp it; create ours below
        }
    }
    let created_target = settings
        .get_string("moodify/shell/shortcutTarget")
        .unwrap_or_default();
    let any_exists = candidates.iter().any(|c| c.exists());
    if any_exists || created_target == exe_string {
        return false;
    }
    let Some(user_lnk) = candidates.first() else {
        return false;
    };
    if create_shortcut(user_lnk, &exe_path) {
        settings.set_string("moodify/shell/shortcutTarget", &exe_string);
        true
    } else {
        false
    }
}

#[cfg(windows)]
fn wide_hstring(text: &str) -> windows::core::HSTRING {
    windows::core::HSTRING::from(text)
}

#[cfg(windows)]
fn make_shell_link() -> Option<windows::Win32::UI::Shell::IShellLinkW> {
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
    use windows::Win32::UI::Shell::IShellLinkW;
    // CLSID_ShellLink (coclass GUID, as defined in the windows crate).
    let clsid = windows::core::GUID::from_u128(0x0002_1401_0000_0000_c000_0000_0000_0046);
    let link: windows::core::Result<IShellLinkW> = unsafe {
        CoCreateInstance(
            &clsid,
            None::<&windows::core::IUnknown>,
            CLSCTX_INPROC_SERVER,
        )
    };
    link.ok()
}

#[cfg(windows)]
fn apply_app_user_model_id(link: &windows::Win32::UI::Shell::IShellLinkW) -> bool {
    use windows::core::Interface;
    use windows::Win32::Storage::EnhancedStorage::PKEY_AppUserModel_ID;
    use windows::Win32::System::Com::CoTaskMemAlloc;
    use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PROPVARIANT};
    use windows::Win32::System::Variant::VT_LPWSTR;
    use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;

    let Ok(store) = link.cast::<IPropertyStore>() else {
        return false;
    };
    unsafe {
        if let Ok(mut current) = store.GetValue(&PKEY_AppUserModel_ID) {
            let same = current.Anonymous.Anonymous.vt == VT_LPWSTR
                && !current.Anonymous.Anonymous.Anonymous.pwszVal.0.is_null()
                && current
                    .Anonymous
                    .Anonymous
                    .Anonymous
                    .pwszVal
                    .to_string()
                    .unwrap_or_default()
                    == APP_USER_MODEL_ID;
            let _ = PropVariantClear(&mut current);
            if same {
                return true;
            }
        }
        // Allocate the wide string with CoTaskMemAlloc so
        // PropVariantClear can free it.
        let wide: Vec<u16> = APP_USER_MODEL_ID
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let size = wide.len() * std::mem::size_of::<u16>();
        let ptr = CoTaskMemAlloc(size);
        if ptr.is_null() {
            return false;
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr() as *const u8, ptr as *mut u8, size);
        let mut value = PROPVARIANT::default();
        (*value.Anonymous.Anonymous).vt = VT_LPWSTR;
        (*value.Anonymous.Anonymous).Anonymous.pwszVal = windows::core::PWSTR(ptr as *mut u16);
        let set_result = store.SetValue(&PKEY_AppUserModel_ID, &value);
        let commit_result = if set_result.is_ok() {
            store.Commit()
        } else {
            set_result
        };
        let _ = PropVariantClear(&mut value);
        commit_result.is_ok()
    }
}

#[cfg(windows)]
fn save_shell_link(link: &windows::Win32::UI::Shell::IShellLinkW, path: &Path) -> bool {
    use windows::core::Interface;
    use windows::Win32::System::Com::IPersistFile;
    let Ok(file) = link.cast::<IPersistFile>() else {
        return false;
    };
    let wide: Vec<u16> = path
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        file.Save(windows::core::PCWSTR(wide.as_ptr()), true)
            .is_ok()
    }
}

#[cfg(windows)]
fn load_shell_link(link: &windows::Win32::UI::Shell::IShellLinkW, path: &Path) -> bool {
    use windows::core::Interface;
    use windows::Win32::System::Com::{IPersistFile, STGM_READ};
    let Ok(file) = link.cast::<IPersistFile>() else {
        return false;
    };
    let wide: Vec<u16> = path
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        file.Load(windows::core::PCWSTR(wide.as_ptr()), STGM_READ)
            .is_ok()
    }
}

#[cfg(windows)]
fn stamp_shortcut(path: &Path, _exe_path: &Path) -> bool {
    let Some(link) = make_shell_link() else {
        return false;
    };
    load_shell_link(&link, path) && apply_app_user_model_id(&link) && save_shell_link(&link, path)
}

#[cfg(windows)]
fn create_shortcut(path: &Path, exe_path: &Path) -> bool {
    let Some(link) = make_shell_link() else {
        return false;
    };
    let exe_h = wide_hstring(&exe_path.to_string_lossy());
    let dir_h = wide_hstring(
        exe_path
            .parent()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default()
            .as_str(),
    );
    let desc_h = wide_hstring("Moodify");
    unsafe {
        if link.SetPath(&exe_h).is_err() {
            return false;
        }
        if link.SetWorkingDirectory(&dir_h).is_err() {
            return false;
        }
        if link.SetDescription(&desc_h).is_err() {
            return false;
        }
        if link.SetIconLocation(&exe_h, 0).is_err() {
            return false;
        }
    }
    apply_app_user_model_id(&link) && save_shell_link(&link, path)
}

// ---------------------------------------------------------------------------
// Toast notification display (Windows), best-effort elsewhere.
// ---------------------------------------------------------------------------

pub fn show_toast(
    settings: &SettingsStore,
    title: &str,
    subtitle: &str,
    launch_arg: &str,
    art_path: Option<&Path>,
) -> bool {
    #[cfg(windows)]
    {
        show_toast_windows(settings, title, subtitle, launch_arg, art_path)
    }
    #[cfg(not(windows))]
    {
        let _ = (settings, title, subtitle, launch_arg, art_path);
        false
    }
}

#[cfg(windows)]
fn init_apartment_once() {
    use std::sync::Once;
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // Either apartment can call the out-of-process WinRT objects;
        // RPC_E_CHANGED_MODE (already initialized by the host) is fine.
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(
                None,
                windows::Win32::System::Com::COINIT_MULTITHREADED,
            );
        }
    });
}

#[cfg(windows)]
fn show_toast_windows(
    settings: &SettingsStore,
    title: &str,
    subtitle: &str,
    launch_arg: &str,
    art_path: Option<&Path>,
) -> bool {
    use windows::core::HSTRING;
    if !ensure_start_menu_shortcut(settings) {
        return false;
    }
    init_apartment_once();
    let silent = settings
        .get_bool("moodify/notifications/silent")
        .unwrap_or(true);
    let xml = toast_xml(title, subtitle, launch_arg, art_path, silent);
    let result = (|| -> windows::core::Result<()> {
        let document = windows::Data::Xml::Dom::XmlDocument::new()?;
        document.LoadXml(&HSTRING::from(xml))?;
        let notifier =
            windows::UI::Notifications::ToastNotificationManager::CreateToastNotifierWithId(
                &HSTRING::from(APP_USER_MODEL_ID),
            )?;
        let toast =
            windows::UI::Notifications::ToastNotification::CreateToastNotification(&document)?;
        notifier.Show(&toast)
    })();
    result.is_ok()
}

// ---------------------------------------------------------------------------
// Discord OAuth protocol handler registration (HKCU\Software\Classes).
// ---------------------------------------------------------------------------

pub fn register_discord_protocol_handler(application_id: &str) {
    #[cfg(windows)]
    {
        register_discord_protocol_handler_windows(application_id);
    }
    #[cfg(not(windows))]
    {
        let _ = application_id;
    }
}

#[cfg(windows)]
fn register_discord_protocol_handler_windows(application_id: &str) {
    use windows::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegSetValueExW, HKEY_CURRENT_USER, KEY_SET_VALUE,
        REG_OPTION_NON_VOLATILE, REG_SZ,
    };
    let Ok(exe_path) = std::env::current_exe() else {
        return;
    };
    let scheme = format!("discord-{application_id}");
    let classes_key = format!(r"Software\Classes\{scheme}");
    let set_value = |subkey_path: &str, name: Option<&str>, value: &str| -> bool {
        let path_h = windows::core::HSTRING::from(subkey_path);
        let mut key = windows::Win32::System::Registry::HKEY::default();
        let result = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                &path_h,
                None,
                windows::core::PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                None,
                &mut key,
                None,
            )
        };
        if result != windows::Win32::Foundation::ERROR_SUCCESS {
            return false;
        }
        let wide_value: Vec<u8> = value
            .encode_utf16()
            .chain(std::iter::once(0))
            .flat_map(|u| u.to_le_bytes())
            .collect();
        let name_h = windows::core::HSTRING::from(name.unwrap_or_default());
        let set = unsafe {
            if name.is_some() {
                RegSetValueExW(key, &name_h, None, REG_SZ, Some(&wide_value))
            } else {
                RegSetValueExW(
                    key,
                    windows::core::PCWSTR::null(),
                    None,
                    REG_SZ,
                    Some(&wide_value),
                )
            }
        };
        unsafe {
            let _ = RegCloseKey(key);
        }
        set == windows::Win32::Foundation::ERROR_SUCCESS
    };
    set_value(&classes_key, Some("URL Protocol"), "");
    set_value(
        &classes_key,
        None,
        "URL:Moodify Discord authorization callback",
    );
    let command = format!(
        "\"{}\" \"%1\"",
        exe_path.to_string_lossy().replace('/', "\\")
    );
    set_value(
        &format!(r"{classes_key}\shell\open\command"),
        None,
        &command,
    );
}

// ---------------------------------------------------------------------------
// SAPI text-to-speech (DJ-line OS-voice fallback).
// ---------------------------------------------------------------------------

/// Speaks `text` with the OS voice on a background thread (SAPI5
/// SpVoice, asynchronous speak + wait). Best-effort; a no-op off
/// Windows. Mirrors the C++ Qt TextToSpeech fallback in DjNarration.
pub fn speak_text_async(text: String) {
    if text.trim().is_empty() {
        return;
    }
    #[cfg(windows)]
    {
        std::thread::spawn(move || {
            let _ = speak_text_windows(&text);
        });
    }
    #[cfg(not(windows))]
    {
        let _ = text;
    }
}

#[cfg(windows)]
fn speak_text_windows(text: &str) -> windows::core::Result<()> {
    use windows::Win32::Media::Speech::ISpVoice;
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
        COINIT_MULTITHREADED,
    };
    // CLSID_SpVoice (SAPI5 desktop voice), verified against the local
    // registry (HKLM\SOFTWARE\Classes\CLSID): "SpVoice Class".
    const CLSID_SPVOICE: windows::core::GUID = windows::core::GUID {
        data1: 0x9674_9377,
        data2: 0x3391,
        data3: 0x11D2,
        data4: [0x9E, 0xE3, 0x00, 0xC0, 0x4F, 0x79, 0x73, 0x96],
    };
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let voice: windows::core::Result<ISpVoice> = CoCreateInstance(
            &CLSID_SPVOICE,
            None::<&windows::core::IUnknown>,
            CLSCTX_INPROC_SERVER,
        );
        let result = (|| -> windows::core::Result<()> {
            let voice = voice?;
            let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
            // SPF_ASYNC (1) | SPF_PURGEBEFORESPEAK (2)
            voice.Speak(windows::core::PCWSTR(wide.as_ptr()), 1 | 2, None)?;
            voice.WaitUntilDone(u32::MAX)?;
            Ok(())
        })();
        CoUninitialize();
        result
    }
}

// ---------------------------------------------------------------------------
// SMTC session (Windows.Media.SystemMediaTransportControls).
// ---------------------------------------------------------------------------

/// Actions arriving from SMTC handlers on arbitrary apartments; the App
/// drains them on the UI thread. Defined here so the App's event enum
/// can embed it without platform types leaking out.
#[derive(Clone, Debug)]
pub enum SmtcAction {
    Play,
    Pause,
    Stop,
    Previous,
    Next,
    FastForward,
    Rewind,
    Seek(i64),
    SetShuffle(bool),
    SetRepeat(i32), // persisted RepeatMode int: Off=0, All=1, One=2
}

pub type SmtcSender = Arc<Mutex<Sender<SmtcAction>>>;

#[cfg(windows)]
pub struct SmtcSession {
    smtc: windows::Media::SystemMediaTransportControls,
    tokens: [i64; 4],
}

#[cfg(not(windows))]
pub struct SmtcSession {}

/// Creates and owns the SMTC session for `hwnd` (main window handle).
/// Returns None when unavailable (older Windows, no window yet, or
/// activation failure) — callers treat that as "no media flyout".
pub fn smtc_ensure(hwnd: isize, settings: &SettingsStore, tx: &SmtcSender) -> Option<SmtcSession> {
    #[cfg(windows)]
    {
        smtc_ensure_windows(hwnd, settings, tx)
    }
    #[cfg(not(windows))]
    {
        let _ = (hwnd, settings, tx);
        None
    }
}

#[cfg(windows)]
fn smtc_ensure_windows(
    hwnd: isize,
    settings: &SettingsStore,
    tx: &SmtcSender,
) -> Option<SmtcSession> {
    use windows::core::factory;
    use windows::Foundation::TypedEventHandler;
    use windows::Media::SystemMediaTransportControls;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Com::CoInitializeEx;
    use windows::Win32::System::WinRT::ISystemMediaTransportControlsInterop;

    let _ = settings;
    if hwnd == 0 {
        return None;
    }
    // COM apartment: either mode can call the out-of-process SMTC
    // object; ignore RPC_E_CHANGED_MODE when the host already did.
    unsafe {
        let _ = CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
    }
    // Register the exe with the shell so the media card shows
    // "Moodify" instead of "Unknown app" (best-effort, once-only).
    let _ = ensure_start_menu_shortcut(settings);

    let interop =
        factory::<SystemMediaTransportControls, ISystemMediaTransportControlsInterop>().ok()?;
    let smtc: SystemMediaTransportControls = unsafe {
        interop
            .GetForWindow(HWND(hwnd as *mut std::ffi::c_void))
            .ok()?
    };

    let _ = smtc.SetIsEnabled(true);
    let _ = smtc.SetIsPlayEnabled(true);
    let _ = smtc.SetIsPauseEnabled(true);
    let _ = smtc.SetIsStopEnabled(true);
    let _ = smtc.SetIsPreviousEnabled(true);
    let _ = smtc.SetIsNextEnabled(true);

    let send = |tx: &SmtcSender, action: SmtcAction| {
        if let Ok(sender) = tx.lock() {
            let _ = sender.send(action);
        }
    };

    let tx_button = tx.clone();
    let button_handler: TypedEventHandler<
        SystemMediaTransportControls,
        windows::Media::SystemMediaTransportControlsButtonPressedEventArgs,
    > = TypedEventHandler::new(
        move |_sender: windows::core::Ref<SystemMediaTransportControls>,
              args: windows::core::Ref<
            windows::Media::SystemMediaTransportControlsButtonPressedEventArgs,
        >| {
            let button = args
                .as_ref()
                .and_then(|a| a.Button().ok())
                .map(|b| b.0)
                .unwrap_or(-1);
            // SMTC button ordinals: Play=0 Pause=1 Stop=2 Record=3
            // FastForward=4 Rewind=5 Next=6 Previous=7.
            let action = match button {
                0 => Some(SmtcAction::Play),
                1 => Some(SmtcAction::Pause),
                2 => Some(SmtcAction::Stop),
                4 => Some(SmtcAction::FastForward),
                5 => Some(SmtcAction::Rewind),
                6 => Some(SmtcAction::Next),
                7 => Some(SmtcAction::Previous),
                _ => None,
            };
            if let Some(action) = action {
                send(&tx_button, action);
            }
            Ok(())
        },
    );
    let button_token = smtc.ButtonPressed(&button_handler).ok()?;

    let tx_seek = tx.clone();
    let seek_handler: TypedEventHandler<
        SystemMediaTransportControls,
        windows::Media::PlaybackPositionChangeRequestedEventArgs,
    > = TypedEventHandler::new(
        move |_sender: windows::core::Ref<SystemMediaTransportControls>,
              args: windows::core::Ref<
            windows::Media::PlaybackPositionChangeRequestedEventArgs,
        >| {
            if let Some(args) = args.as_ref() {
                if let Ok(span) = args.RequestedPlaybackPosition() {
                    send(&tx_seek, SmtcAction::Seek(span.Duration / 10_000));
                }
            }
            Ok(())
        },
    );
    let position_token = smtc.PlaybackPositionChangeRequested(&seek_handler).ok()?;

    let tx_shuffle = tx.clone();
    let shuffle_handler: TypedEventHandler<
        SystemMediaTransportControls,
        windows::Media::ShuffleEnabledChangeRequestedEventArgs,
    > =
        TypedEventHandler::new(
            move |_sender: windows::core::Ref<SystemMediaTransportControls>,
                  args: windows::core::Ref<
                windows::Media::ShuffleEnabledChangeRequestedEventArgs,
            >| {
                if let Some(args) = args.as_ref() {
                    if let Ok(requested) = args.RequestedShuffleEnabled() {
                        send(&tx_shuffle, SmtcAction::SetShuffle(requested));
                    }
                }
                Ok(())
            },
        );
    let shuffle_token = smtc.ShuffleEnabledChangeRequested(&shuffle_handler).ok()?;

    let tx_repeat = tx.clone();
    let repeat_handler: TypedEventHandler<
        SystemMediaTransportControls,
        windows::Media::AutoRepeatModeChangeRequestedEventArgs,
    > =
        TypedEventHandler::new(
            move |_sender: windows::core::Ref<SystemMediaTransportControls>,
                  args: windows::core::Ref<
                windows::Media::AutoRepeatModeChangeRequestedEventArgs,
            >| {
                if let Some(args) = args.as_ref() {
                    if let Ok(mode) = args.RequestedAutoRepeatMode() {
                        // MediaPlaybackAutoRepeatMode: None=0 Track=1 List=2
                        // -> persisted RepeatMode: Off=0 All=1 One=2.
                        let target = match mode.0 {
                            1 => 2,
                            2 => 1,
                            _ => 0,
                        };
                        send(&tx_repeat, SmtcAction::SetRepeat(target));
                    }
                }
                Ok(())
            },
        );
    let repeat_token = smtc.AutoRepeatModeChangeRequested(&repeat_handler).ok()?;

    Some(SmtcSession {
        smtc,
        tokens: [button_token, position_token, shuffle_token, repeat_token],
    })
}

#[cfg(windows)]
impl Drop for SmtcSession {
    fn drop(&mut self) {
        let _ = self.smtc.RemoveButtonPressed(self.tokens[0]);
        let _ = self
            .smtc
            .RemovePlaybackPositionChangeRequested(self.tokens[1]);
        let _ = self
            .smtc
            .RemoveShuffleEnabledChangeRequested(self.tokens[2]);
        let _ = self
            .smtc
            .RemoveAutoRepeatModeChangeRequested(self.tokens[3]);
    }
}

#[cfg(windows)]
fn time_span_ms(ms: i64) -> windows::Foundation::TimeSpan {
    windows::Foundation::TimeSpan {
        Duration: ms.saturating_mul(10_000),
    }
}

impl SmtcSession {
    /// Publishes title/artist/album (+ optional thumbnail file).
    /// Returns false when the session died and should be dropped.
    pub fn publish_display(
        &self,
        title: &str,
        artist: &str,
        album: &str,
        thumbnail_path: Option<&Path>,
    ) -> bool {
        #[cfg(windows)]
        {
            self.publish_display_windows(title, artist, album, thumbnail_path)
        }
        #[cfg(not(windows))]
        {
            let _ = (title, artist, album, thumbnail_path);
            false
        }
    }

    #[cfg(windows)]
    fn publish_display_windows(
        &self,
        title: &str,
        artist: &str,
        album: &str,
        thumbnail_path: Option<&Path>,
    ) -> bool {
        use windows::core::HSTRING;
        use windows::Media::MediaPlaybackType;
        let result = (|| -> windows::core::Result<()> {
            let updater = self.smtc.DisplayUpdater()?;
            updater.SetType(MediaPlaybackType::Music)?;
            let music = updater.MusicProperties()?;
            music.SetTitle(&HSTRING::from(if title.is_empty() {
                "Unknown title"
            } else {
                title
            }))?;
            music.SetArtist(&HSTRING::from(artist))?;
            music.SetAlbumTitle(&HSTRING::from(album))?;
            if let Some(path) = thumbnail_path {
                if let Ok(operation) = windows::Storage::StorageFile::GetFileFromPathAsync(
                    &HSTRING::from(path.to_string_lossy().into_owned()),
                ) {
                    if let Ok(file) = operation.join() {
                        if let Ok(copy_op) =
                            updater.CopyFromFileAsync(MediaPlaybackType::Music, &file)
                        {
                            let _ = copy_op.join();
                        }
                    }
                }
            }
            updater.Update()
        })();
        result.is_ok()
    }

    pub fn publish_status(&self, has_track: bool, playing: bool) -> bool {
        #[cfg(windows)]
        {
            use windows::Media::MediaPlaybackStatus;
            let status = if !has_track {
                MediaPlaybackStatus::Stopped
            } else if playing {
                MediaPlaybackStatus::Playing
            } else {
                MediaPlaybackStatus::Paused
            };
            self.smtc.SetPlaybackStatus(status).is_ok()
                && self.smtc.SetIsNextEnabled(true).is_ok()
                && self.smtc.SetIsPreviousEnabled(true).is_ok()
        }
        #[cfg(not(windows))]
        {
            let _ = (has_track, playing);
            false
        }
    }

    pub fn publish_timeline(&self, position_ms: i64, duration_ms: i64) -> bool {
        #[cfg(windows)]
        {
            let result = (|| -> windows::core::Result<()> {
                let timeline =
                    windows::Media::SystemMediaTransportControlsTimelineProperties::new()?;
                timeline.SetStartTime(time_span_ms(0))?;
                timeline.SetEndTime(time_span_ms(duration_ms.max(0)))?;
                timeline.SetMinSeekTime(time_span_ms(0))?;
                timeline.SetMaxSeekTime(time_span_ms(duration_ms.max(0)))?;
                timeline.SetPosition(time_span_ms(position_ms.max(0)))?;
                self.smtc.UpdateTimelineProperties(&timeline)
            })();
            result.is_ok()
        }
        #[cfg(not(windows))]
        {
            let _ = (position_ms, duration_ms);
            false
        }
    }

    /// `repeat_mode` is the persisted int (Off=0, All=1, One=2).
    pub fn publish_shuffle_repeat(&self, shuffle: bool, repeat_mode: i32) -> bool {
        #[cfg(windows)]
        {
            use windows::Media::MediaPlaybackAutoRepeatMode;
            let mode = match repeat_mode {
                2 => MediaPlaybackAutoRepeatMode::Track,
                1 => MediaPlaybackAutoRepeatMode::List,
                _ => MediaPlaybackAutoRepeatMode::None,
            };
            self.smtc.SetShuffleEnabled(shuffle).is_ok()
                && self.smtc.SetAutoRepeatMode(mode).is_ok()
        }
        #[cfg(not(windows))]
        {
            let _ = (shuffle, repeat_mode);
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notification_launch_argument_round_trips() {
        let arg = notification_launch_argument("chart 1|Some Song|Some Artist");
        assert!(arg.starts_with(NOTIFICATION_LAUNCH_PREFIX));
        assert!(!arg.contains(' '));
        assert_eq!(
            notification_id_from_launch_argument(&arg).as_deref(),
            Some("chart 1|Some Song|Some Artist")
        );
        assert_eq!(notification_id_from_launch_argument("--other=1"), None);
        assert_eq!(
            notification_id_from_launch_argument("--notification-id=!!!"),
            None
        );
    }

    #[test]
    fn toast_xml_shape_matches_cpp() {
        let xml = toast_xml(
            "New release <b>& more</b>",
            "Line\nbreak",
            "--notification-id=abc",
            Some(Path::new(r"C:\art\cover.png")),
            true,
        );
        assert!(xml.contains("launch=\"--notification-id=abc\""));
        assert!(xml.contains("&lt;b&gt;&amp;"));
        assert!(xml.contains("Line break"));
        assert!(xml.contains("appLogoOverride"));
        assert!(xml.contains("<audio silent=\"true\"/>"));
        let quiet = toast_xml("t", "s", "x", None, false);
        assert!(!quiet.contains("<audio"));
        assert!(!quiet.contains("<image"));
    }

    #[test]
    fn pipe_name_sanitizes_user_and_profile() {
        let name = single_instance_pipe_name();
        assert!(name.starts_with("moodify-musicplayer-"));
        assert!(!name.contains(' '));
        assert!(!name.contains('\\'));
    }

    #[test]
    fn random_auth_strings_use_alphabet() {
        let value = random_auth_string(64);
        assert_eq!(value.len(), 64);
        assert!(value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | '~')));
    }
}
