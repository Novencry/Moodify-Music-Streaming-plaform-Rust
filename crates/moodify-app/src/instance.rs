//! One running player per desktop session. A second launch brings the open
//! window forward instead of creating another copy.
use std::time::{Duration, Instant};

#[cfg(windows)]
pub use imp::close_running;
pub use imp::Guard;

pub enum Start {
    First(Guard),
    Existing,
}

/// The title of the player's window, by which another copy finds it. Tests of
/// the whole program use a name of their own beside the user's player.
pub fn name() -> String {
    #[cfg(debug_assertions)]
    if let Ok(test) = std::env::var("MOODIFY_TEST_INSTANCE") {
        return format!("Moodify {test}");
    }
    "Moodify".into()
}

pub fn acquire(handoff: bool) -> Start {
    let start = Instant::now();
    let deadline = start + Duration::from_secs(if handoff { 15 } else { 4 });
    #[cfg(windows)]
    let mut asked = false;
    let mut last_focus = None;
    loop {
        if let Some(guard) = imp::try_acquire() {
            return Start::First(guard);
        }
        if !handoff
            && last_focus.is_none_or(|at: Instant| at.elapsed() >= Duration::from_millis(250))
        {
            last_focus = Some(Instant::now());
            if imp::focus_existing() {
                return Start::Existing;
            }
        }
        // Up to 3.0.1 the old version hid in the tray after an update instead
        // of ending, and the new one gave up.
        #[cfg(windows)]
        if handoff && !asked && start.elapsed() >= Duration::from_secs(3) {
            asked = true;
            let _ = imp::close_running(None);
            continue;
        }
        if Instant::now() >= deadline {
            return Start::Existing;
        }
        std::thread::sleep(Duration::from_millis(45));
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::{
        ffi::OsString,
        path::{Path, PathBuf},
    };
    use windows::{
        core::{BOOL, HSTRING, PWSTR},
        Win32::{
            Foundation::{
                CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, HWND, LPARAM,
                WAIT_TIMEOUT, WPARAM,
            },
            System::Threading::{
                AttachThreadInput, CreateMutexW, GetCurrentThreadId, OpenProcess,
                QueryFullProcessImageNameW, TerminateProcess, WaitForSingleObject,
                PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
                PROCESS_TERMINATE,
            },
            UI::WindowsAndMessaging::{
                BringWindowToTop, EnumWindows, GetForegroundWindow, GetWindowTextW,
                GetWindowThreadProcessId, IsIconic, IsWindowVisible, PostMessageW,
                SetForegroundWindow, ShowWindow, SwitchToThisWindow, SW_RESTORE, SW_SHOW, WM_CLOSE,
            },
        },
    };

    pub struct Guard(Option<HANDLE>);

    impl Drop for Guard {
        fn drop(&mut self) {
            if let Some(handle) = self.0.take() {
                unsafe {
                    let _ = CloseHandle(handle);
                }
            }
        }
    }

    pub fn try_acquire() -> Option<Guard> {
        let name = HSTRING::from(format!("Local\\{}.Player.v1", name()));
        unsafe {
            match CreateMutexW(None, false, &name) {
                Ok(handle) => {
                    if GetLastError() == ERROR_ALREADY_EXISTS {
                        let _ = CloseHandle(handle);
                        None
                    } else {
                        Some(Guard(Some(handle)))
                    }
                }
                Err(_) => Some(Guard(None)),
            }
        }
    }

    struct Search {
        title: String,
        visible: bool,
        found: Vec<HWND>,
    }

    unsafe extern "system" fn collect(hwnd: HWND, lp: LPARAM) -> BOOL {
        let search = &mut *(lp.0 as *mut Search);
        if search.visible && !IsWindowVisible(hwnd).as_bool() {
            return BOOL(1);
        }
        let mut text = [0u16; 64];
        let len = GetWindowTextW(hwnd, &mut text);
        if len > 0
            && String::from_utf16_lossy(&text[..len as usize]) == search.title
            && !search.found.contains(&hwnd)
        {
            search.found.push(hwnd);
        }
        BOOL(1)
    }

    fn player_windows(visible: bool) -> Vec<HWND> {
        let mut search = Search {
            title: name(),
            visible,
            found: Vec::new(),
        };
        unsafe {
            let _ = EnumWindows(
                Some(collect),
                LPARAM((&mut search as *mut Search).cast::<std::ffi::c_void>() as isize),
            );
        }
        search.found
    }

    fn window_pid(hwnd: HWND) -> u32 {
        let mut pid = 0;
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
        }
        pid
    }

    pub fn focus_existing() -> bool {
        player_windows(false).into_iter().any(bring_to_front)
    }

    fn bring_to_front(hwnd: HWND) -> bool {
        unsafe {
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            } else {
                let _ = ShowWindow(hwnd, SW_SHOW);
            }
            let foreground = GetForegroundWindow();
            let current = GetCurrentThreadId();
            let foreground_thread = if foreground.0.is_null() {
                0
            } else {
                GetWindowThreadProcessId(foreground, None)
            };
            let attached = foreground_thread != 0
                && foreground_thread != current
                && AttachThreadInput(current, foreground_thread, true).as_bool();
            let _ = BringWindowToTop(hwnd);
            let raised = SetForegroundWindow(hwnd).as_bool();
            if attached {
                let _ = AttachThreadInput(current, foreground_thread, false);
            }
            if !raised {
                SwitchToThisWindow(hwnd, true);
            }
            raised || GetForegroundWindow() == hwnd
        }
    }

    fn process_path(pid: u32) -> Option<PathBuf> {
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
        let mut buffer = [0u16; 32768];
        let mut len = buffer.len() as u32;
        let result = unsafe {
            QueryFullProcessImageNameW(
                handle,
                PROCESS_NAME_WIN32,
                PWSTR(buffer.as_mut_ptr()),
                &mut len,
            )
        };
        unsafe {
            let _ = CloseHandle(handle);
        }
        result.ok()?;
        Some(PathBuf::from(String::from_utf16_lossy(
            &buffer[..len as usize],
        )))
    }

    fn normalized(path: &Path) -> String {
        let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let mut text: OsString = path.into_os_string();
        let value = text.to_string_lossy();
        let value = value.strip_prefix(r"\\?\").unwrap_or(&value).to_string();
        text = OsString::from(value);
        text.to_string_lossy()
            .replace('/', "\\")
            .to_ascii_lowercase()
    }

    /// An update renames the running program to `Moodify.exe.….previous`.
    fn is_player(program: &Path) -> bool {
        program
            .file_name()
            .is_some_and(|n| n.to_string_lossy().to_ascii_lowercase().starts_with("moodify"))
    }

    /// Closes running Moodify windows gracefully so they save playback first.
    /// `target` limits the gesture to processes started from that executable.
    pub fn close_running(target: Option<&Path>) -> Result<usize, String> {
        let windows = player_windows(false);
        let own = std::process::id();
        let mut selected: Vec<u32> = Vec::new();
        for &hwnd in &windows {
            let pid = window_pid(hwnd);
            if pid == 0 || pid == own || selected.contains(&pid) {
                continue;
            }
            // A folder called Moodify has a window with this title as well.
            let ours = process_path(pid).is_some_and(|path| match target {
                Some(target) => normalized(&path) == normalized(target),
                None => is_player(&path),
            });
            if !ours {
                continue;
            }
            selected.push(pid);
        }
        if selected.is_empty() {
            return Ok(0);
        }
        let mut processes = Vec::new();
        for &pid in &selected {
            if let Ok(handle) = unsafe {
                OpenProcess(
                    PROCESS_SYNCHRONIZE | PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION,
                    false,
                    pid,
                )
            } {
                processes.push((pid, handle));
            }
        }
        for &hwnd in &windows {
            if selected.contains(&window_pid(hwnd)) {
                crate::tray::request_quit(hwnd.0 as isize);
                unsafe {
                    let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
            }
        }
        let alive = |handle: HANDLE| unsafe { WaitForSingleObject(handle, 0) == WAIT_TIMEOUT };
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if processes.iter().all(|(_, handle)| !alive(*handle)) {
                break;
            }
            if Instant::now() >= deadline {
                for (_, handle) in &processes {
                    if alive(*handle) {
                        unsafe {
                            let _ = TerminateProcess(*handle, 1);
                        }
                    }
                }
                let until = Instant::now() + Duration::from_secs(2);
                while Instant::now() < until && processes.iter().any(|(_, handle)| alive(*handle)) {
                    std::thread::sleep(Duration::from_millis(30));
                }
                break;
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        let failed = processes.iter().any(|(_, handle)| alive(*handle))
            || player_windows(false)
                .into_iter()
                .any(|hwnd| selected.contains(&window_pid(hwnd)));
        for (_, handle) in processes {
            unsafe {
                let _ = CloseHandle(handle);
            }
        }
        if failed {
            Err("Couldn’t close the open Moodify window.".into())
        } else {
            Ok(selected.len())
        }
    }

    #[cfg(test)]
    #[test]
    fn only_the_player_is_closed() {
        for (program, ours) in [
            (r"C:\Programs\Moodify\Moodify.exe", true),
            (r"C:\Programs\Moodify\Moodify.exe.18b2.previous", true),
            (r"D:\moodify\moodify.exe", true),
            (r"C:\Windows\explorer.exe", false),
            (r"C:\Moodify\chrome.exe", false),
        ] {
            assert_eq!(is_player(Path::new(program)), ours, "{program}");
        }
    }
}

#[cfg(unix)]
mod imp {
    use super::*;
    use std::{
        fs::{File, OpenOptions, TryLockError},
        path::PathBuf,
        process::Command,
    };

    pub struct Guard {
        _file: File,
    }

    fn lock_path() -> PathBuf {
        crate::user_data::data_dir().join("instance.lock")
    }

    pub fn try_acquire() -> Option<Guard> {
        let path = lock_path();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .open(path)
            .ok()?;
        match file.try_lock() {
            Ok(()) | Err(TryLockError::Error(_)) => Some(Guard { _file: file }),
            Err(TryLockError::WouldBlock) => None,
        }
    }

    pub fn focus_existing() -> bool {
        #[cfg(target_os = "macos")]
        {
            return Command::new("osascript")
                .args(["-e", r#"tell application "Moodify" to activate"#])
                .output()
                .is_ok_and(|out| out.status.success());
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            for (bin, args) in [
                ("wmctrl", vec!["-a", "Moodify"]),
                (
                    "xdotool",
                    vec![
                        "search",
                        "--onlyvisible",
                        "--name",
                        "^Moodify$",
                        "windowactivate",
                        "--sync",
                    ],
                ),
            ] {
                if Command::new(bin)
                    .args(args)
                    .output()
                    .is_ok_and(|out| out.status.success())
                {
                    return true;
                }
            }
        }
        false
    }
}

#[cfg(not(any(windows, unix)))]
mod imp {
    use super::*;

    pub struct Guard;

    pub fn try_acquire() -> Option<Guard> {
        Some(Guard)
    }

    pub fn focus_existing() -> bool {
        false
    }
}
