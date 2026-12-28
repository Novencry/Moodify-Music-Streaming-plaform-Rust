//! Local audio files → tracks and `.m3u` interchange. Port of
//! `src/services/LocalFileImporter.*`: filename convention parsing
//! ("01. Artist - Title" / "Artist - Title" / bare title), recursive
//! folder import sorted by path, and `#EXTINF` playlist export/import
//! with relative-path resolution.

use moodify_core::{ensure_display_data, Track};
use std::path::{Path, PathBuf};

pub const AUDIO_EXTENSIONS: [&str; 11] = [
    "mp3", "flac", "wav", "ogg", "m4a", "aac", "opus", "wma", "aif", "aiff", "webm",
];

pub fn is_audio_file(path: impl AsRef<Path>) -> bool {
    let path = path.as_ref();
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| AUDIO_EXTENSIONS.contains(&ext.to_lowercase().as_str()))
        .unwrap_or(false)
}

fn strip_track_number(base: &str) -> &str {
    // Regex: ^0*\d{1,3}\s*[-._]\s+
    let bytes = base.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i] == b'0' {
        i += 1;
    }
    let digits_start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() && i - digits_start < 3 {
        i += 1;
    }
    if i == digits_start {
        return base;
    }
    let mut j = i;
    while j < bytes.len() && (bytes[j] == b' ' || bytes[j] == b'\t') {
        j += 1;
    }
    if j >= bytes.len() || !matches!(bytes[j], b'-' | b'.' | b'_') {
        return base;
    }
    j += 1;
    let spaces_start = j;
    while j < bytes.len() && (bytes[j] == b' ' || bytes[j] == b'\t') {
        j += 1;
    }
    if j == spaces_start {
        return base;
    }
    &base[j..]
}

pub fn split_file_name(file_name: &str) -> (String, String) {
    let base = strip_track_number(file_name);
    let artist;
    let title;
    if let Some(sep) = base.find(" - ") {
        if sep > 0 {
            artist = base[..sep].trim().to_string();
            title = base[sep + 3..].trim().to_string();
        } else {
            artist = String::new();
            title = base.trim().to_string();
        }
    } else {
        artist = String::new();
        title = base.trim().to_string();
    }
    if title.is_empty() {
        (artist, file_name.trim().to_string())
    } else {
        (artist, title)
    }
}

pub fn file_url(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    let absolute = if text.starts_with('/') {
        text.clone()
    } else {
        format!("/{text}")
    };
    let mut encoded = String::with_capacity(absolute.len());
    for ch in absolute.chars() {
        match ch {
            'A'..='Z' | 'a'..='z' | '0'..='9' | '/' | '.' | '-' | '_' | '~' | ':' => {
                encoded.push(ch)
            }
            other => {
                let mut utf8 = [0u8; 4];
                for byte in other.encode_utf8(&mut utf8).as_bytes() {
                    encoded.push_str(&format!("%{byte:02X}"));
                }
            }
        }
    }
    format!("file://{encoded}")
}

fn complete_base_name(path: &Path) -> String {
    // Split on both separators so Windows-style paths (e.g. from .m3u
    // playlists) still yield just the file name on any platform.
    let raw = path.to_string_lossy();
    let name = raw.rsplit(['/', '\\']).next().unwrap_or(&raw);
    match name.rfind('.') {
        Some(idx) if idx > 0 => name[..idx].to_string(),
        _ => name.to_string(),
    }
}

pub fn track_from_file(path: impl AsRef<Path>) -> Track {
    let path = path.as_ref();
    let (mut artist, mut title) = split_file_name(&complete_base_name(path));
    if artist.is_empty() {
        artist = "Unknown Artist".into();
    }
    let _ = &mut title;
    let mut track = Track {
        id: file_url(path),
        title,
        artist,
        local_file: path.to_string_lossy().into_owned(),
        ..Default::default()
    };
    ensure_display_data(&mut track);
    track
}

