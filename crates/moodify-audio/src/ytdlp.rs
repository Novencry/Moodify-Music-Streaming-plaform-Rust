//! yt-dlp discovery, quality tiers, cache-cycle helpers, stream/download
//! subprocess runners, and the search-JSON parser.
//!
//! Port of the pure parts of `src/player/YtDlp.cpp` plus its exact
//! subprocess argument contracts (see docs/rust-port/MAPPING.md §5).

use moodify_core::{Track, TrackSource};
use serde_json::Value;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

pub const MAX_CACHE_BYTES: i64 = 800 * 1024 * 1024;
pub const CACHE_SUBDIR: &str = "audio";

#[derive(Debug, thiserror::Error)]
pub enum YtDlpError {
    #[error("yt-dlp executable not found (set YTDLP_PATH or install yt-dlp)")]
    NotFound,
    #[error("yt-dlp failed: {0}")]
    Failed(String),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
}

// ---------------------------------------------------------------------------
// Quality mapping (YtDlp::audioFormatForQuality / qualityTier / adaptive)
// ---------------------------------------------------------------------------

pub fn audio_format_for_quality(quality_index: i32) -> String {
    match quality_index.clamp(0, 4) {
        1 => "bestaudio[abr<=64][ext=m4a]/bestaudio[abr<=64]/bestaudio[abr<=96]/bestaudio/best"
            .into(),
        2 => "bestaudio[abr<=128][ext=m4a]/bestaudio[abr<=128]/bestaudio/best".into(),
        3 => "bestaudio[abr<=192][ext=m4a]/bestaudio[abr<=192]/bestaudio[ext=m4a]/bestaudio/best"
            .into(),
        4 => "bestaudio[ext=m4a][abr>=192]/bestaudio[ext=m4a]/bestaudio/best".into(),
        _ => "bestaudio[ext=m4a]/bestaudio/best".into(),
    }
}

pub fn adaptive_tier_for_bandwidth(bytes_per_sec: f64) -> i32 {
    if bytes_per_sec <= 0.0 {
        return 3; // unmeasured: High is a sane first download
    }
    if bytes_per_sec < 700.0 * 1024.0 {
        1
    } else if bytes_per_sec < 2.5 * 1024.0 * 1024.0 {
        2
    } else if bytes_per_sec < 6.0 * 1024.0 * 1024.0 {
        3
    } else {
        4
    }
}

static BANDWIDTH_BPS_BITS: AtomicU64 = AtomicU64::new(0);

pub fn measured_bandwidth_bps() -> f64 {
    f64::from_bits(BANDWIDTH_BPS_BITS.load(Ordering::Relaxed))
}

/// EMA update from yt-dlp's own progress speeds (0.65 old / 0.35 new).
pub fn note_download_speed(bytes_per_sec: f64) {
    if bytes_per_sec <= 0.0 {
        return;
    }
    let current = measured_bandwidth_bps();
    let next = if current <= 0.0 {
        bytes_per_sec
    } else {
        current * 0.65 + bytes_per_sec * 0.35
    };
    BANDWIDTH_BPS_BITS.store(next.to_bits(), Ordering::Relaxed);
}

pub fn quality_tier(quality_index: i32) -> i32 {
    let index = quality_index.clamp(0, 4);
    if index == 0 {
        adaptive_tier_for_bandwidth(measured_bandwidth_bps())
    } else {
        index
    }
}

pub fn audio_file_tag(tier: i32) -> String {
    format!("q{}", tier.clamp(1, 4))
}

// ---------------------------------------------------------------------------
// Cache helpers (pure)
// ---------------------------------------------------------------------------

pub fn cache_id_for_file_name(file_name: &str) -> &str {
    match file_name.find('.') {
        Some(dot) if dot > 0 => &file_name[..dot],
        _ => file_name,
    }
}

pub fn all_cache_files_played(file_names: &[String], played_ids: &HashSet<String>) -> bool {
    if file_names.is_empty() {
        return false;
    }
    file_names
        .iter()
        .all(|name| played_ids.contains(cache_id_for_file_name(name)))
}

