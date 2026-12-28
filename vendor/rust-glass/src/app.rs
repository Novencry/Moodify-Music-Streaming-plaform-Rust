//! Window host: event loop, surface, clipboard, input method and the bridge
//! to screen readers. Draws only when something changes; an idle window uses
//! no CPU or GPU time, and one that nobody can see very little.

use std::collections::VecDeque;
use std::io::Write as _;
use std::sync::Arc;
use std::time::{Duration, Instant};

use winit::application::ApplicationHandler;
use winit::dpi::{LogicalPosition, LogicalSize, PhysicalSize};
use winit::event::{ElementState, Ime, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key as WKey, KeyCode, NamedKey, PhysicalKey};
use winit::window::Theme as WinitTheme;
use winit::window::{CursorIcon, Window, WindowId};

use crate::color::Color;
use crate::context::{Context, Cursor, HostCommand, Waker};
use crate::covered::Cover;
use crate::geometry::{Rect, vec2};
pub use crate::gpu::{FrameStats, Quality};
use crate::gpu::{Gpu, Renderer};
use crate::input::{Event, Key, Modifiers};

/// Timings of recent frames, passed to [`App::update`].
///
/// `ui_ms`, `encode_ms`, `interval_ms` and `gpu.gpu_ms` are smoothed over
/// many frames, which suits a readout. To find a hitch, look at [`Self::last`]
/// and [`Self::peak`], or set the environment variable `RUST_GLASS_TRACE` to a
/// file name to have every frame written there.
#[derive(Clone, Copy, Debug, Default)]
pub struct FrameInfo {
    /// Time spent in UI code and building the draw list, in milliseconds.
    pub ui_ms: f32,
    /// Time spent sending the frame to the GPU, in milliseconds.
    pub encode_ms: f32,
    /// What the renderer did.
    pub gpu: FrameStats,
    /// Time between frames while animating, in milliseconds.
    pub interval_ms: f32,
    /// The last frame, not smoothed.
    pub last: FrameTimes,
    /// The slowest values of the frames in the last two seconds.
    pub peak: FrameTimes,
}

/// Timings of one frame, or the largest of several. See [`FrameInfo`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FrameTimes {
    /// Time in UI code and building the draw list, in milliseconds.
    pub ui_ms: f32,
    /// Time sending the frame to the GPU, in milliseconds.
    pub encode_ms: f32,
    /// GPU time in milliseconds, where the GPU can measure it. The GPU
    /// reports it a frame or two late.
    pub gpu_ms: Option<f32>,
    /// Time since the frame before, in milliseconds. 0 after an idle gap.
    pub interval_ms: f32,
}

impl FrameTimes {
    fn max(self, o: FrameTimes) -> FrameTimes {
        FrameTimes {
            ui_ms: self.ui_ms.max(o.ui_ms),
            encode_ms: self.encode_ms.max(o.encode_ms),
            gpu_ms: match (self.gpu_ms, o.gpu_ms) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            },
            interval_ms: self.interval_ms.max(o.interval_ms),
        }
    }
}

/// The largest timings of the last two seconds.
#[derive(Default)]
pub(crate) struct Peaks(VecDeque<(f64, FrameTimes)>);

impl Peaks {
    pub(crate) fn add(&mut self, time: f64, t: FrameTimes) -> FrameTimes {
        self.0.push_back((time, t));
        while self.0.front().is_some_and(|(at, _)| time - at > 2.0) {
            self.0.pop_front();
        }
        self.0.iter().fold(FrameTimes::default(), |m, (_, t)| m.max(*t))
    }
}

/// Your application. [`run`] calls it to draw each frame.
pub trait App {
    /// Use native window frames unless the application draws its own.
    fn decorations(&self) -> bool { true }
    /// Minimum time between scheduled frames. None allows display refresh rate.
    fn frame_limit(&self) -> Option<Duration> { None }
    /// Opt in to servicing background work without drawing a minimized window.
    fn minimized_interval(&self) -> Option<Duration> { None }
    /// Service non-visual work at the interval requested above.
    fn minimized_update(&mut self) {}
    /// Retain the host window when native integration needs a live window handle.
    fn host_window(&mut self, window: Arc<Window>) { self.window_created(&window); }
    /// Called once, before the first frame. Load images here.
    fn setup(&mut self, _ctx: &mut Context) {}
    /// Describes the whole interface for this frame. Runs only when something
    /// changed or an animation is running.
    fn update(&mut self, ctx: &mut Context, info: &FrameInfo);
    /// Called when a file is dropped on the window.
    fn file_dropped(&mut self, _ctx: &mut Context, _path: &std::path::Path) {}
    /// Called when the user closes the window. Return `false` to keep the
    /// app running, for example after hiding the window with
    /// [`Context::hide_window`] to keep it in the tray.
    fn close_requested(&mut self, _ctx: &mut Context) -> bool {
        true
    }
    /// Called once with the window, after it is created and before it is
    /// shown. It gives the platform handle for calls rust-glass does not make
    /// itself, through `winit::raw_window_handle::HasWindowHandle`.
    fn window_created(&mut self, _window: &winit::window::Window) {}
}

