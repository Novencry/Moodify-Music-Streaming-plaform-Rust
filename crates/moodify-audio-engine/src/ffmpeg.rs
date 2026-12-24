//! ffmpeg subprocess decoder for the grafted Moodify loudnorm/pitch
//! features.
//!
//! Moodify's in-process Symphonia path (`StreamDecoder`) cannot do
//! loudness normalization or pitch shifting, so when those are enabled
//! the player engine decodes through ffmpeg instead — Moodify's exact
//! approach (`Player_dsp.cpp` / `build_ffmpeg_args`): spawn ffmpeg,
//! filter graph on `-af`, raw `f32le` stereo 48 kHz PCM on `pipe:1`.
//! The PCM then flows through the *same* producer thread, resampler,
//! 250 ms queue and `EqRuntime` callback as a Symphonia stream, so the
//! EQ/effects/limiter behavior is identical; only the decode source
//! differs. Seeking respawns ffmpeg with input `-ss` (cheap and
//! accurate enough for audio) instead of packet seeking.

use crate::local::PacketDecoder;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::OnceLock;

/// ffmpeg always outputs this rate/channels (producer resamples onward).
pub const FFMPEG_RATE: u32 = 48_000;
pub const FFMPEG_CHANNELS: usize = 2;

static FFMPEG: OnceLock<Option<PathBuf>> = OnceLock::new();

/// Locates ffmpeg: `$FFMPEG_PATH` / `$MOODIFY_FFMPEG`, then next to
/// the running exe (bundled copy in release packages), then `ffmpeg`
/// (`.exe` on Windows) on `PATH`.
pub fn find_ffmpeg() -> Option<PathBuf> {
    FFMPEG
        .get_or_init(|| {
            for var in ["FFMPEG_PATH", "MOODIFY_FFMPEG"] {
                if let Ok(p) = std::env::var(var) {
                    let p = PathBuf::from(p);
                    if p.is_file() {
                        return Some(p);
                    }
                }
            }
            let exe = if cfg!(windows) {
                "ffmpeg.exe"
            } else {
                "ffmpeg"
            };
            if let Ok(exe_path) = std::env::current_exe() {
                let Some(dir) = exe_path.parent() else {
                    // fall through to PATH search below
                    return std::env::var_os("PATH").and_then(|path| {
                        std::env::split_paths(&path)
                            .map(|d| d.join(exe))
                            .find(|p| p.is_file())
                    });
                };
                for candidate in [dir.join(exe), dir.join("tools").join(exe)] {
                    if candidate.is_file() {
                        return Some(candidate);
                    }
                }
            }
            let path = std::env::var_os("PATH")?;
            std::env::split_paths(&path)
                .map(|d| d.join(exe))
                .find(|p| p.is_file())
        })
        .clone()
}

/// ffmpeg argv mirroring Moodify's `build_ffmpeg_args` (itself a port of
/// `Player_dsp.cpp:105-126`), parameterised by our fixed output rate.
pub fn build_ffmpeg_args(
    input: &str,
    start_ms: u64,
    loudnorm_target: Option<f32>,
    pitch_semitones: f32,
) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "-nostdin".into(),
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
    ];
    if start_ms > 0 {
        args.push("-ss".into());
        args.push(format!("{:.3}", start_ms as f64 / 1000.0));
    }
    args.push("-i".into());
    args.push(input.to_string());
    args.push("-vn".into());
    let mut filters: Vec<String> = Vec::new();
    if pitch_semitones != 0. {
        let factor = (2f64).powf(pitch_semitones as f64 / 12.0);
        filters.push(format!(
            "asetrate={:.6},aresample={},atempo={:.6}",
            FFMPEG_RATE as f64 * factor,
            FFMPEG_RATE,
            1.0 / factor
        ));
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
    args.push(FFMPEG_CHANNELS.to_string());
    args.push("-ar".into());
    args.push(FFMPEG_RATE.to_string());
    args.push("pipe:1".into());
    args
}

pub struct FfmpegDecoder {
    child: Child,
    stdout: ChildStdout,
    buf: Vec<f32>,
    /// ffmpeg `-i` argument verbatim: a file path or a stream URL.
    input: String,
    loudnorm_target: Option<f32>,
    pitch_semitones: f32,
    duration_ms: u64,
}

