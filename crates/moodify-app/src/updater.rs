//! GitHub Releases update checker, downloader and iOS-style update sheet.

use super::*;
use rust_glass::accessibility::Role;
use moodify_spotify::user_data;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
const RELEASES_API: &str =
    "https://api.github.com/repos/Novencry/Moodify-Music-Streaming-plaform-Rust/releases/latest";
const MAX_UPDATE_BYTES: u64 = 400 * 1024 * 1024;
/// Helper programs that ship beside the app in every release package.
pub(super) const TOOLS: [&str; 2] = if cfg!(windows) {
    ["yt-dlp.exe", "ffmpeg.exe"]
} else {
    ["yt-dlp", "ffmpeg"]
};

fn staged_tool(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}.update"))
}

/// Unpacks a bundled tool next to the app. A tool that can't be staged is
/// skipped: the app update itself must not fail because of it.
#[cfg(any(target_os = "windows", target_os = "linux", test))]
fn stage_tool(dir: &Path, name: &str, entry: &mut impl Read) {
    let stage = staged_tool(dir, name);
    if fs::File::create(&stage)
        .and_then(|mut out| std::io::copy(entry, &mut out))
        .is_err()
    {
        let _ = fs::remove_file(&stage);
    }
}

/// Swaps staged tools in; one that is still running keeps its old version.
fn place_tools(dir: &Path) {
    for name in TOOLS {
        let stage = staged_tool(dir, name);
        if !stage.is_file() {
            continue;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&stage, fs::Permissions::from_mode(0o755));
        }
        if fs::rename(&stage, dir.join(name)).is_err() {
            let _ = fs::remove_file(&stage);
        }
    }
}

fn discard_tools(dir: &Path) {
    for name in TOOLS {
        let _ = fs::remove_file(staged_tool(dir, name));
    }
}

#[derive(Clone, Debug, serde::Deserialize)]
struct AssetJson {
    name: String,
    browser_download_url: String,
    size: u64,
}

#[derive(Clone, Debug, serde::Deserialize)]
struct ReleaseJson {
    tag_name: String,
    #[serde(default)]
    assets: Vec<AssetJson>,
}

#[derive(Clone, Debug)]
struct UpdateRelease {
    version: String,
    asset: String,
    url: String,
    size: u64,
    sha256: String,
}

fn parse_version(raw: &str) -> (u32, u32, u32) {
    let raw = raw
        .trim()
        .trim_start_matches("combined-")
        .trim_start_matches(['v', 'V']);
    let core = raw.split(['-', '+']).next().unwrap_or("");
    let mut parts = core.split('.').map(|p| p.parse::<u32>().unwrap_or(0));
    (
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    )
}

pub(super) fn version_newer(latest: &str, current: &str) -> bool {
    parse_version(latest) > parse_version(current)
}

fn checksum_from_sums(text: &str, asset: &str) -> Option<String> {
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        let Some(hash) = fields.next() else { continue };
        let Some(name) = fields.next() else { continue };
        let name = name.trim_start_matches('*');
        if name == asset && hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

#[cfg(target_os = "windows")]
fn asset_name(_version: &str) -> String {
    "Moodify-windows-x64.zip".into()
}

#[cfg(target_os = "linux")]
fn asset_name(_version: &str) -> String {
    "Moodify-linux-x64.tar.gz".into()
}

#[cfg(target_os = "macos")]
fn asset_name(version: &str) -> String {
    format!("Moodify-{version}-macos-universal.zip")
}

#[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
fn asset_name(version: &str) -> String {
    format!("Moodify-{version}-linux-x86_64")
}

fn http_client(seconds: u64) -> Result<reqwest::blocking::Client, String> {
    reqwest::blocking::Client::builder()
        .user_agent(format!("Moodify/{CURRENT_VERSION}"))
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(seconds))
        .build()
        .map_err(|e| format!("network client: {e}"))
}

fn fetch_latest() -> Result<Option<UpdateRelease>, String> {
    let client = http_client(18)?;
    let release: ReleaseJson = client
        .get(RELEASES_API)
        .header("Accept", "application/vnd.github+json")
        .header("Cache-Control", "no-cache")
        .send()
        .map_err(|e| format!("update check: {e}"))?
        .error_for_status()
        .map_err(|e| format!("update check: {e}"))?
        .json()
        .map_err(|e| format!("update check: {e}"))?;
    if !version_newer(&release.tag_name, CURRENT_VERSION) {
        return Ok(None);
    }
    let tag = release.tag_name.trim().to_string();
    let version = tag
        .trim_start_matches("combined-")
        .trim_start_matches(['v', 'V'])
        .to_string();
    let wanted = asset_name(&version);
    let asset = release
        .assets
        .iter()
        .find(|a| a.name == wanted)
        .ok_or_else(|| format!("release {} has no asset {wanted}", release.tag_name))?;
    if asset.size == 0 || asset.size > MAX_UPDATE_BYTES {
        return Err("release asset has an invalid size".into());
    }
    let sums_asset = release
        .assets
        .iter()
        .find(|a| a.name == "SHA256SUMS.txt")
        .ok_or("release has no SHA256SUMS.txt")?;
    let sums = client
        .get(&sums_asset.browser_download_url)
        .send()
        .map_err(|e| format!("checksum download: {e}"))?
        .error_for_status()
        .map_err(|e| format!("checksum download: {e}"))?
        .text()
        .map_err(|e| format!("checksum download: {e}"))?;
    let sha256 = checksum_from_sums(&sums, &asset.name)
        .ok_or_else(|| format!("no checksum for {}", asset.name))?;
    let _ = tag;
    Ok(Some(UpdateRelease {
        version,
        asset: asset.name.clone(),
        url: asset.browser_download_url.clone(),
        size: asset.size,
        sha256,
    }))
}

fn update_dir() -> PathBuf {
    user_data::data_dir().join("updates")
}

