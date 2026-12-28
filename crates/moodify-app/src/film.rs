//! Plays a short looping song video (Canvas). A thread of its own decodes a
//! few pictures ahead at the clip's own size and frame rate, and sleeps while
//! nobody takes them: a paused song, a minimized window or a closed panel
//! decodes nothing. No audio, network protocols or files.
use super::Arc;
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TryRecvError};

/// Width over height of every Canvas on screen; other clips are cropped.
pub const SHAPE: f32 = 9. / 16.;
const AHEAD: usize = 3;

/// How the pictures of one clip lie in memory (NV12) and what they mean.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Layout {
    /// Bytes per row and rows of the brightness plane, padding included.
    pub pitch: u32,
    pub rows: u32,
    /// The part to show: left, top, right and bottom in pixels.
    pub crop: [u32; 4],
    /// Brightness from 16 to 235, as nearly all videos have it.
    pub limited: bool,
    /// Colors of standard definition video instead of HD.
    pub bt601: bool,
}
impl Layout {
    fn new(w: u32, h: u32, pitch: u32, rows: u32, limited: bool, bt601: bool) -> Self {
        let cw = w.min(h * 9 / 16).max(2) & !1;
        let ch = h.min(w * 16 / 9).max(2) & !1;
        let (x, y) = ((w - cw) / 2 & !1, (h - ch) / 2 & !1);
        Self {
            pitch,
            rows,
            crop: [x, y, x + cw, y + ch],
            limited,
            bt601,
        }
    }
    /// Average color (0 to 255) of the left and right half of the picture.
    pub fn light(&self, data: &[u8]) -> [[f32; 3]; 2] {
        let [x0, y0, x1, y1] = self.crop.map(|v| v as usize);
        let (w, h, pitch) = (x1 - x0, y1 - y0, self.pitch as usize);
        [0, w / 2].map(|side| {
            let (mut y, mut u, mut v) = (0., 0., 0.);
            for j in 0..8 {
                for i in 0..8 {
                    let row = y0 + (j * 2 + 1) * h / 16;
                    let col = x0 + side + (i * 2 + 1) * w / 32;
                    let uv = pitch * self.rows as usize + row / 2 * pitch + (col & !1);
                    y += data[row * pitch + col] as f32;
                    u += data[uv] as f32;
                    v += data[uv + 1] as f32
                }
            }
            let (mut y, mut u, mut v) = (y / 64., u / 64. - 128., v / 64. - 128.);
            if self.limited {
                y = (y - 16.) * 255. / 219.;
                u *= 255. / 224.;
                v *= 255. / 224.;
            }
            let [rv, gu, gv, bu] = if self.bt601 {
                [1.402, 0.3441, 0.7141, 1.772]
            } else {
                [1.5748, 0.1873, 0.4681, 1.8556]
            };
            [y + rv * v, y - gu * u - gv * v, y + bu * u].map(|c| c.clamp(0., 255.))
        })
    }
}

pub struct Picture {
    pub data: Arc<Vec<u8>>,
    pub layout: Layout,
    /// Seconds until the next picture.
    pub time: f64,
}
pub struct Film {
    pub first: Option<Picture>,
    rx: Receiver<Picture>,
}
impl Film {
    /// `Ok(None)`: not decoded yet. `Err`: the clip cannot be played further.
    pub fn next(&self) -> Result<Option<Picture>, ()> {
        match self.rx.try_recv() {
            Ok(p) => Ok(Some(p)),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => Err(()),
        }
    }
    /// Starts decoding and waits for the first picture. Blocks.
    pub fn open(clip: Arc<Vec<u8>>) -> Option<Self> {
        Self::start(move |tx| {
            play(&clip, &tx);
        })
    }
    fn start(run: impl FnOnce(SyncSender<Picture>) + Send + 'static) -> Option<Self> {
        let (tx, rx) = sync_channel(AHEAD);
        std::thread::Builder::new()
            .name("canvas".into())
            .spawn(move || run(tx))
            .ok()?;
        let first = rx.recv().ok()?;
        Some(Self {
            first: Some(first),
            rx,
        })
    }
    /// Repeats pictures that are in memory already.
    #[cfg(test)]
    pub fn of(frames: Vec<Arc<Vec<u8>>>, w: u32, h: u32, fps: f64) -> Option<Self> {
        if frames.is_empty() {
            return None;
        }
        Self::start(move |tx| {
            let layout = Layout::new(w, h, w, h, true, false);
            for data in frames.iter().cycle() {
                let p = Picture {
                    data: data.clone(),
                    layout,
                    time: 1. / fps,
                };
                if tx.send(p).is_err() {
                    break;
                }
            }
        })
    }
}