/// Every audio file under `folder` (recursive, sorted case-insensitively
/// by path), as tracks.
pub fn import_folder(folder: impl AsRef<Path>) -> Vec<Track> {
    let folder = folder.as_ref();
    if !folder.is_dir() {
        return Vec::new();
    }
    let mut files: Vec<PathBuf> = Vec::new();
    collect_audio_files(folder, &mut files);
    files.sort_by(|a, b| {
        a.to_string_lossy()
            .to_lowercase()
            .cmp(&b.to_string_lossy().to_lowercase())
    });
    files.iter().map(track_from_file).collect()
}

fn collect_audio_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_audio_files(&path, out);
        } else if is_audio_file(&path) {
            out.push(path);
        }
    }
}

/// `.m3u` export: `#EXTM3U` + `#PLAYLIST:` header, `#EXTINF` lines, then
/// the local file path (or the search query for non-local tracks).
pub fn export_playlist(tracks: &[Track], playlist_name: &str) -> String {
    let mut out = format!("#EXTM3U\n#PLAYLIST:{playlist_name}\n");
    for track in tracks {
        let duration = if track.duration_sec > 0 {
            track.duration_sec
        } else {
            -1
        };
        out.push_str(&format!(
            "#EXTINF:{duration},{} - {}\n",
            track.artist, track.title
        ));
        if track.local_file.is_empty() {
            out.push_str(&track.search_query());
        } else {
            out.push_str(&track.local_file);
        }
        out.push('\n');
    }
    out
}

