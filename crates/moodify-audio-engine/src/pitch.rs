//! Live pitch shifting between the decoded queue and the equalizer.
//!
//! Works on short overlapping spectra that keep their place in time, so a song
//! never changes length. Every spectral peak moves to its new frequency as one
//! rigid group. Output phases are predicted from the previous block, which
//! keeps held notes steady, and from neighbouring bins, which keeps drum hits
//! sharp. This is the method of Signalsmith Stretch (MIT, see THIRD_PARTY.md).
//!
//! The stage reads ahead in the song instead of delaying it. At 0 semitones the
//! samples pass through untouched. Switching on starts from an exact copy of
//! the sound and glides away from it; switching off glides back until both
//! match again, so neither can be heard as a cut.
use symphonia::core::dsp::{complex::Complex, fft::Fft};

/// Window length and distance between windows, in seconds.
const BLOCK: f32 = 0.100;
const OVERLAP: usize = 4;
/// Each of the two smoothing stages a pitch change passes through.
const GLIDE: f32 = 0.060;
const SILENCE: f32 = 1e-6;
const ZERO: Complex = Complex { re: 0., im: 0. };

#[inline]
fn norm(a: Complex) -> f32 {
    a.re * a.re + a.im * a.im
}

/// `a` times the conjugate of `b`: the turn from `b` to `a`.
#[inline]
fn turn(a: Complex, b: Complex) -> Complex {
    Complex::new(a.re * b.re + a.im * b.im, a.im * b.re - a.re * b.im)
}

#[inline]
fn mul(a: Complex, b: Complex) -> Complex {
    Complex::new(a.re * b.re - a.im * b.im, a.re * b.im + a.im * b.re)
}

#[inline]
fn add(a: &mut Complex, b: Complex) {
    a.re += b.re;
    a.im += b.im;
}

/// Value between two bins.
#[inline]
fn between(bins: &[Complex], at: f32) -> Complex {
    if at < 0. {
        return ZERO;
    }
    let i = at as usize;
    if i + 1 >= bins.len() {
        return ZERO;
    }
    let f = at - i as f32;
    let (a, b) = (bins[i], bins[i + 1]);
    Complex::new(a.re + (b.re - a.re) * f, a.im + (b.im - a.im) * f)
}

#[derive(Clone, Copy, Default)]
struct Peak {
    input: f32,
    output: f32,
    /// Where the previous block put this frequency.
    before: f32,
}

/// Where one output bin gets its sound from.
#[derive(Clone, Copy, Default)]
struct Source {
    bin: f32,
    /// Input bins per output bin here; keeps the energy right.
    density: f32,
    before: f32,
}

pub(crate) struct Pitch {
    /// Channels of the song, and of the output they are spread over.
    channels: usize,
    outputs: usize,
    half: i64,
    hop: usize,
    size: usize,
    bins: usize,
    mask: usize,
    /// Timeline in frames since the last reset.
    pushed: i64,
    /// Channels already received of the next frame.
    part: usize,
    played: i64,
    centre: i64,
    active: bool,
    target: f32,
    glide: [f32; 2],
    smooth: f32,
    ratio: f32,
    /// Blocks since the pitch is back at 0.
    level: u32,
    /// Centre of the first block that matches the song again.
    matched: Option<i64>,
    input: Vec<f32>,
    output: Vec<f32>,
    analysis: Vec<f32>,
    synthesis: Vec<f32>,
    fft: Fft,
    work: Vec<Complex>,
    now: Vec<Complex>,
    last: Vec<Complex>,
    out: Vec<Complex>,
    out_last: Vec<Complex>,
    source: Vec<Source>,
    heard: Vec<Complex>,
    level_in: Vec<f32>,
    energy: Vec<f32>,
    smoothed: Vec<f32>,
    peaks: Vec<Peak>,
}

