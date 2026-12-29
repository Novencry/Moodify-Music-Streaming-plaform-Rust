//! Finds out how fast a song is, in beats per minute, by listening to a part
//! of it: where the sound sets in anew, and at which distance that repeats.
use crate::PacketDecoder;
use symphonia::core::dsp::{complex::Complex, fft::Fft};

/// Beats need no high notes, so the song is thinned out to about this rate.
const RATE: u32 = 11025;
const N: usize = 512;
const HOP: usize = 128;
/// How much of the song is listened to.
const LISTEN_SECS: u64 = 60;
const BANDS: usize = 20;
/// Slower and faster songs are counted in double or half beats.
const SLOWEST: f32 = 60.;
const FASTEST: f32 = 200.;

/// Beats per minute, or `None` for something without a beat, such as speech.
pub fn tempo(reader: &mut dyn PacketDecoder) -> Option<f32> {
    let rate = reader.pkt_rate().max(1);
    let channels = reader.pkt_channels().max(1);
    let length = reader.pkt_duration_ms() / 1000;
    let mut ready = true;
    if length > LISTEN_SECS + 20 {
        // Many songs begin without drums.
        let start = (length / 4).min(length - LISTEN_SECS);
        ready = reader.pkt_seek(start * rate as u64).ok()?;
    }
    let every = ((rate + RATE / 2) / RATE).max(1) as usize;
    let rate = rate as f32 / every as f32;
    let wanted = (LISTEN_SECS as f32 * rate) as usize;
    let mut sound = Vec::with_capacity(wanted);
    let (mut sum, mut count) = (0., 0);
    while ready && sound.len() < wanted {
        for frame in reader.pkt_samples().chunks_exact(channels) {
            sum += frame.iter().sum::<f32>();
            count += 1;
            if count == every {
                sound.push(sum / (every * channels) as f32);
                (sum, count) = (0., 0);
            }
        }
        // What was heard before an error is enough.
        ready = reader.pkt_advance().unwrap_or(false);
    }
    beat(&onsets(&sound, rate), rate / HOP as f32)
}

/// How much louder the sound gets at each moment, over all bands.
fn onsets(sound: &[f32], rate: f32) -> Vec<f32> {
    let fft = Fft::new(N);
    let window: Vec<f32> = (0..N)
        .map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / N as f32).cos())
        .collect();
    let top = (rate * 0.45).min(5000.);
    let edge = |b: usize| {
        let hz = 30. * (top / 30.).powf(b as f32 / BANDS as f32);
        ((hz * N as f32 / rate).round() as usize).clamp(1, N / 2)
    };
    let mut bins = vec![Complex::new(0., 0.); N];
    // The last two moments: a drum needs a little longer than one to set in.
    let mut before = [[f32::NAN; BANDS]; 2];
    let mut out = Vec::with_capacity(sound.len() / HOP);
    for part in sound.windows(N).step_by(HOP) {
        for ((bin, x), w) in bins.iter_mut().zip(part).zip(&window) {
            *bin = Complex::new(if x.is_finite() { x * w } else { 0. }, 0.)
        }
        fft.fft_inplace(&mut bins);
        let mut now = [0.; BANDS];
        for (b, level) in now.iter_mut().enumerate() {
            let from = edge(b);
            let to = edge(b + 1).max(from + 1);
            let power = bins[from..to]
                .iter()
                .map(|c| c.re * c.re + c.im * c.im)
                .sum::<f32>();
            // Noise far below the music doesn't count.
            *level = (power + 0.01).ln();
        }
        // The beat is in the low notes; hi-hats often play twice as fast.
        // NaN, before there is anything to compare with, becomes 0 here.
        let rise = |(b, (new, old)): (usize, (&f32, &f32))| {
            (new - old).max(0.) * if b < BANDS / 2 { 1.6 } else { 0.4 }
        };
        let pairs = now.iter().zip(&before[0]).enumerate();
        out.push(pairs.map(rise).sum::<f32>() / BANDS as f32);
        before = [before[1], now];
    }
    out
}