impl FfmpegDecoder {
    fn spawn(
        input: &str,
        start_ms: u64,
        loudnorm_target: Option<f32>,
        pitch_semitones: f32,
    ) -> Result<(Child, ChildStdout), String> {
        let exe =
            find_ffmpeg().ok_or("ffmpeg not found (set FFMPEG_PATH or install ffmpeg)")?;
        let args = build_ffmpeg_args(input, start_ms, loudnorm_target, pitch_semitones);
        let mut cmd = Command::new(exe);
        cmd.args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        // GUI build: never flash a console window for the subprocess.
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let mut child = cmd.spawn().map_err(|e| format!("spawn ffmpeg: {e}"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "ffmpeg stdout unavailable".to_string())?;
        Ok((child, stdout))
    }

    fn open(
        input: String,
        duration_ms: u64,
        loudnorm_target: Option<f32>,
        pitch_semitones: f32,
    ) -> Result<Self, String> {
        let (child, stdout) = Self::spawn(&input, 0, loudnorm_target, pitch_semitones)?;
        let mut dec = Self {
            child,
            stdout,
            buf: Vec::new(),
            input,
            loudnorm_target,
            pitch_semitones,
            duration_ms,
        };
        if !dec.fill() {
            return Err(format!("ffmpeg produced no audio for {}", dec.input));
        }
        Ok(dec)
    }

    /// Opens a local file and decodes the first chunk synchronously,
    /// matching `StreamDecoder`'s "first packet ready" contract.
    pub fn file(
        path: &Path,
        duration_ms: u64,
        loudnorm_target: Option<f32>,
        pitch_semitones: f32,
    ) -> Result<Self, String> {
        Self::open(
            path.to_string_lossy().into_owned(),
            duration_ms,
            loudnorm_target,
            pitch_semitones,
        )
    }

    /// Opens a stream URL (e.g. a Radio Browser station). ffmpeg
    /// follows redirects and protocols itself; loudnorm/pitch filters
    /// apply the same as for files. Duration is the caller's (0 for
    /// live radio — the stream simply never finishes on its own).
    pub fn url(
        url: &str,
        duration_ms: u64,
        loudnorm_target: Option<f32>,
        pitch_semitones: f32,
    ) -> Result<Self, String> {
        Self::open(
            url.to_string(),
            duration_ms,
            loudnorm_target,
            pitch_semitones,
        )
    }

    fn fill(&mut self) -> bool {
        let mut bytes = [0u8; 64 * 1024];
        match self.stdout.read(&mut bytes) {
            Ok(0) | Err(_) => false,
            Ok(n) => {
                self.buf.clear();
                self.buf.extend(
                    bytes[..n]
                        .chunks_exact(4)
                        .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])),
                );
                !self.buf.is_empty()
            }
        }
    }

    fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for FfmpegDecoder {
    fn drop(&mut self) {
        self.kill();
    }
}

impl PacketDecoder for FfmpegDecoder {
    fn pkt_samples(&self) -> &[f32] {
        &self.buf
    }
    fn pkt_advance(&mut self) -> Result<bool, String> {
        Ok(self.fill())
    }
    fn pkt_seek(&mut self, target_source_frames: u64) -> Result<bool, String> {
        let start_ms = target_source_frames * 1000 / FFMPEG_RATE as u64;
        self.kill();
        let (child, stdout) = Self::spawn(
            &self.input.clone(),
            start_ms,
            self.loudnorm_target,
            self.pitch_semitones,
        )?;
        self.child = child;
        self.stdout = stdout;
        self.buf.clear();
        Ok(self.fill())
    }
    fn pkt_rate(&self) -> u32 {
        FFMPEG_RATE
    }
    fn pkt_channels(&self) -> usize {
        FFMPEG_CHANNELS
    }
    fn pkt_duration_ms(&self) -> u64 {
        self.duration_ms
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn args_mirror_moodify_filters() {
        let args = build_ffmpeg_args("in.m4a", 0, Some(-14.), 12.);
        let joined = args.join(" ");
        // Pitch: asetrate double + atempo half (duration preserved).
        assert!(joined.contains("asetrate=96000.000000"), "{joined}");
        assert!(joined.contains("atempo=0.500000"), "{joined}");
        assert!(joined.contains("loudnorm=I=-14.0:TP=-1.5:LRA=11"), "{joined}");
        assert!(joined.contains("-f f32le"), "{joined}");
        assert!(joined.contains("pipe:1"), "{joined}");
    }

    #[test]
    fn args_omit_filter_plugin_when_disabled() {
        let args = build_ffmpeg_args("in.m4a", 1500, None, 0.);
        assert!(!args.iter().any(|a| a == "-af"), "{args:?}");
        // Seeks go before -i (fast input seek), like Moodify.
        let ss = args.iter().position(|a| a == "-ss").unwrap();
        let input = args.iter().position(|a| a == "-i").unwrap();
        assert!(ss < input);
        assert_eq!(args[ss + 1], "1.500");
    }

    #[test]
    fn find_ffmpeg_does_not_panic() {
        let _ = find_ffmpeg();
    }

    /// End-to-end decode through the real ffmpeg binary when one is
    /// available ($FFMPEG_PATH/$MOODIFY_FFMPEG/PATH); skipped otherwise.
    #[test]
    fn decodes_wav_through_ffmpeg_with_filters_and_seek() {
        if find_ffmpeg().is_none() {
            eprintln!("skipping: ffmpeg not found");
            return;
        }
        // 0.5 s of 440 Hz sine as PCM16 WAV, written by hand.
        let path = std::env::temp_dir()
            .join(format!("moodify-ffmpeg-test-{}.wav", std::process::id()));
        let rate = 44_100u32;
        let frames = (rate / 2) as usize;
        let mut data: Vec<u8> = Vec::new();
        for i in 0..frames {
            let s = ((i as f64 * 440. * 2. * std::f64::consts::PI / rate as f64).sin() * 8000.)
                as i16;
            data.extend_from_slice(&s.to_le_bytes());
        }
        let mut wav: Vec<u8> = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&((36 + data.len()) as u32).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&rate.to_le_bytes());
        wav.extend_from_slice(&(rate * 2).to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&(data.len() as u32).to_le_bytes());
        wav.extend_from_slice(&data);
        std::fs::write(&path, &wav).unwrap();

        let mut dec = FfmpegDecoder::file(&path, 500, Some(-14.), 2.)
            .expect("ffmpeg decode with loudnorm+pitch");
        assert_eq!(dec.pkt_rate(), 48_000);
        assert_eq!(dec.pkt_channels(), 2);
        let mut total = dec.pkt_samples().len();
        assert!(total > 0);
        while dec.pkt_advance().unwrap() {
            total += dec.pkt_samples().len();
        }
        assert!(total > 0);
        // Seek respawns ffmpeg at the offset and yields audio again.
        assert!(dec.pkt_seek(0).unwrap());
        assert!(dec.pkt_samples().len() > 0);
        drop(dec);
        let _ = std::fs::remove_file(&path);
    }
}
