use crate::eq::{EqRuntime, EqShared, EQ_BANDS};
use crate::pitch::Pitch;
use crate::resample::Resampler;
use crate::{PacketDecoder, StreamDecoder};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::ErrorKind;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const FADE_SECS: f32 = 0.12;
/// Overlap between the old and the new sound after a seek.
const JOIN_SECS: f32 = 0.02;
/// How quickly the output follows the volume control.
const VOLUME_SECS: f32 = 0.01;
/// `StreamShared::now` counts songs above this bit and frames below it.
const SONG: u32 = 48;

pub struct Player {
    inner: PlayerInner,
}

enum PlayerInner {
    Full(FullInner),
    Stream(StreamInner),
}

struct FullInner {
    _stream: cpal::Stream,
    _device: cpal::Device,
    out_rate: u32,
    src_frames: u64,
    src_rate: u32,
    position: Arc<AtomicU64>,
    playing: Arc<AtomicBool>,
    finished: Arc<AtomicBool>,
    volume: Arc<AtomicU32>,
    gain: Arc<AtomicU32>,
    lost: Arc<AtomicBool>,
    eq: Arc<EqShared>,
}

#[derive(Default)]
struct StreamQueue {
    samples: VecDeque<f32>,
    eof: bool,
    error: Option<String>,
    generation: u64,
    target: u64,
    stop: bool,
    /// The song to carry on with at the end of this one, and its length in ms.
    next: Option<(Box<dyn PacketDecoder>, u64)>,
    /// The producer is on that song already, but it can't be heard yet.
    changing: bool,
    /// Samples the callback has yet to take before it begins.
    joint: Option<usize>,
    /// Its length, for when it is heard.
    next_ms: u64,
    /// A seek came in between: the producer has to return to the old song.
    back: bool,
}

struct StreamShared {
    queue: Mutex<StreamQueue>,
    wake: Condvar,
    /// How many songs have followed the first one, and the frame this one is
    /// at. Kept together so that both always belong to the same song.
    now: AtomicU64,
    duration_ms: AtomicU64,
    playing: AtomicBool,
    finished: AtomicBool,
    /// The device is gone or no longer the one to use.
    lost: AtomicBool,
    volume: AtomicU32,
    gain: AtomicU32,
    eq: Arc<EqShared>,
    rate: u32,
    channels: usize,
}

impl StreamShared {
    /// `channels` are the song's, `outputs` the device's.
    fn new(
        rate: u32,
        channels: usize,
        outputs: usize,
        duration_ms: u64,
        volume: f32,
        eq: Arc<EqShared>,
    ) -> Self {
        Self {
            queue: Mutex::new(StreamQueue {
                samples: VecDeque::with_capacity((rate as usize / 4).max(1) * outputs),
                ..Default::default()
            }),
            wake: Condvar::new(),
            now: AtomicU64::new(0),
            duration_ms: AtomicU64::new(duration_ms),
            playing: AtomicBool::new(true),
            finished: AtomicBool::new(false),
            lost: AtomicBool::new(false),
            volume: AtomicU32::new(volume.clamp(0., 1.5).to_bits()),
            gain: AtomicU32::new(0f32.to_bits()),
            eq,
            rate,
            channels,
        }
    }

    /// The number of the song that can be heard, and its frame.
    fn now(&self) -> (u64, u64) {
        let now = self.now.load(Ordering::Relaxed);
        (now >> SONG, now & ((1 << SONG) - 1))
    }

    /// Moves to an output frame of the song that can be heard; the producer
    /// and the callback follow. Drops the song set by [`Self::follow_with`].
    fn seek(&self, target: u64) -> Result<(), String> {
        let mut q = self.queue.lock().map_err(|_| "audio queue unavailable")?;
        let dropped = self.move_to(&mut q, target);
        drop(q);
        drop(dropped);
        Ok(())
    }

    fn move_to(
        &self,
        q: &mut StreamQueue,
        target: u64,
    ) -> Option<(Box<dyn PacketDecoder>, u64)> {
        q.samples.clear();
        self.now.store(self.now().0 << SONG | target, Ordering::Relaxed);
        q.target = target;
        q.eof = false;
        q.error = None;
        q.back |= std::mem::take(&mut q.changing);
        q.joint = None;
        self.finished.store(false, Ordering::Relaxed);
        q.generation = q.generation.wrapping_add(1);
        self.wake.notify_one();
        q.next.take()
    }

    /// Carries on with another song when this one ends, without a gap. Returns
    /// whether that is still possible.
    fn follow_with(&self, next: Box<dyn PacketDecoder>, duration_ms: u64) -> bool {
        let Ok(mut q) = self.queue.lock() else {
            return false;
        };
        if q.eof || q.changing || q.error.is_some() || next.pkt_channels() != self.channels {
            return false;
        }
        let duration_ms = if duration_ms == 0 { next.pkt_duration_ms() } else { duration_ms };
        let before = q.next.replace((next, duration_ms));
        drop(q);
        drop(before);
        true
    }

    /// Takes [`Self::follow_with`] back, unless the song can be heard already.
    fn stay(&self) {
        let Ok(mut q) = self.queue.lock() else {
            return;
        };
        let dropped = if q.changing {
            self.move_to(&mut q, self.now().1)
        } else {
            q.next.take()
        };
        drop(q);
        drop(dropped);
    }
}

/// Whether playing can only go on with a new stream.
fn needs_new_stream(kind: ErrorKind) -> bool {
    !matches!(
        kind,
        ErrorKind::Xrun | ErrorKind::RealtimeDenied | ErrorKind::DeviceChanged
    )
}

struct StreamInner {
    stream: cpal::Stream,
    _device: cpal::Device,
    /// The device is stopped, see [`Player::rest`].
    resting: AtomicBool,
    shared: Arc<StreamShared>,
}

impl StreamInner {
    fn play(&self) {
        self.shared.playing.store(true, Ordering::Relaxed);
        if self.resting.swap(false, Ordering::Relaxed) && self.stream.play().is_err() {
            self.shared.lost.store(true, Ordering::Relaxed);
        }
    }
}

impl Drop for StreamInner {
    fn drop(&mut self) {
        if let Ok(mut q) = self.shared.queue.lock() {
            q.stop = true;
            self.shared.wake.notify_one();
        }
    }
}