fn is_leftover_rest(rest: &str) -> bool {
    // ^(video|f\d+(-\w+)?)\.
    if let Some(after) = rest.strip_prefix("video.") {
        let _ = after;
        return true;
    }
    let bytes = rest.as_bytes();
    if bytes.len() >= 3 && bytes[0] == b'f' {
        let mut i = 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == 1 {
            return false;
        }
        if i < bytes.len() && bytes[i] == b'-' {
            i += 1;
            let word_start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            if i == word_start {
                return false;
            }
        }
        return i < bytes.len() && bytes[i] == b'.';
    }
    false
}

/// Picks the best cached audio file for `id` at or above `min_tier`.
/// Partial downloads, per-format/video leftovers, and other ids never
/// count; untagged legacy files are served when nothing tagged qualifies.
pub fn pick_cached_audio(file_names: &[String], id: &str, min_tier: i32) -> Option<String> {
    let prefix = format!("{id}.");
    let mut best: Option<String> = None;
    let mut best_tier = 0i32;
    let mut untagged: Option<String> = None;
    for name in file_names {
        if !name.starts_with(&prefix) {
            continue;
        }
        let lower = name.to_lowercase();
        if lower.ends_with(".part") || lower.ends_with(".ytdl") {
            continue;
        }
        let rest = &name[prefix.len()..];
        if is_leftover_rest(rest) {
            continue;
        }
        // tagged: ^q([1-4])\.(.+)$
        let tier = if rest.len() >= 3
            && rest.as_bytes()[0] == b'q'
            && matches!(rest.as_bytes()[1], b'1'..=b'4')
            && rest.as_bytes()[2] == b'.'
        {
            Some((rest.as_bytes()[1] - b'0') as i32)
        } else {
            None
        };
        match tier {
            None => {
                if untagged.is_none() {
                    untagged = Some(name.clone());
                }
            }
            Some(tier) => {
                let group2 = &rest[3..];
                if is_leftover_rest(group2) {
                    continue;
                }
                if tier >= min_tier && tier > best_tier {
                    best = Some(name.clone());
                    best_tier = tier;
                }
            }
        }
    }
    best.or(untagged)
}

pub fn parse_stream_url(output: &[u8]) -> String {
    let text = String::from_utf8_lossy(output);
    for line in text.split('\n') {
        let trimmed = line.trim();
        let lower = trimmed.to_lowercase();
        if lower.starts_with("http://") || lower.starts_with("https://") {
            return trimmed.to_string();
        }
    }
    String::new()
}

#[derive(Clone, Debug)]
pub struct YtSearchCandidate {
    pub video_id: String,
    pub title: String,
    pub duration_sec: f64,
}

impl YtSearchCandidate {
    pub fn new(video_id: impl Into<String>, duration_sec: f64) -> Self {
        YtSearchCandidate {
            video_id: video_id.into(),
            title: String::new(),
            duration_sec,
        }
    }
}

/// First candidate whose duration fits `expected` (tolerance
/// max(15 s, 10%)), in search order. Unmeasured hits are a last resort
/// behind any measured fit. Unknown expected length: first hit wins.
pub fn pick_search_match(candidates: &[YtSearchCandidate], expected_duration_sec: i32) -> i32 {
    if expected_duration_sec <= 0 {
        return if candidates.is_empty() { -1 } else { 0 };
    }
    let tolerance = f64::max(15.0, expected_duration_sec as f64 * 0.10);
    let mut unmeasured = -1i32;
    for (i, cand) in candidates.iter().enumerate() {
        if cand.duration_sec <= 0.0 {
            if unmeasured < 0 {
                unmeasured = i as i32;
            }
            continue;
        }
        if (cand.duration_sec - expected_duration_sec as f64).abs() <= tolerance {
            return i as i32;
        }
    }
    unmeasured
}

fn strip_topic_suffix(artist: &str) -> String {
    // QRegularExpression "\\s*-\\s*Topic$" (case-sensitive).
    let trimmed = artist.trim_end();
    let Some(idx) = trimmed.rfind("Topic") else {
        return artist.to_string();
    };
    if idx + "Topic".len() != trimmed.len() {
        return artist.to_string();
    }
    let before = &trimmed[..idx];
    let before_trimmed = before.trim_end();
    if let Some(dash_pos) = before_trimmed.rfind('-') {
        let between = &before_trimmed[dash_pos + 1..];
        if between.trim().is_empty() {
            return before_trimmed[..dash_pos].trim_end().to_string();
        }
    }
    artist.to_string()
}

