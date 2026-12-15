//! Streaming audio engine: dedicated decode thread → ring buffer → cpal
//! output callback with in-process DSP (EQ/gain/crossfade).
//!
//! Mirrors `DspEngine`'s threading contract: the callback never allocates
//! and never blocks on a lock (ring/mix are `try_lock`ed; contention just
//! yields silence/one callback of latency), generation-tagged events are
//! delivered over a channel, and `frames_played` keeps answering after
//! finish until the next start. Sources: local files decode through
//! symphonia on the decode thread; stream URLs (and pitch/spatial/
//! loudnorm when enabled) decode through an ffmpeg subprocess piped as
//! f32le — the same split as `Player_dsp.cpp`, whose filter strings are
//! reproduced verbatim in [`build_ffmpeg_args`].

use crate::dsp::{DspMix, DspProcessor};
use crate::AudioError;
use std::collections::VecDeque;
use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::time::Duration;

#[derive(Clone, Debug)]
pub enum EngineSource {
    File(PathBuf),
    StreamUrl(String),
}

impl EngineSource {
    pub fn description(&self) -> String {
        match self {
            EngineSource::File(p) => p.display().to_string(),
            EngineSource::StreamUrl(u) => u.clone(),
        }
    }
    pub fn is_stream_url(&self) -> bool {
        matches!(self, EngineSource::StreamUrl(_))
    }
}

#[derive(Clone, Debug)]
pub struct EngineStart {
    pub generation: u16,
    pub source: EngineSource,
    pub mix: DspMix,
    pub base_ms: i64,
    pub duration_hint_ms: i64,
    pub fade_in: bool,
    pub paused: bool,
    pub pitch_semitones: f64,
    pub spatial: bool,
    pub loudnorm_target: Option<f64>,
}

impl EngineStart {
    pub fn new(source: EngineSource, mix: DspMix) -> Self {
        EngineStart {
            generation: 1,
            source,
            mix,
            base_ms: 0,
            duration_hint_ms: 0,
            fade_in: false,
            paused: false,
            pitch_semitones: 0.0,
            spatial: false,
            loudnorm_target: None,
        }
    }
    /// The C++ `shouldUseDspPipeline` trigger, widened to "needs ffmpeg":
    /// pitch/spatial/loudnorm live in the ffmpeg graph, EQ/gain/crossfade
    /// always run in-process.
    pub fn needs_ffmpeg(&self) -> bool {
        self.source.is_stream_url()
            || self.pitch_semitones != 0.0
            || self.spatial
            || self.loudnorm_target.is_some()
    }
}

#[derive(Clone, Debug)]
pub enum EngineEvent {
    DurationProbed {
        generation: u16,
        ms: i64,
    },
    Finished {
        generation: u16,
        error: Option<String>,
    },
    SinkFailed {
        generation: u16,
    },
}

/// The exact ffmpeg argv from `Player::startDspPipeline`
/// (`Player_dsp.cpp:105-126`), parameterised by output rate.
pub fn build_ffmpeg_args(
    source: &str,
    start_ms: i64,
    pitch_semitones: f64,
    spatial: bool,
    loudnorm_target: Option<f64>,
    out_rate: u32,
) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "-nostdin".into(),
        "-hide_banner".into(),
        "-loglevel".into(),
        "info".into(),
    ];
    if start_ms > 0 {
        args.push("-ss".into());
        args.push(format!("{:.3}", start_ms as f64 / 1000.0));
    }
    args.push("-i".into());
    args.push(source.into());
    args.push("-vn".into());
    let mut filters: Vec<String> = Vec::new();
    if pitch_semitones != 0.0 {
        let factor = (2f64).powf(pitch_semitones / 12.0);
        filters.push(format!(
            "asetrate={:.6},aresample={},atempo={:.6}",
            crate::dsp::SAMPLE_RATE as f64 * factor,
            crate::dsp::SAMPLE_RATE,
            1.0 / factor
        ));
    }
    if spatial {
        filters.push("extrastereo=m=1.5".into());
    }
    if let Some(target) = loudnorm_target {
        filters.push(format!("loudnorm=I={target:.1}:TP=-1.5:LRA=11"));
    }
    if !filters.is_empty() {
        args.push("-af".into());
        args.push(filters.join(","));
    }
    args.push("-f".into());
    args.push("f32le".into());
    args.push("-ac".into());
    args.push("2".into());
    args.push("-ar".into());
    args.push(out_rate.to_string());
    args.push("pipe:1".into());
    args
}