#[cfg(not(windows))]
fn play(clip: &[u8], tx: &SyncSender<Picture>) -> Option<()> {
    const W: u32 = 288;
    const H: u32 = 512;
    const FPS: f64 = 20.;
    let frames = super::canvas_codec::decode(clip, W as usize, H as usize, FPS)?;
    let layout = Layout::new(W, H, W, H, true, false);
    for data in frames.iter().cycle() {
        let p = Picture {
            data: data.clone(),
            layout,
            time: 1. / FPS,
        };
        tx.send(p).ok()?
    }
    None
}

#[cfg(windows)]
use windows::{
    core::{Interface, GUID},
    Win32::{
        Foundation::HMODULE,
        Graphics::{Direct3D::D3D_DRIVER_TYPE_HARDWARE, Direct3D11::*, Dxgi::IDXGIDevice3},
        Media::MediaFoundation::*,
        System::Com::{StructuredStorage::PROPVARIANT, *},
        UI::Shell::SHCreateMemStream,
    },
};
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

/// The graphics card's video decoder costs far less than the processor. Where
/// there is none, or it refuses the clip, the processor decodes.
#[cfg(windows)]
fn play(clip: &[u8], tx: &SyncSender<Picture>) -> Option<()> {
    let mut started = false;
    decode(clip, tx, true, &mut started);
    tidy();
    if !started {
        decode(clip, tx, false, &mut started);
    }
    None
}

/// The connection to the graphics card, shared by all videos: drivers do not
/// give back everything a closed one used.
#[cfg(windows)]
struct Card {
    settings: IMFAttributes,
    device: ID3D11Device,
}
// Both may be used from any thread; the device is protected below.
#[cfg(windows)]
unsafe impl Send for Card {}
#[cfg(windows)]
static CARD: std::sync::Mutex<Option<Card>> = std::sync::Mutex::new(None);

/// Reader settings that hand the decoding to the graphics card.
#[cfg(windows)]
fn hardware() -> windows::core::Result<IMFAttributes> {
    let mut card = CARD.lock().unwrap_or_else(|e| e.into_inner());
    // A new driver or a sleeping PC can end the connection.
    if let Some(c) = card.as_ref() {
        if unsafe { c.device.GetDeviceRemovedReason() }.is_ok() {
            return Ok(c.settings.clone());
        }
        *card = None;
    }
    let new = connect()?;
    Ok(card.insert(new).settings.clone())
}

/// Has the driver free the memory of a closed video now instead of some day.
#[cfg(windows)]
fn tidy() {
    let card = CARD.lock().unwrap_or_else(|e| e.into_inner());
    let Some(card) = card.as_ref() else { return };
    unsafe {
        if let Ok(context) = card.device.GetImmediateContext() {
            context.ClearState();
            context.Flush();
        }
        if let Ok(device) = card.device.cast::<IDXGIDevice3>() {
            device.Trim()
        }
    }
}

#[cfg(windows)]
fn connect() -> windows::core::Result<Card> {
    static KEEP: std::sync::Once = std::sync::Once::new();
    unsafe {
        // The connection outlives the thread that made it.
        KEEP.call_once(|| {
            let _ = CoIncrementMTAUsage();
            let _ = MFStartup(MF_VERSION, MFSTARTUP_FULL);
        });
        let mut device: Option<ID3D11Device> = None;
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            None,
        )?;
        let device = device.ok_or_else(windows::core::Error::empty)?;
        // Media Foundation uses it from its own threads.
        let _ = device
            .cast::<ID3D11Multithread>()?
            .SetMultithreadProtected(true);
        let (mut token, mut manager) = (0, None);
        MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
        let manager: IMFDXGIDeviceManager = manager.ok_or_else(windows::core::Error::empty)?;
        manager.ResetDevice(&device, token)?;
        let mut settings = None;
        MFCreateAttributes(&mut settings, 1)?;
        let settings = settings.ok_or_else(windows::core::Error::empty)?;
        settings.SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, &manager)?;
        Ok(Card { settings, device })
    }
}

