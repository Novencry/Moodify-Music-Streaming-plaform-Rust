//! Ogg Vorbis decoding and Windows audio playback for the Rust Spotify engine.

pub mod eq;
pub mod ffmpeg;
pub mod flac;
mod limit;
pub mod local;
pub mod ogg;
mod pitch;
pub mod playback;
mod resample;
mod spectrum;
mod tempo;
pub use spectrum::Spectrum;
pub use tempo::tempo;

pub use eq::{DspSettings, EqShared, EQ_BANDS, EQ_FREQUENCIES, EQ_MAX_DB};
pub use ffmpeg::{find_ffmpeg, FfmpegDecoder};
pub use flac::decode_flac;
pub use local::{decode_file, decode_file_bytes, probe_duration_ms, PacketDecoder, StreamDecoder};
pub use ogg::{decode_ogg_vorbis, vorbis_info, DecodedAudio};
pub use playback::Player;

/// Detects Ogg/FLAC by magic and decodes into interleaved f32 PCM.
pub fn decode_audio(data: &[u8]) -> Result<DecodedAudio, String> {
    let flac_magic = data.starts_with(b"fLaC")
        || data
            .windows(4)
            .take(64)
            .any(|w| w == b"fLaC");
    if flac_magic {
        decode_flac(data)
    } else {
        decode_ogg_vorbis(data)
    }
}