fn run_stream_producer(
    mut reader: Box<dyn PacketDecoder>,
    shared: Arc<StreamShared>,
    out_channels: u16,
) {
    let dst_ch = out_channels as usize;
    let dst_rate = shared.rate;
    let limit = (dst_rate as usize / 4).max(1) * dst_ch;
    let convert = |reader: &dyn PacketDecoder| {
        Resampler::new(reader.pkt_rate(), dst_rate, reader.pkt_channels(), dst_ch)
    };
    let mut generation = 0;
    let mut resampler = convert(&*reader);
    let mut chunk = Vec::with_capacity(limit);
    let mut packet = Ok(true);
    // The song before this one, until this one can be heard.
    let mut before: Option<Box<dyn PacketDecoder>> = None;
    loop {
        let mut q = shared.queue.lock().unwrap();
        while !q.stop && generation == q.generation && (q.samples.len() >= limit || q.eof) {
            q = shared.wake.wait(q).unwrap();
        }
        if q.stop {
            return;
        }
        let current = q.generation;
        let target = q.target;
        let back = std::mem::take(&mut q.back);
        let heard = !q.changing;
        let space = limit.saturating_sub(q.samples.len());
        drop(q);
        if back {
            if let Some(old) = before.take() {
                reader = old;
                resampler = convert(&*reader);
            }
        } else if heard {
            before = None;
        }
        if current != generation {
            generation = current;
            resampler.reset();
            packet = reader.pkt_seek(
                target.saturating_mul(reader.pkt_rate() as u64) / dst_rate.max(1) as u64,
            );
        }
        // Decode and resample outside the callback's queue lock.
        if matches!(packet, Ok(true)) && resampler.hungry() {
            resampler.feed(reader.pkt_samples());
            packet = reader.pkt_advance();
        }
        let ready = matches!(packet, Ok(true));
        chunk.clear();
        if !ready {
            let next = if packet.is_ok() && before.is_none() {
                let mut q = shared.queue.lock().unwrap();
                if generation == q.generation { q.next.take() } else { None }
            } else {
                None
            };
            if let Some((next, duration_ms)) = next {
                // With the same format, both songs are one signal to the
                // converter. Otherwise the old one is played out first.
                let same = next.pkt_rate() == reader.pkt_rate()
                    && next.pkt_channels() == reader.pkt_channels()
                    && !resampler.is_ending();
                let ahead = if same {
                    resampler.ahead() * dst_ch
                } else {
                    resampler.finish();
                    resampler.render(&mut chunk, usize::MAX);
                    resampler = convert(&*next);
                    chunk.len()
                };
                before = Some(std::mem::replace(&mut reader, next));
                packet = Ok(true);
                let mut q = shared.queue.lock().unwrap();
                if generation == q.generation {
                    q.joint = Some(q.samples.len() + ahead);
                    q.changing = true;
                    q.next_ms = duration_ms;
                    q.samples.extend(chunk.iter().copied());
                } else {
                    // A seek got in first, and it is for the old song.
                    q.back = true;
                }
                continue;
            }
            resampler.finish();
        }
        resampler.render(&mut chunk, space);
        let mut q = shared.queue.lock().unwrap();
        if generation == q.generation {
            q.samples.extend(chunk.iter().copied());
            if !ready && resampler.is_done() {
                // Stay asleep at EOF so repeat-one can seek back to the start.
                q.error = packet.as_ref().err().cloned();
                q.eof = true;
            }
        }
    }
}

/// What the audio device calls for the next moments of a streamed song.
struct StreamOutput {
    shared: Arc<StreamShared>,
    channels: usize,
    fade_step: f32,
    fx: EqRuntime,
    pitch: Pitch,
    generation: u64,
    volume: f32,
    volume_step: f32,
    /// Frames given to the device since the position was last updated.
    given: u64,
    /// Frames that went into and came out of `pitch` since the last seek, and
    /// where among them the next song begins.
    pushed: u64,
    pulled: u64,
    joint: Option<u64>,
    /// What was about to play when a seek arrived; it fades out while the new
    /// sound fades in.
    tail: Vec<f32>,
    tail_at: usize,
    join: f32,
    /// Silent frames in a row while paused.
    idle: usize,
}

impl StreamOutput {
    fn new(shared: Arc<StreamShared>, channels: usize) -> Self {
        let fs = shared.rate.max(1) as f32;
        let tail = vec![0.; (JOIN_SECS * fs) as usize * channels];
        Self {
            channels,
            fade_step: 1. / (FADE_SECS * fs).max(1.),
            fx: EqRuntime::new(shared.eq.clone(), fs, channels),
            pitch: Pitch::new(shared.rate, shared.channels, channels),
            generation: 0,
            volume: f32::from_bits(shared.volume.load(Ordering::Relaxed)),
            volume_step: 1. - (-1. / (VOLUME_SECS * fs)).exp(),
            given: 0,
            pushed: 0,
            pulled: 0,
            joint: None,
            tail_at: tail.len(),
            tail,
            join: 1.,
            idle: 0,
            shared,
        }
    }