/// Parses `yt-dlp --dump-single-json` search output into tracks.
/// Tolerant: non-object roots error; empty ids skipped.
pub fn parse_search_json(json: &[u8]) -> Result<Vec<Track>, String> {
    let value: Value =
        serde_json::from_slice(json).map_err(|e| format!("invalid yt-dlp JSON: {e}"))?;
    let Some(root) = value.as_object() else {
        return Err("yt-dlp output is not a JSON object".into());
    };
    let entries = root
        .get("entries")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let mut tracks = Vec::with_capacity(entries.len());
    for entry in &entries {
        let Some(obj) = entry.as_object() else {
            continue;
        };
        let id = obj
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        if id.is_empty() {
            continue;
        }
        let get_str = |key: &str| {
            obj.get(key)
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string()
        };
        let mut artist = strip_topic_suffix(&get_str("uploader"));
        if artist.is_empty() {
            artist = strip_topic_suffix(&get_str("channel"));
        }
        let duration = obj.get("duration").and_then(|v| v.as_f64()).unwrap_or(0.0) as i32;
        let thumbs: Vec<String> = obj
            .get("thumbnails")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|t| t.as_object())
                    .filter_map(|o| o.get("url").and_then(|u| u.as_str()).map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        let mut artwork = thumbs
            .iter()
            .find(|u| u.contains("hqdefault"))
            .cloned()
            .unwrap_or_default();
        if artwork.is_empty() {
            artwork = thumbs.last().cloned().unwrap_or_default();
        }
        if artwork.is_empty() {
            artwork = get_str("thumbnail");
        }
        if artwork.is_empty() {
            artwork = format!("https://i.ytimg.com/vi/{id}/mqdefault.jpg");
        }
        tracks.push(Track {
            source: TrackSource::YouTube,
            id,
            title: get_str("title"),
            artist,
            duration_sec: duration,
            artwork_url: artwork,
            ..Default::default()
        });
    }
    Ok(tracks)
}

// ---------------------------------------------------------------------------
// Tool discovery (injectable env for tests)
// ---------------------------------------------------------------------------

fn path_exists(p: &Path) -> bool {
    p.is_file()
}

fn find_on_path(var: impl Fn(&str) -> Option<String>, exe_name: &str) -> Option<PathBuf> {
    let path_var = var("PATH")?;
    for dir in std::env::split_paths(Path::new(&path_var).as_os_str()) {
        let candidate = dir.join(exe_name);
        if path_exists(&candidate) {
            return Some(candidate);
        }
    }
    None
}

