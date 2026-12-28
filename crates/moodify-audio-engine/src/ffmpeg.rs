//! ffmpeg subprocess decoder for loudness normalization and for live radio.
//!
//! The in-process Symphonia path (`StreamDecoder`) cannot do loudness
//! normalization or open stream URLs, so the player engine decodes through
//! ffmpeg for those (Moodify's approach, `Player_dsp.cpp`): spawn ffmpeg,
//! filter graph on `-af`, raw `f32le` stereo 48 kHz PCM on `pipe:1`. The PCM
//! then flows through the *same* producer thread, resampler, queue, pitch and
//! `EqRuntime` callback as a Symphonia stream; only the decode source differs.
//! Seeking respawns ffmpeg with input `-ss` (cheap and accurate enough for
//! audio) instead of packet seeking.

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

/// ffmpeg `-i` argument for a file. Spotify puts a page of its own in front of
/// the Vorbis stream, and ffmpeg gives up there with "End of file", so point it
/// at the stream itself.
fn input_for(path: &Path) -> String {
    let name = path.to_string_lossy();
    let mut head = Vec::new();
    let start = std::fs::File::open(path)
        .and_then(|f| f.take(64 * 1024).read_to_end(&mut head))
        .ok()
        .and_then(|_| crate::ogg::vorbis_start(&head).ok())
        .unwrap_or(0);
    if start == 0 {
        name.into_owned()
    } else {
        format!("subfile,,start,{start},end,0,,:{name}")
    }
}

/// ffmpeg argv mirroring Moodify's `build_ffmpeg_args` (itself a port of
/// `Player_dsp.cpp:105-126`), parameterised by our fixed output rate.
pub fn build_ffmpeg_args(input: &str, start_ms: u64, loudnorm_target: Option<f32>) -> Vec<String> {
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
    if let Some(target) = loudnorm_target {
        args.push("-af".into());
        args.push(format!("loudnorm=I={target:.1}:TP=-1.5:LRA=11"));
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
    /// Bytes of a frame that was split between two pipe reads.
    partial: Vec<u8>,
    /// ffmpeg `-i` argument verbatim: a file path or a stream URL.
    input: String,
    loudnorm_target: Option<f32>,
    duration_ms: u64,
}

impl FfmpegDecoder {
    fn spawn(
        input: &str,
        start_ms: u64,
        loudnorm_target: Option<f32>,
    ) -> Result<(Child, ChildStdout), String> {
        let exe =
            find_ffmpeg().ok_or("ffmpeg not found (set FFMPEG_PATH or install ffmpeg)")?;
        let args = build_ffmpeg_args(input, start_ms, loudnorm_target);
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
    ) -> Result<Self, String> {
        let (child, stdout) = Self::spawn(&input, 0, loudnorm_target)?;
        let mut dec = Self {
            child,
            stdout,
            buf: Vec::new(),
            partial: Vec::new(),
            input,
            loudnorm_target,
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
    ) -> Result<Self, String> {
        Self::open(input_for(path), duration_ms, loudnorm_target)
    }

    /// Opens a stream URL (e.g. a Radio Browser station). ffmpeg
    /// follows redirects and protocols itself; loudness applies the
    /// same as for files. Duration is the caller's (0 for
    /// live radio — the stream simply never finishes on its own).
    pub fn url(
        url: &str,
        duration_ms: u64,
        loudnorm_target: Option<f32>,
    ) -> Result<Self, String> {
        Self::open(url.to_string(), duration_ms, loudnorm_target)
    }

    fn fill(&mut self) -> bool {
        const FRAME: usize = 4 * FFMPEG_CHANNELS;
        let mut bytes = [0u8; 64 * 1024];
        // A read may end anywhere; keep the rest of a split frame for the next
        // one, or every later sample would be misaligned.
        while self.partial.len() < FRAME {
            match self.stdout.read(&mut bytes) {
                Ok(0) => return false,
                Ok(n) => self.partial.extend_from_slice(&bytes[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => return false,
            }
        }
        let whole = self.partial.len() / FRAME * FRAME;
        self.buf.clear();
        self.buf.extend(
            self.partial[..whole]
                .chunks_exact(4)
                .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])),
        );
        self.partial.drain(..whole);
        true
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
        )?;
        self.child = child;
        self.stdout = stdout;
        self.buf.clear();
        self.partial.clear();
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
        let args = build_ffmpeg_args("in.m4a", 0, Some(-14.));
        let joined = args.join(" ");
        assert!(joined.contains("loudnorm=I=-14.0:TP=-1.5:LRA=11"), "{joined}");
        assert!(joined.contains("-f f32le"), "{joined}");
        assert!(joined.contains("pipe:1"), "{joined}");
    }

    #[test]
    fn args_omit_filter_plugin_when_disabled() {
        let args = build_ffmpeg_args("in.m4a", 1500, None);
        assert!(!args.iter().any(|a| a == "-af"), "{args:?}");
        // Seeks go before -i (fast input seek), like Moodify.
        let ss = args.iter().position(|a| a == "-ss").unwrap();
        let input = args.iter().position(|a| a == "-i").unwrap();
        assert!(ss < input);
        assert_eq!(args[ss + 1], "1.500");
    }

    /// Spotify's own first page must not stop ffmpeg, or loudness silently
    /// does nothing for every Spotify song. Skipped without ffmpeg.
    #[test]
    fn opens_vorbis_behind_a_spotify_page() {
        let Some(ffmpeg) = find_ffmpeg() else {
            eprintln!("skipping: ffmpeg not found");
            return;
        };
        let path = std::env::temp_dir().join(format!("moodify-ogg-page-{}.ogg", std::process::id()));
        let made = Command::new(ffmpeg)
            .args(["-nostdin", "-v", "error", "-y", "-f", "lavfi", "-i"])
            .arg("sine=frequency=440:sample_rate=44100:duration=3")
            .args(["-ac", "2", "-c:a", "libvorbis", "-f", "ogg"])
            .arg(&path)
            .status()
            .unwrap();
        assert!(made.success());
        let song = std::fs::read(&path).unwrap();
        assert_eq!(input_for(&path), path.to_string_lossy());
        // A first page with one 139-byte packet, like the real ones.
        let mut file = b"OggS\0\x06".to_vec();
        file.extend([0; 20]);
        file.extend([1, 139]);
        file.extend([0x81; 139]);
        file.extend(song);
        std::fs::write(&path, file).unwrap();
        assert!(input_for(&path).starts_with("subfile,,start,167,end,0,,:"));
        let mut dec = FfmpegDecoder::file(&path, 3000, Some(-14.)).unwrap();
        let mut frames = dec.pkt_samples().len() / 2;
        while dec.pkt_advance().unwrap() {
            frames += dec.pkt_samples().len() / 2;
        }
        assert!(frames.abs_diff(3 * FFMPEG_RATE as usize) < 4800, "{frames}");
        assert!(dec.pkt_seek(2 * FFMPEG_RATE as u64).unwrap());
        assert!(dec.pkt_samples().iter().any(|s| s.abs() > 0.01));
        drop(dec);
        let _ = std::fs::remove_file(&path);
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

        let mut dec = FfmpegDecoder::file(&path, 500, Some(-14.))
            .expect("ffmpeg decode with loudnorm");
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