fn unique_suffix() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
        ^ (std::process::id() as u128)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn dir_writable(dir: &Path) -> bool {
    if fs::create_dir_all(dir).is_err() {
        return false;
    }
    let probe = dir.join(format!(".moodify-write-{}", unique_suffix()));
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(f) => {
            drop(f);
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

struct DownloadProgress {
    bytes: AtomicU64,
    paused: AtomicBool,
    cancel: AtomicBool,
}

#[allow(dead_code)]
enum StagedInstall {
    ReplaceExe {
        stage: PathBuf,
        target: PathBuf,
        spawn: PathBuf,
        user_desktop: bool,
    },
    MacApp {
        new_app: PathBuf,
        target_app: PathBuf,
        script_dir: PathBuf,
    },
}

struct StagedUpdate {
    install: StagedInstall,
    cleanup: bool,
}

impl Drop for StagedUpdate {
    fn drop(&mut self) {
        if !self.cleanup {
            return;
        }
        match &self.install {
            StagedInstall::ReplaceExe { stage, .. } => {
                let _ = fs::remove_file(stage);
                if let Some(dir) = stage.parent() {
                    discard_tools(dir);
                }
            }
            StagedInstall::MacApp {
                new_app,
                script_dir,
                ..
            } => {
                let _ = fs::remove_dir_all(new_app);
                let _ = fs::remove_dir_all(script_dir);
            }
        }
    }
}

fn download_to_part(
    release: &UpdateRelease,
    part: &Path,
    progress: &DownloadProgress,
) -> Result<(), String> {
    if let Some(parent) = part.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("updates folder: {e}"))?;
    }
    let client = http_client(1800)?;
    let mut response = client
        .get(&release.url)
        .send()
        .map_err(|e| format!("download: {e}"))?
        .error_for_status()
        .map_err(|e| format!("download: {e}"))?;
    let mut file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(part)
        .map_err(|e| format!("create update file: {e}"))?;
    let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        while progress.paused.load(Ordering::Relaxed) && !progress.cancel.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(50));
        }
        if progress.cancel.load(Ordering::Relaxed) {
            drop(file);
            let _ = fs::remove_file(part);
            return Err("Canceled".into());
        }
        let n = match response.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) => {
                drop(file);
                let _ = fs::remove_file(part);
                return Err(format!("download: {e}"));
            }
        };
        total = total.saturating_add(n as u64);
        if total > release.size || total > MAX_UPDATE_BYTES {
            drop(file);
            let _ = fs::remove_file(part);
            return Err("Downloaded update has an unexpected size".into());
        }
        if let Err(e) = file.write_all(&buf[..n]) {
            drop(file);
            let _ = fs::remove_file(part);
            return Err(format!("write update: {e}"));
        }
        hash.update(&buf[..n]);
        progress.bytes.store(total, Ordering::Relaxed);
    }
    if let Err(e) = file.sync_all() {
        drop(file);
        let _ = fs::remove_file(part);
        return Err(format!("write update: {e}"));
    }
    drop(file);
    if total != release.size {
        let _ = fs::remove_file(part);
        return Err(format!(
            "Update size mismatch ({} vs {} bytes)",
            total, release.size
        ));
    }
    let hex: String = hash
        .finish()
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if hex != release.sha256 {
        let _ = fs::remove_file(part);
        return Err("Update checksum mismatch".into());
    }
    Ok(())
}

#[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
fn finalize_update(_r: &UpdateRelease, _part: &Path) -> Result<(PathBuf, PathBuf, bool), String> {
    Err("Automatic updates aren't supported on this platform".into())
}

#[cfg(target_os = "windows")]
fn finalize_update(_r: &UpdateRelease, part: &Path) -> Result<(PathBuf, PathBuf, bool), String> {
    let exe = std::env::current_exe().map_err(|e| format!("current exe: {e}"))?;
    let stage = exe.with_file_name(format!(
        "{}.{}.update",
        exe.file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("Moodify.exe"),
        unique_suffix()
    ));
    let dir = exe.parent().ok_or("invalid app location")?;
    // The release asset is a zip containing Moodify.exe and its tools.
    let file = fs::File::open(part).map_err(|e| format!("open update archive: {e}"))?;
    let mut archive =
        zip::ZipArchive::new(file).map_err(|e| format!("open update archive: {e}"))?;
    let mut extracted = false;
    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| format!("read update archive: {e}"))?;
        if entry.name().ends_with("Moodify.exe") {
            let mut out =
                fs::File::create(&stage).map_err(|e| format!("stage update: {e}"))?;
            std::io::copy(&mut entry, &mut out)
                .map_err(|e| format!("extract update: {e}"))?;
            extracted = true;
        } else if let Some(tool) = TOOLS.into_iter().find(|t| *t == entry.name()) {
            stage_tool(dir, tool, &mut entry);
        }
    }
    let _ = fs::remove_file(part);
    if !extracted {
        let _ = fs::remove_file(&stage);
        discard_tools(dir);
        return Err("Update archive has no Moodify.exe".into());
    }
    Ok((stage, exe, false))
}