/// Shared discovery order for yt-dlp/ffmpeg (both resolvers in the C++ use
/// the same ladder): env override → updater-managed tools dir → PATH →
/// WinGet Links → Scoop → Chocolatey → app dir → WinGet Packages globs.
pub fn find_tool_in(
    var: impl Fn(&str) -> Option<String>,
    env_name: &str,
    exe_name: &str,
    app_dir: &Path,
    package_patterns: &[&str],
) -> Option<PathBuf> {
    if let Some(env_path) = var(env_name) {
        let candidate = PathBuf::from(&env_path);
        if path_exists(&candidate) {
            return Some(candidate);
        }
    }
    if let Some(local) = var("LOCALAPPDATA") {
        let managed = Path::new(&local)
            .join("Moodify")
            .join("tools")
            .join(exe_name);
        if path_exists(&managed) {
            return Some(managed);
        }
    }
    if let Some(on_path) = find_on_path(&var, exe_name) {
        return Some(on_path);
    }
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(local) = var("LOCALAPPDATA") {
        candidates.push(
            Path::new(&local)
                .join("Microsoft")
                .join("WinGet")
                .join("Links")
                .join(exe_name),
        );
    }
    if let Some(profile) = var("USERPROFILE") {
        candidates.push(
            Path::new(&profile)
                .join("scoop")
                .join("shims")
                .join(exe_name),
        );
    }
    candidates.push(PathBuf::from(format!(
        "C:/ProgramData/chocolatey/bin/{exe_name}"
    )));
    candidates.push(app_dir.join(exe_name));
    for candidate in candidates {
        if path_exists(&candidate) {
            return Some(candidate);
        }
    }
    if let Some(local) = var("LOCALAPPDATA") {
        let packages = Path::new(&local)
            .join("Microsoft")
            .join("WinGet")
            .join("Packages");
        if let Ok(entries) = std::fs::read_dir(&packages) {
            let mut dirs: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect();
            dirs.sort();
            for dir in dirs {
                let name = dir.file_name().unwrap_or_default().to_string_lossy();
                if package_patterns.iter().any(|pat| name.starts_with(pat)) {
                    // yt-dlp: <pkg>/yt-dlp.exe ; ffmpeg: <pkg>/ffmpeg-*/bin/ffmpeg.exe
                    let direct = dir.join(exe_name);
                    if path_exists(&direct) {
                        return Some(direct);
                    }
                    if let Ok(subs) = std::fs::read_dir(&dir) {
                        let mut subdirs: Vec<PathBuf> = subs
                            .flatten()
                            .map(|e| e.path())
                            .filter(|p| p.is_dir())
                            .collect();
                        subdirs.sort();
                        for sub in subdirs {
                            if sub
                                .file_name()
                                .unwrap_or_default()
                                .to_string_lossy()
                                .starts_with("ffmpeg-")
                            {
                                let exe = sub.join("bin").join(exe_name);
                                if path_exists(&exe) {
                                    return Some(exe);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    None
}

pub fn find_yt_dlp() -> Option<PathBuf> {
    let app_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|p| p.to_path_buf()))
        .unwrap_or_default();
    find_tool_in(
        |k| std::env::var(k).ok(),
        "YTDLP_PATH",
        if cfg!(windows) { "yt-dlp.exe" } else { "yt-dlp" },
        &app_dir,
        &["yt-dlp.yt-dlp_"],
    )
}

pub fn find_ffmpeg() -> Option<PathBuf> {
    let app_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|p| p.to_path_buf()))
        .unwrap_or_default();
    find_tool_in(
        |k| std::env::var(k).ok(),
        "FFMPEG_PATH",
        if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" },
        &app_dir,
        &["Gyan.FFmpeg"],
    )
}

pub fn cache_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("MusicPlayer"));
    base.join("MusicPlayer")
        .join("MusicPlayer")
        .join("cache")
        .join(CACHE_SUBDIR)
}

// ---------------------------------------------------------------------------
// Subprocess runners
// ---------------------------------------------------------------------------

/// GUI build: never flash a console window for yt-dlp subprocesses.
fn hide_console(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    #[cfg(not(windows))]
    let _ = cmd;
}

/// Collects a pipe on its own thread. The child blocks once a pipe fills
/// up, so both have to be drained while it is still running.
fn drain(
    pipe: Option<impl std::io::Read + Send + 'static>,
) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_end(&mut bytes);
        }
        bytes
    })
}

