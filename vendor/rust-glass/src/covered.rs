//! Tells whether anybody can see the window. A window that is completely
//! behind another one, on another virtual desktop or behind the lock screen
//! still counts as shown to the system, so on Windows this looks at the
//! windows in front of it.
//!
//! The answer is only yes when it is certain. A window that shows even a
//! little, or lies behind something that may let it through, counts as
//! visible.

use std::time::{Duration, Instant};

use winit::window::Window;

/// Time between two looks while the window is visible, and while it is not.
const LOOK: Duration = Duration::from_millis(400);
const LOOK_COVERED: Duration = Duration::from_millis(100);

/// Remembers whether the window is covered.
pub(crate) struct Cover {
    /// Set `RUST_GLASS_DRAW_COVERED=1` to draw covered windows as well.
    off: bool,
    /// Looks in a row that found the window covered.
    seen: u32,
    next: Instant,
    #[cfg(windows)]
    screen: windows::Screen,
}

impl Cover {
    pub(crate) fn new() -> Self {
        Self {
            off: std::env::var_os("RUST_GLASS_DRAW_COVERED").is_some_and(|v| v != "0"),
            seen: 0,
            next: Instant::now(),
            #[cfg(windows)]
            screen: Default::default(),
        }
    }

    /// Returns `true` while nobody can see `window`. It looks a few times a
    /// second at most and wants to see the same twice, since a window that
    /// opens in front fades in.
    pub(crate) fn update(&mut self, window: &Window, now: Instant) -> bool {
        if !self.off && now >= self.next {
            #[cfg(windows)]
            let covered = self.screen.covers(window);
            #[cfg(not(windows))]
            let covered = {
                let _ = window;
                false
            };
            self.seen = if covered { self.seen.saturating_add(1) } else { 0 };
            self.next = now + if self.covered() { LOOK_COVERED } else { LOOK };
        }
        self.covered()
    }

    pub(crate) fn covered(&self) -> bool {
        self.seen >= 2
    }

    /// When to look again.
    pub(crate) fn next(&self) -> Instant {
        self.next
    }

    /// The window was used or shown, so it can be seen.
    pub(crate) fn visible(&mut self) {
        self.seen = 0;
    }
}

/// A rectangle on the screen: left, top, right and bottom.
#[cfg(any(windows, test))]
type Bounds = [i32; 4];

/// `outer` hides all of `inner`. Its corners may be round by `corner` pixels.
#[cfg(any(windows, test))]
fn hides(outer: Bounds, inner: Bounds, corner: i32) -> bool {
    let within = |x: i32, y: i32| {
        inner[0] >= outer[0] + x
            && inner[1] >= outer[1] + y
            && inner[2] <= outer[2] - x
            && inner[3] <= outer[3] - y
    };
    inner[0] < inner[2] && inner[1] < inner[3] && (within(corner, 0) || within(0, corner))
}