/// An image for the window and the task bar, in RGBA order with 8 bits per
/// channel.
#[derive(Clone, Debug)]
pub struct WindowIcon {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// The pixels, row by row.
    pub rgba: Vec<u8>,
}

/// Settings of the window opened by [`run`].
#[derive(Clone, Debug)]
pub struct Options {
    /// Window title.
    pub title: String,
    /// Initial size in points. The window is made smaller if the screen is.
    pub size: (f32, f32),
    /// Smallest size in points.
    pub min_size: (f32, f32),
    /// Wait for the display refresh before showing a frame.
    pub vsync: bool,
    /// Prefer the integrated GPU on machines with two.
    pub low_power: bool,
    /// Show the window once the first frame is ready. With `false` the app
    /// starts hidden and shows it with [`Context::show_window`].
    pub visible: bool,
    /// Icon of the window and the task bar. Windows and X11 only.
    pub icon: Option<WindowIcon>,
    /// The title bar follows [`Theme::dark`](crate::Theme::dark): a dark
    /// title bar on a dark theme.
    pub title_bar_follows_theme: bool,
    /// Title bar background for the light and the dark theme. Windows 11
    /// only; elsewhere the system draws the title bar.
    pub title_bar_colors: Option<[Color; 2]>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            title: "rust-glass".into(),
            size: (1180.0, 780.0),
            min_size: (480.0, 360.0),
            vsync: true,
            low_power: true,
            visible: true,
            icon: None,
            title_bar_follows_theme: true,
            title_bar_colors: None,
        }
    }
}

/// Events sent to the event loop from other threads.
#[derive(Debug)]
pub(crate) enum HostEvent {
    Access(accesskit_winit::Event),
    Wake,
}

impl From<accesskit_winit::Event> for HostEvent {
    fn from(e: accesskit_winit::Event) -> Self {
        HostEvent::Access(e)
    }
}