#[cfg(target_os = "linux")]
fn finalize_update(_r: &UpdateRelease, part: &Path) -> Result<(PathBuf, PathBuf, bool), String> {
    use std::os::unix::fs::PermissionsExt;
    let exe = std::env::current_exe().map_err(|e| format!("current exe: {e}"))?;
    let appimage = std::env::var_os("APPIMAGE")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let (target, user_desktop) = if let Some(app) = appimage {
        (app, false)
    } else if exe.parent().is_some_and(dir_writable)
        && exe.parent().is_some_and(|p| p != Path::new("/usr/bin"))
        && exe.parent().is_some_and(|p| p != Path::new("/usr/sbin"))
    {
        (exe.clone(), false)
    } else {
        (update_dir().join("Moodify"), true)
    };
    let parent = target
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(update_dir);
    fs::create_dir_all(&parent).map_err(|e| format!("updates folder: {e}"))?;
    let stage = parent.join(format!(
        ".{}.{}.update",
        target
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("Moodify"),
        unique_suffix()
    ));
    // The release asset is a tar.gz containing the Moodify binary
    // (in a Moodify-linux-x64/ folder) and its tools.
    let extracted = (|| -> Result<(), String> {
        let file = fs::File::open(part).map_err(|e| format!("open update archive: {e}"))?;
        let gz = flate2::read::GzDecoder::new(file);
        let mut archive = tar::Archive::new(gz);
        let entries = archive
            .entries()
            .map_err(|e| format!("read update archive: {e}"))?;
        let mut found = false;
        for entry in entries {
            let mut entry = entry.map_err(|e| format!("read update archive: {e}"))?;
            let name = entry
                .path()
                .ok()
                .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                .unwrap_or_default();
            if name == "Moodify" {
                let mut out =
                    fs::File::create(&stage).map_err(|e| format!("stage update: {e}"))?;
                std::io::copy(&mut entry, &mut out)
                    .map_err(|e| format!("extract update: {e}"))?;
                found = true;
            } else if let Some(tool) = TOOLS.into_iter().find(|t| *t == name) {
                stage_tool(&parent, tool, &mut entry);
            }
        }
        if found {
            Ok(())
        } else {
            Err("Update archive has no Moodify binary".into())
        }
    })();
    let _ = fs::remove_file(part);
    if extracted.is_err() {
        let _ = fs::remove_file(&stage);
        discard_tools(&parent);
    }
    extracted?;
    let _ = fs::set_permissions(&stage, fs::Permissions::from_mode(0o755));
    Ok((stage, target, user_desktop))
}

#[cfg(target_os = "macos")]
fn mac_app_bundle() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| format!("current exe: {e}"))?;
    for ancestor in exe.ancestors() {
        if ancestor.extension().and_then(|e| e.to_str()) == Some("app") {
            return Ok(ancestor.to_path_buf());
        }
    }
    Err("Moodify is not running from a .app bundle".into())
}

#[cfg(target_os = "macos")]
fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

#[cfg(target_os = "macos")]
fn finalize_update(r: &UpdateRelease, part: &Path) -> Result<StagedInstall, String> {
    let work = update_dir();
    fs::create_dir_all(&work).map_err(|e| format!("updates folder: {e}"))?;
    let extract = work.join(format!("extract-{}", unique_suffix()));
    fs::create_dir_all(&extract).map_err(|e| format!("updates folder: {e}"))?;
    let status = std::process::Command::new("/usr/bin/ditto")
        .args(["-x", "-k"])
        .arg(part)
        .arg(&extract)
        .status()
        .map_err(|e| format!("unzip update: {e}"))?;
    if !status.success() {
        let _ = fs::remove_dir_all(&extract);
        let _ = fs::remove_file(part);
        return Err("Couldn't unpack the update".into());
    }
    let mut app = None;
    if let Ok(entries) = fs::read_dir(&extract) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("app") {
                app = Some(path);
                break;
            }
        }
    }
    let Some(found) = app else {
        let _ = fs::remove_dir_all(&extract);
        let _ = fs::remove_file(part);
        return Err("Update archive has no Moodify.app".into());
    };
    let new_app = work.join(format!("Moodify-{}.app", r.version));
    if new_app.exists() {
        let _ = fs::remove_dir_all(&new_app);
    }
    fs::rename(&found, &new_app).map_err(|e| format!("stage app: {e}"))?;
    let _ = fs::remove_dir_all(&extract);
    let _ = fs::remove_file(part);

    let current = mac_app_bundle()?;
    let parent = current.parent().ok_or("invalid app location")?;
    let target_app = if dir_writable(parent) {
        current
    } else {
        let home = std::env::var("HOME").map_err(|_| "HOME is not set")?;
        let fallback = PathBuf::from(home).join("Applications").join("Moodify.app");
        fs::create_dir_all(fallback.parent().unwrap_or(Path::new("/Applications")))
            .map_err(|e| format!("Applications folder: {e}"))?;
        fallback
    };
    let script_dir = work.join(format!("helper-{}", unique_suffix()));
    fs::create_dir_all(&script_dir).map_err(|e| format!("updates folder: {e}"))?;
    let script = script_dir.join("update.sh");
    let content = format!(
        "#!/bin/sh\nwhile kill -0 {} 2>/dev/null; do sleep 0.2; done\nrm -rf {}\nmkdir -p \"$(dirname {})\"\nmv {} {} || exit 1\nopen {}\nrm -rf {}\n",
        std::process::id(),
        sh_quote(&target_app.to_string_lossy()),
        sh_quote(&target_app.to_string_lossy()),
        sh_quote(&new_app.to_string_lossy()),
        sh_quote(&target_app.to_string_lossy()),
        sh_quote(&target_app.to_string_lossy()),
        sh_quote(&script_dir.to_string_lossy()),
    );
    fs::write(&script, content).map_err(|e| format!("write updater helper: {e}"))?;
    Ok(StagedInstall::MacApp {
        new_app,
        target_app,
        script_dir,
    })
}

#[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
fn stage_update(
    r: &UpdateRelease,
    part: &Path,
    _progress: &DownloadProgress,
) -> Result<StagedUpdate, String> {
    let (stage, target, desktop) = finalize_update(r, part)?;
    Ok(StagedUpdate {
        install: StagedInstall::ReplaceExe {
            stage,
            target,
            spawn: target.clone(),
            user_desktop: desktop,
        },
        cleanup: true,
    })
}

