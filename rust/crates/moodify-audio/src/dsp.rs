//! In-process DSP: 10-band peaking EQ, gain/preamp smoothing and
//! crossfade fades. Port of `src/player/DspEngine.cpp` (`PeakingBiquad`,
//! `DspMix`, `makeDspMix`) and the per-chunk processing in `DspEngine::pump`.

pub const SAMPLE_RATE: u32 = 48_000;
pub const CHANNELS: usize = 2;
pub const BAND_FREQS: [f64; 10] = [
    31.0, 62.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0,
];
pub const BAND_COUNT: usize = 10;

#[derive(Clone, Copy, Debug)]
pub struct PeakingBiquad {
    pub b0: f64,
    pub b1: f64,
    pub b2: f64,
    pub a1: f64,
    pub a2: f64,
    z1_l: f64,
    z2_l: f64,
    z1_r: f64,
    z2_r: f64,
}

impl Default for PeakingBiquad {
    fn default() -> Self {
        PeakingBiquad {
            b0: 1.0,
            b1: 0.0,
            b2: 0.0,
            a1: 0.0,
            a2: 0.0,
            z1_l: 0.0,
            z2_l: 0.0,
            z1_r: 0.0,
            z2_r: 0.0,
        }
    }
}

impl PeakingBiquad {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn configure_peaking(&mut self, freq: f64, sample_rate: f64, q: f64, gain_db: f64) {
        if gain_db.abs() < 0.05 {
            self.b0 = 1.0;
            self.b1 = 0.0;
            self.b2 = 0.0;
            self.a1 = 0.0;
            self.a2 = 0.0;
            return;
        }
        let a = 10f64.powf(gain_db / 40.0);
        let w0 = 2.0 * std::f64::consts::PI * freq / sample_rate;
        let cos_w = w0.cos();
        let alpha = w0.sin() / (2.0 * q);
        let a0 = 1.0 + alpha / a;
        self.b0 = (1.0 + alpha * a) / a0;
        self.b1 = (-2.0 * cos_w) / a0;
        self.b2 = (1.0 - alpha * a) / a0;
        self.a1 = (-2.0 * cos_w) / a0;
        self.a2 = (1.0 - alpha / a) / a0;
    }

    pub fn copy_coefficients(&mut self, other: &PeakingBiquad) {
        self.b0 = other.b0;
        self.b1 = other.b1;
        self.b2 = other.b2;
        self.a1 = other.a1;
        self.a2 = other.a2;
    }

    pub fn reset_state(&mut self) {
        self.z1_l = 0.0;
        self.z2_l = 0.0;
        self.z1_r = 0.0;
        self.z2_r = 0.0;
    }

    #[inline]
    pub fn process_left(&mut self, x: f64) -> f64 {
        let y = self.b0 * x + self.z1_l;
        self.z1_l = self.b1 * x - self.a1 * y + self.z2_l;
        self.z2_l = self.b2 * x - self.a2 * y;
        y
    }

    #[inline]
    pub fn process_right(&mut self, x: f64) -> f64 {
        let y = self.b0 * x + self.z1_r;
        self.z1_r = self.b1 * x - self.a1 * y + self.z2_r;
        self.z2_r = self.b2 * x - self.a2 * y;
        y
    }
}

#[derive(Clone, Copy, Debug)]
pub struct DspMix {
    pub gain: f32,
    pub preamp_gain: f64,
    pub apply_eq: bool,
    pub crossfade: bool,
    pub crossfade_ms: i64,
    pub eq: [PeakingBiquad; BAND_COUNT],
}

impl Default for DspMix {
    fn default() -> Self {
        DspMix {
            gain: 0.4,
            preamp_gain: 1.0,
            apply_eq: true,
            crossfade: false,
            crossfade_ms: 3000,
            eq: [PeakingBiquad::new(); BAND_COUNT],
        }
    }
}

