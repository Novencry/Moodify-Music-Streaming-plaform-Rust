use crate::updater::{version_newer, CURRENT_VERSION, TOOLS};
use std::{
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom},
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::Command,
};
use windows::{
    core::{Interface, GUID, HSTRING},
    Win32::{System::Com::*, UI::Shell::*},
};
use windows_registry::{Transaction, CURRENT_USER};

const KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Moodify";
/// Written by installer/Moodify.iss (its AppId plus Inno Setup's suffix).
const INNO_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{9A3F6C2E-7B41-4E8D-9C2A-5D6E7F8A9B0C}_is1";
/// The end of a setup file. Version 1 is the app and this mark; version 2, made
/// by installer/make_setup.py, is the app, each of `TOOLS`, their lengths (u64,
/// little endian, 0 for a tool that is not inside) and this mark.
const TRAILER: &[u8; 16] = b"Moodify.Setup.v1";
const TRAILER_2: &[u8; 16] = b"Moodify.Setup.v2";
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub fn is_setup(file: &mut File) -> io::Result<bool> {
    let mut tail = [0; TRAILER.len()];
    file.seek(SeekFrom::End(-(tail.len() as i64)))?;
    file.read_exact(&mut tail)?;
    Ok(&tail == TRAILER || &tail == TRAILER_2)
}

/// A program to install: a stretch of a file.
struct Part {
    file: PathBuf,
    start: u64,
    len: u64,
}

impl Part {
    fn whole(file: PathBuf) -> io::Result<Self> {
        let len = file.metadata()?.len();
        Ok(Self {
            file,
            start: 0,
            len,
        })
    }

    fn copy(&self, dest: &Path) -> Result<()> {
        let mut input = File::open(&self.file)?;
        input.seek(SeekFrom::Start(self.start))?;
        let mut output = File::create_new(dest)?;
        if io::copy(&mut input.take(self.len), &mut output)? != self.len {
            return Err(INCOMPLETE.into());
        }
        output.sync_all()?;
        Ok(())
    }
}

const INCOMPLETE: &str = "Incomplete installer. Download Moodify again.";

/// The app and the tools in `source`. Tools that are not inside it are taken
/// from the same folder, where the portable package keeps them.
fn contents(source: &Path) -> Result<(Part, Vec<(&'static str, Part)>)> {
    let mut app = Part::whole(source.to_owned())?;
    let mut inside = [0; TOOLS.len()];
    let mut file = File::open(source)?;
    if app.len >= TRAILER.len() as u64 && is_setup(&mut file)? {
        let mut end = app.len - TRAILER.len() as u64;
        let mut mark = [0; TRAILER.len()];
        file.seek(SeekFrom::Start(end))?;
        file.read_exact(&mut mark)?;
        if &mark == TRAILER_2 {
            end = end.checked_sub(8 * TOOLS.len() as u64).ok_or(INCOMPLETE)?;
            file.seek(SeekFrom::Start(end))?;
            for len in &mut inside {
                let mut bytes = [0; 8];
                file.read_exact(&mut bytes)?;
                *len = u64::from_le_bytes(bytes);
                end = end.checked_sub(*len).ok_or(INCOMPLETE)?;
            }
        }
        app.len = end;
    }
    let mut start = app.len;
    let mut tools = Vec::new();
    for (name, len) in TOOLS.into_iter().zip(inside) {
        let beside = source.with_file_name(name);
        if len > 0 {
            let file = source.to_owned();
            tools.push((name, Part { file, start, len }));
            start += len;
        } else if beside.is_file() {
            tools.push((name, Part::whole(beside)?));
        }
    }
    Ok((app, tools))
}

fn folder(id: &GUID) -> Result<PathBuf> {
    unsafe {
        let ptr = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None)?;
        let path = ptr.to_string();
        CoTaskMemFree(Some(ptr.0.cast()));
        Ok(path?.into())
    }
}

pub fn registered() -> Option<PathBuf> {
    registered_in(KEY)
}