#[cfg(any(target_os = "windows", target_os = "linux"))]
fn stage_update(
    _r: &UpdateRelease,
    part: &Path,
    _progress: &DownloadProgress,
) -> Result<StagedUpdate, String> {
    let (stage, target, user_desktop) = finalize_update(_r, part)?;
    let spawn = target.clone();
    Ok(StagedUpdate {
        install: StagedInstall::ReplaceExe {
            stage,
            target,
            spawn,
            user_desktop,
        },
        cleanup: true,
    })
}

#[cfg(target_os = "macos")]
fn stage_update(
    r: &UpdateRelease,
    part: &Path,
    _progress: &DownloadProgress,
) -> Result<StagedUpdate, String> {
    Ok(StagedUpdate {
        install: finalize_update(r, part)?,
        cleanup: true,
    })
}

fn download_update(r: &UpdateRelease, progress: &DownloadProgress) -> Result<StagedUpdate, String> {
    let part = update_dir().join(format!("{}.{}.part", r.asset, unique_suffix()));
    download_to_part(r, &part, progress)?;
    match stage_update(r, &part, progress) {
        Ok(staged) => Ok(staged),
        Err(e) => {
            let _ = fs::remove_file(&part);
            Err(e)
        }
    }
}

#[cfg(target_os = "linux")]
fn write_user_desktop(exe: &Path) {
    let base = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|h| PathBuf::from(h).join(".local").join("share"))
        });
    let Some(base) = base else { return };
    let dir = base.join("applications");
    if fs::create_dir_all(&dir).is_err() {
        return;
    }
    let exec = exe.to_string_lossy().replace('"', "\\\"");
    let text = format!(
        "[Desktop Entry]\nType=Application\nName=Moodify\nComment=Music player\nExec=\"{exec}\"\nIcon=moodify\nTerminal=false\nCategories=AudioVideo;Audio;Player;\n"
    );
    let _ = fs::write(dir.join("moodify.desktop"), text);
}

fn prune_previous() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let Some(dir) = exe.parent() else { return };
    let Some(name) = exe.file_name().and_then(|s| s.to_str()) else {
        return;
    };
    let prefix = format!("{name}.");
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let file = entry.file_name();
        let Some(name) = file.to_str() else { continue };
        if name.starts_with(&prefix) && name.ends_with(".previous") {
            let _ = fs::remove_file(entry.path());
        }
    }
}

impl StagedUpdate {
    fn install(&mut self) -> Result<(), String> {
        match &self.install {
            StagedInstall::ReplaceExe {
                stage,
                target,
                spawn,
                user_desktop,
            } => {
                let backup = target.with_file_name(format!(
                    "{}.{}.previous",
                    target
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("Moodify"),
                    unique_suffix()
                ));
                if target.exists() {
                    fs::rename(target, &backup).map_err(|e| format!("replace old version: {e}"))?;
                }
                if let Err(e) = fs::rename(stage, target) {
                    if backup.exists() {
                        let _ = fs::rename(&backup, target);
                    }
                    return Err(format!("install update: {e}"));
                }
                if let Some(dir) = target.parent() {
                    place_tools(dir);
                }
                if let Err(e) = std::process::Command::new(spawn)
                    .arg("--replace-instance")
                    .spawn()
                {
                    let _ = fs::remove_file(target);
                    if backup.exists() {
                        let _ = fs::rename(&backup, target);
                    }
                    return Err(format!("launch updated version: {e}"));
                }
                #[cfg(target_os = "linux")]
                if *user_desktop {
                    write_user_desktop(target);
                }
                #[cfg(not(target_os = "linux"))]
                let _ = user_desktop;
                self.cleanup = false;
                Ok(())
            }
            StagedInstall::MacApp {
                new_app,
                target_app,
                script_dir,
            } => {
                let script = script_dir.join("update.sh");
                std::process::Command::new("/bin/sh")
                    .arg(&script)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                    .map_err(|e| format!("launch updater helper: {e}"))?;
                self.cleanup = false;
                let _ = (new_app, target_app);
                Ok(())
            }
        }
    }
}

struct Transfer {
    progress: Arc<DownloadProgress>,
    rx: Receiver<Result<StagedUpdate, String>>,
}

pub struct Updater {
    check_rx: Option<Receiver<Result<Option<UpdateRelease>, String>>>,
    manual: bool,
    offer: Option<UpdateRelease>,
    transfer: Option<Transfer>,
    ready: Option<StagedUpdate>,
    failed: Option<String>,
    status: String,
    opened: f64,
    closing_at: Option<f64>,
}

impl Default for Updater {
    fn default() -> Self {
        Self {
            check_rx: None,
            manual: false,
            offer: None,
            transfer: None,
            ready: None,
            failed: None,
            status: String::new(),
            opened: 0.,
            closing_at: None,
        }
    }
}

impl Drop for Updater {
    fn drop(&mut self) {
        if let Some(t) = &self.transfer {
            t.progress.cancel.store(true, Ordering::Relaxed);
        }
    }
}

impl Updater {
    pub fn check(&mut self, manual: bool) {
        if self.check_rx.is_some() || self.transfer.is_some() {
            return;
        }
        if self.offer.is_some() && self.closing_at.is_none() && manual {
            return;
        }
        if self.closing_at.is_some() {
            self.offer = None;
            self.closing_at = None;
        }
        self.failed = None;
        self.ready = None;
        self.status = "Checking for updates…".into();
        self.manual = manual;
        let (tx, rx) = mpsc::channel();
        self.check_rx = Some(rx);
        std::thread::spawn(move || {
            if !manual {
                std::thread::sleep(Duration::from_secs(2));
            }
            prune_previous();
            let _ = tx.send(fetch_latest());
        });
    }

    /// Called from Settings. Returns true when a check was started.
    pub fn check_now(&mut self) -> bool {
        if self.check_rx.is_some() || self.transfer.is_some() {
            return false;
        }
        self.check(true);
        true
    }

    pub fn visible(&self) -> bool {
        self.offer.is_some() && self.closing_at.is_none()
    }