impl Pitch {
    pub(crate) fn new(rate: u32, channels: usize, outputs: usize) -> Self {
        let outputs = outputs.max(1);
        let channels = channels.clamp(1, outputs);
        let rate = rate.max(8000) as f32;
        let hop = (rate * BLOCK / OVERLAP as f32).round() as usize;
        let block = hop * OVERLAP;
        let size = (block * 3 / 2).next_power_of_two();
        let bins = size / 2 + 1;
        // Room for the window ahead, the one behind, and a very large buffer.
        let ring = (block * 4 + rate as usize / 2).next_power_of_two();
        let analysis: Vec<f32> = (0..block)
            .map(|i| {
                let x = (i as f32 + 0.5) / block as f32;
                0.5 - 0.5 * (std::f32::consts::TAU * x).cos()
            })
            .collect();
        let synthesis = (0..block)
            .map(|i| {
                let sum: f32 = (i % hop..block).step_by(hop).map(|j| analysis[j].powi(2)).sum();
                analysis[i] / sum
            })
            .collect();
        let fft = Fft::new(size);
        let mut work = vec![ZERO; size];
        // The first transform fills in lookup tables; not in the audio callback.
        fft.fft_inplace(&mut work);
        Self {
            channels,
            outputs,
            half: block as i64 / 2,
            hop,
            size,
            bins,
            mask: ring - 1,
            pushed: 0,
            part: 0,
            played: 0,
            centre: 0,
            active: false,
            target: 0.,
            glide: [0.; 2],
            smooth: 1. - (-(hop as f32) / (GLIDE * rate)).exp(),
            ratio: 1.,
            level: 0,
            matched: None,
            input: vec![0.; ring * channels],
            output: vec![0.; ring * channels],
            analysis,
            synthesis,
            fft,
            work,
            now: vec![ZERO; bins * channels],
            last: vec![ZERO; bins * channels],
            out: vec![ZERO; bins * channels],
            out_last: vec![ZERO; bins * channels],
            source: vec![Source::default(); bins],
            heard: vec![ZERO; bins * channels],
            level_in: vec![0.; bins * channels],
            energy: vec![0.; bins],
            smoothed: vec![0.; bins],
            peaks: Vec::with_capacity(bins),
        }
    }

    pub(crate) fn set_target(&mut self, semitones: f32) {
        self.target = semitones;
    }

    /// Forgets the song so far, for example after a seek.
    pub(crate) fn reset(&mut self) {
        self.pushed = 0;
        self.part = 0;
        self.played = 0;
        self.active = false;
        self.input.fill(0.);
        self.output.fill(0.);
    }

    /// Frames not played yet.
    pub(crate) fn waiting(&self) -> usize {
        (self.pushed - self.played) as usize
    }

    /// Frames to push before `frames` can be pulled at any pitch.
    pub(crate) fn wants(&self, frames: usize) -> usize {
        let ahead = self.half as usize * 2 + self.hop;
        (frames + ahead)
            .min(self.mask + 1 - self.half as usize * 2)
            .saturating_sub(self.waiting())
    }

    /// Adds interleaved output samples. A frame may be split over two calls.
    pub(crate) fn push(&mut self, mut samples: &[f32]) {
        while let Some(x) = samples.first() {
            let at = self.pushed as usize & self.mask;
            let whole = samples.len() / self.outputs;
            if self.part == 0 && self.channels == self.outputs && whole > 0 {
                // Up to the end of the ring in one go.
                let frames = whole.min(self.mask + 1 - at);
                let (now, later) = samples.split_at(frames * self.channels);
                self.input[at * self.channels..][..now.len()].copy_from_slice(now);
                self.pushed += frames as i64;
                samples = later;
                continue;
            }
            if self.part < self.channels {
                self.input[at * self.channels + self.part] = *x;
            }
            self.part += 1;
            if self.part == self.outputs {
                self.part = 0;
                self.pushed += 1;
            }
            samples = &samples[1..];
        }
    }

    /// Fills `out` with interleaved frames and returns how many there were.
    /// `ended` means that nothing will be pushed after what is waiting.
    pub(crate) fn pull(&mut self, out: &mut [f32], ended: bool) -> usize {
        let mut frames = (out.len() / self.outputs).min(self.waiting());
        if !self.active && self.target != 0. && frames > 0 {
            let ready = self.pushed >= self.played + self.half * 2 + self.hop as i64;
            if ready || ended {
                self.start();
            } else if self.played == 0 {
                // Don't let the first moments through at the wrong pitch.
                return 0;
            }
        }
        if self.active {
            while self.centre - self.half < self.played + frames as i64 {
                if !ended && self.centre + self.half > self.pushed {
                    frames = (self.centre - self.half - self.played).max(0) as usize;
                    break;
                }
                self.advance();
                if !self.active {
                    break;
                }
            }
        }
        if !self.active && self.channels == self.outputs {
            // The song itself. What an earlier change of pitch may have left
            // in `output` is not used again, see `start`.
            let mut rest = &mut out[..frames * self.channels];
            while !rest.is_empty() {
                let at = self.played as usize & self.mask;
                let n = (rest.len() / self.channels).min(self.mask + 1 - at);
                let (now, later) = rest.split_at_mut(n * self.channels);
                now.copy_from_slice(&self.input[at * self.channels..][..now.len()]);
                self.played += n as i64;
                rest = later;
            }
            return frames;
        }
        for frame in out.chunks_exact_mut(self.outputs).take(frames) {
            let at = (self.played as usize & self.mask) * self.channels;
            for (i, x) in frame.iter_mut().enumerate() {
                let i = at + i % self.channels;
                *x = if self.active { self.output[i] } else { self.input[i] };
            }
            self.output[at..at + self.channels].fill(0.);
            self.played += 1;
        }
        frames
    }

