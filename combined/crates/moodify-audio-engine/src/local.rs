//! Local audio file decoding/probing (MP3, AAC/M4A, FLAC, Ogg Vorbis, WAV)
//! using Symphonia. Used for local-files playback and scanning.

use crate::ogg::DecodedAudio;
use std::fs::File;
use std::io::{Cursor, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Arc;
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{Decoder, DecoderOptions};
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo};
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

fn extension_of(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

pub fn decode_file(path: &Path) -> Result<DecodedAudio, String> {
    StreamDecoder::file(path)?.decode_all()
}

/// Decodes an in-memory audio file. `ext` is a format hint such as `mp3`,
/// `m4a`, `flac`, `ogg`, `wav`.
pub fn decode_file_bytes(data: Vec<u8>, ext: &str) -> Result<DecodedAudio, String> {
    StreamDecoder::open(Box::new(Cursor::new(data)), ext)?.decode_all()
}

struct AudioBytes(Arc<Vec<u8>>, std::ops::Range<usize>);

impl AsRef<[u8]> for AudioBytes {
    fn as_ref(&self) -> &[u8] {
        &self.0[self.1.clone()]
    }
}

/// Keeps only the current decoded packet. The first is decoded synchronously
/// so the output starts with a known rate, channel count and valid audio.
pub struct StreamDecoder {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn Decoder>,
    track: u32,
    start_ts: u64,
    packet_ts: u64,
    time_base: Option<symphonia::core::units::TimeBase>,
    packet: Option<SampleBuffer<f32>>,
    skip: usize,
    pub(crate) rate: u32,
    pub(crate) channels: usize,
    pub(crate) duration_ms: u64,
}

/// Packet-at-a-time decode source for the streaming producer in
/// `playback.rs`. Implemented by the Symphonia [`StreamDecoder`] and by
/// the ffmpeg subprocess decoder (`crate::ffmpeg::FfmpegDecoder`,
/// loudnorm/pitch); both feed the identical resample/queue/EQ chain, so
/// EQ behavior is unchanged whichever source is active.
pub trait PacketDecoder: Send {
    fn pkt_samples(&self) -> &[f32];
    /// Loads the next packet. `Ok(true)` = samples available,
    /// `Ok(false)` = EOF.
    fn pkt_advance(&mut self) -> Result<bool, String>;
    /// Seeks to a source-frame position (per channel).
    fn pkt_seek(&mut self, target_source_frames: u64) -> Result<bool, String>;
    fn pkt_rate(&self) -> u32;
    fn pkt_channels(&self) -> usize;
    fn pkt_duration_ms(&self) -> u64;
}

impl PacketDecoder for StreamDecoder {
    fn pkt_samples(&self) -> &[f32] {
        self.samples()
    }
    fn pkt_advance(&mut self) -> Result<bool, String> {
        self.advance()
    }
    fn pkt_seek(&mut self, target_source_frames: u64) -> Result<bool, String> {
        self.seek(target_source_frames)
    }
    fn pkt_rate(&self) -> u32 {
        self.rate
    }
    fn pkt_channels(&self) -> usize {
        self.channels
    }
    fn pkt_duration_ms(&self) -> u64 {
        self.duration_ms
    }
}

impl StreamDecoder {
    pub fn file(path: &Path) -> Result<Self, String> {
        let file = File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
        Self::open(Box::new(file), &extension_of(path))
    }

    pub fn cached(file: File) -> Result<Self, String> {
        let mut source = MediaSourceStream::new(Box::new(file), Default::default());
        let mut header = [0; 27];
        source.read_exact(&mut header).map_err(|e| e.to_string())?;
        if header.starts_with(b"fLaC") {
            source.rewind().map_err(|e| e.to_string())?;
            return Self::probe(source, "flac");
        }
        // Skip any leading Ogg metadata pages without reading the whole episode.
        let mut offset = 0;
        while header.starts_with(b"OggS") {
            let mut lacing = [0u8; 255];
            let segments = &mut lacing[..header[26] as usize];
            source.read_exact(segments).map_err(|e| e.to_string())?;
            let body = segments.iter().map(|&n| n as u64).sum::<u64>();
            let mut magic = [0; 7];
            if body >= 7 {
                source.read_exact(&mut magic).map_err(|e| e.to_string())?;
                if &magic == b"\x01vorbis" {
                    source
                        .seek(SeekFrom::Start(offset))
                        .map_err(|e| e.to_string())?;
                    return Self::probe(source, "ogg");
                }
            }
            offset += 27 + segments.len() as u64 + body;
            source
                .seek(SeekFrom::Start(offset))
                .map_err(|e| e.to_string())?;
            source.read_exact(&mut header).map_err(|e| e.to_string())?;
        }
        Err("unrecognized cached audio".into())
    }

    pub fn audio(data: Arc<Vec<u8>>) -> Result<Self, String> {
        let (range, ext) = if data.starts_with(b"fLaC") {
            (0..data.len(), "flac")
        } else {
            let (start, end) = crate::ogg::ogg_stream_bounds(&data)?;
            (start..end, "ogg")
        };
        Self::open(Box::new(Cursor::new(AudioBytes(data, range))), ext)
    }

    pub fn sample_rate(&self) -> u32 {
        self.rate
    }

    fn open(source: Box<dyn MediaSource>, ext: &str) -> Result<Self, String> {
        Self::probe(MediaSourceStream::new(source, Default::default()), ext)
    }

    fn probe(mss: MediaSourceStream, ext: &str) -> Result<Self, String> {
        let mut hint = Hint::new();
        if !ext.is_empty() {
            hint.with_extension(ext);
        }
        let format_opts = FormatOptions {
            enable_gapless: true,
            ..Default::default()
        };
        let probed = symphonia::default::get_probe()
            .format(&hint, mss, &format_opts, &MetadataOptions::default())
            .map_err(|e| format!("probe: {e}"))?;
        let format = probed.format;
        let track = format
            .default_track()
            .ok_or_else(|| "no audio track in file".to_string())?;
        let track_id = track.id;
        let codec_params = track.codec_params.clone();
        let decoder = symphonia::default::get_codecs()
            .make(&codec_params, &DecoderOptions::default())
            .map_err(|e| format!("codec: {e}"))?;
        let mut stream = Self {
            format,
            decoder,
            track: track_id,
            start_ts: codec_params.start_ts,
            packet_ts: 0,
            time_base: codec_params.time_base,
            packet: None,
            skip: 0,
            rate: 0,
            channels: 0,
            duration_ms: 0,
        };
        if !stream.advance()? {
            return Err("decoded zero audio samples".into());
        }
        stream.duration_ms =
            codec_params.n_frames.unwrap_or(0).saturating_mul(1000) / stream.rate as u64;
        Ok(stream)
    }

    pub(crate) fn samples(&self) -> &[f32] {
        self.packet
            .as_ref()
            .map_or(&[], |buf| &buf.samples()[self.skip..])
    }

    pub(crate) fn seek(&mut self, frame: u64) -> Result<bool, String> {
        // Let codecs with overlap (Vorbis, MP3) rebuild their history before
        // the requested frame. Discard the preroll, including the packet prefix.
        let start = frame.saturating_sub(self.rate as u64 / 10);
        let (num, den) = self.time_base.map_or((1, 1), |tb| {
            (tb.numer as u64 * self.rate as u64, tb.denom as u64)
        });
        let ts = self.start_ts + start.saturating_mul(den) / num;
        self.format
            .seek(
                SeekMode::Accurate,
                SeekTo::TimeStamp {
                    ts,
                    track_id: self.track,
                },
            )
            .map_err(|e| format!("seek: {e}"))?;
        self.decoder.reset();
        while self.advance()? {
            // A preroll packet can decode to zero frames (notably Vorbis).
            let packet_frame = self
                .packet_ts
                .saturating_sub(self.start_ts)
                .saturating_mul(num)
                / den;
            let skip = frame.saturating_sub(packet_frame);
            let count = (self.samples().len() / self.channels) as u64;
            if skip < count {
                self.skip = skip as usize * self.channels;
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(crate) fn advance(&mut self) -> Result<bool, String> {
        self.skip = 0;
        loop {
            let packet = match self.format.next_packet() {
                Ok(p) => p,
                Err(SymError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                    return Ok(false)
                }
                Err(SymError::ResetRequired) => return Ok(false),
                Err(e) => return Err(format!("packet: {e}")),
            };
            if packet.track_id() != self.track {
                continue;
            }
            match self.decoder.decode(&packet) {
                Ok(decoded) => {
                    let spec = *decoded.spec();
                    let channels = spec.channels.count();
                    if spec.rate == 0
                        || channels == 0
                        || (self.rate != 0 && (spec.rate != self.rate || channels != self.channels))
                    {
                        return Err("invalid or changing audio format".into());
                    }
                    self.rate = spec.rate;
                    self.channels = channels;
                    if decoded.frames() == 0 {
                        continue;
                    }
                    if self
                        .packet
                        .as_ref()
                        .is_none_or(|b| b.capacity() < decoded.frames() * channels)
                    {
                        self.packet = Some(SampleBuffer::new(decoded.capacity() as u64, spec));
                    }
                    let buf = self.packet.as_mut().unwrap();
                    buf.copy_interleaved_ref(decoded);
                    self.packet_ts = packet.ts();
                    return Ok(true);
                }
                Err(SymError::DecodeError(_)) => continue,
                Err(SymError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                    return Ok(false)
                }
                Err(e) => return Err(format!("decode: {e}")),
            }
        }
    }

    fn decode_all(mut self) -> Result<DecodedAudio, String> {
        let mut samples = self.samples().to_vec();
        while self.advance()? {
            samples.extend_from_slice(self.samples());
        }
        Ok(DecodedAudio {
            sample_rate: self.rate,
            channels: self.channels as u16,
            samples,
        })
    }
}

/// Cheaply probes a local audio file for its duration in milliseconds.
pub fn probe_duration_ms(path: &Path) -> Option<u64> {
    let file = File::open(path).ok()?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    let ext = extension_of(path);
    if !ext.is_empty() {
        hint.with_extension(&ext);
    }
    let probed = symphonia::default::get_probe()
        .format(
            &hint,
            mss,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .ok()?;
    let track = probed.format.default_track()?;
    let cp = &track.codec_params;
    let rate = cp.sample_rate? as u64;
    let frames = cp.n_frames?;
    if rate == 0 || frames == 0 {
        None
    } else {
        Some(frames.saturating_mul(1000) / rate)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wav() -> Vec<u8> {
        let mut bytes = b"RIFF".to_vec();
        bytes.extend(32036u32.to_le_bytes());
        bytes.extend(b"WAVEfmt ");
        bytes.extend(16u32.to_le_bytes());
        bytes.extend(1u16.to_le_bytes());
        bytes.extend(1u16.to_le_bytes());
        bytes.extend(8000u32.to_le_bytes());
        bytes.extend(16000u32.to_le_bytes());
        bytes.extend(2u16.to_le_bytes());
        bytes.extend(16u16.to_le_bytes());
        bytes.extend(b"data");
        bytes.extend(32000u32.to_le_bytes());
        for sample in 0i16..16000 {
            bytes.extend(sample.to_le_bytes());
        }
        bytes
    }

    #[test]
    fn packet_seek_and_rewind_after_eof() {
        let mut stream = StreamDecoder::open(Box::new(Cursor::new(wav())), "wav").unwrap();
        assert_eq!(stream.duration_ms, 2000);
        assert!(stream.samples().len() < 16000);
        for frame in [12345, 80, 15999, 0] {
            assert!(stream.seek(frame).unwrap());
            assert_eq!(stream.samples()[0], frame as f32 / 32768.);
            if frame == 15999 {
                assert_eq!(stream.samples().len(), 1);
                assert!(!stream.advance().unwrap());
            }
        }
    }

    #[test]
    fn full_decode_preserves_packet_boundaries() {
        let audio = decode_file_bytes(wav(), "wav").unwrap();
        assert_eq!(audio.samples.len(), 16000);
        for (i, sample) in audio.samples.iter().enumerate() {
            assert_eq!(*sample, i as f32 / 32768.);
        }
    }

    #[test]
    #[ignore = "requires synthetic FLAC and Vorbis fixtures in MOODIFY_RAM_DIR"]
    fn cached_streams() {
        let dir = std::path::PathBuf::from(std::env::var("MOODIFY_RAM_DIR").unwrap());
        for name in ["normal", "large", "vorbis", "prefixed"] {
            let path = dir.join(format!("{name}.ogg"));
            let mut stream = StreamDecoder::cached(File::open(&path).unwrap()).unwrap();
            let first = stream.samples().to_vec();
            assert!(first.iter().any(|s| s.abs() > 0.01));
            let rate = stream.rate as u64;
            let end = rate * if name == "large" { 420 } else { 240 };
            for frame in [rate * 115, rate * 2, end - rate / 3] {
                assert!(stream.seek(frame).unwrap(), "{name} seek to {frame}");
                assert!(stream.samples().iter().any(|s| s.abs() > 0.01));
            }
            let mut remaining = stream.samples().len();
            while stream.advance().unwrap() {
                remaining += stream.samples().len();
            }
            let remaining = (remaining / stream.channels) as u64;
            eprintln!("{name} tail: {remaining} of {}", rate / 3);
            assert_eq!(remaining, rate / 3);
            assert!(stream.seek(0).unwrap(), "{name} rewind");
            assert_eq!(stream.samples().len(), first.len());
            assert!(
                first
                    .iter()
                    .zip(stream.samples())
                    .all(|(a, b)| (a - b).abs() < 1e-5),
                "{name} rewind samples"
            );
        }
    }

    #[test]
    #[ignore = "requires 5s stereo 44.1 kHz fixtures in MOODIFY_RAM_DIR"]
    fn local_streams() {
        let dir = std::path::PathBuf::from(std::env::var("MOODIFY_RAM_DIR").unwrap());
        for ext in ["wav", "flac", "ogg", "mp3", "m4a", "aac"] {
            let path = dir.join(format!("local.{ext}"));
            let mut reader = StreamDecoder::file(&path).unwrap();
            assert_eq!((reader.rate, reader.channels), (44100, 2));
            for frame in [132300, 0] {
                assert!(reader.seek(frame).unwrap(), "{ext} at {frame}");
                let mut count = reader.samples().len();
                while reader.advance().unwrap() {
                    count += reader.samples().len();
                }
                eprintln!("{ext} at {frame}: {} frames", count / 2);
                assert!((count as u64 / 2).abs_diff(220500 - frame) < 2500);
            }
        }
    }
}