fn registered_in(key: &str) -> Option<PathBuf> {
    let key = CURRENT_USER.open(key).ok()?;
    Some(PathBuf::from(key.get_string("InstallLocation").ok()?).join("Moodify.exe"))
}

// Shell links expand DOS short names. The target itself may already have
// been moved aside during uninstall, so resolve only the directory.
fn same_target(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    let (Some(left), Some(right)) = (a.file_name(), b.file_name()) else {
        return false;
    };
    left.eq_ignore_ascii_case(right)
        && a.parent()
            .and_then(|p| p.canonicalize().ok())
            .is_some_and(|p| b.parent().and_then(|d| d.canonicalize().ok()) == Some(p))
}

pub fn installed(exe: &Path) -> bool {
    registered().is_some_and(|target| same_target(&target, exe))
}

pub fn default_dir() -> PathBuf {
    folder(&FOLDERID_LocalAppData)
        .unwrap_or_else(|_| PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default()))
        .join(r"Programs\Moodify")
}

pub fn sync_version(exe: &Path) -> bool {
    let Some(path) = [KEY, INNO_KEY]
        .into_iter()
        .find(|key| registered_in(key).is_some_and(|target| same_target(&target, exe)))
    else {
        return false;
    };
    if let Ok(key) = CURRENT_USER.options().read().write().open(path) {
        if key.get_string("DisplayVersion").ok().as_deref() != Some(CURRENT_VERSION) {
            let _ = key.set_string("DisplayVersion", CURRENT_VERSION);
            if let Ok(info) = exe.metadata() {
                let _ = key.set_u32("EstimatedSize", info.len().div_ceil(1024) as u32);
            }
        }
    }
    true
}

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}

fn apartment() -> Result<Apartment> {
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()? };
    Ok(Apartment)
}

fn shortcut(path: &Path, exe: &Path, create: bool) -> Result<bool> {
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        let file: IPersistFile = link.cast()?;
        let name = HSTRING::from(path.as_os_str());
        if path.try_exists()? {
            file.Load(&name, STGM_READ)?;
            let mut buf = [0; 32768];
            link.GetPath(&mut buf, std::ptr::null_mut(), 0)?;
            let len = buf.iter().position(|&n| n == 0).unwrap_or(buf.len());
            let path_text = String::from_utf16(&buf[..len])?;
            let ours = same_target(Path::new(&path_text), exe);
            if create && !ours {
                return Err("A different Moodify shortcut already exists. Rename it first.".into());
            }
            if !create && ours {
                fs::remove_file(path)?;
            }
            return Ok(false);
        }
        if create {
            let target = HSTRING::from(exe.as_os_str());
            link.SetPath(&target)?;
            link.SetWorkingDirectory(&HSTRING::from(exe.parent().unwrap().as_os_str()))?;
            link.SetIconLocation(&target, 0)?;
            file.Save(&name, true)?;
        }
        Ok(create)
    }
}

struct Locations {
    key: String,
    menu: PathBuf,
    desktop: Option<PathBuf>,
}

impl Locations {
    fn user(desktop: bool) -> Result<Self> {
        Ok(Self {
            key: KEY.into(),
            menu: folder(&FOLDERID_Programs)?.join("Moodify.lnk"),
            desktop: desktop
                .then(|| folder(&FOLDERID_Desktop))
                .transpose()?
                .map(|p| p.join("Moodify.lnk")),
        })
    }