fn run_with_timeout(
    mut cmd: Command,
    timeout: Duration,
) -> Result<(bool, Vec<u8>, Vec<u8>), YtDlpError> {
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    hide_console(&mut cmd);
    let mut child = cmd.spawn()?;
    let stdout = drain(child.stdout.take());
    let stderr = drain(child.stderr.take());
    let started = Instant::now();
    loop {
        match child.try_wait()? {
            Some(status) => {
                let out = stdout.join().unwrap_or_default();
                let err = stderr.join().unwrap_or_default();
                return Ok((status.success(), out, err));
            }
            None => {
                if started.elapsed() > timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(YtDlpError::Failed(format!(
                        "yt-dlp timed out after {}s",
                        timeout.as_secs()
                    )));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

/// `yt-dlp -g -f <fmt> --no-warnings --no-playlist <watch-url>` (30 s).
pub fn resolve_stream_url_exe(
    exe: &Path,
    video_id: &str,
    quality_index: i32,
) -> Result<String, YtDlpError> {
    let mut cmd = Command::new(exe);
    cmd.args([
        "-g",
        "-f",
        &audio_format_for_quality(quality_index),
        "--no-warnings",
        "--no-playlist",
        &format!("https://www.youtube.com/watch?v={video_id}"),
    ]);
    let (_ok, out, err) = run_with_timeout(cmd, Duration::from_secs(30))?;
    let url = parse_stream_url(&out);
    if url.is_empty() {
        return Err(YtDlpError::Failed(format!(
            "no stream URL from yt-dlp: {}",
            String::from_utf8_lossy(&err).trim()
        )));
    }
    Ok(url)
}

pub fn resolve_stream_url(video_id: &str, quality_index: i32) -> Result<String, YtDlpError> {
    let exe = find_yt_dlp().ok_or(YtDlpError::NotFound)?;
    resolve_stream_url_exe(&exe, video_id, quality_index)
}

/// Download args (audio by default; video selector + mp4 merge when
/// `video` is set), verbatim from `YtDlp::startDownload`/`downloadVideo`.
pub fn download_args(
    video_id: &str,
    output_template: &str,
    quality_index: i32,
    video: bool,
    sponsor_block_remove: bool,
) -> Vec<String> {
    let mut args: Vec<String> = Vec::new();
    if video {
        args.push("-f".into());
        args.push(
            "bv*[height<=720][ext=mp4][vcodec^=avc]+ba[ext=m4a]/b[height<=720][ext=mp4][vcodec^=avc]/bv*[height<=480][ext=mp4][vcodec^=avc]+ba[ext=m4a]/b[height<=480][ext=mp4][vcodec^=avc]/best[height<=720][vcodec^=avc]"
                .into(),
        );
        args.push("--merge-output-format".into());
        args.push("mp4".into());
    } else {
        args.push("-f".into());
        args.push(audio_format_for_quality(quality_index));
    }
    args.push("--no-playlist".into());
    args.push("--no-warnings".into());
    args.push("--newline".into());
    args.push("--continue".into());
    if sponsor_block_remove {
        args.push("--sponsorblock-remove".into());
        args.push("sponsor,intro,outro,selfpromo,interaction".into());
    }
    args.push("-o".into());
    args.push(output_template.into());
    args.push(format!("https://www.youtube.com/watch?v={video_id}"));
    args
}

pub fn download_audio_exe(
    exe: &Path,
    video_id: &str,
    output_template: &str,
    quality_index: i32,
    sponsor_block_remove: bool,
) -> Result<(), YtDlpError> {
    download_audio_exe_with(
        exe,
        video_id,
        output_template,
        quality_index,
        sponsor_block_remove,
        &mut |_| true,
    )
}

/// Like [`download_audio_exe`], reporting percent complete. Returning
/// `false` from `progress` stops the download.
pub fn download_audio_exe_with(
    exe: &Path,
    video_id: &str,
    output_template: &str,
    quality_index: i32,
    sponsor_block_remove: bool,
    progress: &mut dyn FnMut(f32) -> bool,
) -> Result<(), YtDlpError> {
    let args = download_args(
        video_id,
        output_template,
        quality_index,
        false,
        sponsor_block_remove,
    );
    let mut cmd = Command::new(exe);
    cmd.args(&args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    hide_console(&mut cmd);
    let mut child = cmd.spawn()?;
    let stderr = drain(child.stderr.take());
    use std::io::{BufRead, BufReader};
    if let Some(stdout) = child.stdout.take() {
        let reader = BufReader::new(stdout);
        for line in reader.lines().map_while(Result::ok) {
            if let Some(bps) = parse_progress_speed(&line) {
                note_download_speed(bps);
            }
            if !progress(parse_progress_percent(&line).unwrap_or(0.)) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(YtDlpError::Failed("cancelled".into()));
            }
        }
    }
    let status = child.wait()?;
    if status.success() {
        Ok(())
    } else {
        let err = stderr.join().unwrap_or_default();
        Err(YtDlpError::Failed(format!(
            "yt-dlp download exited with {status}: {}",
            String::from_utf8_lossy(&err).trim()
        )))
    }
}

/// Parses yt-dlp progress lines like `[download]  84.4% of ...`.
pub fn parse_progress_percent(line: &str) -> Option<f32> {
    let rest = line.strip_prefix("[download]")?;
    rest.split_once('%')?.0.trim().parse().ok()
}

/// Re-encodes audio the player cannot decode (such as WebM/Opus) to M4A.
pub fn convert_to_m4a(ffmpeg: &Path, src: &Path, dest: &Path) -> Result<(), YtDlpError> {
    let mut cmd = Command::new(ffmpeg);
    cmd.args(["-nostdin", "-v", "error", "-y", "-i"])
        .arg(src)
        .args(["-vn", "-c:a", "aac", "-b:a", "192k", "-f", "ipod"])
        .arg(dest);
    let (ok, _, err) = run_with_timeout(cmd, Duration::from_secs(300))?;
    if ok {
        Ok(())
    } else {
        Err(YtDlpError::Failed(format!(
            "ffmpeg: {}",
            String::from_utf8_lossy(&err).trim()
        )))
    }
}

/// Parses yt-dlp progress speeds like `... at 1.23MiB/s ...`.
pub fn parse_progress_speed(line: &str) -> Option<f64> {
    let marker = " at ";
    let start = line.rfind(marker)? + marker.len();
    let rest = &line[start..];
    let (value, mult) = if let Some(v) = rest.strip_suffix("KiB/s") {
        (v, 1024.0)
    } else if let Some(v) = rest.strip_suffix("MiB/s") {
        (v, 1024.0 * 1024.0)
    } else if let Some(v) = rest.strip_suffix("GiB/s") {
        (v, 1024.0 * 1024.0 * 1024.0)
    } else {
        (rest.strip_suffix("B/s")?, 1.0)
    };
    value.trim().parse::<f64>().ok().map(|v| v * mult)
}

/// `yt-dlp --flat-playlist --dump-single-json --no-warnings ytsearch<N>:<q>` (60 s).
pub fn search_exe(exe: &Path, query: &str, max_results: i32) -> Result<Vec<Track>, YtDlpError> {
    let mut cmd = Command::new(exe);
    cmd.args([
        "--flat-playlist",
        "--dump-single-json",
        "--no-warnings",
        &format!("ytsearch{max_results}:{query}"),
    ]);
    let (_ok, out, err) = run_with_timeout(cmd, Duration::from_secs(60))?;
    parse_search_json(&out).map_err(|e| {
        YtDlpError::Failed(format!(
            "{e} (stderr: {})",
            String::from_utf8_lossy(&err).trim()
        ))
    })
}

// ---------------------------------------------------------------------------
// Cache cycle (800 MiB cap / all-played restart)
// ---------------------------------------------------------------------------

pub fn list_cache_file_names(dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|e| e.path().is_file())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect()
}

fn dir_total_bytes(dir: &Path) -> i64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .filter_map(|e| e.metadata().ok())
        .map(|m| m.len() as i64)
        .sum()
}

/// Clears the whole cache when it exceeds [`MAX_CACHE_BYTES`] or every
/// cached file has been played. Locked files survive (removal fails
/// silently), exactly like the C++ cycle. Returns true when cleared.
pub fn maybe_cycle_cache(dir: &Path, played_ids: &HashSet<String>) -> bool {
    let names = list_cache_file_names(dir);
    if names.is_empty() {
        return false;
    }
    let over_cap = dir_total_bytes(dir) > MAX_CACHE_BYTES;
    if over_cap || all_cache_files_played(&names, played_ids) {
        for name in &names {
            let _ = std::fs::remove_file(dir.join(name));
        }
        log_cycle(dir, over_cap);
        true
    } else {
        false
    }
}

fn log_cycle(dir: &Path, over_cap: bool) {
    eprintln!(
        "YtDlp cache cycle: {} — cleared {}",
        if over_cap {
            "800 MiB cap reached"
        } else {
            "every cached song has been played"
        },
        dir.display()
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_subprocess_output_does_not_block() {
        // Far more than any default pipe buffer, on both streams.
        #[cfg(windows)]
        let cmd = {
            let mut cmd = Command::new("cmd");
            cmd.args([
                "/D",
                "/C",
                "for /L %i in (1,1,3000) do @(echo 0123456789012345678901234567890123456789& echo 0123456789012345678901234567890123456789 1>&2)",
            ]);
            cmd
        };
        #[cfg(not(windows))]
        let cmd = {
            let mut cmd = Command::new("sh");
            cmd.args(["-c", "head -c 200000 /dev/zero; head -c 200000 /dev/zero >&2"]);
            cmd
        };
        let (ok, out, err) = run_with_timeout(cmd, Duration::from_secs(20)).unwrap();
        assert!(ok);
        assert!(out.len() > 100_000 && err.len() > 100_000);
    }
}
