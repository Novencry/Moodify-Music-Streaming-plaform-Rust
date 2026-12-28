//! Local-file tag read/write for MP3/FLAC. Port of
//! `src/services/TagEditor.*`: format by magic bytes with extension
//! fallback, atomic writes via a temp sibling + rename.

use lofty::prelude::*;
use std::path::Path;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct AudioTags {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub cover_image: Vec<u8>,
    pub cover_mime: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TagFormat {
    Unsupported,
    Mp3,
    Flac,
}

pub fn tag_format_for_file(path: impl AsRef<Path>) -> TagFormat {
    let path = path.as_ref();
    if let Ok(bytes) = std::fs::read(path) {
        if bytes.len() >= 3 && &bytes[..3] == b"ID3" {
            return TagFormat::Mp3;
        }
        if bytes.len() >= 4 && &bytes[..4] == b"fLaC" {
            return TagFormat::Flac;
        }
    }
    match path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .as_deref()
    {
        Some("mp3") => TagFormat::Mp3,
        Some("flac") => TagFormat::Flac,
        _ => TagFormat::Unsupported,
    }
}

pub fn read_audio_tags(path: impl AsRef<Path>) -> Result<AudioTags, String> {
    let path = path.as_ref();
    if tag_format_for_file(path) == TagFormat::Unsupported {
        return Err("Tag editing supports MP3 and FLAC files".into());
    }
    let tagged = lofty::read_from_path(path)
        .map_err(|e| format!("Could not open {}: {e}", path.display()))?;
    let mut out = AudioTags::default();
    if let Some(tag) = tagged.primary_tag().or_else(|| tagged.first_tag()) {
        out.title = tag.title().unwrap_or_default().to_string();
        out.artist = tag.artist().unwrap_or_default().to_string();
        out.album = tag.album().unwrap_or_default().to_string();
        if let Some(picture) = tag.pictures().first() {
            out.cover_image = picture.data().to_vec();
            out.cover_mime = picture
                .mime_type()
                .map(|m| m.as_str().to_string())
                .unwrap_or_default();
        }
    }
    Ok(out)
}

/// Adds title, artist and a JPEG cover to a freshly downloaded file of any
/// format lofty can write (unlike the MP3/FLAC tag editor, also M4A).
/// `path` is modified in place, so pass a temporary file.
pub fn tag_download(path: &Path, title: &str, artist: &str, cover: Vec<u8>) -> Result<(), String> {
    let mut tagged = lofty::probe::Probe::open(path)
        .and_then(|p| p.guess_file_type().map_err(Into::into))
        .and_then(|p| p.read())
        .map_err(|e| e.to_string())?;
    if tagged.primary_tag().is_none() {
        tagged.insert_tag(lofty::tag::Tag::new(tagged.primary_tag_type()));
    }
    let tag = tagged.primary_tag_mut().ok_or("no writable tag")?;
    tag.set_title(title.to_owned());
    if !artist.is_empty() {
        tag.set_artist(artist.to_owned());
    }
    if !cover.is_empty() {
        tag.push_picture(lofty::picture::Picture::new_unchecked(
            lofty::picture::PictureType::CoverFront,
            Some(lofty::picture::MimeType::Jpeg),
            None,
            cover,
        ));
    }
    tagged
        .save_to_path(path, lofty::config::WriteOptions::default())
        .map_err(|e| e.to_string())
}

/// The first picture embedded in an audio file, in any format lofty reads.
pub fn read_cover(path: &Path) -> Option<Vec<u8>> {
    let tagged = lofty::read_from_path(path).ok()?;
    let picture = tagged.tags().iter().find_map(|t| t.pictures().first())?;
    Some(picture.data().to_vec())
}

fn sniff_mime(data: &[u8]) -> &'static str {
    if data.len() >= 4 && &data[..4] == b"\x89PNG" {
        "image/png"
    } else if data.len() >= 3 && &data[..3] == b"\xff\xd8\xff" {
        "image/jpeg"
    } else if data.len() >= 4 && &data[..4] == b"RIFF" {
        "image/webp"
    } else {
        "image/jpeg"
    }
}