/// Decodes the clip over and over until the receiver is gone.
#[cfg(windows)]
fn decode(
    clip: &[u8],
    tx: &SyncSender<Picture>,
    card: bool,
    started: &mut bool,
) -> Option<()> {
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok().ok()?;
        let _apt = Apartment;
        MFStartup(MF_VERSION, MFSTARTUP_FULL).ok()?;
        let _mf = Media;
        let mem = SHCreateMemStream(Some(clip))?;
        let stream = MFCreateMFByteStreamOnStream(&mem).ok()?;
        let settings = if card { Some(hardware().ok()?) } else { None };
        let reader = MFCreateSourceReaderFromByteStream(&stream, settings.as_ref()).ok()?;
        let video = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
        // A sound track would pile up unread.
        reader
            .SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)
            .ok()?;
        reader.SetStreamSelection(video, true).ok()?;
        let mt = MFCreateMediaType().ok()?;
        mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).ok()?;
        mt.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12).ok()?;
        reader.SetCurrentMediaType(video, None, &mt).ok()?;
        let mt = reader.GetCurrentMediaType(video).ok()?;
        let dims = mt.GetUINT64(&MF_MT_FRAME_SIZE).ok()?;
        let (w, h) = ((dims >> 32) as u32, dims as u32);
        if !(16..=4096).contains(&w) || !(16..=4096).contains(&h) || w % 2 != 0 || h % 2 != 0 {
            return None;
        }
        let limited = mt.GetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE).unwrap_or(0)
            != MFNominalRange_0_255.0 as u32;
        let matrix = mt.GetUINT32(&MF_MT_YUV_MATRIX).unwrap_or(0) as i32;
        let bt601 = matrix == MFVideoTransferMatrix_BT601.0
            || matrix == MFVideoTransferMatrix_Unknown.0 && w < 1280 && h <= 576;
        // Pictures the screen is done with are filled again.
        let mut pool: Vec<Arc<Vec<u8>>> = Vec::new();
        loop {
            let mut any = false;
            loop {
                let (mut flags, mut sample) = (0, None);
                reader
                    .ReadSample(video, 0, None, Some(&mut flags), None, Some(&mut sample))
                    .ok()?;
                if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                    break;
                }
                let Some(s) = sample else { continue };
                let time = s.GetSampleDuration().unwrap_or(0) as f64 / 10_000_000.;
                let buf = s.ConvertToContiguousBuffer().ok()?;
                let plane = buf.cast::<IMF2DBuffer>().ok();
                let len = match &plane {
                    Some(p) => p.GetContiguousLength().ok()?,
                    None => buf.GetCurrentLength().ok()?,
                } as usize;
                let (pitch, rows) = padding(w as usize, h as usize, len)?;
                let mut data = pool
                    .iter()
                    .position(|p| Arc::strong_count(p) == 1 && p.len() == len)
                    .map(|i| pool.swap_remove(i))
                    .unwrap_or_else(|| Arc::new(vec![0; len]));
                let out = Arc::get_mut(&mut data)?;
                if let Some(plane) = plane {
                    plane.ContiguousCopyTo(out).ok()?;
                } else {
                    let mut ptr = std::ptr::null_mut();
                    let mut size = 0;
                    buf.Lock(&mut ptr, None, Some(&mut size)).ok()?;
                    let valid = !ptr.is_null() && size as usize == len;
                    if valid {
                        out.copy_from_slice(std::slice::from_raw_parts(ptr, len))
                    }
                    buf.Unlock().ok()?;
                    if !valid {
                        return None;
                    }
                }
                pool.push(data.clone());
                if pool.len() > AHEAD + 3 {
                    pool.remove(0);
                }
                any = true;
                *started = true;
                let p = Picture {
                    data,
                    layout: Layout::new(w, h, pitch as u32, rows as u32, limited, bt601),
                    time: if (0.008..=1.).contains(&time) { time } else { 1. / 30. },
                };
                tx.send(p).ok()?
            }
            if !any {
                return None;
            }
            reader
                .SetCurrentPosition(&GUID::zeroed(), &PROPVARIANT::from(0i64))
                .ok()?;
        }
    }
}