// ---------------------------------------------------------------------------
// Ring buffer (decoder thread → callback)
// ---------------------------------------------------------------------------

struct RingInner {
    buf: VecDeque<f32>,
    eof: bool,
    error: Option<String>,
}

pub struct Ring {
    inner: Mutex<RingInner>,
    ready: Condvar,
}

const RING_CAP_SAMPLES: usize = 48_000 * 2 * 2; // ~2 s stereo at 48 kHz, scaled by rate use

impl Ring {
    fn new() -> Self {
        Ring {
            inner: Mutex::new(RingInner {
                buf: VecDeque::with_capacity(RING_CAP_SAMPLES),
                eof: false,
                error: None,
            }),
            ready: Condvar::new(),
        }
    }

    fn push(&self, samples: &[f32], stop: &AtomicBool) -> bool {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        while guard.buf.len() + samples.len() > RING_CAP_SAMPLES && !stop.load(Ordering::Relaxed) {
            let (g, _) = self
                .ready
                .wait_timeout(guard, Duration::from_millis(50))
                .unwrap_or_else(|p| p.into_inner());
            guard = g;
        }
        if stop.load(Ordering::Relaxed) {
            return false;
        }
        guard.buf.extend(samples.iter().copied());
        self.ready.notify_all();
        true
    }

    fn set_eof(&self, error: Option<String>) {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        guard.eof = true;
        guard.error = error;
        self.ready.notify_all();
    }

    /// Callback side: never blocks. Returns samples written into `out`.
    fn pop_into(&self, out: &mut [f32]) -> usize {
        let Ok(mut guard) = self.inner.try_lock() else {
            return 0;
        };
        let n = out.len().min(guard.buf.len());
        for slot in out[..n].iter_mut() {
            *slot = guard.buf.pop_front().unwrap_or(0.0);
        }
        if n > 0 {
            self.ready.notify_all();
        }
        n
    }

    fn state(&self) -> (bool, Option<String>, bool) {
        match self.inner.try_lock() {
            Ok(guard) => (guard.eof, guard.error.clone(), guard.buf.is_empty()),
            Err(_) => (false, None, false),
        }
    }
}

#[derive(Default)]
struct EngineStats {
    generation: AtomicU16,
    frames: AtomicU64,
    finished: AtomicBool,
    failed: AtomicBool,
}

// ---------------------------------------------------------------------------
// Resampler (linear, per-frame carry across packets)
// ---------------------------------------------------------------------------

struct Resampler {
    in_rate: u64,
    out_rate: u32,
    queue: VecDeque<[f32; 2]>,
    pos: f64,
}

impl Resampler {
    fn new(in_rate: u64, out_rate: u32) -> Self {
        Resampler {
            in_rate: in_rate.max(1),
            out_rate: out_rate.max(1),
            queue: VecDeque::new(),
            pos: 0.0,
        }
    }

    fn feed(&mut self, frames: &[[f32; 2]], out: &mut Vec<f32>) {
        self.queue.extend(frames.iter().copied());
        let step = self.in_rate as f64 / self.out_rate as f64;
        while self.queue.len() >= 2 {
            let a = self.queue[0];
            let b = self.queue[1];
            out.push((a[0] as f64 + (b[0] as f64 - a[0] as f64) * self.pos) as f32);
            out.push((a[1] as f64 + (b[1] as f64 - a[1] as f64) * self.pos) as f32);
            self.pos += step;
            while self.pos >= 1.0 && self.queue.len() >= 2 {
                self.queue.pop_front();
                self.pos -= 1.0;
            }
        }
    }

    fn flush(&mut self, out: &mut Vec<f32>) {
        if let Some(a) = self.queue.pop_front() {
            out.push(a[0]);
            out.push(a[1]);
        }
    }
}

// ---------------------------------------------------------------------------
// Decoder threads
// ---------------------------------------------------------------------------