    pub fn summary(&self) -> String {
        if self.check_rx.is_some() {
            return "Checking for updates…".into();
        }
        if let Some(t) = &self.transfer {
            let total = self.offer.as_ref().map_or(1, |r| r.size.max(1));
            let pct = (t.progress.bytes.load(Ordering::Relaxed) as f32 / total as f32 * 100.)
                .clamp(0., 100.);
            return format!("Downloading update… {:.0}%", pct);
        }
        if self.ready.is_some() {
            return "Update ready to install".into();
        }
        if self.failed.is_some() {
            return "Couldn’t update. Try again.".into();
        }
        if let Some(r) = &self.offer {
            if self.closing_at.is_none() {
                return format!("Update available: Moodify {}", r.version);
            }
        }
        if self.status.is_empty() {
            "Updates arrive through GitHub Releases".into()
        } else {
            self.status.clone()
        }
    }

    pub fn dismiss(&mut self, now: f64) {
        if self.offer.is_none() || self.closing_at.is_some() {
            return;
        }
        if let Some(t) = self.transfer.take() {
            t.progress.cancel.store(true, Ordering::Relaxed);
        }
        self.ready = None;
        self.failed = None;
        self.closing_at = Some(now);
    }

    fn start_download(&mut self, release: UpdateRelease) {
        if self.transfer.is_some() || self.ready.is_some() {
            return;
        }
        self.failed = None;
        let progress = Arc::new(DownloadProgress {
            bytes: AtomicU64::new(0),
            paused: AtomicBool::new(false),
            cancel: AtomicBool::new(false),
        });
        let (tx, rx) = mpsc::channel();
        let p = progress.clone();
        let r = release.clone();
        std::thread::spawn(move || {
            let _ = tx.send(download_update(&r, &p));
        });
        self.transfer = Some(Transfer { progress, rx });
    }

    pub fn show(&mut self, ctx: &mut Context, reduce: bool) -> bool {
        let now = ctx.time;
        // Poll the background update check.
        if self.check_rx.is_some() {
            let polled = match self.check_rx.as_ref().unwrap().try_recv() {
                Ok(r) => Some(Ok(r)),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => Some(Err("update check stopped".to_string())),
            };
            match polled {
                None => ctx.request_repaint_after(Duration::from_millis(120)),
                Some(result) => {
                    self.check_rx = None;
                    match result {
                        Ok(Ok(Some(release))) => {
                            self.status = format!("Update available: Moodify {}", release.version);
                            self.offer = Some(release);
                            self.opened = now;
                            self.closing_at = None;
                            self.failed = None;
                            self.ready = None;
                        }
                        Ok(Ok(None)) => {
                            self.status = "Moodify is up to date".into();
                            if self.manual {
                                ctx.toast(Some(Icon::Check), "Moodify is up to date");
                            }
                        }
                        Ok(Err(_)) | Err(_) => {
                            self.status = "Couldn’t check for updates".into();
                            if self.manual {
                                ctx.toast(Some(Icon::Warning), "Couldn’t check for updates");
                            }
                        }
                    }
                }
            }
        }
        // Poll the active download.
        if self.transfer.is_some() {
            let polled = match self.transfer.as_ref().unwrap().rx.try_recv() {
                Ok(r) => Some(r),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => Some(Err("update download stopped".to_string())),
            };
            match polled {
                None => ctx.request_repaint_after(Duration::from_millis(50)),
                Some(result) => {
                    self.transfer = None;
                    match result {
                        Ok(staged) => {
                            self.ready = Some(staged);
                            self.failed = None;
                            self.status = "Update ready to install".into();
                        }
                        Err(e) => {
                            self.failed = Some(e);
                            self.status = "Couldn’t download the update".into();
                        }
                    }
                }
            }
        }
        if self.offer.is_none() {
            return false;
        }
        let open = self.closing_at.is_none();
        let t = if reduce {
            if open {
                1.
            } else {
                0.
            }
        } else if let Some(start) = self.closing_at {
            (1. - stage::phase(now, start, 0.20)).clamp(0., 1.)
        } else {
            stage::phase(now, self.opened, 0.24)
        };
        if !open && t <= 0.001 {
            self.offer = None;
            self.closing_at = None;
            self.failed = None;
            self.ready = None;
            return false;
        }
        if t < 1. {
            ctx.request_repaint();
        }
        let release = self.offer.clone().unwrap();
        let screen = ctx.screen;
        let area = Rect::from_center_size(screen.center(), vec2(446., 274.));
        let layer = ctx.layer(Id::new("update-modal-scrim"), Order::Modal);
        ctx.interact(
            Id::new("update-modal-block"),
            screen,
            screen,
            layer,
            Sense::Click,
        );
        {
            let mut p = ctx.painter(layer, screen);
            if !reduce && t > 0.01 {
                p.blur(screen, 0., 16. * t);
            }
            p.fill(screen, 0., Color::black(0.48 * t));
        }
        let panel_rect = area.scale_from_center(1. - 0.05 * (1. - t), 1. - 0.05 * (1. - t));
        let mut clicked_primary = false;
        let mut clicked_secondary = false;
        let downloading = self.transfer.is_some();
        let ready = self.ready.is_some();
        let failed = self.failed.is_some();
        let fraction = self
            .offer
            .as_ref()
            .map(|r| {
                self.transfer.as_ref().map_or(0., |t| {
                    (t.progress.bytes.load(Ordering::Relaxed) as f32 / r.size.max(1) as f32)
                        .clamp(0., 1.)
                })
            })
            .unwrap_or(0.);
        let paused = self
            .transfer
            .as_ref()
            .is_some_and(|t| t.progress.paused.load(Ordering::Relaxed));
        Panel::new(("update-modal", self.opened.to_bits()), panel_rect)
            .presence(t)
            .order(Order::Popup)
            .padding(0.)
            .corner(30.)
            .show(ctx, |ui| {
                ui.opacity = t;
                let full = ui.available();
                ui.painter().gradient(
                    full,
                    30.,
                    Color::hex(0x2a335f).fade(0.76),
                    Color::hex(0x0b0c1a).fade(0.86),
                    vec2(0.16, 1.),
                );
                ui.painter().stroke(full, 30., 1., Color::white(0.17));
                // Soft top highlight like the FearLink update glass.
                ui.painter().gradient(
                    rect(full.left() + 28., full.top() + 1., full.width() - 56., 70.),
                    0.,
                    Color::hex(0x7b9aff).fade(0.10),
                    Color::TRANSPARENT,
                    vec2(0., 1.),
                );
                center(
                    ui,
                    sub(full, 16., 24., full.width() - 32., 40.),
                    "Update Available",
                    27.,
                    Weight::Bold,
                    WHITE,
                );
                let detail = if downloading {
                    format!(
                        "{}  ·  {:.0}%",
                        if paused {
                            "Paused"
                        } else {
                            "Downloading update"
                        },
                        fraction * 100.
                    )
                } else if ready {
                    format!("Moodify {}  ·  Download complete", release.version)
                } else if failed {
                    "Couldn’t download the update".to_string()
                } else {
                    format!(
                        "Moodify {}  ·  {:.1} MB",
                        release.version,
                        release.size as f64 / 1_000_000.
                    )
                };
                center(
                    ui,
                    sub(full, 16., 66., full.width() - 32., 24.),
                    &detail,
                    14.5,
                    Weight::Medium,
                    Color::white(0.64),
                );
                let primary_label = if downloading {
                    if paused {
                        "Resume"
                    } else {
                        "Pause"
                    }
                } else if ready {
                    "Update & Restart"
                } else if failed {
                    "Try Again"
                } else {
                    "Update Now"
                };
                clicked_primary = update_primary(
                    ui,
                    sub(full, 26., 112., full.width() - 52., 58.),
                    primary_label,
                    downloading,
                    fraction,
                    paused,
                );
                let secondary = if downloading { "Cancel" } else { "Not Now" };
                clicked_secondary =
                    update_secondary(ui, sub(full, 26., 188., full.width() - 52., 52.), secondary);
            });
        if clicked_primary && open {
            if let Some(t) = &self.transfer {
                let now_paused = !t.progress.paused.load(Ordering::Relaxed);
                t.progress.paused.store(now_paused, Ordering::Relaxed);
            } else if self.ready.is_some() {
                let mut staged = self.ready.take().unwrap();
                match staged.install() {
                    Ok(()) => {
                        // The new version waits for this one to end.
                        tray::leave();
                        ctx.host_commands
                            .push(rust_glass::context::HostCommand::Close);
                    }
                    Err(e) => {
                        drop(staged);
                        self.failed = Some(e);
                        self.status = "Couldn’t install the update".into();
                    }
                }
            } else if let Some(release) = self.offer.clone() {
                self.start_download(release);
            }
            ctx.request_repaint();
        }
        if clicked_secondary && open {
            self.dismiss(now);
            ctx.request_repaint();
        }
        true
    }
}

