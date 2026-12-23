//! Native platform services: folder picker and Canvas frame decoding.
//! Windows uses shell/Media Foundation; other desktops use desktop dialogs and
//! the cross-platform Canvas decoder (`canvas_codec`).
use super::Arc;

#[cfg(windows)]
use super::worker::{FPS, VH, VW};
#[cfg(windows)]
use windows::{
    core::Interface,
    Win32::{Media::MediaFoundation::*, System::Com::*, UI::Shell::*},
};

#[cfg(all(not(windows), not(target_os = "macos")))]
pub fn pick_folder() -> Option<String> {
    use std::process::Command;
    for (bin, args) in [
        ("zenity", vec!["--file-selection", "--directory"]),
        ("kdialog", vec!["--getexistingdirectory", "."]),
    ] {
        let Ok(out) = Command::new(bin).args(args).output() else {
            continue;
        };
        if !out.status.success() {
            continue;
        }
        let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !path.is_empty() {
            return Some(path);
        }
    }
    None
}

#[cfg(target_os = "macos")]
pub fn pick_folder() -> Option<String> {
    use std::process::Command;
    let script = r#"POSIX path of (choose folder with prompt "Choose a music folder")"#;
    let out = Command::new("osascript")
        .args(["-e", script])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!path.is_empty()).then_some(path)
}

#[cfg(not(windows))]
pub fn decode_canvas(bytes: Vec<u8>) -> Option<Vec<Arc<Vec<u8>>>> {
    use super::worker::{FPS, VH, VW};
    super::canvas_codec::decode(&bytes, VW as usize, VH as usize, FPS)
}

#[cfg(windows)]
struct Apartment;
#[cfg(windows)]
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}
#[cfg(windows)]
struct Media;
#[cfg(windows)]
impl Drop for Media {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
        }
    }
}

#[cfg(windows)]
pub fn pick_folder() -> Option<String> {
    // A fresh STA avoids inheriting a media worker's MTA.
    std::thread::spawn(|| unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().ok()?;
        let _apt = Apartment;
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        dialog
            .SetOptions(FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST)
            .ok()?;
        dialog.Show(None).ok()?;
        let path = dialog
            .GetResult()
            .ok()?
            .GetDisplayName(SIGDN_FILESYSPATH)
            .ok()?;
        let text = path.to_string().ok();
        CoTaskMemFree(Some(path.0.cast()));
        text
    })
    .join()
    .ok()
    .flatten()
}

#[cfg(windows)]
pub fn decode_canvas(bytes: Vec<u8>) -> Option<Vec<Arc<Vec<u8>>>> {
    // The source is an in-memory Canvas MP4, never an episode video or URL.
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok().ok()?;
        let _apt = Apartment;
        MFStartup(MF_VERSION, MFSTARTUP_FULL).ok()?;
        let _mf = Media;
        let mem = SHCreateMemStream(Some(&bytes))?;
        let stream = MFCreateMFByteStreamOnStream(&mem).ok()?;
        let reader = MFCreateSourceReaderFromByteStream(&stream, None).ok()?;
        let video = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
        let mt = MFCreateMediaType().ok()?;
        mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).ok()?;
        mt.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12).ok()?;
        reader.SetCurrentMediaType(video, None, &mt).ok()?;
        let dims = reader
            .GetCurrentMediaType(video)
            .ok()?
            .GetUINT64(&MF_MT_FRAME_SIZE)
            .ok()?;
        let (w, h) = ((dims >> 32) as usize, dims as u32 as usize);
        if !(2..=4096).contains(&w) || !(2..=4096).contains(&h) || w % 2 != 0 || h % 2 != 0 {
            return None;
        }
        let mut tmp = vec![0; w * h * 3 / 2];
        let mut frames = Vec::new();
        let mut origin = None;
        for _ in 0..900 {
            let (mut flags, mut ts, mut sample) = (0, 0, None);
            reader
                .ReadSample(
                    video,
                    0,
                    None,
                    Some(&mut flags),
                    Some(&mut ts),
                    Some(&mut sample),
                )
                .ok()?;
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 || frames.len() >= 180 {
                break;
            }
            let Some(s) = sample else { continue };
            let elapsed = ts.saturating_sub(*origin.get_or_insert(ts)) as f64 / 10_000_000.;
            let index = (elapsed * FPS).round() as usize;
            if index < frames.len() {
                continue;
            }
            let buf = s.ConvertToContiguousBuffer().ok()?;
            let plane = buf.cast::<IMF2DBuffer>().ok();
            let len = match &plane {
                Some(p) => p.GetContiguousLength().ok()?,
                None => buf.GetCurrentLength().ok()?,
            } as usize;
            let (pitch, rows) = layout(w, h, len)?;
            tmp.resize(len, 0);
            if let Some(plane) = plane {
                plane.ContiguousCopyTo(&mut tmp).ok()?;
            } else {
                let mut ptr = std::ptr::null_mut();
                let mut size = 0;
                buf.Lock(&mut ptr, None, Some(&mut size)).ok()?;
                let valid = !ptr.is_null() && size as usize == len;
                if valid {
                    tmp.copy_from_slice(std::slice::from_raw_parts(ptr, len))
                }
                buf.Unlock().ok()?;
                if !valid {
                    return None;
                }
            }
            let frame = Arc::new(scale(&tmp, w, h, pitch, rows));
            while frames.len() < index.min(179) {
                frames.push(frames.last().cloned().unwrap_or_else(|| frame.clone()))
            }
            frames.push(frame);
        }
        Some(frames)
    }
}
// MF may expose coded macroblocks (e.g. 1088 wide) around a 1080px picture.
#[cfg(windows)]
fn layout(w: usize, h: usize, len: usize) -> Option<(usize, usize)> {
    for align in [1, 2, 4, 8, 16, 32, 64, 128, 256] {
        let pitch = w.next_multiple_of(align);
        for rows in [
            h,
            h.next_multiple_of(16),
            h.next_multiple_of(32),
            h.next_multiple_of(64),
        ] {
            if pitch * rows * 3 / 2 == len {
                return Some((pitch, rows));
            }
        }
    }
    None
}
#[cfg(windows)]
#[test]
fn padded_frames() {
    assert_eq!(layout(1080, 1920, 3133440), Some((1088, 1920)));
    assert_eq!(layout(1080, 1920, 42), None);
}
#[cfg(windows)]
fn scale(src: &[u8], w: usize, h: usize, pitch: usize, rows: usize) -> Vec<u8> {
    let (dw, dh) = (VW as usize, VH as usize);
    let (cw, ch) = (w.min(h * dw / dh) & !1, h.min(w * dh / dw) & !1);
    let (ox, oy) = (((w - cw) / 2) & !1, ((h - ch) / 2) & !1);
    let mut out = vec![0; dw * dh * 3 / 2];
    for y in 0..dh {
        let sy = oy + y * ch / dh;
        for x in 0..dw {
            let sx = ox + x * cw / dw;
            out[y * dw + x] = src[sy * pitch + sx];
            if (x | y) & 1 == 0 {
                let a = pitch * rows + (sy / 2) * pitch + (sx & !1);
                let b = dw * dh + (y / 2) * dw + x;
                out[b..b + 2].copy_from_slice(&src[a..a + 2])
            }
        }
    }
    out
}