    fn start(&mut self) {
        self.active = true;
        self.level = 0;
        self.matched = None;
        self.ratio = 1.;
        self.output.fill(0.);
        let hop = self.hop as i64;
        if self.played == 0 {
            // Nothing was heard yet: begin at the chosen pitch.
            self.glide = [self.target; 2];
            self.ratio = ratio(self.target);
            self.centre = hop - self.half;
            self.last.fill(ZERO);
            self.out.fill(ZERO);
            return;
        }
        self.glide = [0.; 2];
        // Every block up to here counts as processed at 0 semitones, which is
        // the song itself under the windows of those blocks.
        self.centre = self.played + self.half;
        let block = self.analysis.len();
        for s in 0..block - self.hop {
            let share: f32 = (s + self.hop..block)
                .step_by(self.hop)
                .map(|i| self.analysis[i] * self.synthesis[i])
                .sum();
            let frame = self.played + s as i64;
            let at = (frame as usize & self.mask) * self.channels;
            for i in at..at + self.channels {
                self.output[i] = if frame < self.pushed { self.input[i] * share } else { 0. };
            }
        }
        self.analyse(self.centre - hop);
        std::mem::swap(&mut self.now, &mut self.last);
        self.out.copy_from_slice(&self.last);
    }

    /// Processes the next block.
    fn advance(&mut self) {
        let before = self.ratio;
        if self.glide != [self.target; 2] {
            self.glide[0] += (self.target - self.glide[0]) * self.smooth;
            self.glide[1] += (self.glide[0] - self.glide[1]) * self.smooth;
            if self.glide.iter().all(|g| (g - self.target).abs() < 0.004) {
                self.glide = [self.target; 2];
            }
        }
        self.ratio = ratio(self.glide[1]);
        self.analyse(self.centre);
        std::mem::swap(&mut self.out, &mut self.out_last);
        if self.ratio == 1. && before == 1. {
            self.level += 1;
        } else {
            self.level = 0;
            self.matched = None;
        }
        if self.matched.is_some() {
            self.out.copy_from_slice(&self.now);
        } else {
            self.locate(before);
            self.predict();
            if self.level > 0 && (self.rejoin() || self.level > 100) {
                self.matched = Some(self.centre);
            }
        }
        self.synthesise(self.centre);
        std::mem::swap(&mut self.now, &mut self.last);
        self.centre += self.hop as i64;
        // Stop once the last block that differed from the song has played out.
        if self.target == 0.
            && self.matched.is_some_and(|c| c - self.hop as i64 + self.half <= self.played)
        {
            self.active = false;
        }
    }

    /// Spectra of the window around `centre`, with phases relative to it.
    fn analyse(&mut self, centre: i64) {
        let first = centre - self.half;
        for pair in 0..self.channels.div_ceil(2) {
            self.work.fill(ZERO);
            let c = pair * 2;
            let stereo = c + 1 < self.channels;
            let mut peak = 0f32;
            for (i, w) in self.analysis.iter().enumerate() {
                let frame = first + i as i64;
                if frame < 0 || frame >= self.pushed {
                    continue;
                }
                let at = (frame as usize & self.mask) * self.channels + c;
                let slot = (i as i64 - self.half) as usize & (self.size - 1);
                let (l, r) = (self.input[at], if stereo { self.input[at + 1] } else { 0. });
                peak = peak.max(l.abs()).max(r.abs());
                self.work[slot] = Complex::new(l * w, r * w);
            }
            if peak < SILENCE {
                // Numbers this small are slow to work with and can't be heard.
                self.now[c * self.bins..(c + 1 + usize::from(stereo)) * self.bins].fill(ZERO);
                continue;
            }
            self.fft.fft_inplace(&mut self.work);
            // One complex transform carries two real channels.
            for k in 0..self.bins {
                let a = self.work[k];
                let b = self.work[(self.size - k) & (self.size - 1)];
                self.now[c * self.bins + k] = Complex::new((a.re + b.re) * 0.5, (a.im - b.im) * 0.5);
                if stereo {
                    self.now[(c + 1) * self.bins + k] =
                        Complex::new((a.im + b.im) * 0.5, (b.re - a.re) * 0.5);
                }
            }
        }
    }