/// Writes frames to the file named by `RUST_GLASS_TRACE`.
struct Trace {
    out: std::io::BufWriter<std::fs::File>,
    /// First input since the last frame, and what it was.
    input: Option<(Instant, &'static str)>,
}

impl Trace {
    fn open() -> Option<Self> {
        let path = std::env::var_os("RUST_GLASS_TRACE")?;
        match std::fs::File::create(&path) {
            Ok(f) => Some(Trace { out: std::io::BufWriter::new(f), input: None }),
            Err(e) => {
                log::warn!("cannot write the trace to {}: {e}", path.to_string_lossy());
                None
            }
        }
    }
}

/// Without a change, the last picture is shown again after this long. A GPU
/// that was reset is noticed then.
const SHOW_AGAIN: Duration = Duration::from_secs(3);
/// Time between frames while other windows hide this one. Previews in the
/// task bar still move.
const COVERED_PAUSE: Duration = Duration::from_millis(250);
/// AMD's driver keeps one processor core busy until a new window has shown
/// this many pictures, changed or not. They are shown soon after the window
/// opens, where a window at rest would take minutes.
const FIRST_PICTURES: u32 = 130;
/// Time between those of them that show nothing new.
const FIRST_PAUSE: Duration = Duration::from_millis(8);
/// With a frame due this soon, measurements wait for it.
const SOON: Duration = Duration::from_millis(33);

/// Runs one frame of UI code, again when sizes were guessed.
pub(crate) fn run_ui(
    ctx: &mut Context,
    app: &mut dyn App,
    info: &FrameInfo,
    size: crate::geometry::Vec2,
    ppp: f32,
    time: f64,
    events: &[Event],
) {
    ctx.begin_frame(size, ppp, time, events);
    app.update(ctx, info);
    ctx.end_frame();
    let mut tries = 0;
    while ctx.wants_relayout() && tries < 3 {
        tries += 1;
        ctx.begin_frame(size, ppp, time, &[]);
        app.update(ctx, info);
        ctx.end_frame();
    }
    if ctx.wants_relayout() {
        ctx.request_repaint();
    }
}

struct Live {
    window: Arc<Window>,
    gpu: Gpu,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    renderer: Option<Renderer>,
    raster: Option<crate::raster::Raster>,
    cursor: Cursor,
    access: accesskit_winit::Adapter,
    /// Caret rectangle given to the input method, `None` while no field has focus.
    ime: Option<Rect>,
}

struct Host<A: App> {
    app: A,
    ctx: Context,
    options: Options,
    live: Option<Live>,
    proxy: EventLoopProxy<HostEvent>,
    events: Vec<Event>,
    start: Instant,
    last: Instant,
    info: FrameInfo,
    clipboard: Option<arboard::Clipboard>,
    redraw: bool,
    was_animating: bool,
    error: Option<String>,
    /// When the app asked for a frame with `request_repaint_after`.
    wake_at: Option<Instant>,
    peaks: Peaks,
    trace: Option<Trace>,
    window_dark: Option<bool>,
    /// Shows the next frame even if nothing changed: the surface is new, or
    /// the system wants the window painted.
    show_again: bool,
    /// When the window last got a picture.
    shown: Instant,
    /// How many it got so far.
    pictures: u32,
    /// The last frame changed nothing, so nothing waited for the display.
    skipped: bool,
    /// Time between two refreshes of the display, once it was needed.
    refresh: Option<Duration>,
    cover: Cover,
}

/// Opens a window and runs `app` until the window closes.
///
/// # Errors
///
/// Returns an error when the window or the GPU cannot be set up.
pub fn run(options: Options, app: impl App + 'static) -> Result<(), String> {
    let start = Instant::now();
    let el = EventLoop::<HostEvent>::with_user_event().build().map_err(|e| e.to_string())?;
    let mut host = Host {
        app,
        ctx: Context::new(),
        options,
        live: None,
        proxy: el.create_proxy(),
        events: Vec::new(),
        start,
        last: Instant::now(),
        info: FrameInfo::default(),
        clipboard: None,
        redraw: true,
        was_animating: false,
        error: None,
        wake_at: None,
        peaks: Peaks::default(),
        trace: Trace::open(),
        window_dark: None,
        show_again: true,
        shown: Instant::now(),
        pictures: 0,
        skipped: false,
        refresh: None,
        cover: Cover::new(),
    };
    el.run_app(&mut host).map_err(|e| e.to_string())?;
    match host.error {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

impl<A: App> Host<A> {
    fn create(&mut self, el: &ActiveEventLoop) -> Result<Live, String> {
        let o = &self.options;
        let attrs = Window::default_attributes()
            .with_decorations(self.app.decorations())
            .with_title(&o.title)
            .with_inner_size(LogicalSize::new(o.size.0, o.size.1))
            .with_min_inner_size(LogicalSize::new(o.min_size.0, o.min_size.1))
            // Shown after the first frame, so there is no flash.
            .with_visible(false);
        let attrs = match &o.icon {
            Some(i) => match winit::window::Icon::from_rgba(i.rgba.clone(), i.width, i.height) {
                Ok(icon) => attrs.with_window_icon(Some(icon)),
                Err(e) => {
                    log::warn!("window icon: {e}");
                    attrs
                }
            },
            None => attrs,
        };
        let window = Arc::new(el.create_window(attrs).map_err(|e| e.to_string())?);
        let proxy = self.proxy.clone();
        self.ctx.set_waker(Waker(Arc::new(move || {
            let _ = proxy.send_event(HostEvent::Wake);
        })));
        // Must exist before the window is shown.
        let access = accesskit_winit::Adapter::with_event_loop_proxy(el, &window, self.proxy.clone());
        fit_on_screen(&window);
        let open = |instance: wgpu::Instance, software: bool| {
            let surface = instance.create_surface(window.clone()).map_err(|e| e.to_string())?;
            let gpu = if software {
                Gpu::new_software(instance, Some(&surface), o.low_power)?
            } else {
                Gpu::new(instance, Some(&surface), o.low_power)?
            };
            Ok::<_, String>((gpu, surface))
        };
        // Prefer the native DX12 stack on Windows, then Vulkan, then WARP.
        // Some third-party Vulkan drivers crash while creating the device even
        // though DX12 works, so DX12 is the safer default.
        let (gpu, surface) = if cfg!(windows) && std::env::var_os("WGPU_BACKEND").is_none() {
            let dx = open(Gpu::instance_for(wgpu::Backends::DX12), false);
            match dx {
                Ok((gpu, surface)) if gpu.adapter.get_info().device_type != wgpu::DeviceType::Cpu => {
                    (gpu, surface)
                }
                dx_soft => {
                    let vk = open(Gpu::instance_for(wgpu::Backends::VULKAN), false);
                    match vk {
                        Ok((gpu, surface))
                            if gpu.adapter.get_info().device_type != wgpu::DeviceType::Cpu =>
                        {
                            (gpu, surface)
                        }
                        vk_soft => dx_soft
                            .ok()
                            .or(vk_soft.ok())
                            .or_else(|| open(Gpu::instance_for(wgpu::Backends::DX12), true).ok())
                            .or_else(|| open(Gpu::instance_for(wgpu::Backends::VULKAN), true).ok())
                            .ok_or_else(|| {
                                "no usable Windows graphics adapter (DX12/Vulkan/WARP failed)"
                                    .to_string()
                            })?,
                    }
                }
            }
        } else {
            match open(Gpu::instance(), false) {
                Ok(gpu) => gpu,
                Err(_) => open(Gpu::instance(), true)?,
            }
        };
        let info = gpu.adapter.get_info();
        self.ctx.paint.software = info.device_type == wgpu::DeviceType::Cpu
            || info.name.contains("Microsoft Basic Render");
        let caps = surface.get_capabilities(&gpu.adapter);
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|f| matches!(f, wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Rgba8Unorm))
            .unwrap_or(caps.formats[0]);
        let size = window.inner_size();
        let mut config = surface
            .get_default_config(&gpu.adapter, size.width.max(1), size.height.max(1))
            .ok_or("the surface is not supported by the adapter")?;
        config.format = format;
        let cpu = cfg!(windows) && self.ctx.paint.software;
        config.present_mode =
            if o.vsync { wgpu::PresentMode::AutoVsync } else { wgpu::PresentMode::AutoNoVsync };
        config.desired_maximum_frame_latency = 1;
        if !cpu { surface.configure(&gpu.device, &config); }
        let mut renderer = (!cpu).then(|| Renderer::new(&gpu, format));
        if let Some(renderer) = &mut renderer {
            renderer.set_timing(self.trace.is_some());
        }
        let raster = cpu.then(crate::raster::Raster::default);
        log::info!("rendering on {}", gpu.describe());
        Ok(Live { window, gpu, surface, config, renderer, raster, cursor: Cursor::Default, access, ime: None })
    }

    fn frame(&mut self) {
        let Some(live) = &mut self.live else { return };
        let PhysicalSize { width, height } = live.window.inner_size();
        if width == 0 || height == 0 {
            return;
        }
        if (width, height) != (live.config.width, live.config.height) {
            live.config.width = width;
            live.config.height = height;
            if live.raster.is_none() { live.surface.configure(&live.gpu.device, &live.config); }
            self.show_again = true;
        }
        let now = Instant::now();
        let mut interval = 0.0;
        if self.was_animating {
            interval = (now - self.last).as_secs_f32() * 1000.0;
            self.info.interval_ms = if self.info.interval_ms == 0.0 {
                interval
            } else {
                self.info.interval_ms * 0.9 + interval * 0.1
            };
        }
        self.last = now;
        self.wake_at = None;

        if let Some(renderer) = &mut live.renderer { self.ctx.apply_stats(renderer.poll_stats()); }
        let ppp = live.window.scale_factor() as f32;
        let size = vec2(width as f32, height as f32) / ppp;
        let events = std::mem::take(&mut self.events);
        let time = (now - self.start).as_secs_f64();
        run_ui(&mut self.ctx, &mut self.app, &self.info, size, ppp, time, &events);
        if self.ctx.accessibility() {
            let (ctx, title) = (&self.ctx, &self.options.title);
            live.access.update_if_active(|| ctx.access_update(title));
        }
        if live.ime != self.ctx.ime_area {
            match self.ctx.ime_area {
                Some(r) => {
                    if live.ime.is_none() {
                        live.window.set_ime_allowed(true);
                    }
                    live.window.set_ime_cursor_area(
                        LogicalPosition::new(r.min.x, r.min.y),
                        LogicalSize::new(r.width().max(1.0), r.height().max(1.0)),
                    );
                }
                None => live.window.set_ime_allowed(false),
            }
            live.ime = self.ctx.ime_area;
        }
        let ui_done = Instant::now();
        let smooth = |old: f32, new: f32| if old == 0.0 { new } else { old * 0.9 + new * 0.1 };
        let ui_ms = (ui_done - now).as_secs_f32() * 1000.0;
        self.info.ui_ms = smooth(self.info.ui_ms, ui_ms);

        if let Some(renderer) = &mut live.renderer {
            for u in self.ctx.uploads.drain(..) {
                renderer.upload_image(u);
            }
            for id in self.ctx.removed_images.drain(..) {
                renderer.remove_image(id);
            }
            renderer.upload_atlas(&mut self.ctx.text);
        } else if let Some(raster)=&mut live.raster {raster.upload(&mut self.ctx); }

        let mut enc = Instant::now();
        let mut encode = Duration::ZERO;
        self.skipped = false;
        if let Some(renderer) = &mut live.renderer {
            use wgpu::CurrentSurfaceTexture as C;
            let changed = renderer.prepare(&self.ctx.paint.data, width, height);
            // On Windows the window keeps its last picture until it gets
            // another one. Elsewhere it may not.
            self.skipped = cfg!(windows)
                && !changed
                && !self.show_again
                && now.duration_since(self.shown) < SHOW_AGAIN;
            if !self.skipped {
                encode = enc.elapsed();
                let frame = match live.surface.get_current_texture() {
                    C::Success(t) => t,
                    C::Suboptimal(t) => {
                        // Use it now, reconfigure on the next frame.
                        live.config.width = 0;
                        t
                    }
                    lost => {
                        renderer.invalidate();
                        self.show_again = true;
                        if matches!(lost, C::Outdated | C::Lost) {
                            live.surface.configure(&live.gpu.device, &live.config);
                            self.redraw = true;
                        } else {
                            self.redraw = !live.window.is_minimized().unwrap_or(false);
                        }
                        return;
                    }
                };
                // Waiting for the display does not count.
                enc = Instant::now();
                let view = frame.texture.create_view(&Default::default());
                renderer.draw(&self.ctx.paint.data, &view);
                live.window.pre_present_notify();
                live.gpu.queue.present(frame);
                self.shown = now;
                self.pictures = self.pictures.saturating_add(1);
                self.show_again = false;
            }
            self.info.gpu = renderer.frame_stats;
        } else {
            #[cfg(windows)]
            if let Some(raster) = &mut live.raster {
                let pixels = raster.draw(&self.ctx, width as usize, height as usize);
                live.window.pre_present_notify();
                crate::raster::present(&live.window, pixels, width, height);
            }
        }
        let encode_ms = (encode + enc.elapsed()).as_secs_f32() * 1000.0;
        self.info.encode_ms = smooth(self.info.encode_ms, encode_ms);

        let last = FrameTimes { ui_ms, encode_ms, gpu_ms: self.info.gpu.gpu_ms_last, interval_ms: interval };
        self.info.last = last;
        self.info.peak = self.peaks.add(time, last);
        if let Some(t) = &mut self.trace {
            let g = &self.info.gpu;
            let gpu = g.gpu_ms_last.map_or("-".into(), |ms| format!("{ms:.2}"));
            let _ = write!(
                t.out,
                "t={time:.3} frame ui {ui_ms:.2} encode {encode_ms:.2} gpu {gpu} interval {interval:.1} ms, \
                 {} passes, {} kpx redrawn, {} kpx captured",
                g.passes,
                g.redrawn_px / 1000,
                g.captured_px / 1000,
            );
            if let Some((at, what)) = t.input.take() {
                let _ = write!(t.out, ", {what} to present {:.1} ms", at.elapsed().as_secs_f32() * 1000.0);
            }
            let _ = writeln!(t.out);
            let _ = t.out.flush();
        }

        if live.cursor != self.ctx.cursor {
            live.cursor = self.ctx.cursor;
            live.window.set_cursor_visible(live.cursor != Cursor::Hidden);
            live.window.set_cursor(match live.cursor {
                Cursor::Default | Cursor::Hidden => CursorIcon::Default,
                Cursor::Pointer => CursorIcon::Pointer,
                Cursor::Text => CursorIcon::Text,
                Cursor::Grab => CursorIcon::Default,
                Cursor::ResizeHorizontal => CursorIcon::EwResize,
                Cursor::NotAllowed => CursorIcon::NotAllowed,
            });
        }
        self.was_animating = self.ctx.wants_repaint();
        self.redraw |= self.was_animating;
        self.wake_at =
            self.ctx.repaint_deadline().map(|at| self.start + Duration::from_secs_f64(at.max(0.0)));
        self.sync_window_theme();
    }

    /// Shows the last picture again until there were [`FIRST_PICTURES`], and
    /// returns when the next one is due. Movement goes first.
    fn first_pictures(&mut self) -> Option<Instant> {
        if !cfg!(windows) || self.pictures == 0 || self.pictures >= FIRST_PICTURES {
            return None;
        }
        let live = self.live.as_mut()?;
        let hidden = live.window.is_minimized() == Some(true) || live.window.is_visible() == Some(false);
        if (self.redraw || self.was_animating) && !hidden && !self.cover.covered() {
            return None;
        }
        let renderer = live.renderer.as_mut()?;
        let now = Instant::now();
        if now >= self.shown + FIRST_PAUSE {
            use wgpu::CurrentSurfaceTexture as C;
            if let C::Success(frame) | C::Suboptimal(frame) = live.surface.get_current_texture() {
                renderer.draw_again(&frame.texture.create_view(&Default::default()));
                live.gpu.queue.present(frame);
            }
            self.shown = now;
            self.pictures += 1;
        }
        Some(self.shown + FIRST_PAUSE)
    }

    /// A dark title bar on a dark theme, and the title bar colors of the
    /// options.
    fn sync_window_theme(&mut self) {
        let Some(live) = &self.live else { return };
        let dark = self.ctx.theme.dark;
        if !self.options.title_bar_follows_theme || self.window_dark == Some(dark) {
            return;
        }
        self.window_dark = Some(dark);
        live.window.set_theme(Some(if dark { WinitTheme::Dark } else { WinitTheme::Light }));
        #[cfg(target_os = "windows")]
        if let Some(colors) = self.options.title_bar_colors {
            use winit::platform::windows::{Color as WinColor, WindowExtWindows};
            let c = colors[dark as usize].to_array();
            let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
            let background = WinColor::from_rgb(byte(c[0]), byte(c[1]), byte(c[2]));
            live.window.set_title_background_color(Some(background));
            let text = if dark { WinColor::from_rgb(255, 255, 255) } else { WinColor::from_rgb(0, 0, 0) };
            live.window.set_title_text_color(text);
        }
    }

    fn run_commands(&mut self, el: &ActiveEventLoop) {
        for c in std::mem::take(&mut self.ctx.host_commands) {
            match c {
                HostCommand::Copy(s) => {
                    if self.clipboard.is_none() {
                        self.clipboard = arboard::Clipboard::new().ok();
                    }
                    if let Some(cb) = &mut self.clipboard {
                        let _ = cb.set_text(s);
                    }
                }
                HostCommand::OpenUrl(u) => open_url(&u),
                HostCommand::Close => if self.app.close_requested(&mut self.ctx) { el.exit() },
                HostCommand::Hide => {
                    if let Some(l) = &self.live {
                        l.window.set_visible(false);
                    }
                }
                HostCommand::Show => {
                    if let Some(l) = &self.live {
                        l.window.set_visible(true);
                        l.window.set_minimized(false);
                        l.window.focus_window();
                        self.cover.visible();
                        self.show_again = true;
                        self.redraw = true;
                    }
                }
            }
        }
    }

    fn key(&mut self, k: &WKey, physical: PhysicalKey) -> Option<Key> {
        Some(match k {
            WKey::Named(n) => match n {
                NamedKey::Enter => Key::Enter,
                NamedKey::Escape => Key::Escape,
                NamedKey::Tab => Key::Tab,
                NamedKey::Space => Key::Space,
                NamedKey::Backspace => Key::Backspace,
                NamedKey::Delete => Key::Delete,
                NamedKey::ArrowLeft => Key::Left,
                NamedKey::ArrowRight => Key::Right,
                NamedKey::ArrowUp => Key::Up,
                NamedKey::ArrowDown => Key::Down,
                NamedKey::Home => Key::Home,
                NamedKey::End => Key::End,
                NamedKey::PageUp => Key::PageUp,
                NamedKey::PageDown => Key::PageDown,
                NamedKey::F11 => Key::F11,
                _ => return None,
            },
            WKey::Character(s) => Key::Char(shortcut_letter(s.chars().next()?, physical)),
            _ => return None,
        })
    }
}

// Preserve logical Latin shortcuts (e.g. AZERTY). With a non-Latin layout
// use the physical letter key for commands only. Text stays in event.text.
fn shortcut_letter(logical: char, physical: PhysicalKey) -> char {
    use KeyCode::*;
    if logical.is_ascii_alphabetic() {
        return logical.to_ascii_lowercase();
    }
    let PhysicalKey::Code(code) = physical else {
        return logical;
    };
    match code {
        KeyA => 'a',
        KeyB => 'b',
        KeyC => 'c',
        KeyD => 'd',
        KeyE => 'e',
        KeyF => 'f',
        KeyG => 'g',
        KeyH => 'h',
        KeyI => 'i',
        KeyJ => 'j',
        KeyK => 'k',
        KeyL => 'l',
        KeyM => 'm',
        KeyN => 'n',
        KeyO => 'o',
        KeyP => 'p',
        KeyQ => 'q',
        KeyR => 'r',
        KeyS => 's',
        KeyT => 't',
        KeyU => 'u',
        KeyV => 'v',
        KeyW => 'w',
        KeyX => 'x',
        KeyY => 'y',
        KeyZ => 'z',
        _ => logical,
    }
}

#[test]
fn shortcut_letters_follow_non_latin_key_positions() {
    assert_eq!(shortcut_letter('ь', KeyCode::KeyM.into()), 'm');
    assert_eq!(shortcut_letter('А', KeyCode::KeyF.into()), 'f');
    assert_eq!(shortcut_letter('М', KeyCode::KeyV.into()), 'v');
    assert_eq!(shortcut_letter('Q', KeyCode::KeyA.into()), 'q');
}

impl<A: App> ApplicationHandler<HostEvent> for Host<A> {
    fn user_event(&mut self, _: &ActiveEventLoop, ev: HostEvent) {
        use accesskit_winit::WindowEvent as W;
        let ev = match ev {
            HostEvent::Access(ev) => ev,
            HostEvent::Wake => {
                self.redraw = true;
                return;
            }
        };
        match ev.window_event {
            W::InitialTreeRequested => self.ctx.set_accessibility(true),
            W::ActionRequested(req) => {
                if let Some((id, a)) = crate::accessibility::from_accesskit(&req) {
                    self.events.push(Event::Access(id, a));
                }
            }
            W::AccessibilityDeactivated => self.ctx.set_accessibility(false),
        }
        self.redraw = true;
    }

    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.live.is_some() {
            return;
        }
        // Raw mouse and keyboard input is not used, and would wake the window
        // for every step of the mouse anywhere on the screen.
        el.listen_device_events(winit::event_loop::DeviceEvents::Never);
        match self.create(el) {
            Ok(l) => {
                self.app.host_window(l.window.clone());
                self.live = Some(l);
                self.app.setup(&mut self.ctx);
                self.frame();
                if let Some(l) = &self.live
                    && self.options.visible
                {
                    l.window.set_visible(true);
                }
                self.redraw = true;
                self.run_commands(el);
            }
            Err(e) => {
                self.error = Some(e);
                el.exit();
            }
        }
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _: WindowId, ev: WindowEvent) {
        if let Some(l) = &mut self.live {
            l.access.process_event(&l.window, &ev);
        }
        let ppp = self.live.as_ref().map_or(1.0, |l| l.window.scale_factor());
        let mut dirty = true;
        let label = match &ev {
            WindowEvent::MouseInput { state: ElementState::Pressed, .. } => "press",
            WindowEvent::MouseInput { .. } => "release",
            WindowEvent::KeyboardInput { .. } => "key",
            WindowEvent::MouseWheel { .. } => "scroll",
            WindowEvent::CursorMoved { .. } => "move",
            _ => "input",
        };
        match ev {
            WindowEvent::CloseRequested => {
                if self.app.close_requested(&mut self.ctx) {
                    el.exit();
                    return;
                }
            }
            WindowEvent::RedrawRequested => {
                self.redraw = false;
                // On Windows only the system asks this way.
                self.show_again = true;
                self.frame();
                dirty = false;
            }
            WindowEvent::CursorMoved { position, .. } => {
                let p = position.to_logical::<f32>(ppp);
                self.events.push(Event::PointerMoved(vec2(p.x, p.y)));
            }
            WindowEvent::CursorLeft { .. } => self.events.push(Event::PointerLeft),
            WindowEvent::MouseInput { state, button, .. } => match (state, button) {
                (ElementState::Pressed, MouseButton::Left) => self.events.push(Event::PointerDown),
                (ElementState::Released, MouseButton::Left) => self.events.push(Event::PointerUp),
                (ElementState::Pressed, MouseButton::Right) => self.events.push(Event::SecondaryDown),
                (ElementState::Pressed, MouseButton::Back) => self.events.push(Event::Back),
                (ElementState::Pressed, MouseButton::Forward) => self.events.push(Event::Forward),
                _ => dirty = false,
            },
            WindowEvent::Touch(t) => {
                let p = t.location.to_logical::<f32>(ppp);
                self.events.push(Event::PointerMoved(vec2(p.x, p.y)));
                match t.phase {
                    winit::event::TouchPhase::Started => self.events.push(Event::PointerDown),
                    winit::event::TouchPhase::Moved => {}
                    _ => {
                        self.events.push(Event::PointerUp);
                        self.events.push(Event::PointerLeft);
                    }
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let d = match delta {
                    MouseScrollDelta::LineDelta(x, y) => vec2(x, y) * 56.0,
                    MouseScrollDelta::PixelDelta(p) => {
                        let p = p.to_logical::<f32>(ppp);
                        vec2(p.x, p.y)
                    }
                };
                self.events.push(Event::Scroll(d));
            }
            WindowEvent::ModifiersChanged(m) => {
                let s = m.state();
                self.events.push(Event::Modifiers(Modifiers {
                    shift: s.shift_key(),
                    ctrl: s.control_key(),
                    alt: s.alt_key(),
                    command: if cfg!(target_os = "macos") { s.super_key() } else { s.control_key() },
                }));
            }
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                // A whole chord may arrive between redraws. Use the most
                // recent queued modifiers, not just the previous frame.
                let m = self.events.iter().rev().find_map(|e| match e {
                    Event::Modifiers(m) => Some(*m),
                    _ => None,
                }).unwrap_or(self.ctx.input.modifiers);
                if let Some(k) = self.key(&event.logical_key, event.physical_key) {
                    if k == Key::Char('v') && m.command {
                        if self.clipboard.is_none() {
                            self.clipboard = arboard::Clipboard::new().ok();
                        }
                        if let Some(t) = self.clipboard.as_mut().and_then(|c| c.get_text().ok()) {
                            self.events.push(Event::Paste(t));
                        }
                    } else {
                        self.events.push(Event::Key(k));
                    }
                }
                if !m.command
                    && let Some(t) = &event.text
                    && !t.chars().all(char::is_control)
                {
                    self.events.push(Event::Text(t.to_string()));
                }
            }
            WindowEvent::Ime(Ime::Commit(t)) => {
                self.events.push(Event::Preedit(String::new(), None));
                self.events.push(Event::Text(t));
            }
            WindowEvent::Ime(Ime::Preedit(t, c)) => self.events.push(Event::Preedit(t, c)),
            WindowEvent::Ime(Ime::Disabled) => self.events.push(Event::Preedit(String::new(), None)),
            WindowEvent::Focused(f) => {
                self.events.push(Event::Focus(f));
                self.show_again = true;
                if f {
                    self.cover.visible();
                }
            }
            WindowEvent::DroppedFile(p) => self.app.file_dropped(&mut self.ctx, &p),
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => {
                self.show_again = true;
                self.refresh = None;
                self.cover.visible();
            }
            WindowEvent::Occluded(false) => {
                self.show_again = true;
                self.cover.visible();
            }
            WindowEvent::ThemeChanged(_) => self.show_again = true,
            WindowEvent::Moved(_) => {
                // It may be on another display now.
                self.refresh = None;
                dirty = false;
            }
            _ => dirty = false,
        }
        if dirty && label != "input" {
            self.cover.visible();
        }
        self.redraw |= dirty;
        if dirty
            && let Some(t) = &mut self.trace
            && t.input.is_none()
        {
            t.input = Some((Instant::now(), label));
        }
        self.run_commands(el);
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        self.next_frame(el);
        if let Some(at) = self.first_pictures() {
            match el.control_flow() {
                ControlFlow::Poll => {}
                ControlFlow::Wait => el.set_control_flow(ControlFlow::WaitUntil(at)),
                ControlFlow::WaitUntil(other) => el.set_control_flow(ControlFlow::WaitUntil(at.min(other))),
            }
        }
    }
}

impl<A: App> Host<A> {
    /// Draws the frame that is due, and sleeps until the next one.
    fn next_frame(&mut self, el: &ActiveEventLoop) {
        self.run_commands(el);
        let Some(live) = &mut self.live else { return };
        let now = Instant::now();
        if let Some(dt) = self.app.minimized_interval()
            && (live.window.is_minimized() == Some(true)
                || live.window.is_visible() == Some(false))
        {
            if now.duration_since(self.last) >= dt {
                self.last = now;
                self.app.minimized_update();
            }
            self.was_animating = false;
            self.redraw = true;
            el.set_control_flow(ControlFlow::WaitUntil(self.last + dt));
            return;
        }
        if self.wake_at.is_some_and(|at| at <= now) {
            self.wake_at = None;
            self.redraw = true;
        }
        let was_covered = self.cover.covered();
        let covered = self.cover.update(&live.window, now);
        if was_covered && !covered {
            // What it shows is a moment old.
            self.redraw = true;
            self.last = now.checked_sub(COVERED_PAUSE).unwrap_or(now);
        }
        // Nobody sees the way a movement takes, so it is done at once.
        self.ctx.longest_step = if covered { COVERED_PAUSE.as_secs_f32() } else { Context::LONGEST_STEP };
        if self.redraw {
            let mut pace = self.app.frame_limit().unwrap_or_default();
            if self.skipped {
                // Nothing was shown, so the display did not hold it back.
                pace = pace.max(*self.refresh.get_or_insert_with(|| refresh_of(&live.window)));
            }
            if covered {
                pace = pace.max(COVERED_PAUSE);
            }
            let ready = self.last + pace;
            if now < ready {
                let until = if covered { ready.min(self.cover.next()) } else { ready };
                el.set_control_flow(ControlFlow::WaitUntil(until));
                return;
            }
            if !cfg!(windows) {
                live.window.request_redraw();
                el.set_control_flow(ControlFlow::Wait);
                return;
            }
            // Input that arrived is handled by now. Asking the system for a
            // paint message first would only come back here.
            self.redraw = false;
            self.frame();
            self.run_commands(el);
            // The loop comes right back to plan the next frame.
            el.set_control_flow(ControlFlow::Poll);
            return;
        }
        // Nothing to draw, but measurements may still be on their way. A
        // frame that comes soon looks at them anyway.
        let mut until = self.wake_at;
        if let Some(renderer) = &mut live.renderer
            && until.is_none_or(|at| at > now + SOON)
            && renderer.stats_pending()
        {
            let stats = renderer.poll_stats();
            if self.ctx.apply_stats(stats) {
                self.redraw = true;
            }
            let soon = now + Duration::from_millis(8);
            until = Some(until.map_or(soon, |at| at.min(soon)));
        }
        el.set_control_flow(match until {
            Some(at) => ControlFlow::WaitUntil(at),
            None => ControlFlow::Wait,
        });
    }
}

/// Time between two refreshes of the display that shows the window.
fn refresh_of(window: &Window) -> Duration {
    let rate = window.current_monitor().and_then(|m| m.refresh_rate_millihertz());
    Duration::from_secs_f64(1000.0 / f64::from(rate.filter(|r| *r > 0).unwrap_or(60_000)))
}

/// Center the window on its monitor, smaller if it would not fit.
fn fit_on_screen(window: &Window) {
    let Some(m) = window.current_monitor().or_else(|| window.primary_monitor()) else { return };
    let (area, at) = (m.size(), m.position());
    // Room for a taskbar or dock and the title bar.
    let reserve = (96.0 * m.scale_factor()) as u32;
    let size = window.inner_size();
    let w = size.width.min(area.width.saturating_sub(reserve / 4));
    let h = size.height.min(area.height.saturating_sub(reserve));
    if (w, h) != (size.width, size.height) {
        let _ = window.request_inner_size(PhysicalSize::new(w, h));
    }
    let x = at.x + (area.width.saturating_sub(w) / 2) as i32;
    let y = at.y + (area.height.saturating_sub(h + reserve / 2) / 3) as i32;
    window.set_outer_position(winit::dpi::PhysicalPosition::new(x, y));
}

#[cfg(target_os = "windows")]
fn open_url_windows(u: &str) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "shell32")]
    unsafe extern "system" {
        fn ShellExecuteW(
            hwnd: *mut std::ffi::c_void,
            operation: *const u16,
            file: *const u16,
            parameters: *const u16,
            directory: *const u16,
            show: i32,
        ) -> isize;
    }
    let operation: Vec<u16> = "open".encode_utf16().chain(std::iter::once(0)).collect();
    let file: Vec<u16> = std::ffi::OsStr::new(u)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            operation.as_ptr(),
            file.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            1,
        )
    };
    if result > 32 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

fn open_url(u: &str) {
    if !(u.starts_with("https://") || u.starts_with("http://")) {
        return;
    }
    #[cfg(target_os = "windows")]
    let r = open_url_windows(u);
    #[cfg(target_os = "macos")]
    let r = std::process::Command::new("open")
        .arg(u)
        .spawn()
        .map(|_| ());
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let r = std::process::Command::new("xdg-open")
        .arg(u)
        .spawn()
        .map(|_| ());
    if let Err(e) = r {
        log::warn!("could not open {u}: {e}");
    }
}
