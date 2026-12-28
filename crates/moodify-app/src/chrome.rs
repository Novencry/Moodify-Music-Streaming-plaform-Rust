use super::*;

#[cfg(windows)]
use rust_glass::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
#[cfg(windows)]
use windows::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM},
    UI::{
        HiDpi::GetDpiForWindow,
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::*,
    },
};

#[cfg(windows)]
#[link(name = "dwmapi")]
extern "system" {
    fn DwmSetWindowAttribute(
        hwnd: isize,
        attr: u32,
        value: *const core::ffi::c_void,
        size: u32,
    ) -> i32;
}

// Native non-client hit tests run before press/move events can be batched
// by the frame limiter. No Rust pointers are retained by the window.
#[cfg(windows)]
pub fn native_frame(w: &Window, enabled: bool) {
    if let Ok(handle) = w.window_handle() {
        if let RawWindowHandle::Win32(raw) = handle.as_raw() {
            let hwnd = HWND(raw.hwnd.get() as _);
            unsafe {
                if enabled {
                    let _ = SetWindowSubclass(hwnd, Some(test_frame), 1, 0);
                    // Windows 11 DWM rounds the borderless window corners.
                    let corner: i32 = 2; // DWMWCP_ROUND
                    let _ = DwmSetWindowAttribute(
                        hwnd.0 as isize,
                        33, // DWMWA_WINDOW_CORNER_PREFERENCE
                        (&corner as *const i32).cast(),
                        std::mem::size_of::<i32>() as u32,
                    );
                } else {
                    let _ = RemoveWindowSubclass(hwnd, Some(test_frame), 1);
                }
            }
        }
    }
}

/// Keeps the display on while the fullscreen player is up.
#[cfg(windows)]
pub fn keep_awake(on: bool) {
    use windows::Win32::System::Power::{
        SetThreadExecutionState, ES_CONTINUOUS, ES_DISPLAY_REQUIRED,
    };
    unsafe {
        SetThreadExecutionState(if on {
            ES_CONTINUOUS | ES_DISPLAY_REQUIRED
        } else {
            ES_CONTINUOUS
        });
    }
}

#[cfg(not(windows))]
pub fn keep_awake(_on: bool) {}

#[cfg(not(windows))]
pub fn native_frame(_w: &Window, _enabled: bool) {}

#[cfg(windows)]
unsafe extern "system" fn test_frame(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    if msg == WM_NCDESTROY {
        let _ = RemoveWindowSubclass(hwnd, Some(test_frame), id);
    }
    if msg == WM_NCHITTEST {
        let mut r = RECT::default();
        if GetWindowRect(hwnd, &mut r).is_ok() {
            let scale = GetDpiForWindow(hwnd).max(96) as f32 / 96.;
            let x = (lp.0 as i16 as i32 - r.left) as f32 / scale;
            let y = ((lp.0 >> 16) as i16 as i32 - r.top) as f32 / scale;
            let w = (r.right - r.left) as f32 / scale;
            let h = (r.bottom - r.top) as f32 / scale;
            if !IsZoomed(hwnd).as_bool() {
                let edge = match (x < 7., x > w - 7., y < 7., y > h - 7.) {
                    (true, _, true, _) => Some(HTTOPLEFT),
                    (true, _, _, true) => Some(HTBOTTOMLEFT),
                    (_, true, true, _) => Some(HTTOPRIGHT),
                    (_, true, _, true) => Some(HTBOTTOMRIGHT),
                    (true, _, _, _) => Some(HTLEFT),
                    (_, true, _, _) => Some(HTRIGHT),
                    (_, _, true, _) => Some(HTTOP),
                    (_, _, _, true) => Some(HTBOTTOM),
                    _ => None,
                };
                if let Some(code) = edge {
                    return LRESULT(code as isize);
                }
            }
            if y < 36. && x < w - 105. {
                return LRESULT(HTCAPTION as isize);
            }
        }
    }
    DefSubclassProc(hwnd, msg, wp, lp)
}