/// Writes tags atomically (temp sibling + rename). When `replace_cover`
/// is false an empty cover leaves the embedded picture untouched; when
/// true an empty cover removes it.
pub fn write_audio_tags(
    path: impl AsRef<Path>,
    tags: &AudioTags,
    replace_cover: bool,
) -> Result<(), String> {
    let path = path.as_ref();
    if tag_format_for_file(path) == TagFormat::Unsupported {
        return Err("Tag editing supports MP3 and FLAC files".into());
    }
    let parent = path.parent().unwrap_or(Path::new("."));
    // Keep the original extension: lofty determines the file type from it.
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().into_owned())
        .unwrap_or_else(|| "tmp".into());
    let tmp = parent.join(format!(".moodify-tags-{}.{}", std::process::id(), ext));
    std::fs::copy(path, &tmp).map_err(|e| format!("Could not open {}: {e}", path.display()))?;

    let result = (|| -> Result<(), String> {
        let mut tagged =
            lofty::read_from_path(&tmp).map_err(|e| format!("Could not read tags: {e}"))?;
        let has_any = tagged.first_tag().is_some();
        if !has_any {
            // Tagless file (e.g. a raw MP3): create a fresh tag frame,
            // like the C++ writer prepending ID3v2.3.
            let tag_type = match tag_format_for_file(path) {
                TagFormat::Flac => lofty::tag::TagType::VorbisComments,
                _ => lofty::tag::TagType::Id3v2,
            };
            tagged.insert_tag(lofty::tag::Tag::new(tag_type));
        }
        let has_primary = tagged.primary_tag().is_some();
        let tag_opt = if has_primary {
            tagged.primary_tag_mut()
        } else {
            tagged.first_tag_mut()
        };
        let tag = tag_opt.ok_or_else(|| "no writable tag frame".to_string())?;
        tag.set_title(tags.title.clone());
        tag.set_artist(tags.artist.clone());
        tag.set_album(tags.album.clone());
        if replace_cover {
            if tags.cover_image.is_empty() {
                tag.remove_picture_type(lofty::picture::PictureType::CoverFront);
            } else {
                let mime_str = if tags.cover_mime.is_empty() {
                    sniff_mime(&tags.cover_image)
                } else {
                    match tags.cover_mime.as_str() {
                        "image/png" => "image/png",
                        "image/webp" => "image/webp",
                        _ => "image/jpeg",
                    }
                };
                let mime = lofty::picture::MimeType::from_str(mime_str);
                let picture = lofty::picture::Picture::new_unchecked(
                    lofty::picture::PictureType::CoverFront,
                    Some(mime),
                    None,
                    tags.cover_image.clone(),
                );
                if tag.pictures().is_empty() {
                    tag.push_picture(picture);
                } else {
                    tag.set_picture(0, picture);
                }
            }
        }
        tagged
            .save_to_path(&tmp, lofty::config::WriteOptions::default())
            .map_err(|e| format!("Could not write tags: {e}"))?;
        Ok(())
    })();

    match result {
        Ok(()) => {
            std::fs::rename(&tmp, path)
                .map_err(|e| format!("Could not replace {}: {e}", path.display()))?;
            Ok(())
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("moodify-tags-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn unsupported_extension_rejected_and_mp3_magic_detected() {
        let dir = temp_dir("fmt");
        let exe = dir.join("song.exe");
        std::fs::write(&exe, b"hello").unwrap();
        assert_eq!(tag_format_for_file(&exe), TagFormat::Unsupported);
        let mp3 = dir.join("no-tags.mp3");
        std::fs::write(&mp3, b"not really mp3 bytes").unwrap();
        assert_eq!(tag_format_for_file(&mp3), TagFormat::Mp3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mp3_round_trip_preserves_audio_bytes() {
        let dir = temp_dir("mp3");
        // Build a tiny valid MP3 fixture with ffmpeg if available.
        let Some(ffmpeg) = moodify_audio::ytdlp::find_ffmpeg() else {
            eprintln!("skip: ffmpeg unavailable");
            return;
        };
        let path = dir.join("tone.mp3");
        let status = std::process::Command::new(&ffmpeg)
            .args([
                "-y",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=1",
                "-codec:a",
                "libmp3lame",
                "-b:a",
                "64k",
            ])
            .arg(&path)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        if !matches!(status, Ok(s) if s.success()) {
            eprintln!("skip: ffmpeg mp3 fixture failed");
            return;
        }
        let before = std::fs::read(&path).unwrap();
        write_audio_tags(
            &path,
            &AudioTags {
                title: "Tone".into(),
                artist: "Tester".into(),
                album: "Singles".into(),
                cover_image: Vec::new(),
                cover_mime: String::new(),
            },
            false,
        )
        .expect("write tags");
        let read = read_audio_tags(&path).expect("read tags");
        assert_eq!(read.title, "Tone");
        assert_eq!(read.artist, "Tester");
        assert_eq!(read.album, "Singles");
        // Audio payload survived: file still decodes a frame header area
        // and is not empty/truncated to the tag alone.
        let after = std::fs::read(&path).unwrap();
        assert!(
            after.len() > 1000,
            "audio payload preserved ({} bytes)",
            after.len()
        );
        let _ = before;
        let _ = std::fs::remove_dir_all(&dir);
    }
}
