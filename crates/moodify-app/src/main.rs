#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
mod artist_modal;
mod chrome;
mod cinema;
mod connect;
mod credits;
mod dj;
mod downloads;
mod drift;
mod equalizer;
mod instance;
mod media;
mod model;
mod stage;
mod verse;
use rust_glass::winit::window::{Fullscreen, Window};
mod changes;
mod film;
mod library;
mod menus;
mod native;
mod pages;
mod playback;
mod session;
#[cfg(any(not(windows), test))]
mod canvas_codec;
#[cfg(windows)]
mod setup;
mod shell;
#[cfg(test)]
mod smoke;
mod tray;
mod ui_kit;
mod updater;
mod worker;

use model::*;
use rust_glass::{input::Key, prelude::*};
use moodify_spotify::{
    actions, canvas,
    catalog::*,
    discord, local_files, login, lyrics,
    podcast::{self, ShowPage},
    user_data::{self, Preferences},
    ApiClient, AudioCache, AuthSession, Pathfinder, SpClient, SpotifyError,
};
use moodify_playback::{Player, PlayerCommand, PlayerState, RepeatMode, EQ_BANDS, EQ_MAX_DB};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{mpsc, Arc},
    time::{Duration, Instant},
};
use ui_kit::*;
use worker::{Event, Jobs};