    /// Finds the peaks and decides which input each output bin takes.
    fn locate(&mut self, before: f32) {
        let ratio = self.ratio;
        if ratio == 1. && before == 1. {
            for (b, s) in self.source.iter_mut().enumerate() {
                *s = Source { bin: b as f32, density: 1., before: b as f32 };
            }
            return;
        }
        self.energy.fill(0.);
        for channel in self.now.chunks_exact(self.bins) {
            for (e, x) in self.energy.iter_mut().zip(channel) {
                *e += norm(*x);
            }
        }
        let slew = 1. / (1. + 0.5 * self.size as f32 / self.hop as f32);
        self.smoothed.copy_from_slice(&self.energy);
        let mut e = 0.;
        for _ in 0..2 {
            for s in self.smoothed.iter_mut().rev() {
                e += (*s - e) * slew;
                *s = e;
            }
            for s in self.smoothed.iter_mut() {
                e += (*s - e) * slew;
                *s = e;
            }
        }
        self.peaks.clear();
        let mut b = 0;
        while b < self.bins {
            let (mut sum, mut weighted) = (0., 0.);
            while b < self.bins && self.energy[b] > self.smoothed[b] {
                sum += self.energy[b];
                weighted += self.energy[b] * b as f32;
                b += 1;
            }
            if sum > 0. {
                let input = weighted / sum;
                self.peaks.push(Peak { input, output: input * ratio, before: input * before });
            }
            b += 1;
        }
        let end = self.bins as f32;
        let (Some(first), Some(last)) = (self.peaks.first().copied(), self.peaks.last().copied())
        else {
            for (b, s) in self.source.iter_mut().enumerate() {
                *s = Source { bin: b as f32, density: 1., before: b as f32 };
            }
            return;
        };
        let edge = |b: usize, p: Peak| Source {
            bin: b as f32 + p.input - p.output,
            density: 1.,
            before: b as f32 + p.before - p.output,
        };
        for b in 0..first.output.ceil().min(end) as usize {
            self.source[b] = edge(b, first);
        }
        for pair in self.peaks.windows(2) {
            let (low, high) = (pair[0], pair[1]);
            let scale = 1. / (high.output - low.output);
            let offset = low.input - low.output;
            let change = high.input - high.output - offset;
            let drift = low.before - low.output;
            let drift_change = high.before - high.output - drift;
            for b in low.output.ceil().min(end) as usize..high.output.ceil().min(end) as usize {
                // Rigid at the peaks, stretched in between.
                let r = (b as f32 - low.output) * scale;
                let h = r * r * (3. - 2. * r);
                self.source[b] = Source {
                    bin: b as f32 + offset + h * change,
                    density: (1. + 6. * r * (1. - r) * change * scale).max(0.),
                    before: b as f32 + drift + h * drift_change,
                };
            }
        }
        for b in last.output.ceil().min(end) as usize..self.bins {
            self.source[b] = edge(b, last);
        }
    }