    fn install(&self, source: &Path, dir: &Path) -> Result<()> {
        let _apt = apartment()?;
        let exe = dir.join("Moodify.exe");
        let txn = Transaction::new()?;
        let key = CURRENT_USER
            .options()
            .read()
            .write()
            .create()
            .transaction(&txn)
            .open(&self.key)?;
        let previous = key.get_string("InstallLocation").ok();
        if let Some(old) = &previous {
            if Path::new(old) != dir {
                return Err("Uninstall the existing copy before changing folders.".into());
            }
            if key
                .get_string("DisplayVersion")
                .is_ok_and(|v| version_newer(&v, CURRENT_VERSION))
            {
                return Err("A newer version is installed. Download the latest Setup.".into());
            }
        }
        let fresh = !dir.try_exists()?;
        if !fresh && previous.is_none() && fs::read_dir(dir)?.next().is_some() {
            return Err("Choose an empty folder or create a new one.".into());
        }
        let (app, tools) = contents(source)?;
        let tools: Vec<_> = tools
            .into_iter()
            .map(|(name, from)| (from, dir.join(name)))
            .filter(|(from, to)| !same_target(&from.file, to))
            .collect();
        let size = app.len + tools.iter().map(|(from, _)| from.len).sum::<u64>();
        super::drives::check_space(dir, size)?;
        fs::create_dir_all(dir)?;
        let stage = dir.join(format!("{}.tmp", uuid::Uuid::new_v4()));
        let backup = dir.join(format!("Moodify.exe.{}.previous", uuid::Uuid::new_v4()));
        let mut saved = false;
        let mut placed = false;
        let mut created = Vec::new();
        let mut added = Vec::new();
        let result = (|| -> Result<()> {
            app.copy(&stage)?;
            if previous.is_some() && exe.try_exists()? {
                crate::instance::close_running(Some(&exe))
                    .map_err(|error| io::Error::other(error))?;
                fs::rename(&exe, &backup)?;
                saved = true;
            }
            fs::rename(&stage, &exe)?;
            placed = true;
            for (from, to) in &tools {
                if to.try_exists()? {
                    // An existing tool may be in use; the old one still works.
                    // Swapped in one step, so it is never left half written.
                    let new = dir.join(format!("{}.tmp", uuid::Uuid::new_v4()));
                    if from.copy(&new).is_err() || fs::rename(&new, to).is_err() {
                        let _ = fs::remove_file(&new);
                    }
                } else {
                    added.push(to);
                    from.copy(to)?;
                }
            }
            for link in std::iter::once(&self.menu).chain(self.desktop.iter()) {
                if shortcut(link, &exe, true)? {
                    created.push(link);
                }
            }
            key.set_string("DisplayName", "Moodify")?;
            key.set_string("Publisher", "Moodify")?;
            key.set_string("DisplayVersion", CURRENT_VERSION)?;
            key.set_string("InstallLocation", dir.to_string_lossy())?;
            key.set_string("DisplayIcon", format!("\"{}\",0", exe.display()))?;
            key.set_string(
                "UninstallString",
                format!("\"{}\" --uninstall", exe.display()),
            )?;
            key.set_u32("EstimatedSize", exe.metadata()?.len().div_ceil(1024) as u32)?;
            key.set_u32("NoModify", 1)?;
            key.set_u32("NoRepair", 1)?;
            key.set_u32("DesktopShortcut", self.desktop.is_some() as u32)?;
            drop(key);
            txn.commit()?;
            Ok(())
        })();
        if result.is_err() {
            for link in created {
                let _ = fs::remove_file(link);
            }
            for tool in added {
                let _ = fs::remove_file(tool);
            }
            let _ = fs::remove_file(stage);
            if placed {
                let _ = fs::remove_file(&exe);
            }
            if saved {
                let _ = fs::rename(&backup, &exe);
            }
            if fresh {
                let _ = fs::remove_dir(dir);
            }
        } else if saved {
            let _ = fs::remove_file(backup);
        }
        result
    }
}

pub fn desktop_selected() -> bool {
    CURRENT_USER
        .open(KEY)
        .and_then(|k| k.get_u32("DesktopShortcut"))
        .unwrap_or(1)
        != 0
}

