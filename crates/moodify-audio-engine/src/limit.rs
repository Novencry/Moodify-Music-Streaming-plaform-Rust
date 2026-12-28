//! Look-ahead peak limiter at the very end of the output.
//!
//! The sound is held back by 5 ms, so the level is already down when a peak
//! arrives and no waveform is ever flattened. Sound that stays below full scale
//! passes through unchanged, sample for sample.

const LOOK: f32 = 0.005;
/// Keeps the level down between the peaks of a bass note, which would
/// otherwise be reshaped twice per cycle.
const HOLD: f32 = 0.012;
/// A single peak lets go quickly, so it doesn't make the song quieter.
const RELEASE: f32 = 0.040;
/// Steady loudness builds up a second reduction that lets go slowly, so the
/// level doesn't flutter.
const BUILD: f32 = 0.080;
const RELAX: f32 = 0.250;
/// A reduction this small changes nothing, but ever smaller numbers are slow
/// to work with.
const NOTHING: f32 = 1e-25;
/// Frames looked at together, see [`Limiter::block`].
const PART: usize = 64;

pub(crate) struct Limiter {
    channels: usize,
    look: usize,
    /// Frames seen so far.
    count: usize,
    /// `count` within the look-ahead.
    slot: usize,
    held: Vec<f32>,
    /// Lowest gain needed within the window: a queue of (frame, gain) with
    /// rising gains, in a ring.
    queue: Vec<(usize, f32)>,
    first: usize,
    len: usize,
    /// Speeds of the constants above, per frame.
    release: f32,
    build: f32,
    relax: f32,
    /// Current reductions, 0 to 1.
    peak: f32,
    steady: f32,
    /// The last `look` gains, their sum, and how many of them are exactly 1.
    recent: Vec<f32>,
    sum: f64,
    open: usize,
}

impl Limiter {
    pub(crate) fn new(rate: f32, channels: usize) -> Self {
        let look = ((rate * LOOK) as usize).max(1);
        let window = look + (rate * HOLD) as usize + 1;
        let speed = |seconds: f32| 1. - (-1. / (seconds * rate)).exp();
        Self {
            channels,
            look,
            count: 0,
            slot: 0,
            held: vec![0.; look * channels],
            queue: vec![(0, 1.); window + 1],
            first: 0,
            len: 0,
            release: speed(RELEASE),
            build: speed(BUILD),
            relax: speed(RELAX),
            peak: 0.,
            steady: 0.,
            recent: vec![1.; look],
            sum: look as f64,
            open: look,
        }
    }

    /// Frames between a sound going in and coming out.
    pub(crate) fn delay(&self) -> usize {
        self.look
    }

    /// Any number of frames, with the same result as [`Self::frame`] for each.
    pub(crate) fn block(&mut self, block: &mut [f32]) {
        for part in block.chunks_mut(PART * self.channels) {
            // Looking at all of them is quicker than stopping at the first.
            let loud = |x: &f32| u32::from(!(x.abs() <= 1.));
            if self.rests() && part.iter().map(loud).sum::<u32>() == 0 {
                self.hold(part);
            } else {
                part.chunks_exact_mut(self.channels).for_each(|f| self.frame(f));
            }
        }
    }

    /// Nothing was too loud for a while, so sound within full scale only waits.
    fn rests(&self) -> bool {
        self.open == self.look
            && self.peak == 0.
            && self.steady == 0.
            && self.len == 1
            && self.queue[self.first].1 == 1.
    }

    /// What [`Self::frame`] comes down to at rest: every frame changes places
    /// with the one that has waited long enough.
    fn hold(&mut self, part: &mut [f32]) {
        let frames = part.len() / self.channels;
        let mut rest = part;
        while !rest.is_empty() {
            let from = self.slot * self.channels;
            let n = rest.len().min(self.held.len() - from);
            let (now, later) = rest.split_at_mut(n);
            self.held[from..from + n].swap_with_slice(now);
            rest = later;
            self.slot += n / self.channels;
            if self.slot == self.look {
                self.slot = 0;
            }
        }
        self.count += frames;
        self.queue[self.first].0 = self.count - 1;
    }

