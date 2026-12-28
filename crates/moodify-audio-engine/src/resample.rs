//! Sample-rate conversion from a song to the output device.
//!
//! Most songs are 44.1 kHz and most devices run at 48 kHz, so nearly everything
//! passes through here. A windowed sinc keeps the treble that drawing straight
//! lines between samples loses, and the false tones that it adds.

/// Samples on each side of the new one, at a rate that does not go down.
const REACH: usize = 32;
/// Filter positions between two samples; values in between are interpolated.
const STEPS: usize = 512;
const BETA: f64 = 9.;
/// The usual rates only ever stop at a few positions, 160 from 44.1 to 48 kHz.
/// Up to this many, every filter is worked out just once.
const FEW: u64 = 700;

pub(crate) struct Resampler {
    /// Both rates, divided by what they have in common.
    from: u64,
    to: u64,
    channels: usize,
    outputs: usize,
    reach: usize,
    /// Filters at `STEPS` positions, if there are too many to have them all.
    table: Vec<f32>,
    /// The filter of every position in turn, or the one that was last needed.
    /// For stereo every weight is there twice, side by side.
    weights: Vec<f32>,
    buf: Vec<f32>,
    /// Next output position in `buf`, in frames times `to`.
    at: u64,
    /// Frames in `buf` before the padding, once the song has ended.
    end: Option<usize>,
}

fn common(a: u64, b: u64) -> u64 {
    if b == 0 { a } else { common(b, a % b) }
}

/// The filter for a frame that lies `rest / to` of the way between two others.
fn filter(table: &[f32], taps: usize, rest: u64, to: u64) -> impl Iterator<Item = f32> + '_ {
    let fine = rest as f64 / to as f64 * STEPS as f64;
    let (step, f) = (fine as usize, fine.fract() as f32);
    let (low, high) = table[step * taps..(step + 2) * taps].split_at(taps);
    low.iter().zip(high).map(move |(a, b)| a + (b - a) * f)
}

/// Adds up stereo sound under a filter whose weights are doubled, in eight
/// sums for each side. On its own, so that the compiler sees sixteen equal
/// lanes: with what follows it shuffles them around, at twice the cost.
#[inline(never)]
fn stereo_lanes(weights: &[f32], window: &[f32], out: &mut [f32; 16]) {
    let mut lanes = [0f32; 16];
    for (w, x) in weights.chunks_exact(16).zip(window.chunks_exact(16)) {
        for k in 0..16 {
            lanes[k] += w[k] * x[k];
        }
    }
    *out = lanes;
}

fn stereo(weights: &[f32], window: &[f32]) -> [f32; 2] {
    let mut lanes = [0f32; 16];
    stereo_lanes(weights, window, &mut lanes);
    let done = weights.len() / 16 * 16;
    for (w, x) in weights[done..].chunks_exact(2).zip(window[done..].chunks_exact(2)) {
        lanes[0] += w[0] * x[0];
        lanes[1] += w[1] * x[1];
    }
    let mut sum = [-0f32; 2];
    for pair in lanes.chunks_exact(2) {
        sum[0] += pair[0];
        sum[1] += pair[1];
    }
    sum
}

fn bessel(x: f64) -> f64 {
    let (mut sum, mut term, mut k) = (1., 1., 1.);
    while term > sum * 1e-12 {
        term *= (x / (2. * k)).powi(2);
        sum += term;
        k += 1.;
    }
    sum
}

impl Resampler {
    /// Song channels are spread over `outputs` in order, repeating.
    pub(crate) fn new(from: u32, to: u32, channels: usize, outputs: usize) -> Self {
        let (from, to) = (from.max(1) as u64, to.max(1) as u64);
        let unit = common(from, to);
        let (from, to) = (from / unit, to / unit);
        let channels = channels.max(1);
        let mut reach = 0;
        let mut table = Vec::new();
        if from != to {
            let scale = (to as f64 / from as f64).min(1.);
            reach = (REACH as f64 / scale).ceil() as usize;
            let cutoff = scale * 0.995;
            let full = bessel(BETA);
            table.reserve((STEPS + 1) * reach * 2);
            for step in 0..=STEPS {
                let start = table.len();
                for tap in 0..reach * 2 {
                    let x = tap as f64 - (reach - 1) as f64 - step as f64 / STEPS as f64;
                    let edge = (x / reach as f64).clamp(-1., 1.);
                    let window = bessel(BETA * (1. - edge * edge).sqrt()) / full;
                    let angle = std::f64::consts::PI * x * cutoff;
                    let sinc = if angle.abs() < 1e-9 { 1. } else { angle.sin() / angle };
                    table.push((sinc * window) as f32);
                }
                let sum: f32 = table[start..].iter().sum();
                table[start..].iter_mut().for_each(|w| *w /= sum);
            }
        }
        let mut weights = Vec::new();
        if from != to && to <= FEW {
            let copies = if channels == 2 { 2 } else { 1 };
            weights.reserve_exact(to as usize * reach * 2 * copies);
            for rest in 0..to {
                for w in filter(&table, reach * 2, rest, to) {
                    weights.extend(std::iter::repeat_n(w, copies));
                }
            }
            table = Vec::new();
        }
        let mut new = Self {
            from,
            to,
            channels,
            outputs: outputs.max(1),
            reach,
            table,
            weights,
            buf: Vec::new(),
            at: 0,
            end: None,
        };
        new.reset();
        new
    }