    /// Output phases and levels for this block.
    fn predict(&mut self) {
        let bins = self.bins;
        let advance = std::f32::consts::TAU * self.hop as f32 / self.size as f32;
        // First guess: every partial carries on from the previous block.
        for c in 0..self.channels {
            let range = c * bins..(c + 1) * bins;
            let now = &self.now[range.clone()];
            let last = &self.last[range.clone()];
            let out_last = &self.out_last[range.clone()];
            let out = &mut self.out[range.clone()];
            let heard = &mut self.heard[range.clone()];
            let level = &mut self.level_in[range];
            for (b, s) in self.source.iter().enumerate() {
                let i = s.bin as usize;
                if s.bin < 0. || i + 1 >= bins {
                    out[b] = ZERO;
                    heard[b] = ZERO;
                    level[b] = 0.;
                    continue;
                }
                let f = s.bin - i as f32;
                let (e0, e1) = (norm(now[i]), norm(now[i + 1]));
                let e = (e0 + (e1 - e0) * f) * s.density;
                let x = between(now, s.bin);
                let previous = (s.before + 0.5) as usize;
                let o = if s.before >= -0.5 && previous < bins { out_last[previous] } else { ZERO };
                let shift = (b as f32 + s.before) * 0.5 - s.bin;
                let mut twist = turn(x, between(last, s.bin));
                if shift != 0. {
                    let (sin, cos) = (advance * shift).sin_cos();
                    twist = mul(twist, Complex::new(cos, sin));
                }
                let p = mul(o, twist);
                let scale = 1. / (norm(o).max(e) + 1e-20);
                out[b] = Complex::new(p.re * scale, p.im * scale);
                heard[b] = x;
                level[b] = e;
            }
        }
        // Then settle each bin with its neighbours, from low to high. The
        // loudest channel leads; the others keep their phase relation to it.
        let far = (self.size / self.hop / 2).max(2);
        for b in 0..bins {
            let mut lead = 0;
            for c in 1..self.channels {
                if self.level_in[c * bins + b] > self.level_in[lead * bins + b] {
                    lead = c;
                }
            }
            let at = lead * bins;
            let x = self.heard[at + b];
            let e = self.level_in[at + b];
            if e <= 0. {
                for c in 0..self.channels {
                    self.out[c * bins + b] = ZERO;
                }
                continue;
            }
            let now = &self.now[at..at + bins];
            let own = self.out[at + b];
            let mut phase = Complex::new(own.re * e, own.im * e);
            for step in [1, far] {
                if b >= step {
                    let twist = turn(x, between(now, self.source[b].bin - step as f32));
                    add(&mut phase, mul(self.out[at + b - step], twist));
                }
                if b + step < bins {
                    let up = self.heard[at + b + step];
                    let twist = turn(up, between(now, self.source[b + step].bin - step as f32));
                    add(&mut phase, turn(self.out[at + b + step], twist));
                }
            }
            let size = norm(phase);
            let lead_out = if size > 1e-30 {
                let s = (e / size).sqrt();
                Complex::new(phase.re * s, phase.im * s)
            } else {
                let s = (e / (norm(x) + 1e-30)).sqrt();
                Complex::new(x.re * s, x.im * s)
            };
            for c in 0..self.channels {
                let i = c * bins + b;
                if c == lead {
                    self.out[i] = lead_out;
                    continue;
                }
                let p = mul(lead_out, turn(self.heard[i], x));
                let size = norm(p);
                self.out[i] = if size > 1e-30 {
                    let s = (self.level_in[i] / size).sqrt();
                    Complex::new(p.re * s, p.im * s)
                } else {
                    ZERO
                };
            }
        }
    }

    /// Back at 0 semitones: turns every bin a little towards the song itself.
    /// Returns true once they agree.
    fn rejoin(&mut self) -> bool {
        let bins = self.bins;
        let mut off = 0f64;
        let mut all = 0f64;
        for b in 0..bins {
            // About 10 cents of detuning at most, and no less than 1 Hz.
            let bin_hz_step = std::f32::consts::TAU * self.hop as f32 / self.size as f32;
            let limit = (bin_hz_step * (b as f32 * 0.006).max(0.17)).min(0.9);
            let (sin, cos) = limit.sin_cos();
            for c in 0..self.channels {
                let i = c * bins + b;
                let (x, y) = (self.now[i], self.out[i]);
                let t = turn(y, x);
                let size = norm(t).sqrt();
                if t.re >= size * cos {
                    self.out[i] = x;
                } else {
                    let side = if t.im > 0. { -sin } else { sin };
                    self.out[i] = mul(y, Complex::new(cos, side));
                    off += norm(x) as f64;
                }
                all += norm(x) as f64;
            }
        }
        off <= all * 1e-4
    }