    fn fill(&mut self, output: &mut [f32]) {
        let ch = self.channels;
        let frames = output.len() / ch;
        output.fill(0.);
        self.fx.begin_buffer();
        self.pitch.set_target(self.shared.eq.pitch());
        let playing = self.shared.playing.load(Ordering::Relaxed);
        let mut fade = f32::from_bits(self.shared.gain.load(Ordering::Relaxed));
        if !playing && fade <= 0.0001 {
            fade = 0.;
            // Let the limiter hand over its last moments before going quiet.
            if self.idle > self.fx.delay() {
                self.shared.gain.store(0f32.to_bits(), Ordering::Relaxed);
                return;
            }
        }
        let wanted = if playing {
            frames
        } else {
            frames.min((fade / self.fade_step).ceil() as usize)
        };
        let ended = {
            let Ok(mut q) = self.shared.queue.lock() else {
                return;
            };
            if q.generation != self.generation {
                self.generation = q.generation;
                self.given = 0;
                self.pushed = 0;
                self.pulled = 0;
                self.joint = None;
                let kept = self.pitch.pull(&mut self.tail, true) * ch;
                self.tail[kept..].fill(0.);
                self.tail_at = 0;
                self.join = 0.;
                self.pitch.reset();
            }
            let given = std::mem::take(&mut self.given);
            match self.joint {
                Some(joint) if self.pulled > joint => {
                    // The next song has begun.
                    self.joint = None;
                    q.changing = false;
                    self.shared.duration_ms.store(q.next_ms, Ordering::Relaxed);
                    let now = (self.shared.now().0 + 1) << SONG | (self.pulled - joint);
                    self.shared.now.store(now, Ordering::Relaxed);
                }
                _ => {
                    self.shared.now.fetch_add(given, Ordering::Relaxed);
                }
            }
            let before = q.samples.len();
            let count = before.min(self.pitch.wants(wanted) * ch);
            let (a, b) = q.samples.as_slices();
            let first = a.len().min(count);
            self.pitch.push(&a[..first]);
            self.pitch.push(&b[..count - first]);
            q.samples.drain(..count);
            match &mut q.joint {
                Some(left) if *left <= count => {
                    self.joint = Some(self.pushed + (*left / ch) as u64);
                    q.joint = None;
                }
                Some(left) => *left -= count,
                None => {}
            }
            self.pushed += (count / ch) as u64;
            let ended = q.eof && q.samples.is_empty();
            if ended && self.pitch.waiting() == 0 && playing {
                self.shared.finished.store(true, Ordering::Relaxed);
            }
            let low = (self.shared.rate as usize / 8) * ch;
            if before > low && q.samples.len() <= low {
                self.shared.wake.notify_one();
            }
            ended
        };
        let got = self.pitch.pull(&mut output[..wanted * ch], ended);
        self.given = got as u64;
        self.pulled += got as u64;
        let volume = f32::from_bits(self.shared.volume.load(Ordering::Relaxed));
        let join_step = ch as f32 / self.tail.len().max(1) as f32;
        let mut rest = &mut output[..frames * ch];
        for i in 0..frames {
            if playing
                && fade == 1.
                && self.join == 1.
                && self.tail_at >= self.tail.len()
                && self.volume == volume
            {
                // Nothing is on the move, so nothing changes until the end.
                self.fx.block(rest, volume);
                self.idle = 0;
                break;
            }
            let (frame, later) = rest.split_at_mut(ch);
            rest = later;
            if i < got {
                fade = if playing {
                    (fade + self.fade_step).min(1.)
                } else {
                    (fade - self.fade_step).max(0.)
                };
                if self.join < 1. {
                    self.join = (self.join + join_step).min(1.);
                    frame.iter_mut().for_each(|x| *x *= self.join);
                }
            } else if !playing {
                fade = 0.;
            }
            if self.tail_at < self.tail.len() {
                let left = 1. - self.tail_at as f32 / self.tail.len() as f32;
                for (x, old) in frame.iter_mut().zip(&self.tail[self.tail_at..]) {
                    *x += old * left;
                }
                self.tail_at += ch;
            }
            let off = volume - self.volume;
            self.volume = if off.abs() < 1e-4 {
                volume
            } else {
                self.volume + off * self.volume_step
            };
            self.fx.frame(frame, self.volume * fade);
            self.idle = if fade == 0. && !playing { self.idle + 1 } else { 0 };
        }
        self.shared.gain.store(fade.to_bits(), Ordering::Relaxed);
    }
}

/// The chosen output, or the system default while that one is unplugged.
fn output(id: Option<&str>) -> Result<(cpal::Device, cpal::StreamConfig), String> {
    let host = cpal::default_host();
    let mut error = String::new();
    for attempt in 0..3 {
        // Windows can need a moment to settle on another output.
        if attempt > 0 {
            thread::sleep(Duration::from_millis(150));
        }
        let chosen = id
            .and_then(|raw| raw.parse().ok())
            .and_then(|id| host.device_by_id(&id));
        error = "audio output device unavailable".into();
        for device in chosen.into_iter().chain(host.default_output_device()) {
            match device.default_output_config() {
                Ok(config) => return Ok((device, config.config())),
                Err(e) => error = format!("default output config: {e}"),
            }
        }
    }
    Err(error)
}

impl Player {
    /// Stable host ID and user-facing name of each local audio output.
    pub fn outputs() -> Vec<(String, String)> {
        let host = cpal::default_host();
        let Ok(devices) = host.output_devices() else {
            return Vec::new();
        };
        devices
            .filter_map(|d| {
                Some((
                    d.id().ok()?.to_string(),
                    d.description().ok()?.name().to_owned(),
                ))
            })
            .collect()
    }

    pub fn play(samples: &[f32], sample_rate: u32, channels: u16) -> Result<Self, String> {
        Self::play_on(samples, sample_rate, channels, None)
    }

    pub fn play_on(
        samples: &[f32],
        sample_rate: u32,
        channels: u16,
        id: Option<&str>,
    ) -> Result<Self, String> {
        Self::play_with_eq(
            samples,
            sample_rate,
            channels,
            id,
            Arc::new(EqShared::new()),
        )
    }

    pub fn play_with_eq(
        samples: &[f32],
        sample_rate: u32,
        channels: u16,
        id: Option<&str>,
        eq: Arc<EqShared>,
    ) -> Result<Self, String> {
        Self::play_owned(samples.to_vec(), sample_rate, channels, id, eq, 1.)
    }