fn decode_file_thread(
    path: PathBuf,
    skip_out_frames: usize,
    out_rate: u32,
    ring: Arc<Ring>,
    stop: Arc<AtomicBool>,
    events: mpsc::Sender<EngineEvent>,
    generation: u16,
) {
    use symphonia::core::codecs::DecoderOptions;
    use symphonia::core::errors::Error as SymError;
    use symphonia::core::formats::FormatOptions;
    use symphonia::core::io::MediaSourceStream;
    use symphonia::core::meta::MetadataOptions;
    use symphonia::core::probe::Hint;

    let run = (|| -> Result<(), String> {
        let file = std::fs::File::open(&path)
            .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
        let mss = MediaSourceStream::new(Box::new(file), Default::default());
        let mut format = symphonia::default::get_probe()
            .format(
                &Hint::new(),
                mss,
                &FormatOptions::default(),
                &MetadataOptions::default(),
            )
            .map_err(|e| format!("probe failed: {e:?}"))?
            .format;
        let track = format
            .tracks()
            .iter()
            .find(|t| t.codec_params.sample_rate.is_some())
            .ok_or_else(|| "no audio track".to_string())?;
        let track_id = track.id;
        let params = track.codec_params.clone();
        let in_rate = params.sample_rate.unwrap_or(48_000) as u64;
        let in_channels = params.channels.map(|c| c.count()).unwrap_or(1).max(1);
        if let Some(n_frames) = params.n_frames {
            if let Some(ms) = n_frames
                .checked_mul(1000)
                .and_then(|n| n.checked_div(in_rate))
            {
                let _ = events.send(EngineEvent::DurationProbed {
                    generation,
                    ms: ms as i64,
                });
            }
        }
        let mut decoder = symphonia::default::get_codecs()
            .make(&params, &DecoderOptions::default())
            .map_err(|e| format!("decoder: {e:?}"))?;
        let mut resampler = Resampler::new(in_rate, out_rate);
        let mut skipped = 0usize;
        let mut out_buf: Vec<f32> = Vec::new();
        loop {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            let packet = match format.next_packet() {
                Ok(p) => p,
                Err(SymError::IoError(_)) => break,
                Err(SymError::DecodeError(_)) => continue,
                Err(e) => return Err(format!("read packet: {e:?}")),
            };
            if packet.track_id() != track_id {
                continue;
            }
            let decoded = match decoder.decode(&packet) {
                Ok(d) => d,
                Err(SymError::DecodeError(_)) => continue,
                Err(e) => return Err(format!("decode: {e:?}")),
            };
            let mut buf = symphonia::core::audio::SampleBuffer::<f32>::new(
                decoded.capacity() as u64,
                *decoded.spec(),
            );
            buf.copy_interleaved_ref(decoded);
            let samples = buf.samples();
            let mut frames: Vec<[f32; 2]> = Vec::with_capacity(samples.len() / in_channels.max(1));
            for chunk in samples.chunks_exact(in_channels) {
                frames.push([chunk[0], *chunk.get(1).unwrap_or(&chunk[0])]);
            }
            out_buf.clear();
            resampler.feed(&frames, &mut out_buf);
            let mut push_from = 0usize;
            if skipped < skip_out_frames {
                let drop_frames = skip_out_frames - skipped;
                push_from = (drop_frames * 2).min(out_buf.len());
                skipped += push_from / 2;
            }
            if push_from < out_buf.len() && !ring.push(&out_buf[push_from..], &stop) {
                break;
            }
        }
        out_buf.clear();
        resampler.flush(&mut out_buf);
        if !out_buf.is_empty() {
            let _ = ring.push(&out_buf, &stop);
        }
        Ok(())
    })();

    match run {
        Ok(()) => ring.set_eof(None),
        Err(msg) => {
            if stop.load(Ordering::Relaxed) {
                ring.set_eof(None);
            } else {
                ring.set_eof(Some(msg));
            }
        }
    }
}

fn ffmpeg_decode_thread(
    program: PathBuf,
    args: Vec<String>,
    ring: Arc<Ring>,
    stop: Arc<AtomicBool>,
) {
    let mut cmd = Command::new(&program);
    cmd.args(&args)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .stdin(Stdio::null());
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            ring.set_eof(Some(format!("could not start ffmpeg: {e}")));
            return;
        }
    };
    let mut stdout = child.stdout.take();
    let mut remainder: Vec<u8> = Vec::new();
    let mut byte_buf = [0u8; 16384];
    let mut read_error: Option<String> = None;
    let mut reader = StdoutReader::new(&mut stdout);
    loop {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        match reader.read(&mut byte_buf) {
            Ok(0) => break,
            Ok(n) => {
                remainder.extend_from_slice(&byte_buf[..n]);
                let usable = remainder.len() / 4 * 4;
                let samples: Vec<f32> = remainder[..usable]
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|b| f32::from_le_bytes(*b))
                    .collect();
                remainder.drain(..usable);
                if !samples.is_empty() && !ring.push(&samples, &stop) {
                    break;
                }
            }
            Err(e) => {
                read_error = Some(format!("ffmpeg read: {e}"));
                break;
            }
        }
    }
    if stop.load(Ordering::Relaxed) {
        let _ = child.kill();
    }
    let status = child.wait().ok();
    match read_error {
        Some(msg) => ring.set_eof(Some(msg)),
        None => {
            if stop.load(Ordering::Relaxed) || status.map(|s| s.success()).unwrap_or(false) {
                ring.set_eof(None);
            } else {
                ring.set_eof(Some(format!(
                    "ffmpeg exited with {}",
                    status
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| "unknown status".into())
                )));
            }
        }
    }
}

