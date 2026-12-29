//! System notification-area icon with Spotify-style playback actions.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Show,
    Toggle,
    Next,
    Previous,
    #[cfg_attr(windows, allow(dead_code))]
    Quit,
}

pub fn next() -> Option<Command> {
    imp::next()
}

pub fn status(tip: &str, playing: bool) {
    imp::status(tip, playing)
}

pub fn enabled() -> bool {
    imp::enabled()
}

pub fn exiting() -> bool {
    imp::exiting()
}

/// The next close ends the app instead of hiding it here.
pub fn leave() {
    imp::leave()
}

#[cfg(windows)]
pub fn request_quit(hwnd: isize) {
    imp::request_quit(hwnd)
}

pub fn shutdown() {
    imp::shutdown()
}

pub fn init(window: std::sync::Arc<rust_glass::winit::window::Window>) {
    imp::init(window);
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
mod imp {
    use super::Command;

    pub fn init(_window: std::sync::Arc<rust_glass::winit::window::Window>) {}
    pub fn next() -> Option<Command> {
        None
    }
    pub fn status(_tip: &str, _playing: bool) {}
    pub fn enabled() -> bool {
        false
    }
    pub fn exiting() -> bool {
        true
    }
    pub fn leave() {}
    pub fn shutdown() {}
}

#[cfg(target_os = "linux")]
mod imp {
    use super::Command;
    use std::collections::{HashMap, VecDeque};
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::sync::{Mutex, OnceLock};
    use std::time::Duration;
    use zbus::interface;
    use zbus::zvariant::{OwnedObjectPath, OwnedValue, Str, Value};

    const BUS_NAME: &str = "org.kde.StatusNotifierItem.moodify";
    const ITEM_PATH: &str = "/StatusNotifierItem";
    const MENU_PATH: &str = "/MenuBar";
    type Pixmap = (i32, i32, Vec<u8>);
    type Props = HashMap<String, OwnedValue>;
    type Layout = (i32, Props, Vec<OwnedValue>);

    static ACTIVE: AtomicBool = AtomicBool::new(false);
    static EXITING: AtomicBool = AtomicBool::new(false);
    static PLAYING: AtomicBool = AtomicBool::new(false);
    static TIP: Mutex<String> = Mutex::new(String::new());
    static QUEUE: Mutex<VecDeque<Command>> = Mutex::new(VecDeque::new());
    static ICON: OnceLock<Vec<Pixmap>> = OnceLock::new();
    static CONN: OnceLock<zbus::blocking::Connection> = OnceLock::new();
    static REV: AtomicU32 = AtomicU32::new(1);

    fn push(command: Command) {
        if let Ok(mut queue) = QUEUE.lock() {
            if queue.len() < 8 {
                queue.push_back(command);
            }
        }
    }

    fn tip() -> String {
        TIP.lock()
            .map(|s| s.clone())
            .unwrap_or_else(|_| "Moodify".into())
    }

    fn icon_pixmap() -> Vec<Pixmap> {
        ICON.get_or_init(|| {
            let icon = crate::chrome::app_icon();
            let mut data = Vec::with_capacity(icon.rgba.len());
            for px in icon.rgba.chunks_exact(4) {
                data.extend_from_slice(&[px[3], px[0], px[1], px[2]]);
            }
            vec![(icon.width as i32, icon.height as i32, data)]
        })
        .clone()
    }

    fn sval(s: &str) -> OwnedValue {
        OwnedValue::from(Str::from(s.to_owned()))
    }
    fn bval(b: bool) -> OwnedValue {
        OwnedValue::try_from(Value::from(b)).unwrap_or_else(|_| sval(""))
    }
    struct StatusItem;

    #[interface(name = "org.kde.StatusNotifierItem")]
    impl StatusItem {
        #[zbus(property)]
        fn category(&self) -> String {
            "ApplicationStatus".into()
        }
        #[zbus(property)]
        fn id(&self) -> String {
            "moodify".into()
        }
        #[zbus(property)]
        fn title(&self) -> String {
            "Moodify".into()
        }
        #[zbus(property)]
        fn status(&self) -> String {
            "Active".into()
        }
        #[zbus(property)]
        fn window_id(&self) -> i32 {
            0
        }
        #[zbus(property)]
        fn icon_theme_path(&self) -> String {
            String::new()
        }
        #[zbus(property)]
        fn icon_name(&self) -> String {
            "moodify".into()
        }
        #[zbus(property)]
        fn icon_pixmap(&self) -> Vec<Pixmap> {
            icon_pixmap()
        }
        #[zbus(property)]
        fn overlay_icon_name(&self) -> String {
            String::new()
        }
        #[zbus(property)]
        fn overlay_icon_pixmap(&self) -> Vec<Pixmap> {
            Vec::new()
        }
        #[zbus(property)]
        fn attention_icon_name(&self) -> String {
            String::new()
        }
        #[zbus(property)]
        fn attention_icon_pixmap(&self) -> Vec<Pixmap> {
            Vec::new()
        }
        #[zbus(property)]
        fn attention_movie_name(&self) -> String {
            String::new()
        }
        #[zbus(property)]
        fn tool_tip(&self) -> (String, Vec<Pixmap>, String, String) {
            let t = tip();
            ("moodify".into(), icon_pixmap(), t.clone(), t)
        }
        #[zbus(property)]
        fn item_is_menu(&self) -> bool {
            false
        }
        #[zbus(property)]
        fn menu(&self) -> OwnedObjectPath {
            OwnedObjectPath::try_from(MENU_PATH.to_string()).unwrap()
        }
        fn activate(&self, _x: i32, _y: i32) {
            push(Command::Show);
        }
        fn context_menu(&self, _x: i32, _y: i32) {}
        fn secondary_activate(&self, _x: i32, _y: i32) {}
        fn scroll(&self, _delta: i32, _orientation: String) {}
    }

    fn item_props(id: i32) -> (Props, Vec<i32>) {
        let mut p = Props::new();
        let mut children = Vec::new();
        if id == 0 {
            p.insert("children-display".into(), sval("submenu"));
            children = vec![1, 6, 2, 3, 4, 7, 5];
        } else if id == 6 || id == 7 {
            p.insert("type".into(), sval("separator"));
            p.insert("visible".into(), bval(true));
        } else {
            let label = match id {
                1 => "Show Moodify",
                2 => {
                    if PLAYING.load(Ordering::Relaxed) {
                        "Pause"
                    } else {
                        "Play"
                    }
                }
                3 => "Next track",
                4 => "Previous track",
                5 => "Quit Moodify",
                _ => "",
            };
            p.insert("label".into(), sval(label));
            p.insert("enabled".into(), bval(true));
            p.insert("visible".into(), bval(true));
        }
        (p, children)
    }

    fn layout(id: i32) -> Layout {
        let (props, children) = item_props(id);
        let items = children
            .into_iter()
            .map(|cid| {
                let (_, cp, cc) = layout(cid);
                OwnedValue::try_from(Value::new((cid, cp, cc))).unwrap()
            })
            .collect();
        (id, props, items)
    }

    struct Menu;

    #[interface(name = "com.canonical.dbusmenu")]
    impl Menu {
        #[zbus(property)]
        fn version(&self) -> u32 {
            3
        }
        #[zbus(property)]
        fn text_direction(&self) -> String {
            "ltr".into()
        }
        #[zbus(property)]
        fn status(&self) -> String {
            "normal".into()
        }
        #[zbus(property)]
        fn icon_theme_path(&self) -> Vec<String> {
            Vec::new()
        }
        fn get_layout(
            &self,
            parent_id: i32,
            _recursion_depth: i32,
            _property_names: Vec<String>,
        ) -> (u32, Layout) {
            (REV.load(Ordering::Relaxed), layout(parent_id))
        }
        fn get_group_properties(
            &self,
            ids: Vec<i32>,
            _property_names: Vec<String>,
        ) -> Vec<(i32, Props)> {
            ids.into_iter().map(|id| (id, item_props(id).0)).collect()
        }
        fn get_property(&self, id: i32, name: String) -> OwnedValue {
            item_props(id).0.remove(&name).unwrap_or_else(|| sval(""))
        }
        fn about_to_show(&self, _id: i32) -> bool {
            false
        }
        fn event(&self, id: i32, event_id: String, _data: OwnedValue, _timestamp: u32) {
            if event_id != "clicked" {
                return;
            }
            match id {
                1 => push(Command::Show),
                2 => push(Command::Toggle),
                3 => push(Command::Next),
                4 => push(Command::Previous),
                5 => {
                    EXITING.store(true, Ordering::Relaxed);
                    push(Command::Quit)
                }
                _ => {}
            }
        }
    }

    fn start() -> Option<()> {
        let conn = zbus::blocking::connection::Builder::session()
            .ok()?
            .name(BUS_NAME)
            .ok()?
            .serve_at(ITEM_PATH, StatusItem)
            .ok()?
            .serve_at(MENU_PATH, Menu)
            .ok()?
            .build()
            .ok()?;
        conn.call_method(
            Some("org.kde.StatusNotifierWatcher"),
            "/StatusNotifierWatcher",
            Some("org.kde.StatusNotifierWatcher"),
            "RegisterStatusNotifierItem",
            &(BUS_NAME,),
        )
        .ok()?;
        let _ = CONN.set(conn);
        Some(())
    }

    pub fn init(_window: std::sync::Arc<rust_glass::winit::window::Window>) {
        static STARTED: AtomicBool = AtomicBool::new(false);
        if STARTED.swap(true, Ordering::Relaxed) {
            return;
        }
        let _ = std::thread::Builder::new()
            .name("moodify-tray".into())
            .spawn(|| {
                while start().is_none() {
                    std::thread::sleep(Duration::from_secs(3));
                }
                ACTIVE.store(true, Ordering::Relaxed);
                loop {
                    std::thread::park_timeout(Duration::from_secs(3600));
                }
            });
    }
    pub fn next() -> Option<Command> {
        QUEUE.lock().ok()?.pop_front()
    }
    pub fn status(t: &str, playing: bool) {
        PLAYING.store(playing, Ordering::Relaxed);
        if let Ok(mut tip) = TIP.lock() {
            *tip = t.to_owned();
        }
        let Some(conn) = CONN.get() else { return };
        let _ = conn.emit_signal(
            None::<&str>,
            ITEM_PATH,
            "org.kde.StatusNotifierItem",
            "NewToolTip",
            &(),
        );
        let rev = REV.fetch_add(1, Ordering::Relaxed) + 1;
        let _ = conn.emit_signal(
            None::<&str>,
            MENU_PATH,
            "com.canonical.dbusmenu",
            "LayoutUpdated",
            &(rev, 0i32),
        );
    }
    pub fn enabled() -> bool {
        ACTIVE.load(Ordering::Relaxed)
    }
    pub fn exiting() -> bool {
        EXITING.load(Ordering::Relaxed)
    }
    pub fn leave() {
        EXITING.store(true, Ordering::Relaxed)
    }
    pub fn shutdown() {
        ACTIVE.store(false, Ordering::Relaxed);
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::Command;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyObject, Sel};
    use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadOnly};
    use objc2_app_kit::{
        NSMenu, NSMenuItem, NSStatusBar, NSStatusItem, NSVariableStatusItemLength,
    };
    use objc2_foundation::{MainThreadMarker, NSObject, NSObjectProtocol, NSString};
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Mutex;

    static ACTIVE: AtomicBool = AtomicBool::new(false);
    static EXITING: AtomicBool = AtomicBool::new(false);
    static QUEUE: Mutex<VecDeque<Command>> = Mutex::new(VecDeque::new());

    fn push(command: Command) {
        if let Ok(mut queue) = QUEUE.lock() {
            if queue.len() < 8 {
                queue.push_back(command);
            }
        }
    }

    define_class!(
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[ivars = ()]
        struct TrayDelegate;

        unsafe impl NSObjectProtocol for TrayDelegate {}

        impl TrayDelegate {
            #[unsafe(method(showMoodify:))]
            fn show(&self, _sender: Option<&AnyObject>) {
                push(Command::Show);
            }
            #[unsafe(method(togglePlay:))]
            fn toggle(&self, _sender: Option<&AnyObject>) {
                push(Command::Toggle);
            }
            #[unsafe(method(nextTrack:))]
            fn next(&self, _sender: Option<&AnyObject>) {
                push(Command::Next);
            }
            #[unsafe(method(previousTrack:))]
            fn previous(&self, _sender: Option<&AnyObject>) {
                push(Command::Previous);
            }
            #[unsafe(method(quitMoodify:))]
            fn quit(&self, _sender: Option<&AnyObject>) {
                EXITING.store(true, Ordering::Relaxed);
                push(Command::Quit);
            }
        }
    );

    impl TrayDelegate {
        fn new(mtm: MainThreadMarker) -> Retained<Self> {
            let this = Self::alloc(mtm).set_ivars(());
            unsafe { msg_send![super(this), init] }
        }
    }

    struct MacTray {
        item: Retained<NSStatusItem>,
        _delegate: Retained<TrayDelegate>,
        _menu: Retained<NSMenu>,
        play: Retained<NSMenuItem>,
    }

    thread_local! {
        static TRAY: RefCell<Option<MacTray>> = const { RefCell::new(None) };
    }

    fn menu_item(
        menu: &NSMenu,
        mtm: MainThreadMarker,
        title: &str,
        action: Sel,
        target: &AnyObject,
    ) -> Retained<NSMenuItem> {
        let item = NSMenuItem::new(mtm);
        item.setTitle(&NSString::from_str(title));
        unsafe {
            item.setTarget(Some(target));
            item.setAction(Some(action));
        }
        menu.addItem(&item);
        item
    }

    pub fn init(_window: std::sync::Arc<rust_glass::winit::window::Window>) {
        if ACTIVE.load(Ordering::Relaxed) {
            return;
        }
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let item = NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
        if let Some(button) = item.button(mtm) {
            button.setTitle(&NSString::from_str("♪"));
            button.setToolTip(Some(&NSString::from_str("Moodify")));
        }
        let menu = NSMenu::new(mtm);
        menu.setAutoenablesItems(false);
        let delegate = TrayDelegate::new(mtm);
        let target: &AnyObject =
            unsafe { &*(Retained::as_ptr(&delegate) as *const AnyObject) };
        menu_item(&menu, mtm, "Show Moodify", sel!(showMoodify:), target);
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        let play = menu_item(&menu, mtm, "Play", sel!(togglePlay:), target);
        menu_item(&menu, mtm, "Next track", sel!(nextTrack:), target);
        menu_item(&menu, mtm, "Previous track", sel!(previousTrack:), target);
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        menu_item(&menu, mtm, "Quit Moodify", sel!(quitMoodify:), target);
        item.setMenu(Some(&menu));
        TRAY.with(|cell| {
            *cell.borrow_mut() = Some(MacTray {
                item,
                _delegate: delegate,
                _menu: menu,
                play,
            })
        });
        ACTIVE.store(true, Ordering::Relaxed);
    }

    pub fn next() -> Option<Command> {
        QUEUE.lock().ok()?.pop_front()
    }

    pub fn status(tip: &str, playing: bool) {
        let label = if playing { "Pause" } else { "Play" };
        TRAY.with(|cell| {
            if let Some(tray) = &*cell.borrow() {
                if let Some(mtm) = MainThreadMarker::new() {
                    if let Some(button) = tray.item.button(mtm) {
                        button.setToolTip(Some(&NSString::from_str(tip)));
                    }
                    tray.play.setTitle(&NSString::from_str(label));
                }
            }
        });
    }

    pub fn enabled() -> bool {
        ACTIVE.load(Ordering::Relaxed)
    }
    pub fn exiting() -> bool {
        EXITING.load(Ordering::Relaxed)
    }
    pub fn leave() {
        EXITING.store(true, Ordering::Relaxed)
    }
    pub fn shutdown() {
        ACTIVE.store(false, Ordering::Relaxed);
        TRAY.with(|cell| {
            *cell.borrow_mut() = None;
        });
    }
}