    pub fn play_owned(
        source: Vec<f32>,
        sample_rate: u32,
        channels: u16,
        id: Option<&str>,
        eq: Arc<EqShared>,
        initial_volume: f32,
    ) -> Result<Self, String> {
        let (device, config) = output(id)?;
        let out_rate = config.sample_rate;
        let out_channels = config.channels;
        let src_channels = channels.max(1) as usize;
        let src_rate = sample_rate.max(1);
        let src_frames = (source.len() / src_channels) as u64;
        let total_out_frames = src_frames as u64 * out_rate as u64 / src_rate as u64;
        let ratio = src_rate as f64 / out_rate as f64;
        let position = Arc::new(AtomicU64::new(0));
        let playing = Arc::new(AtomicBool::new(true));
        let finished = Arc::new(AtomicBool::new(false));
        let volume = Arc::new(AtomicU32::new(initial_volume.clamp(0., 1.5).to_bits()));
        let gain = Arc::new(AtomicU32::new(0.0f32.to_bits()));
        let lost = Arc::new(AtomicBool::new(false));
        let gone = lost.clone();
        let pos = position.clone();
        let plying = playing.clone();
        let fin = finished.clone();
        let vol = volume.clone();
        let gain_state = gain.clone();
        let eq_rt = eq.clone();
        let fade_step = 1.0 / (FADE_SECS * out_rate.max(1) as f32).max(1.0);
        let mut fx = EqRuntime::new(eq_rt, out_rate as f32, out_channels as usize);
        let stream = device
            .build_output_stream(
                config,
                move |output: &mut [f32], _| {
                    fx.begin_buffer();
                    let frames = output.len() / out_channels as usize;
                    let out_ch = out_channels as usize;
                    let playing_now = plying.load(Ordering::Relaxed);
                    let mut fade = f32::from_bits(gain_state.load(Ordering::Relaxed));
                    if !playing_now && fade <= 0.0001 {
                        gain_state.store(0f32.to_bits(), Ordering::Relaxed);
                        for x in output.iter_mut() {
                            *x = 0.0;
                        }
                        return;
                    }
                    let target = if playing_now { 1.0 } else { 0.0 };
                    let volume = f32::from_bits(vol.load(Ordering::Relaxed));
                    let mut frame = pos.load(Ordering::Relaxed);
                    for i in 0..frames {
                        if !playing_now && fade <= 0.0001 {
                            for x in &mut output[i * out_ch..] {
                                *x = 0.0;
                            }
                            break;
                        }
                        if fade < target {
                            fade = (fade + fade_step).min(target);
                        } else if fade > target {
                            fade = (fade - fade_step).max(target);
                        }
                        if !playing_now && fade <= 0.0001 {
                            for x in &mut output[i * out_ch..] {
                                *x = 0.0;
                            }
                            break;
                        }
                        if frame >= total_out_frames {
                            fin.store(true, Ordering::Relaxed);
                            for x in &mut output[i * out_ch..] {
                                *x = 0.0;
                            }
                            break;
                        }
                        let src_pos = frame as f64 * ratio;
                        let i0 = src_pos.floor() as u64;
                        let frac = (src_pos - i0 as f64) as f32;
                        let i1 = (i0 + 1).min(src_frames.saturating_sub(1));
                        let base0 = i0 as usize * src_channels;
                        let base1 = i1 as usize * src_channels;
                        let effective = volume * fade;
                        for c in 0..out_ch {
                            let sc = c % src_channels;
                            let s0 = *source.get(base0 + sc).unwrap_or(&0.0);
                            let s1 = *source.get(base1 + sc).unwrap_or(&s0);
                            output[i * out_ch + c] = s0 + (s1 - s0) * frac;
                        }
                        fx.frame(&mut output[i * out_ch..(i + 1) * out_ch], effective);
                        frame += 1;
                    }
                    pos.store(frame, Ordering::Relaxed);
                    gain_state.store(fade.to_bits(), Ordering::Relaxed);
                },
                move |err| {
                    if needs_new_stream(err.kind()) {
                        gone.store(true, Ordering::Relaxed);
                    }
                },
                None,
            )
            .map_err(|e| format!("build output stream: {e}"))?;
        stream.play().map_err(|e| format!("play stream: {e}"))?;
        Ok(Self {
            inner: PlayerInner::Full(FullInner {
                _stream: stream,
                _device: device,
                out_rate,
                src_frames,
                src_rate,
                position,
                playing,
                finished,
                volume,
                gain,
                lost,
                eq,
            }),
        })
    }

    /// Decode and resample on a worker, buffering at most 250 ms of output.
    pub fn play_stream(data: Arc<Vec<u8>>, duration_ms: u64) -> Result<Self, String> {
        Self::play_stream_on(data, duration_ms, None)
    }

    pub fn play_stream_on(
        data: Arc<Vec<u8>>,
        duration_ms: u64,
        id: Option<&str>,
    ) -> Result<Self, String> {
        Self::play_stream_with_eq(data, duration_ms, id, Arc::new(EqShared::new()))
    }

    pub fn play_stream_with_eq(
        data: Arc<Vec<u8>>,
        duration_ms: u64,
        id: Option<&str>,
        eq: Arc<EqShared>,
    ) -> Result<Self, String> {
        Self::play_decoder(Box::new(StreamDecoder::audio(data)?), duration_ms, id, eq, 1.)
    }

    /// Streaming playback: any [`PacketDecoder`] (Symphonia
    /// `StreamDecoder`, or the ffmpeg loudness decoder) feeds the same
    /// producer thread -> resample -> queue -> pitch -> EQ callback chain.
    pub fn play_decoder(
        reader: Box<dyn PacketDecoder>,
        duration_ms: u64,
        id: Option<&str>,
        eq: Arc<EqShared>,
        initial_volume: f32,
    ) -> Result<Self, String> {
        let duration_ms = if duration_ms == 0 {
            reader.pkt_duration_ms()
        } else {
            duration_ms
        };
        let (device, config) = output(id)?;
        let out_rate = config.sample_rate;
        let out_channels = config.channels;
        let outputs = out_channels.max(1) as usize;
        let shared = Arc::new(StreamShared::new(
            out_rate,
            reader.pkt_channels(),
            outputs,
            duration_ms,
            initial_volume,
            eq,
        ));
        let mut song = StreamOutput::new(shared.clone(), outputs);
        let gone = shared.clone();
        let stream = device
            .build_output_stream(
                config,
                move |output: &mut [f32], _| song.fill(output),
                move |err| {
                    if needs_new_stream(err.kind()) {
                        gone.lost.store(true, Ordering::Relaxed);
                    }
                },
                None,
            )
            .map_err(|e| format!("build output stream: {e}"))?;
        stream.play().map_err(|e| format!("play stream: {e}"))?;
        let producer_shared = shared.clone();
        thread::spawn(move || run_stream_producer(reader, producer_shared, out_channels));
        Ok(Self {
            inner: PlayerInner::Stream(StreamInner {
                stream,
                _device: device,
                resting: AtomicBool::new(false),
                shared,
            }),
        })
    }

    /// Carries on with another song when this one ends, as if they were one.
    /// Returns whether that is possible; if not, start it on a new player.
    pub fn follow_with(&self, next: Box<dyn PacketDecoder>, duration_ms: u64) -> bool {
        match &self.inner {
            PlayerInner::Full(_) => false,
            PlayerInner::Stream(s) => s.shared.follow_with(next, duration_ms),
        }
    }

    /// Takes back [`Self::follow_with`]. A seek does the same.
    pub fn stay(&self) {
        if let PlayerInner::Stream(s) = &self.inner {
            s.shared.stay()
        }
    }