/// Builds the per-chunk mix from player state. The EQ power toggle and the
/// system-EQ bypass both gate `apply_eq` (and neutralise the preamp): a mix
/// built for a disabled EQ must leave the signal untouched even when the
/// pipeline runs for loudnorm/pitch/spatial reasons (Player_dsp.cpp).
#[allow(clippy::too_many_arguments)] // mirrors the C++ makeDspMix signature
pub fn make_dsp_mix(
    eq_enabled: bool,
    system_eq: bool,
    bit_perfect: bool,
    preamp_db: f64,
    gains_db: &[f64; BAND_COUNT],
    volume_percent: f32,
    crossfade: bool,
    crossfade_ms: i64,
) -> DspMix {
    let mut mix = DspMix {
        gain: if bit_perfect {
            1.0
        } else {
            volume_percent / 100.0
        },
        apply_eq: !system_eq && eq_enabled,
        preamp_gain: if system_eq || !eq_enabled {
            1.0
        } else {
            10f64.powf(preamp_db / 20.0)
        },
        crossfade,
        crossfade_ms,
        ..Default::default()
    };
    for (i, band) in mix.eq.iter_mut().enumerate() {
        band.configure_peaking(BAND_FREQS[i], SAMPLE_RATE as f64, 1.41, gains_db[i]);
    }
    mix
}

/// Stateful per-chunk processor (lives in the cpal callback).
pub struct DspProcessor {
    eq: [PeakingBiquad; BAND_COUNT],
    gain: f32,
    frames: u64,
    fade_in: bool,
    base_ms: i64,
    duration_ms: i64,
}

impl DspProcessor {
    pub fn new(fade_in: bool, base_ms: i64, duration_ms: i64) -> Self {
        DspProcessor {
            eq: [PeakingBiquad::new(); BAND_COUNT],
            gain: 0.4,
            frames: 0,
            fade_in,
            base_ms,
            duration_ms,
        }
    }

    pub fn reset_bands(&mut self) {
        for band in self.eq.iter_mut() {
            band.reset_state();
        }
        self.frames = 0;
        self.gain = 0.4;
    }

    /// Pulls a pending mix (coeffs copied band-by-band, like `pullMix`).
    pub fn apply_mix(&mut self, mix: &DspMix) {
        for (dst, src) in self.eq.iter_mut().zip(mix.eq.iter()) {
            dst.copy_coefficients(src);
        }
    }

    pub fn frames(&self) -> u64 {
        self.frames
    }

    /// Processes interleaved stereo f32 in place, exactly like
    /// `DspEngine::pump`: smoothed gain, crossfade fades, EQ, clamp.
    pub fn process(&mut self, samples: &mut [f32], mix: &DspMix) {
        let frames = samples.len() / CHANNELS;
        if frames == 0 {
            return;
        }
        self.gain += (mix.gain - self.gain) * 0.5;
        let mut gain = mix.preamp_gain * self.gain as f64;
        if mix.crossfade && mix.crossfade_ms > 0 {
            let mut fade = 1.0f64;
            let played_ms = (self.frames * 1000) / SAMPLE_RATE as u64;
            if self.fade_in && (played_ms as i64) < mix.crossfade_ms {
                fade = fade.min(played_ms as f64 / mix.crossfade_ms as f64);
            }
            if self.duration_ms > mix.crossfade_ms {
                let remain_ms = self.duration_ms - (self.base_ms + played_ms as i64);
                if remain_ms >= 0 && remain_ms < mix.crossfade_ms {
                    fade = fade.min(remain_ms as f64 / mix.crossfade_ms as f64);
                }
            }
            gain *= fade;
        }
        for f in 0..frames {
            let mut l = samples[f * 2] as f64 * gain;
            let mut r = samples[f * 2 + 1] as f64 * gain;
            if mix.apply_eq {
                for band in self.eq.iter_mut() {
                    l = band.process_left(l);
                    r = band.process_right(r);
                }
            }
            samples[f * 2] = (l as f32).clamp(-1.0, 1.0);
            samples[f * 2 + 1] = (r as f32).clamp(-1.0, 1.0);
        }
        self.frames += frames as u64;
    }
}