    fn synthesise(&mut self, centre: i64) {
        let first = centre - self.half;
        let scale = 1. / self.size as f32;
        for pair in 0..self.channels.div_ceil(2) {
            let c = pair * 2;
            let stereo = c + 1 < self.channels;
            self.work.fill(ZERO);
            for k in 0..self.bins {
                let l = self.out[c * self.bins + k];
                let r = if stereo { self.out[(c + 1) * self.bins + k] } else { ZERO };
                // Real and imaginary parts swapped, which makes the forward
                // transform an inverse one.
                self.work[k] = Complex::new(l.im + r.re, l.re - r.im);
                let mirror = (self.size - k) & (self.size - 1);
                if mirror != k {
                    self.work[mirror] = Complex::new(r.re - l.im, l.re + r.im);
                } else {
                    self.work[k] = Complex::new(r.re, l.re);
                }
            }
            self.fft.fft_inplace(&mut self.work);
            for (i, w) in self.synthesis.iter().enumerate() {
                let frame = first + i as i64;
                if frame < self.played {
                    continue;
                }
                let slot = (i as i64 - self.half) as usize & (self.size - 1);
                let y = self.work[slot];
                let at = (frame as usize & self.mask) * self.channels + c;
                self.output[at] += y.im * w * scale;
                if stereo {
                    self.output[at + 1] += y.re * w * scale;
                }
            }
        }
    }
}

