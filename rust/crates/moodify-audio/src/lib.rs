//! Audio engine.
//!
//! Phase 0 spike: decode a file with symphonia into an in-memory f32 buffer
//! (resampled to the output device), then play it through a cpal output
//! stream whose callback only touches atomics. The point of the spike is
//! the threading proof: the callback keeps firing on schedule while the
//! calling/UI thread is blocked, with inter-callback gaps recorded in
//! [`AudioStats`]. Phase 3 replaces preload-decode with streaming decode +
//! the DSP chain on a dedicated audio thread (never lock/allocate in the
//! cpal callback there either).

use std::fs::File;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Debug, thiserror::Error)]
pub enum AudioError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("symphonia: {0}")]
    Symphonia(String),
    #[error("cpal: {0}")]
    Cpal(String),
}

/// Callback statistics shared with the UI/test thread. Atomics only — safe
/// to poll from the render loop.
#[derive(Debug, Default)]
pub struct AudioStats {
    pub callbacks: AtomicU64,
    pub max_gap_us: AtomicU64,
    pub played_frames: AtomicUsize,
    pub finished: AtomicBool,
    pub failed: AtomicBool,
}

impl AudioStats {
    pub fn snapshot(&self) -> (u64, f64, usize) {
        (
            self.callbacks.load(Ordering::Relaxed),
            self.max_gap_us.load(Ordering::Relaxed) as f64 / 1000.0,
            self.played_frames.load(Ordering::Relaxed),
        )
    }
    pub fn is_finished(&self) -> bool {
        self.finished.load(Ordering::Relaxed)
    }
}

fn now_us() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_micros() as u64)
        .unwrap_or(0)
}

/// Decodes `path` fully to interleaved f32 at `out_rate`/`out_channels`.
fn decode_to_pcm(path: &Path, out_rate: u32, out_channels: usize) -> Result<Vec<f32>, AudioError> {
    use symphonia::core::codecs::DecoderOptions;
    use symphonia::core::errors::Error as SymError;
    use symphonia::core::formats::FormatOptions;
    use symphonia::core::io::MediaSourceStream;
    use symphonia::core::meta::MetadataOptions;
    use symphonia::core::probe::Hint;

    let file = File::open(path)?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut format = symphonia::default::get_probe()
        .format(
            &Hint::new(),
            mss,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .map_err(|e: SymError| AudioError::Symphonia(format!("{e:?}")))?
        .format;
    let track = format
        .tracks()
        .iter()
        .find(|t| t.codec_params.sample_rate.is_some())
        .ok_or_else(|| AudioError::Symphonia("no audio track".into()))?;
    let track_id = track.id;
    let params = track.codec_params.clone();
    let in_rate = params.sample_rate.unwrap_or(48000) as u64;
    let in_channels = params.channels.map(|c| c.count()).unwrap_or(1).max(1);

    let mut decoder = symphonia::default::get_codecs()
        .make(&params, &DecoderOptions::default())
        .map_err(|e: SymError| AudioError::Symphonia(format!("{e:?}")))?;

    let mut raw: Vec<f32> = Vec::new();
    loop {
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(SymError::IoError(_)) => break,
            Err(SymError::DecodeError(_)) => continue,
            Err(e) => return Err(AudioError::Symphonia(format!("{e:?}"))),
        };
        if packet.track_id() != track_id {
            continue;
        }
        match decoder.decode(&packet) {
            Ok(decoded) => {
                let mut buf = symphonia::core::audio::SampleBuffer::<f32>::new(
                    decoded.capacity() as u64,
                    *decoded.spec(),
                );
                buf.copy_interleaved_ref(decoded);
                raw.extend_from_slice(buf.samples());
            }
            Err(SymError::DecodeError(_)) => continue,
            Err(e) => return Err(AudioError::Symphonia(format!("{e:?}"))),
        }
    }
    if raw.is_empty() {
        return Err(AudioError::Symphonia("no samples decoded".into()));
    }

    // Channel-map then linear-resample into the device format.
    let in_frames = raw.len() / in_channels;
    let mut mapped: Vec<f32> = Vec::with_capacity(in_frames * out_channels);
    for frame in raw.chunks_exact(in_channels) {
        for ch in 0..out_channels {
            let src = frame[ch.min(in_channels - 1)];
            mapped.push(src);
        }
    }
    if in_rate == out_rate as u64 {
        return Ok(mapped);
    }
    let out_frames = (in_frames as u64 * out_rate as u64 / in_rate) as usize;
    let mut out = Vec::with_capacity(out_frames * out_channels);
    for i in 0..out_frames {
        let pos = i as f64 * in_rate as f64 / out_rate as f64;
        let base = pos.floor() as usize;
        let frac = (pos - base as f64) as f32;
        let next = mapped[(base + 1).min(in_frames.saturating_sub(1)) * out_channels
            ..((base + 1).min(in_frames.saturating_sub(1)) + 1) * out_channels]
            .to_vec();
        let cur = &mapped
            [base.min(in_frames - 1) * out_channels..(base.min(in_frames - 1) + 1) * out_channels];
        for ch in 0..out_channels {
            let a = cur.get(ch).copied().unwrap_or(0.0);
            let b = next.get(ch).copied().unwrap_or(a);
            out.push(a + (b - a) * frac);
        }
    }
    Ok(out)
}