pub(super) fn update_primary(
    ui: &mut Ui,
    slot: Rect,
    label: &str,
    downloading: bool,
    progress: f32,
    paused: bool,
) -> bool {
    let id = ui.make_id("update-primary");
    let t = ui
        .ctx
        .animate_bool(id.with("collapse"), downloading, Tuning::new(0.32, 1.0))
        .clamp(0., 1.);
    let r = Rect::from_center_size(
        slot.center(),
        vec2(slot.width() + (58. - slot.width()) * t, 58. - 4. * t),
    );
    let response = ui.interact(id, r, Sense::Click);
    ui.ctx.focusable(id);
    if let Some(n) = ui.access(id, Role::Button, r) {
        n.label(label);
    }
    if response.hovered {
        ui.ctx.cursor = rust_glass::context::Cursor::Pointer;
    }
    let hover = ui
        .ctx
        .animate_bool(id.with("hover"), response.hovered, Tuning::SNAP);
    let press = ui
        .ctx
        .animate_bool(id.with("down"), response.held, Tuning::PRESS);
    let f = ui
        .ctx
        .animate(id.with("progress"), progress, Tuning::new(0.18, 1.0))
        .clamp(0., 1.);
    let a = slot.center();
    let angle = if ui.ctx.theme.reduce_motion {
        0.
    } else {
        ui.ctx.time as f32 * 5.
    };
    if downloading && !paused && progress == 0. && !ui.ctx.theme.reduce_motion {
        ui.ctx.request_repaint();
    }
    let body = r.shrink(press * 1.5);
    {
        let mut p = ui.painter();
        if t < 0.98 {
            let base = Color::hex(0x4f95ff).lerp(Color::hex(0x6cb2ff), hover);
            let bottom = Color::hex(0x2f70f2).lerp(Color::hex(0x4e92ff), hover);
            p.shadow(
                body,
                Corner::Capsule,
                15.,
                Color::hex(0x3f7dff).fade((0.28 + 0.12 * hover) * (1. - t)),
            );
            p.gradient(body, Corner::Capsule, base, bottom, vec2(0.15, 1.));
            p.stroke(body, Corner::Capsule, 1., Color::white(0.18 * (1. - t)));
        }
        if t > 0.01 {
            let c = Color::white(t);
            let track = Color::white(0.20 * t);
            p.arc(a, 18., 3.4, 0., std::f32::consts::TAU, track, track);
            if downloading && progress == 0. && !paused {
                p.arc(a, 18., 3.4, angle, 1.5, Color::TRANSPARENT, c);
            } else {
                p.arc(
                    a,
                    18.,
                    3.4,
                    -std::f32::consts::FRAC_PI_2,
                    f * std::f32::consts::TAU,
                    c,
                    c,
                );
                let icon = if paused { Icon::Play } else { Icon::Pause };
                p.icon(a, 16., icon, c);
            }
        }
    }
    if t < 0.6 {
        let alpha = ((0.6 - t) / 0.6).clamp(0., 1.);
        center(ui, body, label, 18., Weight::Bold, Color::WHITE.fade(alpha));
    }
    ui.focus_ring(id, r, Corner::Capsule);
    response.clicked()
}