fn ratio(semitones: f32) -> f32 {
    if semitones == 0. {
        1.
    } else {
        (semitones / 12.).exp2()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48000;

    /// Plays a stereo song through the stage in uneven buffers. `target` gives
    /// the pitch at each frame.
    fn play(song: &[[f32; 2]], target: impl Fn(usize) -> f32) -> Vec<[f32; 2]> {
        let mut stage = Pitch::new(RATE, 2, 2);
        let flat: Vec<f32> = song.iter().flatten().copied().collect();
        let mut fed = 0;
        let mut out = Vec::new();
        for size in [480usize, 441, 17, 1056].iter().cycle() {
            stage.set_target(target(out.len()));
            let end = (fed + stage.wants(*size) * 2).min(flat.len());
            // Samples can arrive split in the middle of a frame.
            let middle = (fed + (end - fed) / 3) | 1;
            let middle = middle.min(end);
            stage.push(&flat[fed..middle]);
            stage.push(&flat[middle..end]);
            fed = end;
            let mut buffer = vec![0f32; size * 2];
            let got = stage.pull(&mut buffer, fed == flat.len());
            if got == 0 {
                break;
            }
            out.extend(buffer[..got * 2].chunks(2).map(|f| [f[0], f[1]]));
        }
        assert_eq!(out.len(), song.len(), "a song must keep its length");
        out
    }

    fn tones(hz: &[f64], frames: usize) -> Vec<[f32; 2]> {
        (0..frames)
            .map(|i| {
                let t = i as f64 * std::f64::consts::TAU / RATE as f64;
                let x: f64 = hz.iter().map(|f| (t * f).sin()).sum::<f64>() * 0.4 / hz.len() as f64;
                [x as f32, x as f32 * -0.5]
            })
            .collect()
    }

    /// Frequency from the time between the first and last rising zero crossing.
    fn frequency(x: &[[f32; 2]]) -> f64 {
        let rising: Vec<f64> = x
            .windows(2)
            .enumerate()
            .filter(|(_, w)| w[0][0] < 0. && w[1][0] >= 0.)
            .map(|(i, w)| i as f64 + (w[0][0] / (w[0][0] - w[1][0])) as f64)
            .collect();
        let span = rising[rising.len() - 1] - rising[0];
        (rising.len() - 1) as f64 * RATE as f64 / span
    }

    fn power(x: &[[f32; 2]]) -> f64 {
        x.iter().map(|f| (f[0] as f64).powi(2)).sum::<f64>() / x.len() as f64
    }

    #[test]
    fn off_is_the_untouched_song() {
        let song = tones(&[440., 95., 7000.], 50_000);
        assert_eq!(play(&song, |_| 0.), song);
    }

    #[test]
    fn tones_move_by_the_chosen_interval() {
        for (hz, semitones) in [(55., 3f32), (440., -6.), (440., 6.), (440., 0.5), (3000., -2.5)] {
            let song = tones(&[hz], 72_000);
            let out = play(&song, |_| semitones);
            let middle = &out[12_000..60_000];
            let want = hz * 2f64.powf(semitones as f64 / 12.);
            let got = frequency(middle);
            assert!((got / want - 1.).abs() < 0.0015, "{hz} Hz {semitones:+}: {got}, want {want}");
            let level = 10. * (power(middle) / power(&song[12_000..60_000])).log10();
            assert!(level.abs() < 0.3, "{hz} Hz {semitones:+}: {level} dB");
            for f in middle {
                assert!((f[1] + f[0] * 0.5).abs() < 0.01, "the stereo image must stay: {f:?}");
            }
        }
    }

    /// Turning pitch on, moving it and turning it off never cuts the sound, and
    /// afterwards the song is exactly itself again.
    #[test]
    fn changes_glide_and_return_to_the_song() {
        let song = tones(&[196., 247., 294., 392.], 240_000);
        let plan = |at: usize| match at {
            0..=47_999 => 0.,
            48_000..=59_999 => 4.,
            60_000..=63_999 => -1.5,
            64_000..=119_999 => -5.,
            _ => 0.,
        };
        let out = play(&song, plan);
        assert_eq!(out[..48_000], song[..48_000]);
        assert_ne!(out[52_000..60_000], song[52_000..60_000]);
        assert_eq!(out[200_000..], song[200_000..]);
        // A cut would show up as a step far steeper than the tones themselves.
        let steepest = |x: &[[f32; 2]]| {
            x.windows(3)
                .map(|w| (w[0][0] - 2. * w[1][0] + w[2][0]).abs())
                .fold(0f32, f32::max)
        };
        let (was, is) = (steepest(&song), steepest(&out));
        assert!(is < was * 2.5, "{is} against {was}");
        // And no moment may drop out.
        for (i, part) in out.chunks(4800).enumerate() {
            let level = 10. * (power(part) / power(&song)).log10();
            assert!(level > -4., "{level} dB at {} ms", i * 100);
        }
    }

    #[test]
    fn drum_hits_keep_their_moment() {
        let mut song = vec![[0f32; 2]; 96_000];
        let hit = 50_000;
        for i in 0..6000 {
            let t = i as f32 / RATE as f32;
            let x = (t * 200. * std::f32::consts::TAU).sin() * (-t * 40.).exp() * 0.8;
            song[hit + i] = [x; 2];
        }
        let out = play(&song, |_| 4.);
        let before = power(&out[hit - 2400..hit - 240]);
        let after = power(&out[hit..hit + 960]);
        assert!(10. * (after / before.max(1e-12)).log10() > 18., "{before} {after}");
    }

    #[test]
    fn a_song_can_start_shifted_and_survive_a_seek() {
        let mut stage = Pitch::new(RATE, 1, 2);
        stage.set_target(3.);
        let mut buffer = [0f32; 960];
        for part in 0..3 {
            let hz = [440., 330., 550.][part];
            let song = tones(&[hz], 40_000);
            let mut out = Vec::new();
            let mut fed = 0;
            while out.len() < 30_000 {
                let want = stage.wants(480);
                // The queue fills slowly at first.
                let n = want.min(700).min(song.len() - fed);
                let input: Vec<f32> = song[fed..fed + n].iter().flat_map(|f| [f[0]; 2]).collect();
                stage.push(&input);
                fed += n;
                let got = stage.pull(&mut buffer, false);
                assert!(got > 0 || stage.waiting() < 8000);
                out.extend(buffer[..got * 2].chunks(2).map(|f| [f[0], f[1]]));
            }
            assert!(out.iter().all(|f| f[0] == f[1]));
            let got = frequency(&out[6000..30_000]);
            let want = hz * 2f64.powf(0.25);
            assert!((got / want - 1.).abs() < 0.002, "part {part}: {got}, want {want}");
            stage.reset();
        }
    }

    /// Fading to nothing must not get slow, and rates and channels may vary.
    #[test]
    fn keeps_up_with_every_format() {
        for (rate, channels, outputs) in [(44100, 2, 2), (48000, 1, 2), (48000, 6, 6), (96000, 2, 8), (8000, 2, 1)] {
            let mut stage = Pitch::new(rate, channels, outputs);
            stage.set_target(-4.);
            let mut n = 0u32;
            let mut played = 0;
            let mut buffer = vec![0f32; 512 * outputs];
            while played < rate as usize {
                let want = stage.wants(512);
                let input: Vec<f32> = (0..want)
                    .flat_map(|_| {
                        n += 1;
                        let level = (-(n as f32) / rate as f32 * 60.).exp();
                        vec![(n as f32 * 0.05).sin() * level; outputs]
                    })
                    .collect();
                stage.push(&input);
                played += stage.pull(&mut buffer, false);
                assert!(buffer.iter().all(|x| x.is_finite() && x.abs() < 2.));
            }
        }
    }
}