fn file_url_to_path(target: &str) -> Option<String> {
    let rest = target.strip_prefix("file://")?;
    let rest = rest.strip_prefix("file:").unwrap_or(rest);
    let decoded = percent_decode(rest);
    // file:///C:/... -> C:\...
    let trimmed = decoded.strip_prefix('/').unwrap_or(&decoded);
    Some(trimmed.replace('/', "\\"))
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(value) =
                u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or(""), 16)
            {
                out.push(value);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Parses `.m3u` contents; relative paths resolve against `base_dir`.
/// Non-path lines are treated as bare "Artist - Title" search queries.
pub fn parse_playlist(contents: &str, base_dir: impl AsRef<Path>) -> Vec<Track> {
    let base_dir = base_dir.as_ref();
    let mut tracks = Vec::new();
    let mut pending_artist = String::new();
    let mut pending_title = String::new();
    let mut pending_duration: i32 = 0;

    for raw_line in contents.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix('#') {
            let _ = rest;
            if line.len() >= 8 && line[..8].eq_ignore_ascii_case("#EXTINF:") {
                let body = &line[8..];
                if let Some(comma) = body.find(',') {
                    pending_duration = body[..comma].trim().parse::<i32>().unwrap_or(0);
                    let label = body[comma + 1..].trim();
                    if let Some(sep) = label.find(" - ") {
                        if sep > 0 {
                            pending_artist = label[..sep].trim().to_string();
                            pending_title = label[sep + 3..].trim().to_string();
                        } else {
                            pending_artist.clear();
                            pending_title = label.to_string();
                        }
                    } else {
                        pending_artist.clear();
                        pending_title = label.to_string();
                    }
                }
            }
            continue;
        }

        let mut track = Track {
            duration_sec: pending_duration,
            ..Default::default()
        };
        let target_owned;
        let mut target = line;
        if target.len() >= 7 && target[..7].eq_ignore_ascii_case("file://") {
            target_owned = file_url_to_path(target).unwrap_or_else(|| target.to_string());
            target = &target_owned;
        }
        let looks_like_path =
            target.contains('/') || target.contains('\\') || is_audio_file(target);
        if looks_like_path {
            let path = if Path::new(target).is_absolute() {
                PathBuf::from(target)
            } else {
                base_dir.join(target)
            };
            track.local_file = path.to_string_lossy().into_owned();
            track.id = file_url(&path);
            if !pending_title.is_empty() {
                track.artist = pending_artist.clone();
                track.title = pending_title.clone();
            } else {
                let (artist, title) = split_file_name(&complete_base_name(&path));
                track.artist = artist;
                track.title = title;
            }
        } else {
            track.id = target.to_string();
            track.artist = pending_artist.clone();
            track.title = pending_title.clone();
            if track.title.is_empty() {
                if let Some(sep) = target.find(" - ") {
                    if sep > 0 {
                        track.artist = target[..sep].trim().to_string();
                        track.title = target[sep + 3..].trim().to_string();
                    } else {
                        track.title = target.to_string();
                    }
                } else {
                    track.title = target.to_string();
                }
            }
        }
        if track.artist.is_empty() {
            track.artist = "Unknown Artist".into();
        }
        if !track.title.is_empty() {
            ensure_display_data(&mut track);
            tracks.push(track);
        }
        pending_artist.clear();
        pending_title.clear();
        pending_duration = 0;
    }
    tracks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_artist_title() {
        let (artist, title) = split_file_name("Nova Lane - Electric Blue");
        assert_eq!(artist, "Nova Lane");
        assert_eq!(title, "Electric Blue");
    }

    #[test]
    fn strips_track_number() {
        let (artist, title) = split_file_name("01. Nova Lane - Electric Blue");
        assert_eq!(artist, "Nova Lane");
        assert_eq!(title, "Electric Blue");
        let (artist2, title2) = split_file_name("07 - Some Song");
        assert_eq!(artist2, "");
        assert_eq!(title2, "Some Song");
        let (_, title3) = split_file_name("1234. Not A Track Number Cut");
        assert_eq!(title3, "1234. Not A Track Number Cut");
    }

    #[test]
    fn bare_title_gets_unknown_artist() {
        let track = track_from_file("C:\\music\\Just A Title.mp3");
        assert_eq!(track.artist, "Unknown Artist");
        assert_eq!(track.title, "Just A Title");
        assert!(track.id.starts_with("file://"));
        assert!(track.local_file.ends_with("Just A Title.mp3"));
    }

    #[test]
    fn audio_extension_check() {
        assert!(is_audio_file("song.MP3"));
        assert!(is_audio_file("x.flac"));
        assert!(!is_audio_file("notes.txt"));
        assert!(!is_audio_file("noextension"));
    }

    #[test]
    fn import_folder_scans_recursively_sorted() {
        let base = std::env::temp_dir().join(format!("moodify-import-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let nested = base.join("sub");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(base.join("B Artist - Second.mp3"), b"x").unwrap();
        std::fs::write(nested.join("A Artist - First.mp3"), b"x").unwrap();
        std::fs::write(base.join("ignore.txt"), b"x").unwrap();
        let tracks = import_folder(&base);
        assert_eq!(tracks.len(), 2);
        // Sorted by full path, case-insensitive: the root file sorts
        // before the nested one ("b..." < "sub/..."), as in C++.
        assert_eq!(tracks[0].title, "Second");
        assert_eq!(tracks[1].title, "First");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn m3u_round_trip() {
        let local = Track {
            title: "Electric Blue".into(),
            artist: "Nova Lane".into(),
            duration_sec: 214,
            local_file: r"C:\music\Nova Lane - Electric Blue.mp3".into(),
            ..Default::default()
        };
        let remote = Track {
            title: "Web Song".into(),
            artist: "Echo Harbor".into(),
            ..Default::default()
        };
        let exported = export_playlist(&[local, remote], "Mix");
        assert!(exported.starts_with("#EXTM3U\n#PLAYLIST:Mix\n"));
        assert!(exported.contains("#EXTINF:214,Nova Lane - Electric Blue\n"));
        assert!(exported.contains("#EXTINF:-1,Echo Harbor - Web Song\n"));

        let parsed = parse_playlist(&exported, Path::new(r"C:\music"));
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].title, "Electric Blue");
        assert_eq!(parsed[0].duration_sec, 214);
        assert!(parsed[0].local_file.ends_with("Electric Blue.mp3"));
        assert_eq!(parsed[1].title, "Web Song");
        assert_eq!(parsed[1].artist, "Echo Harbor");
        assert!(parsed[1].local_file.is_empty());
    }

    #[test]
    fn m3u_relative_path_resolves() {
        let contents = "#EXTM3U\n#EXTINF:100,Rel Artist - Rel Title\nsub\\song.mp3\n";
        let parsed = parse_playlist(contents, Path::new(r"C:\base"));
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].title, "Rel Title");
        assert!(parsed[0].local_file.contains("base"));
        assert!(parsed[0].local_file.contains("song.mp3"));
    }
}