    /// Starts again with whatever is fed next.
    pub(crate) fn reset(&mut self) {
        let before = self.reach.saturating_sub(1);
        self.buf.clear();
        self.buf.resize(before * self.channels, 0.);
        self.at = before as u64 * self.to;
        self.end = None;
    }

    fn frames(&self) -> usize {
        self.buf.len() / self.channels
    }

    /// Whether the next output frame needs more of the song.
    pub(crate) fn hungry(&self) -> bool {
        self.end.is_none() && (self.at / self.to) as usize + self.reach >= self.frames()
    }

    pub(crate) fn feed(&mut self, samples: &[f32]) {
        self.buf.extend_from_slice(samples);
    }

    /// Nothing more will be fed.
    pub(crate) fn finish(&mut self) {
        if self.end.is_none() {
            self.end = Some(self.frames());
            self.buf.resize(self.buf.len() + self.reach * self.channels, 0.);
        }
    }

    /// Whether [`Self::finish`] was called.
    pub(crate) fn is_ending(&self) -> bool {
        self.end.is_some()
    }

    /// Output frames that what was fed so far still makes. The one after them
    /// is the first at or after the next frame to be fed.
    pub(crate) fn ahead(&self) -> usize {
        (self.frames() as u64 * self.to).saturating_sub(self.at).div_ceil(self.from) as usize
    }

    pub(crate) fn is_done(&self) -> bool {
        self.end.is_some_and(|end| (self.at / self.to) as usize >= end)
    }

    /// Appends interleaved output until `out` holds `space` samples or the
    /// song so far is used up.
    pub(crate) fn render(&mut self, out: &mut Vec<f32>, space: usize) {
        let frames = self.frames();
        let last = self.end.unwrap_or(frames.saturating_sub(self.reach));
        let ready = (last as u64 * self.to).saturating_sub(self.at).div_ceil(self.from) as usize;
        let count = ready.min(space.saturating_sub(out.len()) / self.outputs);
        if self.reach == 0 {
            let first = self.at as usize;
            let song = &self.buf[first * self.channels..(first + count) * self.channels];
            if self.channels == self.outputs {
                out.extend_from_slice(song);
            } else {
                for frame in song.chunks_exact(self.channels) {
                    out.extend(frame.iter().cycle().take(self.outputs));
                }
            }
        } else if self.channels == 2 {
            self.filtered::<true>(out, count);
        } else {
            self.filtered::<false>(out, count);
        }
        self.at += count as u64 * self.from;
        // Forget what no later frame can reach.
        // Forget what no later frame can reach.
        let used = ((self.at / self.to) as usize)
            .saturating_sub(self.reach.saturating_sub(1))
            .min(frames);
        self.buf.drain(..used * self.channels);
        self.at -= used as u64 * self.to;
        if let Some(end) = &mut self.end {
            *end = end.saturating_sub(used);
        }
    }