    /// Acts as if the output device was unplugged, for tests.
    #[doc(hidden)]
    pub fn lose(&self) {
        match &self.inner {
            PlayerInner::Full(f) => f.lost.store(true, Ordering::Relaxed),
            PlayerInner::Stream(s) => s.shared.lost.store(true, Ordering::Relaxed),
        }
        self.pause();
    }

    /// The output device is gone, or the system uses another one now. Playing
    /// goes on with a new player.
    pub fn is_lost(&self) -> bool {
        match &self.inner {
            PlayerInner::Full(f) => f.lost.load(Ordering::Relaxed),
            PlayerInner::Stream(s) => s.shared.lost.load(Ordering::Relaxed),
        }
    }

    pub fn set_volume(&self, value: f32) {
        let bits = value.clamp(0.0, 1.5).to_bits();
        match &self.inner {
            PlayerInner::Full(f) => f.volume.store(bits, Ordering::Relaxed),
            PlayerInner::Stream(s) => s.shared.volume.store(bits, Ordering::Relaxed),
        }
    }

    pub fn volume(&self) -> f32 {
        let bits = match &self.inner {
            PlayerInner::Full(f) => f.volume.load(Ordering::Relaxed),
            PlayerInner::Stream(s) => s.shared.volume.load(Ordering::Relaxed),
        };
        f32::from_bits(bits)
    }

    /// Updates the six-band equalizer; changes are picked up smoothly by the
    /// realtime callback without restarting playback.
    pub fn set_equalizer(&self, enabled: bool, gains: &[f32; EQ_BANDS]) {
        match &self.inner {
            PlayerInner::Full(f) => f.eq.set(enabled, gains),
            PlayerInner::Stream(s) => s.shared.eq.set(enabled, gains),
        }
    }

    pub fn position_ms(&self) -> u64 {
        self.now().1
    }

    /// How many songs have followed the first one, and the position in the one
    /// that can be heard.
    pub fn now(&self) -> (u64, u64) {
        match &self.inner {
            PlayerInner::Full(f) => {
                let frame = f.position.load(Ordering::Relaxed);
                (0, frame * 1000 / f.out_rate.max(1) as u64)
            }
            PlayerInner::Stream(s) => {
                let (song, frame) = s.shared.now();
                (song, frame * 1000 / s.shared.rate.max(1) as u64)
            }
        }
    }

    pub fn total_ms(&self) -> u64 {
        match &self.inner {
            PlayerInner::Full(f) => f.src_frames * 1000 / f.src_rate.max(1) as u64,
            PlayerInner::Stream(s) => s.shared.duration_ms.load(Ordering::Relaxed),
        }
    }

    pub fn is_finished(&self) -> bool {
        match &self.inner {
            PlayerInner::Full(f) => f.finished.load(Ordering::Relaxed),
            PlayerInner::Stream(s) => s.shared.finished.load(Ordering::Relaxed),
        }
    }

    pub fn stream_error(&self) -> Option<String> {
        match &self.inner {
            PlayerInner::Stream(s) => s.shared.queue.lock().ok()?.error.clone(),
            PlayerInner::Full(_) => None,
        }
    }

    pub fn toggle_pause(&self) -> bool {
        match &self.inner {
            PlayerInner::Full(f) => {
                let now = !f.playing.load(Ordering::Relaxed);
                f.playing.store(now, Ordering::Relaxed);
                now
            }
            PlayerInner::Stream(s) => {
                let now = !s.shared.playing.load(Ordering::Relaxed);
                if now {
                    s.play();
                } else {
                    s.shared.playing.store(false, Ordering::Relaxed);
                }
                now
            }
        }
    }

    pub fn pause(&self) {
        match &self.inner {
            PlayerInner::Full(f) => f.playing.store(false, Ordering::Relaxed),
            PlayerInner::Stream(s) => s.shared.playing.store(false, Ordering::Relaxed),
        }
    }

    pub fn resume(&self) {
        match &self.inner {
            PlayerInner::Full(f) => f.playing.store(true, Ordering::Relaxed),
            PlayerInner::Stream(s) => s.play(),
        }
    }

    /// Stops the output device while a song is paused, until it goes on. A
    /// device that plays silence uses power, and Windows does not go to sleep
    /// by itself. Wait a moment after pausing, so the last of the sound is
    /// out. Does nothing while the song plays.
    pub fn rest(&self) {
        let PlayerInner::Stream(s) = &self.inner else {
            return;
        };
        let loud = f32::from_bits(s.shared.gain.load(Ordering::Relaxed)) > 0.0001;
        if cfg!(windows)
            && !loud
            && !s.shared.playing.load(Ordering::Relaxed)
            && !s.resting.swap(true, Ordering::Relaxed)
            && s.stream.pause().is_err()
        {
            s.resting.store(false, Ordering::Relaxed);
        }
    }

    /// The output device is stopped until the song goes on.
    pub fn is_resting(&self) -> bool {
        matches!(&self.inner, PlayerInner::Stream(s) if s.resting.load(Ordering::Relaxed))
    }

    /// Fades the current output to silence without cutting the waveform, then
    /// waits up to `wait` for the audio callback to reach zero gain.
    pub fn fade_out(&self, wait: Duration) {
        match &self.inner {
            PlayerInner::Full(f) => f.playing.store(false, Ordering::Relaxed),
            PlayerInner::Stream(s) => s.shared.playing.store(false, Ordering::Relaxed),
        }
        let start = Instant::now();
        while start.elapsed() < wait {
            let gain = match &self.inner {
                PlayerInner::Full(f) => f32::from_bits(f.gain.load(Ordering::Relaxed)),
                PlayerInner::Stream(s) => f32::from_bits(s.shared.gain.load(Ordering::Relaxed)),
            };
            if gain <= 0.001 {
                // The device still holds the end of the fade.
                thread::sleep(Duration::from_millis(25));
                break;
            }
            thread::sleep(Duration::from_millis(2));
        }
    }