enum Auth {
    Checking,
    Start(&'static str),
    Waiting {
        code: String,
        url: String,
        base: String,
        end: Instant,
    },
    Ready(AuthSession),
    Approved(login::StoredSession),
}
struct Moodify {
    window: Option<Arc<Window>>,
    auth: Auth,
    rx: mpsc::Receiver<Auth>,
    task: Option<tokio::task::JoinHandle<()>>,
    desk: Option<Desk>,
    glow: Option<ImageId>,
    login_since: Option<f64>,
}
fn signed_out() -> PathBuf {
    user_data::data_dir().join("signed-out")
}
/// Combined app: set when the user chooses "Continue without Spotify".
/// On the next launch the guest desk opens directly instead of the
/// pairing screen. Cleared on (guest) logout.
fn guest_marker() -> PathBuf {
    user_data::data_dir().join("guest-mode")
}
fn enter_guest() -> AuthSession {
    let marker = guest_marker();
    if let Some(parent) = marker.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(&marker, b"");
    AuthSession::guest()
}
impl Moodify {
    fn pump_tray(&mut self) {
        let mut show = false;
        let mut quit = false;
        while let Some(command) = tray::next() {
            match command {
                tray::Command::Show => show = true,
                tray::Command::Quit => quit = true,
                tray::Command::Toggle => {
                    if let Some(d) = self.desk.as_mut() {
                        d.toggle()
                    }
                }
                tray::Command::Next => {
                    if let Some(d) = self.desk.as_mut() {
                        d.skip(1)
                    }
                }
                tray::Command::Previous => {
                    if let Some(d) = self.desk.as_mut() {
                        d.skip(-1)
                    }
                }
            }
        }
        if quit {
            self.shutdown();
            std::process::exit(0);
        }
        if show {
            if let Some(w) = &self.window {
                w.set_visible(true);
                w.set_minimized(false);
                w.focus_window();
                w.request_redraw();
            }
            if let Some(d) = self.desk.as_mut() {
                d.v.transition = Transition::Reveal;
                d.v.transition_at = -1.;
                d.v.entered = -1.;
                d.v.prev_route = None;
                d.v.prev_page = None;
                d.v.loading_done = None;
                d.v.loading_since = None;
            } else {
                self.login_since = None;
            }
        }
    }
    fn shutdown(&mut self) {
        if let Some(d) = self.desk.as_mut() {
            d.save();
            d.connect.close();
            d.player.stop();
            if let Some(r) = &d.presence {
                r.clear()
            }
        }
        tray::shutdown();
    }
    fn connect(&mut self, device: bool) {
        if let Some(t) = self.task.take() {
            t.abort()
        }
        let (tx, rx) = mpsc::channel();
        self.rx = rx;
        self.auth = Auth::Checking;
        self.task = Some(tokio::spawn(async move {
            let event = if !device {
                match AuthSession::from_default().await {
                    Ok(s) => Auth::Ready(s),
                    Err(_) => Auth::Start("Connect your Spotify account to get started."),
                }
            } else {
                Self::pair(&tx).await
            };
            let _ = tx.send(event);
        }));
    }
    async fn pair(tx: &mpsc::Sender<Auth>) -> Auth {
        let Ok(d) = login::start_device_login(login::DEFAULT_SCOPES).await else {
            return Auth::Start("Couldn’t request a code. Try again.");
        };
        let end = Instant::now() + Duration::from_secs(d.expires_in.min(3600));
        let _ = tx.send(Auth::Waiting {
            code: d.user_code,
            url: if d.verification_uri_complete.is_empty() {
                d.verification_uri.clone()
            } else {
                d.verification_uri_complete
            },
            base: d.verification_uri,
            end,
        });
        loop {
            tokio::time::sleep(Duration::from_secs(d.interval.clamp(1, 60))).await;
            if Instant::now() >= end {
                break;
            }
            match login::poll_device_token(&d.device_code).await {
                Ok(login::DevicePoll::Pending) => (),
                Ok(login::DevicePoll::Denied) => {
                    return Auth::Start("Request declined. You can try again.")
                }
                Ok(login::DevicePoll::Expired) => break,
                Ok(login::DevicePoll::Approved(mut session)) => {
                    session.username = login::fetch_current_username(&session.access_token).await;
                    return Auth::Approved(session);
                }
                Err(_) => return Auth::Start("Couldn’t verify this code. Check your connection."),
            }
        }
        Auth::Start("Your code expired. Request a new one.")
    }
    fn login_screen(&mut self, ctx: &mut Context) {
        use updater::{update_primary, update_secondary};
        let t = if ctx.theme.reduce_motion {
            1.
        } else {
            stage::phase(ctx.time, *self.login_since.get_or_insert(ctx.time), 0.36)
        };
        if t < 1. {
            ctx.request_repaint();
        }
        welcome_panel("sign", ctx.screen, t, 0.).show(ctx, |ui| {
            let a = ui.available();
            let w = a.width();
            let primary = sub(a, 142., 306., w - 142., 58.);
            let secondary = sub(a, 0., 306., 130., 58.);
            match &self.auth {
                Auth::Waiting {
                    code,
                    url,
                    base,
                    end,
                } => {
                    welcome_header(
                        ui,
                        "Connect Spotify",
                        "Enter this code on the Spotify pairing page.",
                        t,
                        false,
                    );
                    let code_box = sub(a, 80., 147., w - 160., 68.);
                    surface(ui, code_box, 21., 0.25);
                    center(ui, code_box.shrink(8.), code, 36., Weight::Bold, ACCENT);
                    center(
                        ui,
                        sub(a, 0., 222., w, 26.),
                        base,
                        14.,
                        Weight::Medium,
                        WHITE,
                    );
                    if update_primary(ui, primary, "Open in browser", false, 0., false)
                        && url.starts_with("https://")
                    {
                        ui.ctx
                            .host_commands
                            .push(rust_glass::context::HostCommand::OpenUrl(url.clone()))
                    }
                    let secs = end.saturating_duration_since(Instant::now()).as_secs();
                    center(
                        ui,
                        sub(a, 0., 249., w, 28.),
                        &format!("Waiting for approval  ·  {}:{:02}", secs / 60, secs % 60),
                        14.,
                        Weight::Medium,
                        MUTED,
                    );
                    ui.ctx.request_repaint_after(Duration::from_millis(250));
                    if update_secondary(ui, secondary, "Cancel")
                        || ui.ctx.input.take_key(Key::Escape)
                    {
                        if let Some(task) = self.task.take() {
                            task.abort()
                        }
                        self.rx = mpsc::channel().1;
                        self.auth = Auth::Start("Sign in when you’re ready.");
                    }
                }
                Auth::Start(msg) => {
                    welcome_header(ui, "Welcome to Moodify", msg, t, false);
                    let retry = !signed_out().exists();
                    center(
                        ui,
                        sub(a, 0., 178., w, 32.),
                        "Sign in through your browser",
                        18.,
                        Weight::Semibold,
                        WHITE,
                    );
                    center(
                        ui,
                        sub(a, 0., 213., w, 28.),
                        "Use a one-time code to link this device to Spotify.",
                        14.,
                        Weight::Regular,
                        MUTED,
                    );
                    let slot = if retry {
                        primary
                    } else {
                        sub(a, 0., 306., w, 58.)
                    };
                    if update_primary(ui, slot, "Sign in with Spotify", false, 0., false) {
                        self.connect(true)
                    } else if retry && update_secondary(ui, secondary, "Retry") {
                        self.connect(false)
                    }
                    // Combined app: unpaired mode — local files, yt-dlp
                    // search, radio, Deezer and the Moodify library all
                    // work without a Spotify account.
                    let guest = "Continue without Spotify";
                    let guest_w = ui.ctx.measure(guest, 14., Weight::Semibold).x.min(w);
                    if link_text_ex(
                        ui,
                        "guest-continue",
                        sub(a, (w - guest_w) * 0.5, 254., guest_w + 1., 28.),
                        guest,
                        14.,
                        Weight::Semibold,
                        ACCENT,
                    )
                    .0
                    {
                        self.desk = Some(Desk::new(enter_guest()));
                        self.login_since = None;
                        self.auth = Auth::Checking;
                    }
                }
                _ => {
                    welcome_header(ui, "Moodify", "Connecting to Spotify…", t, true);
                    ui.in_rect("busy", sub(a, w * 0.5 - 14., 210., 28., 28.), |ui| {
                        ui.spinner();
                    });
                    ui.ctx.request_repaint_after(Duration::from_millis(100));
                }
            }
        });
    }
}
impl App for Moodify {
    fn decorations(&self) -> bool {
        // Windows uses the custom traffic-light title strip; other desktops
        // get their native window decorations for moving/closing the window.
        !cfg!(windows)
    }
    fn minimized_interval(&self) -> Option<Duration> {
        Some(Duration::from_millis(400))
    }
    fn minimized_update(&mut self) {
        self.pump_tray();
        if let Some(d) = &mut self.desk {
            let a = d.player.snapshot();
            if let Some(media) = &mut d.media {
                d.v.media_error = media.sync(&a).is_err();
            }
            if d.v.connect_remote.is_empty() {
                d.audio = a;
            }
            d.sleep_poll(None);
            d.sync_discord();
            d.sync_tray();
        }
    }
    fn frame_limit(&self) -> Option<Duration> {
        // 120 fps when open (vsync present mode still caps at the
        // display rate); Eco mode stays at 30 fps to save battery.
        // Minimized windows don't render at all (400 ms poll only).
        Some(Duration::from_micros(
            if self.desk.as_ref().is_some_and(|d| d.extra.eco) {
                33333
            } else {
                8333
            },
        ))
    }
    fn host_window(&mut self, w: Arc<Window>) {
        chrome::native_frame(&w, true);
        tray::init(w.clone());
        self.window = Some(w)
    }