#[cfg(windows)]
pub fn controls(ctx: &mut Context, w: &Window) {
    if w.fullscreen().is_some() {
        return;
    }
    let a = ctx.screen;
    let id = Id::new("chrome");
    let layer = ctx.layer(id, Order::Bar);
    let top = sub(a, 6., 6., a.width() - 12., 29.);
    let mut ui = Ui::new(ctx, layer, id, top);
    text(
        &mut ui,
        rect(24., 7., 100., 26.),
        "Moodify",
        13.,
        Weight::Bold,
        WHITE,
    );
    for (n, (col, label, i)) in [
        (0xffc457, "Minimize window", Icon::Minus),
        (0x58dc8e, "Maximize window", Icon::Expand),
        (0xff6968, "Close window", Icon::Close),
    ]
    .into_iter()
    .enumerate()
    {
        let b = rect(a.right() - 100. + n as f32 * 29., 7., 26., 26.);
        let (r, t) = hit(&mut ui, label, b, label);
        let d = press(&mut ui, &r);
        let mut p = ui.painter();
        p.fill(b.shrink(6.5 - 2. * t + d), Corner::Capsule, Color::hex(col));
        if t > 0.02 {
            p.icon(b.center(), 12., i, INK.fade(t))
        }
        if r.clicked() {
            match n {
                0 => w.set_minimized(true),
                1 => w.set_maximized(!w.is_maximized()),
                _ => ui
                    .ctx
                    .host_commands
                    .push(rust_glass::context::HostCommand::Close),
            }
        }
    }
}

#[cfg(not(windows))]
pub fn controls(_ctx: &mut Context, _w: &Window) {}

/// Window/tray icon: Moodify's logo (`assets/moodify-logo.png`, from
/// `D:\Moodify\assets\icons\m.png`) decoded and downscaled to 64px.
/// Falls back to the procedural mark below if decoding ever fails.
pub fn app_icon() -> rust_glass::WindowIcon {
    if let Ok(img) = image::load_from_memory(include_bytes!("../../../assets/moodify-logo.png")) {
        let small = img.thumbnail(64, 64).to_rgba8();
        let (width, height) = (small.width(), small.height());
        let mut rgba = Vec::with_capacity((width * height * 4) as usize);
        rgba.extend_from_slice(small.as_raw());
        return rust_glass::WindowIcon {
            width,
            height,
            rgba,
        };
    }
    procedural_app_icon()
}

/// Moodify mark (headphones + waveform) as a pixel fallback for
/// `app_icon` if the embedded PNG ever fails to decode.
fn procedural_app_icon() -> rust_glass::WindowIcon {
    // Waveform centre-line (x, y) points in 64x64 space.
    let wave = [
        (9., 42.),
        (16., 28.),
        (23., 44.),
        (29., 27.),
        (36., 42.),
        (43., 31.),
        (51., 40.),
    ];
    let wave_y = |x: f32| -> f32 {
        for w in wave.windows(2) {
            if x >= w[0].0 && x <= w[1].0 {
                let t = (x - w[0].0) / (w[1].0 - w[0].0);
                return w[0].1 + t * (w[1].1 - w[0].1);
            }
        }
        42.
    };
    let mut rgba = Vec::with_capacity(64 * 64 * 4);
    for y in 0..64 {
        for x in 0..64 {
            let (x, y) = (x as f32, y as f32);
            let dx = (x - 31.5).abs();
            let dy = (y - 31.5).abs();
            let dist = ((dx - 14.).max(0.)).hypot((dy - 14.).max(0.));
            let alpha = ((17.5 - dist).clamp(0., 1.) * 255.) as u8;
            // Headband arc (top semicircle, centre 31.5,38 r=22), ear
            // cups, and the waveform squiggle.
            let band = y < 38.5 && (((x - 31.5).powi(2) + (y - 38.).powi(2)).sqrt() - 22.).abs() < 3.4;
            let cup = ((4.6..15.4).contains(&x) || (48.6..59.4).contains(&x))
                && (29.5..52.).contains(&y);
            let on_wave = (9.14..51.).contains(&x) && (y - wave_y(x)).abs() < 3.1;
            let pixel = if band || cup || on_wave {
                [248, 240, 255, 255]
            } else {
                [75 + (y as u8) / 2, 36 + (y as u8) / 2, 156 + y as u8, alpha]
            };
            rgba.extend_from_slice(&pixel);
        }
    }
    rust_glass::WindowIcon {
        width: 64,
        height: 64,
        rgba,
    }
}