pub(super) fn update_secondary(ui: &mut Ui, slot: Rect, label: &str) -> bool {
    let id = ui.make_id("update-secondary");
    let response = ui.interact(id, slot, Sense::Click);
    ui.ctx.focusable(id);
    if let Some(n) = ui.access(id, Role::Button, slot) {
        n.label(label);
    }
    if response.hovered {
        ui.ctx.cursor = rust_glass::context::Cursor::Pointer;
    }
    let hover = ui
        .ctx
        .animate_bool(id.with("hover"), response.hovered, Tuning::SNAP);
    let press = ui
        .ctx
        .animate_bool(id.with("down"), response.held, Tuning::PRESS);
    let body = slot.shrink(press * 1.5);
    let mut p = ui.painter();
    p.gradient(
        body,
        Corner::Capsule,
        Color::white(0.13 + 0.07 * hover),
        Color::white(0.085 + 0.06 * hover),
        vec2(0.15, 1.),
    );
    p.stroke(body, Corner::Capsule, 1., Color::white(0.10 + 0.08 * hover));
    drop(p);
    center(ui, body, label, 17., Weight::Bold, Color::WHITE.fade(0.94));
    ui.focus_ring(id, slot, Corner::Capsule);
    response.clicked()
}

// Keep the short in-app list available offline, including for manual upgrades.
fn highlights() -> impl Iterator<Item = &'static str> {
    include_str!("../../../RELEASE_NOTES.md")
        .lines()
        .skip_while(|line| *line != "## What’s new")
        .skip(1)
        .take_while(|line| !line.starts_with('#'))
        .filter_map(|line| line.strip_prefix("- "))
        .filter(|line| cfg!(windows) || !line.starts_with("Windows:"))
        .take(3)
}

fn pending_news(dir: &Path, current: &str) -> bool {
    let path = dir.join("last-version");
    match fs::read_to_string(&path) {
        Ok(old) => version_newer(current, &old),
        // Versions through 0.1.2 saved preferences but no version marker.
        Err(_) if dir.join("interface.json").is_file() || dir.join("prefs.json").is_file() => true,
        Err(_) => {
            remember_version(dir, current);
            false
        }
    }
}

fn remember_version(dir: &Path, current: &str) {
    let tmp = dir.join(format!("last-version.{}.tmp", unique_suffix()));
    if fs::create_dir_all(dir)
        .and_then(|_| fs::write(&tmp, current))
        .and_then(|_| fs::rename(&tmp, dir.join("last-version")))
        .is_err()
    {
        let _ = fs::remove_file(tmp);
    }
}

#[derive(Default)]
pub(super) struct News {
    opened: Option<f64>,
    closing: Option<f64>,
    pending: Option<PathBuf>,
}

impl News {
    pub fn startup() -> Option<Self> {
        if cfg!(test) {
            return None;
        }
        let dir = user_data::data_dir();
        pending_news(&dir, CURRENT_VERSION).then_some(Self {
            pending: Some(dir),
            ..Self::default()
        })
    }

    pub fn visible(&self) -> bool {
        self.opened.is_some()
    }