    fn setup(&mut self, ctx: &mut Context) {
        ctx.theme.dark = true;
        ctx.theme.accent = ACCENT;
        ctx.theme.focus_ring = false;
        ctx.theme.body_size = 15.;
        ctx.theme.glass_tint = 0.22;
        ctx.theme.thick.blur = 32.;
        ctx.theme.regular.blur = 24.;
        ctx.quality = Quality::Reduced;
        self.glow = Some(glow(ctx));
        if !signed_out().exists() {
            if guest_marker().exists() {
                // Returning unpaired user: reopen the guest desk instead
                // of the pairing screen.
                self.desk = Some(Desk::new(enter_guest()));
            } else {
                self.connect(false)
            }
        }
    }
    fn update(&mut self, ctx: &mut Context, _info: &FrameInfo) {
        self.pump_tray();
        while let Ok(event) = self.rx.try_recv() {
            match event {
                Auth::Ready(s) => {
                    self.desk = Some(Desk::new(s));
                    self.login_since = None;
                    self.auth = Auth::Checking;
                }
                Auth::Approved(s) => {
                    if login::save_stored_session(&s).is_ok() {
                        let _ = std::fs::remove_file(signed_out());
                        let _ = std::fs::remove_file(guest_marker());
                        self.connect(false);
                    } else {
                        self.auth = Auth::Start("Can’t save the session. Check disk permissions.")
                    }
                }
                e => self.auth = e,
            }
        }
        if let Some(d) = self.desk.as_mut() {
            d.tick(ctx);
            d.shell(ctx, self.glow.unwrap());
            d.windows(self.window.as_deref());
            if d.v.logout {
                if std::fs::write(signed_out(), b"").is_ok() && login::logout().is_ok() {
                    let _ = std::fs::remove_file(guest_marker());
                    d.shutdown(ctx);
                    self.desk = None;
                    self.auth = Auth::Start("Sign in to listen on this device.");
                } else {
                    d.v.logout = false;
                    let _ = std::fs::remove_file(signed_out());
                    ctx.toast(Some(Icon::Warning), "Couldn’t sign out. Try again.")
                }
            }
        } else {
            background(ctx, self.glow.unwrap(), 0x8056fa);
            self.login_screen(ctx)
        }
        if let Some(w) = &self.window {
            chrome::controls(ctx, w)
        }
    }
    fn file_dropped(&mut self, _: &mut Context, p: &std::path::Path) {
        if let Some(d) = self.desk.as_mut() {
            if p.is_dir() {
                d.add_folder(p.to_string_lossy().into_owned());
                d.go(Route::Files)
            }
        }
    }
    fn close_requested(&mut self, ctx: &mut Context) -> bool {
        if tray::enabled() && !tray::exiting() {
            ctx.hide_window();
            return false;
        }
        self.shutdown();
        true
    }
}
fn run_app() -> Result<(), String> {
    // Shell identity (SMTC app name/artwork) + discrete-GPU preference,
    // before any window exists.
    #[cfg(windows)]
    media::init_windows_identity();
    #[cfg(windows)]
    if let Some(result) = setup::startup() {
        return result;
    }
    let handoff = std::env::args_os()
        .skip(1)
        .any(|arg| arg.to_str() == Some("--replace-instance"));
    let instance = match instance::acquire(handoff) {
        instance::Start::First(guard) => guard,
        instance::Start::Existing => return Ok(()),
    };
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    let enter = rt.enter();
    let app = Moodify {
        window: None,
        auth: Auth::Start("Sign in to listen on this device."),
        rx: mpsc::channel().1,
        task: None,
        desk: None,
        glow: None,
        login_since: None,
    };
    let result = run(
        Options {
            title: instance::name(),
            icon: Some(chrome::app_icon()),
            size: (1340., 844.),
            min_size: (760., 540.),
            ..Default::default()
        },
        app,
    );
    drop(instance);
    // A download that is still running must not keep the program open.
    drop(enter);
    rt.shutdown_background();
    result
}

fn report_startup_error(error: &str) {
    let dir = user_data::data_dir();
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(dir.join("startup-error.log"), format!("{error}\n"));
    #[cfg(windows)]
    {
        use windows::core::PCWSTR;
        use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
        let body: Vec<u16> = format!("Moodify couldn’t start:\n\n{error}")
            .encode_utf16()
            .chain(Some(0))
            .collect();
        let title: Vec<u16> = "Moodify".encode_utf16().chain(Some(0)).collect();
        unsafe {
            MessageBoxW(
                None,
                PCWSTR(body.as_ptr()),
                PCWSTR(title.as_ptr()),
                MB_OK | MB_ICONERROR,
            );
        }
    }
    #[cfg(not(windows))]
    eprintln!("Moodify couldn’t start: {error}");
}

fn main() {
    if let Err(error) = run_app() {
        report_startup_error(&error);
    }
}

struct Desk {
    downloads: downloads::Downloads,
    #[cfg(windows)]
    setup_child: Option<std::process::Child>,
    dj: dj::PanelState,
    dj_access: Option<bool>,
    connect: connect::Receiver,
    media: Option<media::Media>,
    jobs: Jobs,
    rx: mpsc::Receiver<Event>,
    player: Player,
    audio: Arc<PlayerState>,
    local: Arc<PlayerState>,
    prefs: Preferences,
    extra: Extras,
    presence: Option<discord::DiscordPresence>,
    route: Route,
    pages: Pages,
    loading: HashMap<Route, u64>,
    errors: HashMap<Route, &'static str>,
    serial: u64,
    likes: HashSet<String>,
    pending: Option<changes::Undo>,
    art: Art,
    movie: playback::Movie,
    updater: updater::Updater,
    news: Option<updater::News>,
    v: View,
}