    pub fn seek_ms(&self, ms: u64) -> Result<(), String> {
        match &self.inner {
            PlayerInner::Full(f) => {
                let total_out = f.src_frames * f.out_rate as u64 / f.src_rate as u64;
                let frame = (ms * f.out_rate as u64 / 1000).min(total_out);
                f.position.store(frame, Ordering::Relaxed);
                f.finished.store(false, Ordering::Relaxed);
                Ok(())
            }
            PlayerInner::Stream(s) => {
                let total = self.total_ms();
                let ms = if total > 0 { ms.min(total) } else { ms };
                s.shared.seek(ms * s.shared.rate as u64 / 1000)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A song made of one steady tone.
    struct Tone {
        hz: f64,
        rate: u32,
        channels: usize,
        /// Where the tone begins, to cut a long one into songs.
        start: u64,
        frames: u64,
        at: u64,
        packet: Vec<f32>,
    }

    impl Tone {
        fn new(hz: f64, rate: u32, seconds: u64) -> Self {
            Self::part(hz, rate, 0, rate as u64 * seconds)
        }
        fn part(hz: f64, rate: u32, start: u64, frames: u64) -> Self {
            let mut tone = Self { hz, rate, channels: 2, start, frames, at: 0, packet: Vec::new() };
            tone.pkt_advance().unwrap();
            tone
        }
        fn sample(&self, frame: u64) -> f32 {
            let turns = (self.start + frame) as f64 * self.hz / self.rate as f64;
            ((turns * std::f64::consts::TAU).sin() * 0.5) as f32
        }
    }

    impl PacketDecoder for Tone {
        fn pkt_samples(&self) -> &[f32] {
            &self.packet
        }
        fn pkt_advance(&mut self) -> Result<bool, String> {
            let end = (self.at + 1024).min(self.frames);
            self.packet = (self.at..end)
                .flat_map(|i| std::iter::repeat_n(self.sample(i), self.channels))
                .collect();
            self.at = end;
            Ok(!self.packet.is_empty())
        }
        fn pkt_seek(&mut self, frame: u64) -> Result<bool, String> {
            self.at = frame;
            self.pkt_advance()
        }
        fn pkt_rate(&self) -> u32 {
            self.rate
        }
        fn pkt_channels(&self) -> usize {
            self.channels
        }
        fn pkt_duration_ms(&self) -> u64 {
            self.frames * 1000 / self.rate as u64
        }
    }

    const OUT: u32 = 48000;

    /// The real producer and callback, without a sound card.
    struct Rig {
        shared: Arc<StreamShared>,
        output: StreamOutput,
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            self.shared.queue.lock().unwrap().stop = true;
            self.shared.wake.notify_one();
        }
    }

    impl Rig {
        fn new(song: impl PacketDecoder + 'static) -> Self {
            let shared = Arc::new(StreamShared::new(
                OUT,
                song.pkt_channels(),
                2,
                song.pkt_duration_ms(),
                1.,
                Arc::new(EqShared::new()),
            ));
            let output = StreamOutput::new(shared.clone(), 2);
            let producer = shared.clone();
            thread::spawn(move || run_stream_producer(Box::new(song), producer, 2));
            Self { shared, output }
        }
        /// The left channel of the next `ms` in 10 ms buffers. Waits for the
        /// producer, which a sound card would not outrun.
        fn play(&mut self, ms: usize) -> Vec<f32> {
            let mut out = Vec::new();
            for _ in 0..ms / 10 {
                let end = Instant::now() + Duration::from_secs(5);
                loop {
                    let q = self.shared.queue.lock().unwrap();
                    if q.eof || q.samples.len() >= OUT as usize / 4 || !self.playing() {
                        break;
                    }
                    drop(q);
                    assert!(Instant::now() < end, "the producer stopped");
                    thread::sleep(Duration::from_micros(200));
                }
                let mut buffer = [0f32; 960];
                self.output.fill(&mut buffer);
                out.extend(buffer.iter().step_by(2));
            }
            out
        }
        fn playing(&self) -> bool {
            self.shared.playing.load(Ordering::Relaxed)
        }
        /// Waits until the producer has gone on to the next song.
        fn until_changing(&self) {
            let end = Instant::now() + Duration::from_secs(5);
            while !self.shared.queue.lock().unwrap().changing {
                assert!(Instant::now() < end, "the producer did not go on");
                thread::sleep(Duration::from_micros(200));
            }
        }
        fn finished(&self) -> bool {
            self.shared.finished.load(Ordering::Relaxed)
        }
        fn position_ms(&self) -> u64 {
            self.shared.now().1 * 1000 / OUT as u64
        }
    }

    fn frequency(x: &[f32]) -> f64 {
        let rising: Vec<usize> =
            (1..x.len()).filter(|i| x[i - 1] < 0. && x[*i] >= 0.).collect();
        (rising.len() - 1) as f64 * OUT as f64 / (rising[rising.len() - 1] - rising[0]) as f64
    }

    /// Largest change of slope: a cut in the waveform makes it jump.
    fn roughness(x: &[f32]) -> f32 {
        x.windows(3).map(|w| (w[0] - 2. * w[1] + w[2]).abs()).fold(0., f32::max)
    }

    /// Average level at each tenth of a semitone from 80 Hz to 5 kHz.
    fn notes(x: &[f32]) -> Vec<f32> {
        use symphonia::core::dsp::{complex::Complex, fft::Fft};
        const N: usize = 32768;
        let fft = Fft::new(N);
        let mut power = vec![0f32; N / 2];
        for part in x.windows(N).step_by(N / 2) {
            let mut bins: Vec<Complex> = part
                .iter()
                .enumerate()
                .map(|(i, x)| {
                    let w = 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / N as f32).cos();
                    Complex::new(x * w, 0.)
                })
                .collect();
            fft.fft_inplace(&mut bins);
            for (p, b) in power.iter_mut().zip(&bins) {
                *p += b.re * b.re + b.im * b.im;
            }
        }
        let mut level: Vec<f32> = (0..715)
            .map(|i| {
                let hz = 80. * 2f32.powf(i as f32 / 120.);
                (power[(hz * N as f32 / OUT as f32).round() as usize] + 1e-9).ln()
            })
            .collect();
        // Only the notes matter, not how bright the song is.
        let smooth: Vec<f32> = (0..level.len())
            .map(|i| {
                let near = &level[i.saturating_sub(25)..(i + 26).min(level.len())];
                near.iter().sum::<f32>() / near.len() as f32
            })
            .collect();
        level.iter_mut().zip(smooth).for_each(|(l, s)| *l -= s);
        level
    }

    /// Real songs through the complete output: MOODIFY_SONGS lists cached
    /// songs of at least a minute, separated like PATH.
    #[test]
    #[ignore = "needs the paths of some cached songs in MOODIFY_SONGS"]
    fn real_songs_move_by_the_chosen_interval() {
        let files = std::env::var_os("MOODIFY_SONGS").unwrap();
        let mut jobs = Vec::new();
        for file in std::env::split_paths(&files) {
            jobs.push(thread::spawn(move || {
                let play = |semitones: f32| {
                    let song = StreamDecoder::cached(std::fs::File::open(&file).unwrap()).unwrap();
                    let mut rig = Rig::new(song);
                    // Below the limiter, which would hide a change of level.
                    rig.shared.volume.store(0.4f32.to_bits(), Ordering::Relaxed);
                    rig.shared.seek(OUT as u64 * 45).unwrap();
                    rig.play(200);
                    // Switched on while the song is playing, as in the app.
                    rig.shared.eq.set_dsp(None, semitones, 0);
                    rig.play(800);
                    let out = rig.play(8000);
                    assert!(out.iter().all(|x| x.abs() <= 1.));
                    assert_eq!(rig.position_ms(), 53_990);
                    let power = out.iter().map(|x| x * x).sum::<f32>() / out.len() as f32;
                    (notes(&out), 10. * power.log10())
                };
                let (song, level) = play(0.);
                [-5f32, -1., 2., 6.].map(|semitones| {
                    let (shifted, new_level) = play(semitones);
                    let best = (-90i32..=90)
                        .max_by(|a, b| {
                            let score = |lag: i32| -> f32 {
                                (100..615).map(|i| song[i] * shifted[(i as i32 + lag) as usize]).sum()
                            };
                            score(*a).total_cmp(&score(*b))
                        })
                        .unwrap();
                    (semitones, best as f32 / 10., new_level - level)
                })
            }));
        }
        let mut wrong = 0;
        for (i, job) in jobs.into_iter().enumerate() {
            for (asked, got, level) in job.join().unwrap() {
                println!("song {i}: asked {asked:+.1}, moved {got:+.1} semitones, level {level:+.1} dB");
                wrong += usize::from((asked - got).abs() > 0.11 || level.abs() > 0.5);
            }
        }
        assert_eq!(wrong, 0);
    }

    #[test]
    fn plays_a_song_exactly_and_to_its_end() {
        let mut rig = Rig::new(Tone::new(300., OUT, 2));
        let reference = Tone::new(300., OUT, 2);
        let out = rig.play(1990);
        let delay = rig.output.fx.delay();
        for (i, x) in out.iter().enumerate().skip(12_000) {
            assert_eq!(*x, reference.sample((i - delay) as u64), "frame {i}");
        }
        assert!(!rig.shared.finished.load(Ordering::Relaxed));
        rig.play(40);
        assert!(rig.shared.finished.load(Ordering::Relaxed));
        assert_eq!(rig.position_ms(), 2000);
        // Repeat one: back to the start.
        rig.shared.seek(0).unwrap();
        assert!((frequency(&rig.play(500)[4800..]) - 300.).abs() < 1.);
        assert!(!rig.shared.finished.load(Ordering::Relaxed));
    }

    /// Two songs cut from one tone sound exactly like the whole tone.
    #[test]
    fn the_next_song_follows_without_a_gap() {
        for (rate, semitones) in [(OUT, 0.), (44_100, 0.), (44_100, 3.)] {
            let mut whole = Rig::new(Tone::new(330., rate, 4));
            whole.shared.eq.set_dsp(None, semitones, 0);
            let expected = whole.play(3990);
            let cut = rate as u64 * 2 + 77;
            let mut rig = Rig::new(Tone::part(330., rate, 0, cut));
            rig.shared.eq.set_dsp(None, semitones, 0);
            let rest = Tone::part(330., rate, cut, rate as u64 * 4 - cut);
            assert!(rig.shared.follow_with(Box::new(rest), 1998));
            let mut out = rig.play(2000);
            assert_eq!(rig.shared.now().0, 0);
            assert!((1980..=1990).contains(&rig.position_ms()), "{}", rig.position_ms());
            out.extend(rig.play(30));
            assert_eq!(rig.shared.now().0, 1);
            assert!((10..=20).contains(&rig.position_ms()), "{}", rig.position_ms());
            assert_eq!(rig.shared.duration_ms.load(Ordering::Relaxed), 1998);
            out.extend(rig.play(1960));
            for (i, (got, want)) in out.iter().zip(&expected).enumerate() {
                assert!((got - want).abs() < 1e-5, "{rate} Hz {semitones:+}: {got} not {want} at {i}");
            }
            assert!(!rig.finished());
            rig.play(40);
            assert!(rig.finished());
        }
    }

    #[test]
    fn songs_of_different_formats_follow_each_other() {
        let mut rig = Rig::new(Tone::new(300., 44_100, 2));
        let mut mono = Tone::new(500., OUT, 1);
        mono.channels = 1;
        assert!(!rig.shared.follow_with(Box::new(mono), 0), "needs another stage");
        assert!(rig.shared.follow_with(Box::new(Tone::new(500., 96_000, 2)), 0));
        let out = rig.play(3990);
        assert!((frequency(&out[24_000..90_000]) - 300.).abs() < 1.);
        assert!((frequency(&out[102_000..186_000]) - 500.).abs() < 1.);
        for (i, part) in out[12_000..].chunks_exact(480).enumerate() {
            let peak = part.iter().fold(0f32, |a, x| a.max(x.abs()));
            assert!(peak > 0.45, "a gap after {} ms: {peak}", 250 + i * 10);
        }
        assert!(!rig.shared.finished.load(Ordering::Relaxed));
        rig.play(40);
        assert!(rig.finished());
        assert_eq!(rig.shared.now(), (1, OUT as u64 * 2));
        assert!(!rig.shared.follow_with(Box::new(Tone::new(500., OUT, 1)), 0), "too late");
    }

    /// Between the producer going on to the next song and that song being
    /// heard, seeking and changing plans are still about the old one.
    #[test]
    fn plans_can_change_at_the_last_moment() {
        for semitones in [0., -3.] {
            let tuned = |hz: f64| hz * 2f64.powf(semitones as f64 / 12.);
            let start = || {
                let mut rig = Rig::new(Tone::new(300., 44_100, 2));
                rig.shared.eq.set_dsp(None, semitones, 0);
                assert!(rig.shared.follow_with(Box::new(Tone::new(500., OUT, 2)), 0));
                rig.play(1860);
                rig.until_changing();
                assert_eq!(rig.shared.now().0, 0);
                rig
            };
            let mut rig = start();
            rig.shared.seek(OUT as u64 / 2).unwrap();
            let out = rig.play(1000);
            assert!((frequency(&out[9600..]) - tuned(300.)).abs() < 1.5);
            assert!((1480..=1500).contains(&rig.position_ms()), "{}", rig.position_ms());
            assert!(!rig.finished());
            rig.play(540);
            assert!(rig.finished(), "the seek dropped the next song");
            assert_eq!(rig.shared.now(), (0, OUT as u64 * 2));

            let mut rig = start();
            rig.shared.stay();
            let out = rig.play(120);
            assert!((frequency(&out) - tuned(300.)).abs() < 6., "{}", frequency(&out));
            rig.play(60);
            assert!(rig.finished());
            assert_eq!(rig.shared.now(), (0, OUT as u64 * 2));

            // Once it is heard, a seek is about the new song.
            let mut rig = start();
            rig.play(300);
            rig.shared.stay();
            assert_eq!(rig.shared.now().0, 1);
            rig.shared.seek(OUT as u64).unwrap();
            let out = rig.play(500);
            assert!((frequency(&out[9600..]) - tuned(500.)).abs() < 1.5);
            assert_eq!(rig.shared.now().0, 1);
        }
    }

    /// Whatever happens in whatever order, the song that is reported is the
    /// one that is heard, at the position that is reported.
    #[test]
    fn random_use_keeps_song_and_position_right() {
        const HZ: [f64; 3] = [300., 440., 620.];
        let mut seed = 7u64;
        let mut random = |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        for round in 0..12 {
            let rate = |k: u64| if (k + round) % 4 == 0 { OUT } else { 44_100 };
            let song = |k: u64| Tone::part(HZ[k as usize % 3], rate(k), 0, rate(k) as u64 * 9 / 10);
            let mut rig = Rig::new(song(0));
            let mut heard = 0;
            for _ in 0..60 {
                let now = rig.shared.now().0;
                match random(9) {
                    0 => rig.shared.seek(random(OUT as u64)).unwrap(),
                    1 => rig.shared.stay(),
                    2 => {
                        let playing = !rig.playing();
                        rig.shared.playing.store(playing, Ordering::Relaxed);
                    }
                    3 => rig.shared.eq.set_dsp(None, 0., 0),
                    _ => drop(rig.shared.follow_with(Box::new(song(now + 1)), 0)),
                }
                rig.play(10 + random(12) as usize * 10);
                if rig.finished() {
                    // What the app does then: a new start.
                    rig.shared.seek(0).unwrap();
                }
                let (k, at) = rig.shared.now();
                assert!(k == heard || k == heard + 1, "songs are counted one by one");
                heard = k;
                let out = rig.play(60);
                let (after, end) = rig.shared.now();
                // Not near its end, where the window would reach past it.
                if after == k && rig.playing() && end - at >= 2400 && end + 960 < 43_200 {
                    let hz = frequency(&out[960..]);
                    let want = HZ[k as usize % 3];
                    assert!((hz - want).abs() < want * 0.03, "song {k} at {at}: {hz} Hz, not {want}");
                }
                heard = heard.max(after);
            }
        }
    }

    #[test]
    fn a_lost_device_is_told_from_a_hiccup() {
        for kind in [ErrorKind::DeviceNotAvailable, ErrorKind::StreamInvalidated, ErrorKind::BackendError] {
            assert!(needs_new_stream(kind), "{kind:?}");
        }
        for kind in [ErrorKind::Xrun, ErrorKind::RealtimeDenied, ErrorKind::DeviceChanged] {
            assert!(!needs_new_stream(kind), "{kind:?}");
        }
    }

    #[test]
    fn pitch_changes_while_the_song_keeps_going() {
        let mut rig = Rig::new(Tone::new(440., 44_100, 8));
        let before = rig.play(1000);
        assert!((frequency(&before[12_000..]) - 440.).abs() < 1.);
        rig.shared.eq.set_dsp(None, 3., 0);
        let glide = rig.play(700);
        let after = rig.play(1000);
        let want = 440. * 2f64.powf(0.25);
        assert!((frequency(&after) - want).abs() < 1.5, "{} {want}", frequency(&after));
        assert!(roughness(&glide) < roughness(&before) * 2., "the change must be smooth");
        assert!((2680..=2700).contains(&rig.position_ms()), "{}", rig.position_ms());
        rig.shared.eq.set_dsp(None, 0., 0);
        rig.play(2000);
        assert!((frequency(&rig.play(1000)) - 440.).abs() < 1.);
        // The shifted song ends where the song ends.
        rig.shared.eq.set_dsp(None, -5., 0);
        rig.play(2320);
        assert!(rig.shared.finished.load(Ordering::Relaxed));
        assert_eq!(rig.position_ms(), 8000);
    }

    #[test]
    fn seeking_pausing_and_volume_make_no_clicks() {
        for semitones in [0., 2.] {
            let mut rig = Rig::new(Tone::new(200., 44_100, 30));
            rig.shared.eq.set_dsp(None, semitones, 0);
            let steady = roughness(&rig.play(500)[12_000..]);
            let mut all = Vec::new();
            for ms in [10_013u64, 3, 20_477, 20_001] {
                rig.shared.seek(ms * OUT as u64 / 1000).unwrap();
                let part = rig.play(200);
                assert!(part[4800..].iter().any(|x| x.abs() > 0.4), "sound after a seek");
                all.extend(part);
                assert!(rig.position_ms().abs_diff(ms + 190) <= 10, "{}", rig.position_ms());
            }
            for volume in [0.2f32, 1., 0.5] {
                rig.shared.volume.store(volume.to_bits(), Ordering::Relaxed);
                all.extend(rig.play(100));
            }
            rig.shared.playing.store(false, Ordering::Relaxed);
            let stopping = rig.play(300);
            assert!(stopping[9600..].iter().all(|x| *x == 0.));
            all.extend(stopping);
            let at = rig.position_ms();
            rig.shared.playing.store(true, Ordering::Relaxed);
            all.extend(rig.play(300));
            assert!(rig.position_ms() >= at + 280);
            let rough = roughness(&all);
            assert!(rough < steady * 6., "{semitones:+}: {rough} against {steady}");
        }
    }
}