pub fn install(dir: &Path, desktop: bool) -> std::result::Result<(), String> {
    if !dir.is_absolute() || dir.file_name().is_none() || dir.to_string_lossy().contains('"') {
        return Err("Enter a full folder path, including the drive.".into());
    }
    let result = (|| -> Result<()> {
        let source = std::env::current_exe()?;
        let dir = std::path::absolute(dir)?;
        let old_link = !desktop && desktop_selected() && registered().is_some();
        Locations::user(desktop)?.install(&source, &dir)?;
        crate::instance::close_running(None).map_err(|error| {
            format!("Moodify is installed. Close the open app and start Moodify again. {error}")
        })?;
        if old_link {
            if let (Ok(_apt), Ok(folder)) = (apartment(), folder(&FOLDERID_Desktop)) {
                let _ = shortcut(&folder.join("Moodify.lnk"), &dir.join("Moodify.exe"), false);
            }
        }
        Ok(())
    })();
    result.map_err(|e| {
        if e.downcast_ref::<io::Error>()
            .is_some_and(|e| e.kind() == io::ErrorKind::PermissionDenied)
        {
            "Access denied. Choose a writable folder in your profile.".into()
        } else {
            e.to_string()
        }
    })
}

pub fn uninstall() -> std::result::Result<(), String> {
    remove_installed().map_err(|e| e.to_string())
}