/// Plays `path` to the default output device until EOF or `stop` is set.
/// Blocks the calling thread; run it on a dedicated thread (the spike's
/// `--audio-test` mode spawns one and then blocks the main thread on
/// purpose to prove the callback keeps flowing).
pub fn play_file(
    path: &Path,
    stats: Arc<AudioStats>,
    stop: Arc<AtomicBool>,
) -> Result<(), AudioError> {
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

    let host = cpal::default_host();
    let device = host
        .default_output_device()
        .ok_or_else(|| AudioError::Cpal("no default output device".into()))?;
    let supported = device
        .default_output_config()
        .map_err(|e| AudioError::Cpal(format!("{e}")))?;
    let channels = supported.channels() as usize;
    let rate = supported.sample_rate().0;
    let config: cpal::StreamConfig = supported.into();

    let samples = Arc::new(decode_to_pcm(path, rate, channels)?);
    let total_frames = samples.len().checked_div(channels).unwrap_or(0);
    let cursor = Arc::new(AtomicUsize::new(0));

    let stats_cb = stats.clone();
    let stats_err = stats.clone();
    let samples_cb = samples.clone();
    let cursor_cb = cursor.clone();
    let last_cb = Arc::new(AtomicU64::new(0));

    let stream = device
        .build_output_stream(
            &config,
            move |data: &mut [f32], _| {
                let now = now_us();
                let prev = last_cb.swap(now, Ordering::Relaxed);
                if prev > 0 {
                    let gap = now.saturating_sub(prev);
                    let mut cur = stats_cb.max_gap_us.load(Ordering::Relaxed);
                    while gap > cur {
                        match stats_cb.max_gap_us.compare_exchange(
                            cur,
                            gap,
                            Ordering::Relaxed,
                            Ordering::Relaxed,
                        ) {
                            Ok(_) => break,
                            Err(actual) => cur = actual,
                        }
                    }
                }
                stats_cb.callbacks.fetch_add(1, Ordering::Relaxed);
                let frames = data.len() / channels.max(1);
                let start = cursor_cb.fetch_add(frames, Ordering::Relaxed);
                stats_cb.played_frames.store(
                    start.saturating_add(frames).min(total_frames),
                    Ordering::Relaxed,
                );
                let buf = &samples_cb;
                for (i, slot) in data.iter_mut().enumerate() {
                    // frames are interleaved: data index i maps to flat sample
                    let flat = start * channels + i;
                    *slot = if flat < buf.len() { buf[flat] } else { 0.0 };
                }
                if start >= total_frames && total_frames > 0 {
                    stats_cb.finished.store(true, Ordering::Relaxed);
                }
            },
            move |err| {
                eprintln!("audio stream error: {err}");
                stats_err.failed.store(true, Ordering::Relaxed);
                stats_err.finished.store(true, Ordering::Relaxed);
            },
            None,
        )
        .map_err(|e| AudioError::Cpal(format!("{e}")))?;

    stream
        .play()
        .map_err(|e| AudioError::Cpal(format!("{e}")))?;
    while !stats.is_finished()
        && !stop.load(Ordering::Relaxed)
        && !stats.failed.load(Ordering::Relaxed)
    {
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = stream.pause();
    drop(stream);
    Ok(())
}

pub mod downloads;
pub mod dsp;
pub mod engine;
pub mod resolver;
pub mod ytdlp;