/// Bytes per row and rows. MF may expose coded macroblocks (e.g. 1088 wide)
/// around a 1080px picture.
#[cfg(windows)]
fn padding(w: usize, h: usize, len: usize) -> Option<(usize, usize)> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn padded_frames() {
        assert_eq!(padding(1080, 1920, 3133440), Some((1088, 1920)));
        assert_eq!(padding(1080, 1920, 42), None);
    }
    /// Both decoders must give the same picture; the test passes where the
    /// graphics card has none.
    #[cfg(windows)]
    #[test]
    fn card_and_processor_decode_alike() {
        let clip = include_bytes!("../tests/fixtures/canvas_tiny.mp4");
        let shot = |card| {
            let (tx, rx) = sync_channel(AHEAD);
            std::thread::spawn(move || {
                decode(clip, &tx, card, &mut false);
            });
            rx.recv().ok()
        };
        let slow = shot(false).expect("processor");
        let Some(fast) = shot(true) else {
            return eprintln!("no video decoder in the graphics card");
        };
        assert_eq!(slow.layout.crop, fast.layout.crop);
        assert_eq!(slow.layout.limited, fast.layout.limited);
        let (a, b) = (slow.layout.light(&slow.data), fast.layout.light(&fast.data));
        for (a, b) in a.iter().flatten().zip(b.iter().flatten()) {
            assert!((a - b).abs() < 1., "{a} {b}");
        }
    }
    #[test]
    fn other_shapes_are_cropped_in_the_middle() {
        let crop = |w, h| Layout::new(w, h, w, h, true, false).crop;
        assert_eq!(crop(720, 1280), [0, 0, 720, 1280]);
        assert_eq!(crop(1080, 1920), [0, 0, 1080, 1920]);
        assert_eq!(crop(720, 720), [158, 0, 562, 720]);
        assert_eq!(crop(720, 1600), [0, 160, 720, 1440]);
    }
    #[test]
    fn light_knows_the_brightness_range() {
        let mut data = vec![16; 288 * 512];
        data.resize(288 * 512 * 3 / 2, 128);
        let light = |limited| Layout::new(288, 512, 288, 512, limited, false).light(&data)[0][1];
        assert_eq!(light(true), 0.);
        assert_eq!(light(false), 16.);
    }
    #[test]
    fn plays_in_a_loop_and_stops() {
        let clip = include_bytes!("../tests/fixtures/canvas_tiny.mp4").to_vec();
        let mut film = Film::open(Arc::new(clip)).expect("open");
        let first = film.first.take().expect("picture");
        let [x0, y0, x1, y1] = first.layout.crop;
        assert!(x1 > x0 && y1 > y0 && first.time > 0.);
        let size = first.layout.pitch * first.layout.rows * 3 / 2;
        assert_eq!(first.data.len(), size as usize);
        // Longer than the clip, so it has to start over.
        let (mut n, mut same) = (0, 0);
        let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while n < 150 {
            assert!(std::time::Instant::now() < end, "only {n} pictures");
            match film.next().expect("still playing") {
                Some(p) => {
                    n += 1;
                    same += usize::from(p.data == first.data)
                }
                None => std::thread::sleep(std::time::Duration::from_millis(1)),
            }
        }
        assert!(same > 0 && same < n);
    }
    #[test]
    fn broken_clips_are_refused() {
        assert!(Film::open(Arc::new(Vec::new())).is_none());
        assert!(Film::open(Arc::new(b"not an mp4".to_vec())).is_none());
    }
}