    #[inline]
    pub(crate) fn frame(&mut self, frame: &mut [f32]) {
        let peak = frame.iter().fold(0f32, |p, x| p.max(x.abs()));
        let need = if peak > 1. { 1. / peak } else { 1. };
        // Dividing to stay within the ring would take most of the time here.
        let ring = self.queue.len();
        let place = |at: usize| if at < ring { at } else { at - ring };
        while self.len > 0 && self.queue[place(self.first + self.len - 1)].1 >= need {
            self.len -= 1;
        }
        self.queue[place(self.first + self.len)] = (self.count, need);
        self.len += 1;
        if self.count - self.queue[self.first].0 >= ring - 1 {
            self.first = place(self.first + 1);
            self.len -= 1;
        }
        let lowest = self.queue[self.first].1;
        let cut = 1. - lowest;
        self.peak = cut.max(self.peak + (cut - self.peak) * self.release);
        let speed = if cut > self.steady { self.build } else { self.relax };
        self.steady += (cut - self.steady) * speed;
        if self.peak < NOTHING {
            self.peak = 0.;
        }
        if self.steady < NOTHING {
            self.steady = 0.;
        }
        let cut = self.peak.max(self.steady);
        let now = if cut < 0.0002 { lowest } else { (1. - cut).min(lowest) };
        // Averaging over the look-ahead turns every drop into a ramp that
        // arrives exactly with its peak.
        let slot = self.slot;
        self.slot = if slot + 1 < self.look { slot + 1 } else { 0 };
        let old = std::mem::replace(&mut self.recent[slot], now);
        self.sum += now as f64 - old as f64;
        self.open = self.open + usize::from(now == 1.) - usize::from(old == 1.);
        self.count += 1;
        let held = &mut self.held[slot * self.channels..(slot + 1) * self.channels];
        if self.open == self.look {
            self.sum = self.look as f64;
            held.swap_with_slice(frame);
            return;
        }
        let gain = (self.sum / self.look as f64) as f32;
        for (h, x) in held.iter_mut().zip(frame) {
            let y = std::mem::replace(h, *x);
            *x = (y * gain).clamp(-1., 1.);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(limiter: &mut Limiter, x: impl Iterator<Item = f32>) -> Vec<f32> {
        x.map(|x| {
            let mut frame = [x, x * 0.5];
            limiter.frame(&mut frame);
            assert_eq!(frame[1], frame[0] * 0.5, "channels must share one gain");
            frame[0]
        })
        .collect()
    }

    #[test]
    fn quiet_sound_is_only_held_back() {
        let mut limiter = Limiter::new(48000., 2);
        let song: Vec<f32> = (0..5000).map(|i| (i as f32 * 0.37).sin()).collect();
        let out = run(&mut limiter, song.iter().copied());
        assert_eq!(&out[limiter.delay()..], &song[..song.len() - limiter.delay()]);
    }

    #[test]
    fn peaks_never_pass_full_scale_and_the_level_returns() {
        let mut limiter = Limiter::new(48000., 2);
        let mut noise = 1u32;
        let out = run(
            &mut limiter,
            (0..96000).map(|i| {
                noise = noise.wrapping_mul(1664525).wrapping_add(1013904223);
                let x = noise as f32 / u32::MAX as f32 * 2. - 1.;
                if i < 48000 { x * 5. } else { x * 0.5 }
            }),
        );
        assert!(out.iter().all(|x| x.abs() <= 1.));
        assert!(out[..48000].iter().any(|x| x.abs() > 0.95));
        let loudest = out[90000..].iter().fold(0f32, |a, x| a.max(x.abs()));
        assert!((0.49..=0.5).contains(&loudest), "{loudest}");
    }

    /// Boosted bass stays a clean tone instead of getting its tops cut off.
    #[test]
    fn loud_bass_is_not_distorted() {
        let rate = 48000.;
        for (hz, most) in [(50., -55.), (80., -55.), (32., -34.)] {
            let mut limiter = Limiter::new(rate, 2);
            let phase = |i: usize| i as f64 * hz * std::f64::consts::TAU / rate as f64;
            let out = run(&mut limiter, (0..144_000).map(|i| phase(i).sin() as f32 * 3.2));
            // Take out the best-fitting tone; what is left is distortion.
            let tail = &out[96_000..];
            let n = tail.len() as f64;
            let (mut s, mut c, mut all) = (0., 0., 0.);
            for (i, y) in tail.iter().enumerate() {
                s += *y as f64 * phase(i).sin() * 2. / n;
                c += *y as f64 * phase(i).cos() * 2. / n;
            }
            let mut rest = 0.;
            for (i, y) in tail.iter().enumerate() {
                rest += (*y as f64 - s * phase(i).sin() - c * phase(i).cos()).powi(2);
                all += (*y as f64).powi(2);
            }
            let db = 10. * (rest / all).log10();
            println!("{hz} Hz: distortion {db:.0} dB");
            assert!(db < most, "{hz} Hz: {db} dB");
        }
    }
}