#[cfg(windows)]
mod imp {
    use super::Command;
    use rust_glass::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use rust_glass::winit::window::Window;
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
    use std::sync::{Arc, Mutex};
    use windows::{
        core::PCWSTR,
        Win32::{
            Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM},
            UI::{
                Shell::{
                    DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass, Shell_NotifyIconW,
                    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
                    NOTIFYICONDATAW,
                },
                WindowsAndMessaging::{
                    AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos,
                    LoadIconW, PostMessageW, RegisterWindowMessageW,
                    SendMessageW, SetForegroundWindow, TrackPopupMenu, HICON,
                    ICON_SMALL, IDI_APPLICATION, MF_SEPARATOR, MF_STRING,
                    TPM_BOTTOMALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_CLOSE, WM_GETICON,
                    WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_NCDESTROY, WM_NULL, WM_RBUTTONUP,
                },
            },
        },
    };

    const TRAY_ID: u32 = 1;
    const CALLBACK: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 1;
    const QUIT: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 2;
    const SUBCLASS_ID: usize = 2;

    static HWND_RAW: AtomicIsize = AtomicIsize::new(0);
    static HICON_RAW: AtomicIsize = AtomicIsize::new(0);
    static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);
    static ACTIVE: AtomicBool = AtomicBool::new(false);
    static EXITING: AtomicBool = AtomicBool::new(false);
    static PLAYING: AtomicBool = AtomicBool::new(false);
    static TIP: Mutex<String> = Mutex::new(String::new());
    static QUEUE: Mutex<VecDeque<Command>> = Mutex::new(VecDeque::new());
    thread_local! {
        static WINDOW: RefCell<Option<Arc<Window>>> = const { RefCell::new(None) };
    }

    fn hwnd(raw: isize) -> HWND {
        HWND(raw as *mut std::ffi::c_void)
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn icon_data() -> NOTIFYICONDATAW {
        let mut data = NOTIFYICONDATAW::default();
        data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        data.hWnd = hwnd(HWND_RAW.load(Ordering::Relaxed));
        data.uID = TRAY_ID;
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        data.uCallbackMessage = CALLBACK;
        data.hIcon = HICON(HICON_RAW.load(Ordering::Relaxed) as *mut _);
        let tip = TIP.lock().map(|s| s.clone()).unwrap_or_default();
        let tip = if tip.is_empty() { "Moodify".to_owned() } else { tip };
        let mut units: Vec<u16> = tip.encode_utf16().take(127).collect();
        units.resize(128, 0);
        data.szTip.copy_from_slice(&units);
        data
    }

    fn add_icon() -> bool {
        if HWND_RAW.load(Ordering::Relaxed) == 0 {
            return false;
        }
        let data = icon_data();
        unsafe { Shell_NotifyIconW(NIM_ADD, &data).as_bool() }
    }

    fn show_window(_raw: isize) {
        let window = WINDOW.with(|slot| slot.borrow().clone());
        if let Some(window) = window {
            window.set_visible(true);
            window.set_minimized(false);
            window.focus_window();
            window.request_redraw();
        }
        push(Command::Show);
    }

    fn menu_separator(menu: windows::Win32::UI::WindowsAndMessaging::HMENU) {
        let _ = unsafe { AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null()) };
    }

    fn menu_item(
        menu: windows::Win32::UI::WindowsAndMessaging::HMENU,
        id: usize,
        label: &str,
    ) {
        let text = wide(label);
        let _ = unsafe { AppendMenuW(menu, MF_STRING, id, PCWSTR(text.as_ptr())) };
    }

    fn popup(raw: isize) {
        let w = hwnd(raw);
        let Ok(menu) = (unsafe { CreatePopupMenu() }) else {
            return;
        };
        menu_item(menu, 1, "Show Moodify");
        menu_separator(menu);
        menu_item(
            menu,
            2,
            if PLAYING.load(Ordering::Relaxed) {
                "Pause"
            } else {
                "Play"
            },
        );
        menu_item(menu, 3, "Next track");
        menu_item(menu, 4, "Previous track");
        menu_separator(menu);
        menu_item(menu, 5, "Quit Moodify");
        let mut point = POINT::default();
        let _ = unsafe { GetCursorPos(&mut point) };
        unsafe {
            let _ = SetForegroundWindow(w);
        }
        let command = unsafe {
            TrackPopupMenu(
                menu,
                TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_BOTTOMALIGN,
                point.x,
                point.y,
                None,
                w,
                None,
            )
        };
        let _ = unsafe { DestroyMenu(menu) };
        let _ = unsafe { PostMessageW(Some(w), WM_NULL, WPARAM(0), LPARAM(0)) };
        match command.0 as usize {
            1 => show_window(raw),
            2 => push(Command::Toggle),
            3 => push(Command::Next),
            4 => push(Command::Previous),
            5 => quit(raw),
            _ => {}
        }
    }

    fn push(command: Command) {
        if let Ok(mut queue) = QUEUE.lock() {
            if queue.len() < 8 {
                queue.push_back(command);
            }
        }
    }

    fn quit(raw: isize) {
        EXITING.store(true, Ordering::Relaxed);
        let _ = unsafe { PostMessageW(Some(hwnd(raw)), WM_CLOSE, WPARAM(0), LPARAM(0)) };
    }

    unsafe extern "system" fn tray_proc(
        window: HWND,
        msg: u32,
        wp: WPARAM,
        lp: LPARAM,
        id: usize,
        _: usize,
    ) -> LRESULT {
        if msg == CALLBACK && wp.0 as u32 == TRAY_ID {
            match lp.0 as u32 {
                WM_LBUTTONUP | WM_LBUTTONDBLCLK => show_window(window.0 as isize),
                WM_RBUTTONUP => popup(window.0 as isize),
                _ => {}
            }
            return LRESULT(0);
        }
        if msg == QUIT {
            EXITING.store(true, Ordering::Relaxed);
            let _ = PostMessageW(Some(window), WM_CLOSE, WPARAM(0), LPARAM(0));
            return LRESULT(0);
        }
        let taskbar = TASKBAR_CREATED.load(Ordering::Relaxed);
        if taskbar != 0 && msg == taskbar {
            add_icon();
            return LRESULT(0);
        }
        if msg == WM_NCDESTROY {
            let _ = RemoveWindowSubclass(window, Some(tray_proc), id);
        }
        DefSubclassProc(window, msg, wp, lp)
    }

    pub fn init(window: Arc<Window>) {
        if ACTIVE.load(Ordering::Relaxed) {
            return;
        }
        let Ok(handle) = window.window_handle() else {
            return;
        };
        let RawWindowHandle::Win32(raw) = handle.as_raw() else {
            return;
        };
        let hwnd = HWND(raw.hwnd.get() as _);
        let mut icon = HICON(
            unsafe {
                SendMessageW(
                    hwnd,
                    WM_GETICON,
                    Some(WPARAM(ICON_SMALL as usize)),
                    Some(LPARAM(0)),
                )
            }
            .0 as *mut _,
        );
        if icon.0.is_null() {
            icon = unsafe { LoadIconW(None, IDI_APPLICATION).unwrap_or(HICON::default()) };
        }
        HWND_RAW.store(hwnd.0 as isize, Ordering::Relaxed);
        HICON_RAW.store(icon.0 as isize, Ordering::Relaxed);
        let created = wide("TaskbarCreated");
        let message = unsafe { RegisterWindowMessageW(PCWSTR(created.as_ptr())) };
        TASKBAR_CREATED.store(message, Ordering::Relaxed);
        if add_icon() {
            let _ = unsafe { SetWindowSubclass(hwnd, Some(tray_proc), SUBCLASS_ID, 0) };
            WINDOW.with(|slot| *slot.borrow_mut() = Some(window));
            ACTIVE.store(true, Ordering::Relaxed);
        }
    }

    pub fn next() -> Option<Command> {
        QUEUE.lock().ok()?.pop_front()
    }

    pub fn status(tip: &str, playing: bool) {
        PLAYING.store(playing, Ordering::Relaxed);
        let changed = TIP
            .lock()
            .map(|mut current| {
                if *current == tip {
                    false
                } else {
                    *current = tip.to_owned();
                    true
                }
            })
            .unwrap_or(false);
        if changed && ACTIVE.load(Ordering::Relaxed) {
            let data = icon_data();
            unsafe {
                let _ = Shell_NotifyIconW(NIM_MODIFY, &data);
            }
        }
    }

    pub fn enabled() -> bool {
        ACTIVE.load(Ordering::Relaxed)
    }

    pub fn exiting() -> bool {
        EXITING.load(Ordering::Relaxed)
    }
    pub fn leave() {
        EXITING.store(true, Ordering::Relaxed)
    }

    pub fn request_quit(raw: isize) {
        if raw != 0 {
            let _ = unsafe { PostMessageW(Some(hwnd(raw)), QUIT, WPARAM(0), LPARAM(0)) };
        }
    }

    pub fn shutdown() {
        if ACTIVE.swap(false, Ordering::Relaxed) {
            let data = icon_data();
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &data);
                let _ = RemoveWindowSubclass(hwnd(HWND_RAW.load(Ordering::Relaxed)), Some(tray_proc), SUBCLASS_ID);
            }
        }
    }
}