    pub fn show(&mut self, ctx: &mut Context) -> bool {
        let now = ctx.time;
        let open = *self.opened.get_or_insert(now);
        let t = if ctx.theme.reduce_motion {
            if self.closing.is_some() {
                return true;
            }
            1.
        } else if let Some(start) = self.closing {
            1. - stage::phase(now, start, 0.18)
        } else {
            stage::phase(now, open, 0.36)
        };
        if self.closing.is_some() && t <= 0.001 {
            return true;
        }
        if t < 1. || self.closing.is_some() {
            ctx.request_repaint();
        }
        let screen = ctx.screen;
        let layer = ctx.layer(Id::new("news-scrim"), Order::Modal);
        let top = if cfg!(windows) { 36. } else { 0. };
        let body = sub(screen, 0., top, screen.width(), screen.height() - top);
        ctx.interact(Id::new("news-block"), body, screen, layer, Sense::Click);
        let blur = !ctx.theme.reduce_motion && ctx.quality != Quality::Low;
        let mut p = ctx.painter(layer, screen);
        if blur && t > 0.01 {
            p.blur(body, 0., 6. * t);
        }
        p.fill(body, 0., Color::black(0.42 * t));
        drop(p);
        let mut done = ctx.input.take_key(Key::Escape)
            || ctx.input.take_key(Key::Enter)
            || ctx.input.take_key(Key::Space);
        welcome_panel("updated", screen, t, 0.)
            .order(Order::Popup)
            .show(ctx, |ui| {
                let a = ui.available();
                welcome_header(
                    ui,
                    "Moodify updated",
                    &format!("What’s new in {CURRENT_VERSION}"),
                    t,
                    false,
                );
                let first = 201. - (highlights().count() as f32 - 1.) * 20.;
                for (i, line) in highlights().enumerate() {
                    let y = first + i as f32 * 40.;
                    ui.painter()
                        .icon(sub(a, 22., y, 24., 32.).center(), 17., Icon::Check, ACCENT);
                    text(
                        ui,
                        sub(a, 56., y, a.width() - 62., 32.),
                        line,
                        15.,
                        Weight::Medium,
                        WHITE,
                    );
                }
                done |=
                    update_primary(ui, sub(a, 0., 306., a.width(), 58.), "OK", false, 0., false);
            });
        if t >= 0.95 || done {
            if let Some(dir) = self.pending.take() {
                remember_version(&dir, CURRENT_VERSION);
            }
        }
        if done {
            self.closing.get_or_insert(now);
            ctx.request_repaint();
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn news_once_after_upgrade_only() {
        let dir = std::env::temp_dir().join(format!("moodify-news-{}", unique_suffix()));
        assert!(!pending_news(&dir, "0.1.2"));
        assert!(pending_news(&dir, "0.1.3"));
        assert_eq!(
            fs::read_to_string(dir.join("last-version")).unwrap(),
            "0.1.2"
        );
        remember_version(&dir, "0.1.3");
        assert!(!pending_news(&dir, "0.1.3"));
        assert!(!pending_news(&dir, "0.1.2"));
        assert!(!pending_news(&dir, "0.1.3"));
        fs::remove_file(dir.join("last-version")).unwrap();
        fs::write(dir.join("interface.json"), "{}").unwrap();
        assert!(pending_news(&dir, CURRENT_VERSION));
        remember_version(&dir, CURRENT_VERSION);
        assert!(!pending_news(&dir, CURRENT_VERSION));
        fs::remove_dir_all(dir).unwrap();
        assert!(include_str!("../../../RELEASE_NOTES.md")
            .starts_with(&format!("# Moodify {CURRENT_VERSION}")));
        assert!((1..=3).contains(&highlights().count()));
    }

    #[test]
    fn bundled_tools_are_replaced_with_the_app() {
        let dir = std::env::temp_dir().join(format!("moodify-tools-{}", unique_suffix()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(TOOLS[0]), "old").unwrap();
        for name in TOOLS {
            stage_tool(&dir, name, &mut "new".as_bytes());
        }
        assert_eq!(fs::read(dir.join(TOOLS[0])).unwrap(), b"old");
        place_tools(&dir);
        for name in TOOLS {
            assert_eq!(fs::read(dir.join(name)).unwrap(), b"new");
        }
        stage_tool(&dir, TOOLS[0], &mut "canceled".as_bytes());
        discard_tools(&dir);
        place_tools(&dir);
        assert_eq!(fs::read(dir.join(TOOLS[0])).unwrap(), b"new");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), TOOLS.len());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn compares_versions() {
        assert!(version_newer("v0.2.0", "0.1.0"));
        assert!(version_newer("0.2.10", "0.2.9"));
        assert!(!version_newer("v0.2.0", "0.2.0"));
        assert!(!version_newer("0.1.9", "0.2.0"));
        assert_eq!(parse_version("v1.2.3-beta"), (1, 2, 3));
    }

    #[test]
    fn parses_sha256sums() {
        let h = "a".repeat(64);
        let text = format!(
            "{h}  Moodify-0.2.0-windows-x86_64.exe\n{}  *other.zip\n",
            "b".repeat(64)
        );
        assert_eq!(
            checksum_from_sums(&text, "Moodify-0.2.0-windows-x86_64.exe").as_deref(),
            Some(h.as_str())
        );
        assert_eq!(checksum_from_sums(&text, "other.zip"), Some("b".repeat(64)));
        assert_eq!(checksum_from_sums(&text, "missing"), None);
        assert_eq!(checksum_from_sums("nothex  x", "x"), None);
    }

    #[test]
    fn asset_names_match_release_assets() {
        #[cfg(windows)]
        assert_eq!(asset_name("0.2.0"), "Moodify-windows-x64.zip");
        #[cfg(target_os = "linux")]
        assert_eq!(asset_name("0.2.0"), "Moodify-linux-x64.tar.gz");
        #[cfg(target_os = "macos")]
        assert!(asset_name("0.2.0").contains("0.2.0"));
    }

    /// Closing the window normally only hides it in the tray. After an update
    /// the program has to end, or the new version never starts.
    #[cfg(windows)]
    #[test]
    #[ignore = "renders the update window on a GPU"]
    fn update_and_restart_ends_this_version() {
        use rust_glass::{context::HostCommand, headless::Headless, input::Event as E};
        let dir = std::env::temp_dir().join(format!("moodify-update-{}", unique_suffix()));
        fs::create_dir_all(&dir).unwrap();
        let (stage, target) = (dir.join("new.update"), dir.join("Moodify.exe"));
        fs::write(&stage, "new").unwrap();
        fs::write(&target, "old").unwrap();
        struct Sheet(Updater);
        impl App for Sheet {
            fn update(&mut self, ctx: &mut Context, _: &FrameInfo) {
                self.0.show(ctx, true);
            }
        }
        let mut updater = Updater::default();
        updater.offer = Some(UpdateRelease {
            version: "9.9.9".into(),
            asset: String::new(),
            url: String::new(),
            size: 1,
            sha256: String::new(),
        });
        updater.ready = Some(StagedUpdate {
            install: StagedInstall::ReplaceExe {
                stage,
                target: target.clone(),
                // Any program that ends by itself.
                spawn: "where.exe".into(),
                user_desktop: false,
            },
            cleanup: true,
        });
        let mut app = Sheet(updater);
        let mut host = Headless::new(760, 540, 1.).unwrap();
        host.settle(&mut app, 0.5);
        assert!(!tray::exiting());
        // The first button of the sheet in the middle of the window.
        let button = vec2(380., 270. - 137. + 141.);
        for event in [E::PointerMoved(button), E::PointerDown, E::PointerUp] {
            host.step(&mut app, 0.04, &[event]);
        }
        assert_eq!(app.0.failed, None);
        assert_eq!(fs::read_to_string(&target).unwrap(), "new");
        assert!(tray::exiting(), "closing would only hide the old version");
        assert!(host.ctx.host_commands.iter().any(|c| matches!(c, HostCommand::Close)));
        fs::remove_dir_all(dir).unwrap();
    }
}