fn remove_installed() -> Result<()> {
    let _apt = apartment()?;
    let exe = std::env::current_exe()?;
    if !installed(&exe) {
        return Err("This copy is not the installed version.".into());
    }
    let locations = Locations::user(desktop_selected())?;
    let helper = folder(&FOLDERID_System)?.join(r"WindowsPowerShell\v1.0\powershell.exe");
    let retired = exe.with_file_name(format!("{}.uninstall", uuid::Uuid::new_v4()));
    fs::rename(&exe, &retired)?;
    // The running image stays locked until this window exits. Pass paths as
    // data, and remove only our renamed image and its now-empty directory.
    let cleanup = Command::new(helper)
        .args(["-NoProfile", "-NonInteractive", "-Command", r#"
            Wait-Process -Id $env:MOODIFY_PARENT -ErrorAction SilentlyContinue
            for ($i=0; $i -lt 50; $i++) {
                try { [IO.File]::Delete($env:MOODIFY_RETIRED); break } catch { Start-Sleep -Milliseconds 200 }
            }
            try { [IO.Directory]::Delete([IO.Path]::GetDirectoryName($env:MOODIFY_RETIRED), $false) } catch {}
        "#])
        .env("MOODIFY_PARENT", std::process::id().to_string())
        .env("MOODIFY_RETIRED", &retired)
        .current_dir(std::env::temp_dir())
        .creation_flags(0x08000000) // CREATE_NO_WINDOW
        .spawn();
    if let Err(e) = cleanup {
        fs::rename(retired, exe)?;
        return Err(e.into());
    }
    if let Err(e) = CURRENT_USER.remove_tree(KEY) {
        fs::rename(retired, exe)?;
        return Err(e.into());
    }
    for path in std::iter::once(&locations.menu).chain(locations.desktop.iter()) {
        let _ = shortcut(path, &exe, false);
    }
    for name in TOOLS {
        let _ = fs::remove_file(exe.with_file_name(name));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pack(app: &[u8], tools: [&[u8]; 2]) -> Vec<u8> {
        let mut out = [app, tools[0], tools[1]].concat();
        for tool in tools {
            out.extend((tool.len() as u64).to_le_bytes());
        }
        out.extend(TRAILER_2);
        out
    }

    #[test]
    fn setup_carries_the_tools() -> Result<()> {
        let tmp = std::env::temp_dir().join(format!("Moodify parts {}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&tmp)?;
        let setup = tmp.join("Setup.exe");
        let read = |bytes: &[u8]| -> Result<Vec<Vec<u8>>> {
            fs::write(&setup, bytes)?;
            let (app, tools) = contents(&setup)?;
            let mut out = Vec::new();
            for part in std::iter::once(&app).chain(tools.iter().map(|(_, part)| part)) {
                let dest = tmp.join(uuid::Uuid::new_v4().to_string());
                part.copy(&dest)?;
                out.push(fs::read(dest)?);
            }
            Ok(out)
        };
        let result = (|| -> Result<()> {
            let all = pack(b"app", [b"first tool", b"second"]);
            assert_eq!(read(&all)?, [&b"app"[..], b"first tool", b"second"]);
            assert_eq!(read(&pack(b"app", [b"", b"second"]))?, [&b"app"[..], b"second"]);
            assert_eq!(read(&[&b"app"[..], TRAILER].concat())?, [b"app"]);
            assert_eq!(read(b"a portable copy of the app")?, [b"a portable copy of the app"]);
            assert_eq!(read(b"tiny")?, [b"tiny"]);
            // Tools beside the file only count when they are not inside.
            fs::write(tmp.join(TOOLS[0]), "beside")?;
            assert_eq!(read(&all)?[1], b"first tool");
            assert_eq!(read(&pack(b"app", [b"", b""]))?, [&b"app"[..], b"beside"]);
            // Lengths that do not fit the file.
            let mut bad = all.clone();
            let at = bad.len() - 17;
            bad[at] = 1;
            assert!(read(&bad).is_err());
            assert!(read(TRAILER_2).is_err());
            Ok(())
        })();
        fs::remove_dir_all(tmp)?;
        result
    }

    #[test]
    fn setup_repairs_and_rolls_back_without_overwriting_other_files() -> Result<()> {
        let id = uuid::Uuid::new_v4();
        let tmp = std::env::temp_dir().join(format!("Moodify test {id}"));
        let dir = tmp.join("Музыка & Moodify");
        let exe = dir.join("Moodify.exe");
        fs::create_dir_all(&dir)?;
        let setup = tmp.join("Renamed.exe");
        let payload = b"Portable test file, no trailer";
        fs::write(&setup, pack(payload, [b"tool", b""]))?;
        let mut locations = Locations {
            key: format!(r"Software\MoodifyTest-{id}"),
            menu: tmp.join("Start.lnk"),
            desktop: None,
        };
        let desktop = tmp.join("Desktop.lnk");
        let result = (|| -> Result<()> {
            fs::write(&exe, "unrelated")?;
            assert!(locations.install(&setup, &dir).is_err());
            assert_eq!(fs::read(&exe)?, b"unrelated");
            assert!(!dir.join(TOOLS[0]).exists());
            fs::remove_file(&exe)?;
            locations.install(&setup, &dir)?;
            assert_eq!(fs::read(&exe)?, payload);
            assert_eq!(fs::read(dir.join(TOOLS[0]))?, b"tool");
            assert!(locations.menu.is_file() && !desktop.exists());
            let key = CURRENT_USER.open(&locations.key)?;
            assert_eq!(key.get_string("DisplayVersion")?, CURRENT_VERSION);
            assert_eq!(
                key.get_string("UninstallString")?,
                format!("\"{}\" --uninstall", exe.display())
            );
            drop(key);
            locations.desktop = Some(desktop.clone());
            fs::write(&desktop, "foreign shortcut")?;
            fs::write(&exe, "old version")?;
            assert!(locations.install(&setup, &dir).is_err());
            assert_eq!(fs::read(&desktop)?, b"foreign shortcut");
            assert_eq!(fs::read(&exe)?, b"old version");
            fs::remove_file(&desktop)?;
            fs::write(&setup, pack(payload, [b"newer", b"other"]))?;
            locations.install(&setup, &dir)?;
            assert_eq!(fs::read(&exe)?, payload);
            assert_eq!(fs::read(dir.join(TOOLS[0]))?, b"newer");
            assert_eq!(fs::read(dir.join(TOOLS[1]))?, b"other");
            assert_eq!(fs::read_dir(&dir)?.count(), 3);
            assert!(desktop.is_file());
            let _apt = apartment()?;
            shortcut(&desktop, &setup, false)?;
            assert!(desktop.exists());
            shortcut(&desktop, &exe, false)?;
            shortcut(&locations.menu, &exe, false)?;
            assert!(!desktop.exists() && !locations.menu.exists());
            Ok(())
        })();
        let _ = CURRENT_USER.remove_tree(&locations.key);
        fs::remove_dir_all(tmp)?;
        result
    }
}