/// Tiny adapter so `read` works whether or not stdout was taken.
struct StdoutReader<'a> {
    inner: &'a mut Option<std::process::ChildStdout>,
}
impl<'a> StdoutReader<'a> {
    fn new(inner: &'a mut Option<std::process::ChildStdout>) -> Self {
        StdoutReader { inner }
    }
}
impl Read for StdoutReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self.inner.as_mut() {
            Some(s) => s.read(buf),
            None => Ok(0),
        }
    }
}

// ---------------------------------------------------------------------------
// Engine
// ---------------------------------------------------------------------------

pub struct AudioEngine {
    stream: Option<cpal::Stream>,
    decoder_handle: Option<std::thread::JoinHandle<()>>,
    decoder_stop: Arc<AtomicBool>,
    ring: Option<Arc<Ring>>,
    pending_mix: Arc<Mutex<Option<DspMix>>>,
    stats: Arc<EngineStats>,
    events_rx: mpsc::Receiver<EngineEvent>,
    duration_ms: i64,
    base_ms: i64,
    out_rate: u32,
    paused: bool,
    generation: u16,
}

impl AudioEngine {
    pub fn new() -> Result<Self, AudioError> {
        let (_tx, rx) = mpsc::channel();
        Ok(AudioEngine {
            stream: None,
            decoder_handle: None,
            decoder_stop: Arc::new(AtomicBool::new(true)),
            ring: None,
            pending_mix: Arc::new(Mutex::new(None)),
            stats: Arc::new(EngineStats::default()),
            events_rx: rx,
            duration_ms: 0,
            base_ms: 0,
            out_rate: crate::dsp::SAMPLE_RATE,
            paused: false,
            generation: 0,
        })
    }

