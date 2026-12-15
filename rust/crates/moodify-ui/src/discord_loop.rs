//! Discord Rich Presence live loop: connects to the local Discord IPC
//! pipe, performs the v1 handshake, and forwards SET_ACTIVITY frames
//! from the App. Port of the connection/framing behaviour in
//! `DiscordRichPresence.cpp` (application id, pipe `discord-ipc-0..9`,
//! opcode framing) using the `moodify-clients::discord` codec.
//!
//! The loop runs on its own thread: it polls the command channel and
//! `PeekNamedPipe` so writes never block reads. When Discord is not
//! running it retries quietly; when the App drops the command sender
//! the thread exits.

use moodify_clients::discord;
use std::sync::mpsc::{Receiver, Sender};
use std::time::Duration;

/// Spawns the presence loop. Send `SET_ACTIVITY` JSON payloads (already
/// built with `discord::set_activity_frame`) on `cmd_tx`.
pub fn spawn_loop(application_id: String, cmd_rx: Receiver<String>) {
    std::thread::spawn(move || {
        run(application_id, cmd_rx);
    });
}

#[cfg(windows)]
struct PipeHandle(windows::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl Drop for PipeHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

#[cfg(windows)]
fn connect_pipe(index: usize) -> Option<PipeHandle> {
    use windows::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    let path: Vec<u16> = format!(r"\\.\pipe\discord-ipc-{index}")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let handle = unsafe {
        CreateFileW(
            windows::core::PCWSTR(path.as_ptr()),
            (GENERIC_READ | GENERIC_WRITE).0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
    };
    match handle {
        Ok(h) if !h.is_invalid() => Some(PipeHandle(h)),
        _ => None,
    }
}

#[cfg(windows)]
fn write_all(handle: windows::Win32::Foundation::HANDLE, bytes: &[u8]) -> bool {
    use windows::Win32::Storage::FileSystem::WriteFile;
    let mut written_total: usize = 0;
    while written_total < bytes.len() {
        let mut written: u32 = 0;
        let chunk = &bytes[written_total..];
        let result = unsafe { WriteFile(handle, Some(chunk), Some(&mut written), None) };
        if result.is_err() || written == 0 {
            return false;
        }
        written_total += written as usize;
    }
    true
}

#[cfg(windows)]
fn read_exact(handle: windows::Win32::Foundation::HANDLE, mut buffer: &mut [u8]) -> bool {
    use windows::Win32::Storage::FileSystem::ReadFile;
    while !buffer.is_empty() {
        let mut read: u32 = 0;
        let result = unsafe { ReadFile(handle, Some(buffer), Some(&mut read), None) };
        if result.is_err() || read == 0 {
            return false;
        }
        let (_, rest) = buffer.split_at_mut(read as usize);
        buffer = rest;
    }
    true
}

#[cfg(windows)]
fn peek_available(handle: windows::Win32::Foundation::HANDLE) -> u32 {
    use windows::Win32::System::Pipes::PeekNamedPipe;
    let mut available: u32 = 0;
    let result = unsafe { PeekNamedPipe(handle, None, 0, None, Some(&mut available), None) };
    if result.is_err() {
        u32::MAX
    } else {
        available
    }
}

#[cfg(windows)]
fn run(application_id: String, cmd_rx: Receiver<String>) {
    loop {
        // Drain commands while disconnected; bail out when the App goes away.
        match cmd_rx.try_recv() {
            Ok(_) => {}
            Err(std::sync::mpsc::TryRecvError::Disconnected) => return,
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
        }
        let mut pipe: Option<PipeHandle> = None;
        for index in 0..discord::PIPE_COUNT {
            if let Some(handle) = connect_pipe(index) {
                pipe = Some(handle);
                break;
            }
        }
        let Some(pipe) = pipe else {
            std::thread::sleep(Duration::from_secs(5));
            continue;
        };
        if !write_all(pipe.0, &discord::handshake_frame(&application_id)) {
            std::thread::sleep(Duration::from_secs(1));
            continue;
        }
        // Connected: serve writes from the channel and inbound frames
        // (PING → PONG with the same payload, close frames end us).
        loop {
            match cmd_rx.try_recv() {
                Ok(payload) => {
                    if !write_all(pipe.0, &discord::encode_frame(1, &payload)) {
                        break;
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => return,
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
            let available = peek_available(pipe.0);
            if available == u32::MAX {
                break;
            }
            if available >= 8 {
                let mut header = [0u8; 8];
                if !read_exact(pipe.0, &mut header) {
                    break;
                }
                let opcode = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
                let len = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
                if len > 1_048_576 {
                    break;
                }
                let mut payload = vec![0u8; len];
                if !read_exact(pipe.0, &mut payload) {
                    break;
                }
                match opcode {
                    0 => {
                        // FRAME: DISPATCH (READY etc.) — presence is live.
                    }
                    1 => {
                        // PING: answer PONG (opcode 3) with the same payload.
                        if let Ok(text) = String::from_utf8(payload) {
                            if !write_all(pipe.0, &discord::encode_frame(3, &text)) {
                                break;
                            }
                        }
                    }
                    2 => {
                        // CLOSE: Discord is going away; reconnect later.

                        break;
                    }
                    _ => {}
                }
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

#[cfg(not(windows))]
fn run(_application_id: String, cmd_rx: Receiver<String>) {
    // Presence is Windows-only in practice (named pipes); drain and exit
    // when the App drops the sender.
    while cmd_rx.recv().is_ok() {}
}

/// Convenience: builds the SET_ACTIVITY JSON payload for the loop.
pub fn activity_payload(
    title: &str,
    artist: &str,
    album: &str,
    started_epoch_sec: i64,
    artwork_url: &str,
    duration_sec: i32,
    nonce_counter: u64,
) -> String {
    let pid = std::process::id();
    let activity = discord::build_activity(
        title,
        artist,
        album,
        started_epoch_sec,
        artwork_url,
        duration_sec,
    );
    let nonce = format!("moodify-{pid}-{nonce_counter}");
    discord::set_activity_frame(pid, &activity, &nonce, None, None, 0).to_string()
}

pub fn cmd_sender() -> (Sender<String>, Receiver<String>) {
    std::sync::mpsc::channel()
}