    /// Appends the next `count` frames at another rate than the song's.
    fn filtered<const STEREO: bool>(&mut self, out: &mut Vec<f32>, count: usize) {
        let start = out.len();
        out.resize(start + count * self.outputs, 0.);
        let channels = if STEREO { 2 } else { self.channels };
        let taps = self.reach * 2;
        let size = if STEREO { taps * 2 } else { taps };
        let (mut i, mut rest) = ((self.at / self.to) as usize, self.at % self.to);
        let (whole, part) = ((self.from / self.to) as usize, self.from % self.to);
        let mut sums = vec![0f32; if STEREO { 0 } else { channels }];
        for frame in out[start..].chunks_exact_mut(self.outputs) {
            let weights = if self.table.is_empty() {
                &self.weights[rest as usize * size..][..size]
            } else {
                self.weights.clear();
                for w in filter(&self.table, taps, rest, self.to) {
                    self.weights.extend(std::iter::repeat_n(w, size / taps));
                }
                &self.weights[..]
            };
            let window = &self.buf[(i + 1 - self.reach) * channels..][..taps * channels];
            if STEREO {
                let pair = stereo(weights, window);
                frame.iter_mut().enumerate().for_each(|(c, x)| *x = pair[c % 2]);
            } else {
                sums.fill(-0.);
                for (w, x) in weights.iter().zip(window.chunks_exact(channels)) {
                    sums.iter_mut().zip(x).for_each(|(sum, x)| *sum += w * x);
                }
                frame.iter_mut().zip(sums.iter().cycle()).for_each(|(x, y)| *x = *y);
            }
            i += whole;
            rest += part;
            if rest >= self.to {
                rest -= self.to;
                i += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Converts a song fed in uneven pieces and rendered into small chunks.
    fn convert(song: &[f32], from: u32, to: u32, channels: usize, outputs: usize) -> Vec<f32> {
        let mut r = Resampler::new(from, to, channels, outputs);
        let mut out = Vec::new();
        let mut pieces = song.chunks(channels * 577);
        while !r.is_done() {
            if r.hungry() {
                match pieces.next() {
                    Some(p) => r.feed(p),
                    None => r.finish(),
                }
            }
            let mut chunk = Vec::new();
            r.render(&mut chunk, 700 * outputs);
            out.extend(chunk);
        }
        out
    }

    /// Every frame on its own, exactly as the filter is defined.
    fn plain(song: &[f32], from: u32, to: u32, channels: usize, outputs: usize) -> Vec<f32> {
        let (from, to) = (from as u64, to as u64);
        let scale = (to as f64 / from as f64).min(1.);
        let reach = (REACH as f64 / scale).ceil() as usize;
        let mut table = Vec::new();
        for step in 0..=STEPS {
            let mut taps: Vec<f32> = (0..reach * 2)
                .map(|tap| {
                    let x = tap as f64 - (reach - 1) as f64 - step as f64 / STEPS as f64;
                    let edge = (x / reach as f64).clamp(-1., 1.);
                    let window = bessel(BETA * (1. - edge * edge).sqrt()) / bessel(BETA);
                    let angle = std::f64::consts::PI * x * scale * 0.995;
                    let angle = if scale == 1. { std::f64::consts::PI * x * 0.995 } else { angle };
                    let sinc = if angle.abs() < 1e-9 { 1. } else { angle.sin() / angle };
                    (sinc * window) as f32
                })
                .collect();
            let sum: f32 = taps.iter().sum();
            taps.iter_mut().for_each(|w| *w /= sum);
            table.push(taps);
        }
        let mut padded = vec![0.; (reach - 1) * channels];
        padded.extend_from_slice(song);
        padded.resize(padded.len() + reach * channels, 0.);
        let frames = (song.len() / channels) as u64;
        (0..(frames * to).div_ceil(from))
            .flat_map(|n| {
                let (i, rest) = ((n * from / to) as usize, n * from % to);
                let fine = rest as f64 / to as f64 * STEPS as f64;
                let (step, f) = (fine as usize, fine.fract() as f32);
                let weights: Vec<f32> =
                    table[step].iter().zip(&table[step + 1]).map(|(a, b)| a + (b - a) * f).collect();
                let window = &padded[i * channels..(i + reach * 2) * channels];
                let sums: Vec<f32> = (0..channels)
                    .map(|c| {
                        let products = weights.iter().zip(window[c..].iter().step_by(channels));
                        let products: Vec<f32> = products.map(|(w, x)| w * x).collect();
                        if channels != 2 {
                            return products.iter().sum();
                        }
                        // Stereo is added up in eight parts.
                        let mut parts = [0f32; 8];
                        let done = products.len() / 8 * 8;
                        products[..done].iter().enumerate().for_each(|(k, p)| parts[k % 8] += p);
                        products[done..].iter().for_each(|p| parts[0] += p);
                        parts.iter().sum()
                    })
                    .collect();
                (0..outputs).map(move |c| sums[c % channels])
            })
            .collect()
    }

    #[test]
    fn every_sample_is_exactly_what_the_filter_defines() {
        let mut noise = 7u32;
        let song: Vec<f32> = (0..13_860)
            .map(|_| {
                noise = noise.wrapping_mul(1664525).wrapping_add(1013904223);
                noise as f32 / u32::MAX as f32 * 2.4 - 1.2
            })
            .collect();
        for (from, to) in [
            (44_100, 48_000),
            (48_000, 44_100),
            (96_000, 48_000),
            (22_050, 48_000),
            (44_100, 192_000),
            (32_000, 44_100),
            (11_025, 48_000),
            // Too many positions to have a filter ready for each.
            (44_100, 47_999),
        ] {
            for (channels, outputs) in [(2, 2), (1, 2), (2, 6), (6, 6), (3, 3), (1, 1)] {
                let song = &song[..if to == 192_000 { 2_520 } else { 13_860 }];
                let (is, want) = (
                    convert(song, from, to, channels, outputs),
                    plain(song, from, to, channels, outputs),
                );
                let what = format!("{from} to {to}, {channels} channels on {outputs}");
                assert_eq!(is.len(), want.len(), "{what}");
                let differ = is.iter().zip(&want).position(|(a, b)| a.to_bits() != b.to_bits());
                assert_eq!(differ, None, "{what}");
            }
        }
    }

    #[test]
    fn same_rate_is_an_exact_copy() {
        let song: Vec<f32> = (0..9000).map(|i| (i as f32 * 0.7).sin()).collect();
        assert_eq!(convert(&song, 48000, 48000, 2, 2), song);
        let mono = convert(&song, 48000, 48000, 1, 2);
        assert_eq!(mono.len(), 18000);
        assert!(mono.chunks(2).zip(&song).all(|(f, s)| f[0] == *s && f[1] == *s));
    }

    /// `ahead` counts the output frames up to the next one to be fed.
    #[test]
    fn ahead_finds_the_frame_where_the_next_song_begins() {
        for (from, to) in [(44_100, 48_000), (48_000, 48_000), (96_000, 48_000), (48_000, 44_100)] {
            let mut r = Resampler::new(from, to, 1, 1);
            let mut out = Vec::new();
            let mut fed = 0u64;
            for size in [1000usize, 37, 1152, 64, 4096] {
                r.feed(&vec![0.; size]);
                fed += size as u64;
                r.render(&mut out, usize::MAX);
                let first = (fed * to as u64).div_ceil(from as u64);
                assert_eq!(out.len() as u64 + r.ahead() as u64, first, "{from} to {to}");
            }
        }
    }

    #[test]
    fn length_and_timing_are_kept() {
        for (from, to) in [(44100, 48000), (48000, 44100), (96000, 48000), (22050, 48000), (44100, 192000)] {
            let mut song = vec![0f32; from as usize];
            song[from as usize / 2] = 1.;
            let out = convert(&song, from, to, 1, 1);
            assert_eq!(out.len(), to as usize, "{from} to {to}");
            let peak = (0..out.len()).max_by(|a, b| out[*a].total_cmp(&out[*b])).unwrap();
            assert!(peak.abs_diff(to as usize / 2) <= 2, "{from} to {to}: {peak}");
        }
    }

    /// Level and purity of a tone, including the treble.
    #[test]
    fn tones_stay_clean_up_to_the_top() {
        for (from, to, hz) in [
            (44100u32, 48000u32, 1000f64),
            (44100, 48000, 15000.),
            (44100, 48000, 19000.),
            (48000, 44100, 18000.),
            (96000, 48000, 18000.),
        ] {
            let tau = std::f64::consts::TAU;
            let song: Vec<f32> = (0..from as usize / 2)
                .map(|i| (i as f64 * hz * tau / from as f64).sin() as f32 * 0.5)
                .collect();
            let out = convert(&song, from, to, 1, 1);
            let (mut rest, mut all) = (0f64, 0f64);
            for (i, y) in out.iter().enumerate().take(out.len() - 400).skip(400) {
                let want = (i as f64 * hz * tau / to as f64).sin() * 0.5;
                rest += (*y as f64 - want).powi(2);
                all += want * want;
            }
            let db = 10. * (rest / all).log10();
            assert!(db < -75., "{hz} Hz, {from} to {to}: {db:.0} dB");
        }
        // A tone the new rate can't hold must vanish, not fold down.
        let high: Vec<f32> = (0..48000).map(|i| (i as f64 * 1.9635).sin() as f32).collect();
        let out = convert(&high, 96000, 48000, 1, 1);
        let loudest = out[400..out.len() - 400].iter().fold(0f32, |a, x| a.max(x.abs()));
        assert!(loudest < 2e-4, "{loudest}");
    }
}