#[cfg(windows)]
mod windows {
    use super::{Bounds, hides};
    use std::ffi::c_void;
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use winit::window::Window;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetForegroundWindow() -> isize;
        fn GetWindow(hwnd: isize, which: u32) -> isize;
        fn IsWindowVisible(hwnd: isize) -> i32;
        fn IsIconic(hwnd: isize) -> i32;
        fn IsZoomed(hwnd: isize) -> i32;
        fn GetWindowLongW(hwnd: isize, index: i32) -> i32;
        fn GetWindowRgnBox(hwnd: isize, rect: *mut Bounds) -> i32;
        fn MonitorFromWindow(hwnd: isize, flags: u32) -> isize;
        fn GetMonitorInfoW(monitor: isize, info: *mut MonitorInfo) -> i32;
        fn OpenInputDesktop(flags: u32, inherit: i32, access: u32) -> isize;
        fn CloseDesktop(desktop: isize) -> i32;
    }
    #[link(name = "dwmapi")]
    unsafe extern "system" {
        fn DwmGetWindowAttribute(hwnd: isize, attribute: u32, value: *mut c_void, size: u32) -> i32;
    }

    #[repr(C)]
    struct MonitorInfo {
        size: u32,
        monitor: Bounds,
        work: Bounds,
        flags: u32,
    }

    const GW_HWNDPREV: u32 = 3;
    const GWL_EXSTYLE: i32 = -20;
    const WS_EX_TRANSPARENT: u32 = 0x20;
    const WS_EX_LAYERED: u32 = 0x8_0000;
    const WS_EX_NOREDIRECTIONBITMAP: u32 = 0x20_0000;
    const MONITOR_DEFAULTTONEAREST: u32 = 2;
    const DESKTOP_READOBJECTS: u32 = 1;
    const DWMWA_EXTENDED_FRAME_BOUNDS: u32 = 9;
    const DWMWA_CLOAKED: u32 = 14;
    const DWMWA_SYSTEMBACKDROP_TYPE: u32 = 38;
    /// More than the corners of Windows 11 at any scale up to 200 percent.
    const CORNER: i32 = 20;
    /// Enough for any desktop, and an end if windows change places meanwhile.
    const MOST_WINDOWS: usize = 2000;

    /// Reads an attribute of a window made of whole 32 bit numbers.
    fn attribute<T: Copy + Default>(hwnd: isize, which: u32) -> Option<T> {
        let mut value = T::default();
        // SAFETY: the pointer and size describe `value`, and every bit pattern
        // is valid for the integers read here.
        let result = unsafe {
            DwmGetWindowAttribute(hwnd, which, (&raw mut value).cast(), std::mem::size_of::<T>() as u32)
        };
        (result == 0).then_some(value)
    }

    fn cloaked(hwnd: isize) -> bool {
        attribute::<u32>(hwnd, DWMWA_CLOAKED).is_some_and(|c| c != 0)
    }

    fn monitor(hwnd: isize) -> Option<MonitorInfo> {
        let mut info =
            MonitorInfo { size: std::mem::size_of::<MonitorInfo>() as u32, monitor: [0; 4], work: [0; 4], flags: 0 };
        // SAFETY: `info` has the size it says.
        let ok = unsafe { GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut info) };
        (ok != 0).then_some(info)
    }

    /// The bounds of a window that nothing shows through, and how round its
    /// corners may be.
    fn solid(hwnd: isize) -> Option<(Bounds, i32)> {
        // SAFETY: these only read. A window that is gone reads as hidden.
        unsafe {
            if IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 {
                return None;
            }
            let style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
            if style & (WS_EX_LAYERED | WS_EX_TRANSPARENT) != 0 {
                return None;
            }
            // Its own shape may leave holes.
            if GetWindowRgnBox(hwnd, &mut [0; 4]) != 0 || cloaked(hwnd) {
                return None;
            }
            // A backdrop is opaque when it only shows the wallpaper (2 and 4)
            // but not when it blurs what is behind the window (3). Without
            // one, a window that draws with alpha may show anything.
            match attribute::<i32>(hwnd, DWMWA_SYSTEMBACKDROP_TYPE) {
                Some(2 | 4) => {}
                Some(3) => return None,
                _ if style & WS_EX_NOREDIRECTIONBITMAP != 0 => return None,
                _ => {}
            }
            let bounds: Bounds = attribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS)?;
            let square = IsZoomed(hwnd) != 0 || monitor(hwnd).is_some_and(|m| hides(bounds, m.monitor, 0));
            Some((bounds, if square { 0 } else { CORNER }))
        }
    }

    /// What is in front of a window.
    #[derive(Default)]
    pub(super) struct Screen {
        /// The desktop could be opened before. While the lock screen or a
        /// security prompt has the screen, it cannot.
        opened: bool,
    }

    impl Screen {
        pub(super) fn covers(&mut self, window: &Window) -> bool {
            let Ok(RawWindowHandle::Win32(handle)) = window.window_handle().map(|h| h.as_raw()) else {
                return false;
            };
            let ours = handle.hwnd.get();
            // SAFETY: these only read, and the desktop is closed again.
            unsafe {
                let desktop = OpenInputDesktop(0, 0, DESKTOP_READOBJECTS);
                if desktop != 0 {
                    CloseDesktop(desktop);
                    self.opened = true;
                } else if self.opened {
                    return true;
                }
                if GetForegroundWindow() == ours {
                    return false;
                }
            }
            if cloaked(ours) {
                return true;
            }
            let Some(mut bounds) = attribute::<Bounds>(ours, DWMWA_EXTENDED_FRAME_BOUNDS) else { return false };
            // A window that fills the screen reaches a little past its edges.
            // SAFETY: this only reads.
            if unsafe { IsZoomed(ours) } != 0
                && let Some(m) = monitor(ours)
            {
                for i in 0..2 {
                    bounds[i] = bounds[i].max(m.work[i]);
                    bounds[i + 2] = bounds[i + 2].min(m.work[i + 2]);
                }
            }
            let mut above = ours;
            for _ in 0..MOST_WINDOWS {
                // SAFETY: this only reads, and gives 0 for a window that is gone.
                above = unsafe { GetWindow(above, GW_HWNDPREV) };
                if above == 0 {
                    break;
                }
                if solid(above).is_some_and(|(b, corner)| hides(b, bounds, corner)) {
                    return true;
                }
            }
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_is_hidden_only_when_all_of_it_is() {
        let ours = [100, 100, 900, 700];
        assert!(hides([0, 0, 1920, 1080], ours, 0));
        assert!(hides(ours, ours, 0));
        // One pixel shows on each side in turn.
        for (i, by) in [(0, 1), (1, 1), (2, -1), (3, -1)] {
            let mut b = ours;
            b[i] += by;
            assert!(!hides(b, ours, 0), "{b:?}");
        }
        // Round corners show a little at the same size, but not further out.
        assert!(!hides(ours, ours, 20));
        assert!(hides([80, 100, 920, 700], ours, 20));
        assert!(hides([100, 80, 900, 720], ours, 20));
        assert!(!hides([90, 90, 910, 710], ours, 20));
        // Nothing hides a window without a size, such as one being made.
        assert!(!hides([0, 0, 1920, 1080], [5, 5, 5, 5], 0));
    }
}