/// The tempo at which the onsets repeat. `rate` is how many there are a second.
fn beat(onsets: &[f32], rate: f32) -> Option<f32> {
    let slowest = (60. / SLOWEST * 4. * rate).ceil() as usize + 2;
    if onsets.len() < slowest * 2 {
        return None;
    }
    // Only what stands out from its surroundings of half a second each way.
    let reach = (rate * 0.5) as usize;
    let mut sums = Vec::with_capacity(onsets.len() + 1);
    sums.push(0f64);
    for x in onsets {
        sums.push(sums[sums.len() - 1] + *x as f64)
    }
    let mut peaks: Vec<f32> = (0..onsets.len())
        .map(|i| {
            let (from, to) = (i.saturating_sub(reach), (i + reach + 1).min(onsets.len()));
            let mean = (sums[to] - sums[from]) / (to - from) as f64;
            (onsets[i] - mean as f32).max(0.)
        })
        .collect();
    let mean = peaks.iter().sum::<f32>() / peaks.len() as f32;
    if mean < 0.004 {
        return None;
    }
    peaks.iter_mut().for_each(|x| *x -= mean);
    let alike = |lag: usize| {
        let n = peaks.len() - lag;
        peaks[..n].iter().zip(&peaks[lag..]).map(|(a, b)| a * b).sum::<f32>() / n as f32
    };
    let whole = alike(0);
    let alike: Vec<f32> = (0..slowest).map(|lag| alike(lag) / whole).collect();
    let at = |lag: f32| {
        let i = lag as usize;
        alike[i] + (alike[i + 1] - alike[i]) * lag.fract()
    };
    let steps = ((FASTEST - SLOWEST) * 2.) as usize;
    let (bpm, _, score) = (0..=steps)
        .map(|i| {
            let bpm = SLOWEST + i as f32 * 0.5;
            let lag = 60. / bpm * rate;
            // A beat comes again after one, two, three and four of them.
            let score = (1..=4).map(|k| at(lag * k as f32)).sum::<f32>() / 4.;
            // Half and double the tempo fit as well: take the one people
            // would tap along to.
            let off = (bpm / 120.).log2() / 0.9;
            (bpm, score * (-0.5 * off * off).exp(), score)
        })
        .max_by(|a, b| a.1.total_cmp(&b.1))?;
    (score > 0.06).then_some(bpm)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A song as samples, read in packets.
    struct Song {
        sound: Vec<f32>,
        rate: u32,
        at: usize,
        packet: Vec<f32>,
    }
    impl Song {
        fn new(rate: u32, seconds: usize, mut sample: impl FnMut(f32) -> f32) -> Self {
            let sound = (0..rate as usize * seconds)
                .map(|i| sample(i as f32 / rate as f32))
                .collect();
            let mut song = Self { sound, rate, at: 0, packet: Vec::new() };
            song.pkt_advance().unwrap();
            song
        }
    }
    impl PacketDecoder for Song {
        fn pkt_samples(&self) -> &[f32] {
            &self.packet
        }
        fn pkt_advance(&mut self) -> Result<bool, String> {
            let end = (self.at + 1000).min(self.sound.len());
            self.packet = self.sound[self.at..end].iter().flat_map(|x| [*x, *x]).collect();
            self.at = end;
            Ok(!self.packet.is_empty())
        }
        fn pkt_seek(&mut self, frame: u64) -> Result<bool, String> {
            self.at = (frame as usize).min(self.sound.len());
            self.pkt_advance()
        }
        fn pkt_rate(&self) -> u32 {
            self.rate
        }
        fn pkt_channels(&self) -> usize {
            2
        }
        fn pkt_duration_ms(&self) -> u64 {
            self.sound.len() as u64 * 1000 / self.rate as u64
        }
    }

    fn noise(seed: &mut u32) -> f32 {
        *seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        *seed as f32 / u32::MAX as f32 * 2. - 1.
    }

    /// Kick, snare and hi-hat over a chord and some noise.
    fn band(bpm: f32, rate: u32, seconds: usize) -> Song {
        let mut seed = 7;
        Song::new(rate, seconds, |t| {
            let beats = t * bpm / 60.;
            let since = beats.fract() * 60. / bpm;
            let kick = (since * 55. * std::f32::consts::TAU).sin() * (-since * 14.).exp();
            let n = noise(&mut seed);
            let snare = if beats as u32 % 2 == 1 { n * (-since * 22.).exp() } else { 0. };
            let half = (beats * 2.).fract() * 30. / bpm;
            let hat = n * (-half * 70.).exp();
            let chord = [220f32, 277., 330.]
                .map(|hz| (t * hz * std::f32::consts::TAU).sin())
                .iter()
                .sum::<f32>();
            0.5 * kick + 0.25 * snare + 0.08 * hat + 0.05 * chord + 0.01 * n
        })
    }

    #[test]
    fn hears_the_tempo_of_a_song() {
        std::thread::scope(|s| {
            for (bpm, rate) in [(72., 44100), (90., 48000), (100., 44100), (128., 44100), (150., 96000)] {
                s.spawn(move || {
                    let found = tempo(&mut band(bpm, rate, 40)).unwrap();
                    assert!((found - bpm).abs() <= 1.5, "{found} instead of {bpm}");
                });
            }
        });
        // Long enough to skip the beginning.
        let found = tempo(&mut band(110., 22050, 100)).unwrap();
        assert!((found - 110.).abs() <= 1.5, "{found}");
    }

    /// Set `MOODIFY_TEMPO_SONGS` to a folder of songs. Two parts of a song
    /// should give the same tempo.
    #[test]
    #[ignore = "measures real songs"]
    fn real_songs() {
        let dir = std::env::var_os("MOODIFY_TEMPO_SONGS").expect("a folder");
        let open = |path: &std::path::Path| {
            crate::StreamDecoder::file(path)
                .or_else(|_| crate::StreamDecoder::cached(std::fs::File::open(path).map_err(|e| e.to_string())?))
        };
        let files: Vec<_> = std::fs::read_dir(dir).unwrap().flatten().map(|f| f.path()).collect();
        let next = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    while let Some(path) =
                        files.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
                    {
                        let Ok(mut song) = open(path) else { continue };
                        let began = std::time::Instant::now();
                        let whole = tempo(&mut song);
                        let took = began.elapsed().as_millis();
                        let Ok(mut song) = open(path) else { continue };
                        // The first minute only.
                        song.duration_ms = 0;
                        println!("{whole:?} {:?} {took} ms", tempo(&mut song));
                    }
                });
            }
        });
    }

    #[test]
    fn hears_no_tempo_where_there_is_none() {
        assert_eq!(tempo(&mut Song::new(44100, 30, |_| 0.)), None);
        assert_eq!(tempo(&mut Song::new(44100, 30, |t| (t * 2764.6).sin() * 0.5)), None);
        let mut seed = 3;
        assert_eq!(tempo(&mut Song::new(44100, 30, |_| noise(&mut seed) * 0.3)), None);
        // Too short to tell.
        assert_eq!(tempo(&mut band(120., 44100, 3)), None);
    }
}