    pub fn start(&mut self, start: EngineStart) -> Result<(), AudioError> {
        use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
        self.stop_internal();

        self.generation = start.generation;
        self.base_ms = start.base_ms;
        self.duration_ms = start.duration_hint_ms;
        self.paused = start.paused;
        self.stats
            .generation
            .store(start.generation, Ordering::Relaxed);
        self.stats.frames.store(0, Ordering::Relaxed);
        self.stats.finished.store(false, Ordering::Relaxed);
        self.stats.failed.store(false, Ordering::Relaxed);

        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or_else(|| AudioError::Cpal("no default output device".into()))?;
        let supported = device
            .default_output_config()
            .map_err(|e| AudioError::Cpal(format!("{e}")))?;
        let channels = supported.channels() as usize;
        self.out_rate = supported.sample_rate().0;
        let config: cpal::StreamConfig = supported.into();
        let out_rate = self.out_rate;

        let ring = Arc::new(Ring::new());
        self.ring = Some(ring.clone());
        let stop = Arc::new(AtomicBool::new(false));
        self.decoder_stop = stop.clone();
        let (tx, rx) = mpsc::channel::<EngineEvent>();
        self.events_rx = rx;

        let pending_mix = Arc::new(Mutex::new(Some(start.mix)));
        self.pending_mix = pending_mix.clone();
        let stats = self.stats.clone();
        let stats_err = stats.clone();
        let ring_cb = ring.clone();
        let tx_cb = tx.clone();
        let generation = start.generation;
        let mut processor = DspProcessor::new(start.fade_in, start.base_ms, start.duration_hint_ms);
        let mut current_mix = start.mix;
        let mut finished_sent = false;

        let stream = device
            .build_output_stream(
                &config,
                move |data: &mut [f32], _| {
                    if let Ok(mut slot) = pending_mix.try_lock() {
                        if let Some(mix) = slot.take() {
                            current_mix = mix;
                            processor.apply_mix(&current_mix);
                        }
                    }
                    let popped = ring_cb.pop_into(data);
                    for slot in data[popped..].iter_mut() {
                        *slot = 0.0;
                    }
                    if popped > 0 {
                        processor.process(&mut data[..popped], &current_mix);
                        stats
                            .frames
                            .fetch_add((popped / channels.max(1)) as u64, Ordering::Relaxed);
                    }
                    let (eof, error, empty) = ring_cb.state();
                    if eof && empty && !finished_sent {
                        finished_sent = true;
                        stats.finished.store(true, Ordering::Relaxed);
                        if error.is_some() {
                            stats.failed.store(true, Ordering::Relaxed);
                        }
                        let _ = tx_cb.send(EngineEvent::Finished { generation, error });
                    }
                },
                {
                    let tx_err = tx.clone();
                    move |err| {
                        eprintln!("audio sink error: {err}");
                        stats_err.failed.store(true, Ordering::Relaxed);
                        let _ = tx_err.send(EngineEvent::SinkFailed { generation });
                    }
                },
                None,
            )
            .map_err(|e| AudioError::Cpal(format!("{e}")))?;

        // Decoder thread.
        let decoder_handle = if start.needs_ffmpeg() {
            let program = crate::ytdlp::find_ffmpeg()
                .ok_or_else(|| AudioError::Cpal("ffmpeg not found".into()))?;
            let args = build_ffmpeg_args(
                &start.source.description(),
                start.base_ms,
                start.pitch_semitones,
                start.spatial,
                start.loudnorm_target,
                out_rate,
            );
            let (ring2, stop2) = (ring.clone(), stop.clone());
            std::thread::spawn(move || ffmpeg_decode_thread(program, args, ring2, stop2))
        } else if let EngineSource::File(path) = &start.source {
            let path = path.clone();
            let skip = (start.base_ms.max(0) as usize) * (out_rate as usize) / 1000;
            let (ring2, stop2, tx2) = (ring.clone(), stop.clone(), tx.clone());
            std::thread::spawn(move || {
                decode_file_thread(path, skip, out_rate, ring2, stop2, tx2, generation)
            })
        } else {
            unreachable!("stream urls always take the ffmpeg route");
        };
        self.decoder_handle = Some(decoder_handle);

        if !start.paused {
            stream
                .play()
                .map_err(|e| AudioError::Cpal(format!("{e}")))?;
        }
        self.stream = Some(stream);
        Ok(())
    }

    pub fn set_mix(&self, mix: DspMix) {
        if let Ok(mut slot) = self.pending_mix.lock() {
            *slot = Some(mix);
        }
    }

    pub fn set_paused(&mut self, paused: bool) {
        use cpal::traits::StreamTrait;
        if let Some(stream) = self.stream.as_ref() {
            if paused {
                let _ = stream.pause();
            } else {
                let _ = stream.play();
            }
        }
        self.paused = paused;
    }

    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// Frames rendered for `generation`, or -1 when it is not the active
    /// generation (mirrors `DspEngine::framesPlayed`).
    pub fn frames_played(&self, generation: u16) -> i64 {
        if self.stats.generation.load(Ordering::Relaxed) != generation {
            return -1;
        }
        self.stats.frames.load(Ordering::Relaxed) as i64
    }

    pub fn position_ms(&self) -> i64 {
        let frames = self.stats.frames.load(Ordering::Relaxed) as i64;
        self.base_ms + frames * 1000 / self.out_rate.max(1) as i64
    }

    pub fn duration_ms(&self) -> i64 {
        self.duration_ms
    }

    pub fn output_rate(&self) -> u32 {
        self.out_rate
    }

    pub fn poll_events(&mut self) -> Vec<EngineEvent> {
        let mut out = Vec::new();
        while let Ok(ev) = self.events_rx.try_recv() {
            if let EngineEvent::DurationProbed { ms, .. } = ev {
                if ms > 0 {
                    self.duration_ms = ms;
                }
            }
            out.push(ev);
        }
        out
    }

    pub fn is_finished(&self) -> bool {
        self.stats.finished.load(Ordering::Relaxed)
    }

    pub fn stop(&mut self) {
        self.stop_internal();
    }

    fn stop_internal(&mut self) {
        self.decoder_stop.store(true, Ordering::Relaxed);
        if let Some(ring) = self.ring.take() {
            ring.set_eof(None);
        }
        self.stream = None;
        if let Some(handle) = self.decoder_handle.take() {
            let _ = handle.join();
        }
    }

    pub fn shutdown(&mut self) {
        self.stop_internal();
    }
}

impl Drop for AudioEngine {
    fn drop(&mut self) {
        self.stop_internal();
    }
}
