use super::*;
use windows::{
    core::HSTRING,
    Win32::Storage::FileSystem::{
        GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
    },
};

const ROW: f32 = 82.;
const VISIBLE: usize = 4;

struct Drive {
    letter: char,
    name: String,
    removable: bool,
    free: u64,
    total: u64,
}

fn letter(path: &str) -> Option<char> {
    let b = path.trim().as_bytes();
    match b {
        [drive, b':', ..] if drive.is_ascii_alphabetic() => {
            Some(drive.to_ascii_uppercase() as char)
        }
        _ => None,
    }
}

fn destination(current: &str, default: &str, selected: char) -> String {
    let current = current.trim();
    if let Some(old) = letter(current) {
        if old == selected {
            return current.to_owned();
        }
        if current[2..].starts_with(['\\', '/'])
            && !current.eq_ignore_ascii_case(default)
            && !current[2..].eq_ignore_ascii_case(r"\Programs\Moodify")
        {
            return format!("{selected}{}", &current[1..]);
        }
    }
    if letter(default) == Some(selected) {
        default.to_owned()
    } else {
        format!(r"{selected}:\Programs\Moodify")
    }
}

fn space(path: &HSTRING) -> Option<(u64, u64)> {
    let (mut free, mut total) = (0, 0);
    unsafe { GetDiskFreeSpaceExW(path, Some(&mut free), Some(&mut total), None) }.ok()?;
    (total > 0).then_some((free, total))
}

pub(super) fn check_space(dir: &Path, required: u64) -> Result<(), String> {
    if let Some(parent) = dir.ancestors().find(|p| p.is_dir()) {
        if space(&HSTRING::from(parent.as_os_str())).is_some_and(|(free, _)| free < required) {
            return Err(format!(
                "Not enough free space. Moodify needs {}.",
                size(required)
            ));
        }
    }
    Ok(())
}

fn scan() -> Vec<Drive> {
    let mask = unsafe { GetLogicalDrives() };
    (b'A'..=b'Z')
        .filter(|&b| mask & (1 << (b - b'A')) != 0)
        .filter_map(|b| {
            let letter = b as char;
            let root = HSTRING::from(format!("{letter}:\\"));
            // Only ready removable and fixed volumes. Skip network shares and optical drives.
            let kind = unsafe { GetDriveTypeW(&root) };
            if !matches!(kind, 2 | 3) {
                return None;
            }
            let (free, total) = space(&root)?;
            let mut buf = [0; 261];
            let _ = unsafe { GetVolumeInformationW(&root, Some(&mut buf), None, None, None, None) };
            let len = buf.iter().position(|&n| n == 0).unwrap_or(buf.len());
            let name = match len {
                0 if kind == 2 => "External Drive".into(),
                0 => "Local Disk".into(),
                _ => String::from_utf16_lossy(&buf[..len]),
            };
            Some(Drive {
                letter,
                name,
                removable: kind == 2,
                free,
                total,
            })
        })
        .collect()
}

fn size(bytes: u64) -> String {
    let mb = bytes as f64 / 1048576.;
    if mb < 1024. {
        format!("{mb:.0} MB")
    } else if mb < 1048576. {
        format!("{:.1} GB", mb / 1024.)
    } else {
        format!("{:.1} TB", mb / 1048576.)
    }
}

#[derive(Default)]
pub(super) struct Picker {
    items: Vec<Drive>,
    loading: Option<mpsc::Receiver<Vec<Drive>>>,
    drag: Spring,
    dragging: bool,
    confirm_until: f64,
    trigger: Option<Id>,
    icons: Option<[ImageId; 2]>,
    open: bool,
    cursor: Option<usize>,
    pick: bool,
}

impl Picker {
    #[cfg(test)]
    pub fn is_open(&self) -> bool {
        self.open
    }

    #[cfg(test)]
    pub fn preview() -> Self {
        let items = [('C', 3, 930), ('D', 112, 256), ('E', 41, 512)]
            .into_iter()
            .map(|(letter, free, total)| Drive {
                letter,
                name: match letter {
                    'C' => "Windows",
                    'D' => "Music",
                    _ => "External Drive",
                }
                .into(),
                removable: letter == 'E',
                free: free << 30,
                total: total << 30,
            })
            .collect();
        Self {
            items,
            ..Self::default()
        }
    }

    pub fn setup(&mut self, ctx: &mut Context) {
        let load = |ctx: &mut Context, bytes: &[u8]| {
            let img = image::load_from_memory(bytes)
                .expect("bundled drive icon")
                .into_rgba8();
            ctx.add_image(img.width(), img.height(), img.into_raw())
        };
        self.icons = Some([
            load(ctx, include_bytes!("../../../../assets/drive.png")),
            load(ctx, include_bytes!("../../../../assets/drive-usb.png")),
        ]);
        self.refresh();
    }

    fn refresh(&mut self) {
        if self.loading.is_some() || cfg!(test) {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.loading = Some(rx);
        std::thread::spawn(move || {
            let _ = tx.send(scan());
        });
    }

    pub fn update(&mut self, ctx: &mut Context, path: &str) {
        if let Some(rx) = &self.loading {
            match rx.try_recv() {
                Ok(items) => {
                    if !self
                        .items
                        .iter()
                        .map(|d| d.letter)
                        .eq(items.iter().map(|d| d.letter))
                    {
                        self.cursor = None;
                    }
                    self.items = items;
                    self.loading = None;
                }
                Err(mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(Duration::from_millis(50))
                }
                Err(_) => self.loading = None,
            }
        }
        if !self.open {
            if self.confirm_until > ctx.time {
                ctx.input.take_key(Key::Escape);
            }
            return;
        }
        if ctx.input.scroll.y != 0. {
            self.cursor = None;
        }
        ctx.set_focus(None);
        if ctx.input.take_key(Key::Escape) || !ctx.input.focused {
            self.open = false;
        } else if !self.items.is_empty() {
            let at = self
                .cursor
                .or_else(|| {
                    self.items
                        .iter()
                        .position(|d| Some(d.letter) == letter(path))
                })
                .unwrap_or(0);
            let len = self.items.len();
            if ctx.input.take_key(Key::Down) {
                self.cursor = Some((at + 1) % len);
            } else if ctx.input.take_key(Key::Up) {
                self.cursor = Some((at + len - 1) % len);
            } else if ctx.input.take_key(Key::Enter) || ctx.input.take_key(Key::Space) {
                self.cursor = Some(at);
                self.pick = true;
            }
        }
    }

    pub fn button(&mut self, ui: &mut Ui, a: Rect, path: &str, locked: bool) {
        let selected = letter(path);
        let (hover, down) = if locked {
            (0., 0.)
        } else {
            let (r, hover) = hit(ui, "drive", a, "Choose installation drive");
            if r.clicked() {
                self.open = true;
                self.cursor = None;
                self.trigger = Some(r.id);
                self.drag.set(0.);
                self.dragging = false;
                self.refresh();
            }
            (hover, press(ui, &r))
        };
        let a = a.scale_from_center(1. - 0.035 * down, 1. - 0.035 * down);
        let drive = self.items.iter().find(|d| Some(d.letter) == selected);
        let label = match (drive, selected) {
            (Some(d), _) => format!("{}:  ·  {} free", d.letter, size(d.free)),
            (None, Some(c)) if self.loading.is_some() => format!("{c}:   ·   Checking…"),
            (None, Some(c)) => format!("{c}:   ·   Unavailable"),
            _ => "Choose drive".to_string(),
        };
        let mut glass = ui.ctx.theme.regular;
        glass.shadow_radius = 8.;
        glass.refraction = 7.;
        glass.tint = Some(Color::hex(0x9f99dd).fade(0.09 + hover * 0.11));
        ui.glass(ui.make_id("drive-glass"), a, Corner::Capsule, glass, false);
        let icon = self.icons.unwrap()[drive.is_some_and(|d| d.removable) as usize];
        ui.painter()
            .image(sub(a, 9., 5., 38., 38.), 0., icon, UV, Color::WHITE);
        text(
            ui,
            sub(a, 54., 6., a.width() - 84., 21.),
            &label,
            13.5,
            Weight::Semibold,
            WHITE,
        );
        if let Some(d) = drive {
            let used = ui
                .ctx
                .animate(ui.make_id("usage"), d.used(), Tuning::new(0.32, 1.));
            meter(ui, sub(a, 54., 31., a.width() - 90., 5.), used, d.used());
        }
        if !locked {
            let pos = vec2(a.right() - 19., a.center().y);
            ui.painter()
                .icon(pos - vec2(0., 3.5), 14., Icon::ChevronUp, MUTED);
            ui.painter()
                .icon(pos + vec2(0., 3.5), 14., Icon::ChevronDown, MUTED);
        }
    }

    pub fn popup(&mut self, ctx: &mut Context, path: &str) -> Option<String> {
        let confirming = ctx.time < self.confirm_until;
        if confirming {
            ctx.request_repaint_after(Duration::from_secs_f64(self.confirm_until - ctx.time));
        }
        let visible = self.open || confirming;
        let motion = if visible {
            Tuning::new(0.34, 0.91)
        } else {
            Tuning::SNAP
        };
        let t = ctx
            .animate_bool(Id::new("drive-menu"), visible, motion)
            .clamp(0., 1.);
        if t < 0.001 && !visible {
            if let Some(trigger) = self.trigger.take() {
                ctx.set_focus(Some(trigger));
                ctx.request_repaint();
            }
            return None;
        }
        let count = self.items.len().clamp(1, VISIBLE);
        let height = 100. + count as f32 * ROW;
        let screen = ctx.screen;
        let bottom = screen.center().y + 222.;
        let lift = if ctx.theme.reduce_motion {
            0.
        } else {
            (1. - t) * (height + 50.)
        };
        if self.open && !self.dragging && self.drag.step(0., ctx.tuning(Tuning::PRESS), ctx.dt) {
            ctx.request_repaint();
        }
        let drag = self.drag.value;
        let area = rect(
            screen.center().x - 232.,
            bottom - height + lift + drag,
            464.,
            height,
        );
        let layer = ctx.layer(Id::new("drive-dismiss"), Order::Modal);
        let shade = t * (1. - drag / height).clamp(0., 1.);
        let blur = !ctx.theme.reduce_motion && ctx.quality != Quality::Low;
        {
            let mut painter = ctx.painter(layer, screen);
            if blur && shade > 0.01 {
                painter.blur(screen, 0., 10. * shade);
            }
            painter.fill(screen, 0., Color::black(0.36 * shade));
        }
        ctx.interact(
            Id::new("drive-outside"),
            screen,
            screen,
            layer,
            Sense::Click,
        );
        if ctx.input.pressed && ctx.input.pointer.is_some_and(|p| !area.contains(p)) {
            self.open = false;
            ctx.request_repaint();
        }
        let selected = letter(path);
        let mut choice = None;
        let mut glass = ctx.theme.thick;
        glass.blur = 29.;
        glass.tint = Some(Color::hex(0x29233e).fade(0.46));
        glass.rim = 0.7;
        Panel::new("drive-list", area)
            .order(Order::Popup)
            .presence(t)
            .material(glass)
            .corner(36.)
            .padding(0.)
            .show(ctx, |ui| {
                let a = ui.available();
                let w = a.width();
                let grab = ui.interact(
                    ui.make_id("grab"),
                    sub(a, 0., 0., w - 68., 74.),
                    Sense::Drag,
                );
                if grab.hovered {
                    ui.ctx.cursor = rust_glass::context::Cursor::Grab;
                }
                self.dragging = grab.held && self.open;
                if self.open && (grab.held || grab.released) && !grab.pressed {
                    self.drag.set((drag + grab.delta.y).clamp(0., height));
                    ui.ctx.request_repaint();
                }
                if grab.released && self.drag.value > 60. {
                    self.open = false;
                    ui.ctx.request_repaint();
                }
                ui.painter().fill(
                    sub(a, w * 0.5 - 21., 10., 42., 5.),
                    Corner::Capsule,
                    Color::white(0.32),
                );
                center(
                    ui,
                    sub(a, 68., 26., w - 136., 38.),
                    "Choose a drive",
                    21.,
                    Weight::Bold,
                    WHITE,
                );
                let x = sub(a, w - 56., 26., 36., 36.);
                let (close, hover) = hit(ui, "dismiss", x.expand(4.), "Close drive picker");
                let x = x.shrink(press(ui, &close) * 2.);
                surface(ui, x, 18., hover);
                ui.painter().icon(x.center(), 19., Icon::Close, WHITE);
                if close.clicked() {
                    self.open = false;
                    ui.ctx.request_repaint();
                }
                let list = sub(a, 18., 78., w - 36., count as f32 * ROW);
                ui.painter().fill(list, 22., Color::white(0.073));
                ui.painter().stroke(list, 22., 1., Color::white(0.065));
                if self.items.is_empty() {
                    let msg = if self.loading.is_some() {
                        "Checking drives…"
                    } else {
                        "No available drives"
                    };
                    center(ui, list, msg, 14., Weight::Medium, MUTED);
                    return;
                }
                ui.in_rect("drives", list, |ui| {
                    if let Some(index) = self.cursor {
                        let first = index.saturating_sub(2).min(self.items.len() - count);
                        rust_glass::widgets::scroll::set_scroll_offset(
                            ui,
                            "volumes",
                            vec2(0., first as f32 * ROW),
                        );
                    }
                    ScrollArea::new()
                        .id("volumes")
                        .height(list.height())
                        .show(ui, |ui| {
                            ui.spacing = 0.;
                            for (i, drive) in self.items.iter().enumerate() {
                                let slot = row(ui, ROW);
                                let current = selected == Some(drive.letter);
                                let active = self.cursor == Some(i);
                                if i > 0 {
                                    ui.painter().fill(
                                        sub(slot, 78., 0., slot.width() - 93., 1.),
                                        0.,
                                        Color::white(0.10),
                                    );
                                }
                                let drive_icon = self.icons.unwrap()[drive.removable as usize];
                                let clicked = drive.row(ui, slot, drive_icon, current, active, t);
                                if self.open && (clicked || (active && self.pick)) {
                                    choice = Some(drive.letter);
                                }
                            }
                        });
                });
            });
        self.pick = false;
        if let Some(drive) = choice {
            self.open = false;
            if Some(drive) != selected && !ctx.theme.reduce_motion {
                self.confirm_until = ctx.time + 0.105;
            }
            ctx.set_focus(None);
            ctx.request_repaint();
        }
        choice.map(|c| destination(path, &install::default_dir().to_string_lossy(), c))
    }
}

impl Drive {
    fn used(&self) -> f32 {
        (1. - self.free as f32 / self.total as f32).clamp(0., 1.)
    }

    fn row(
        &self,
        ui: &mut Ui,
        slot: Rect,
        icon: ImageId,
        current: bool,
        active: bool,
        t: f32,
    ) -> bool {
        let name = format!("{} ({}:)", self.name, self.letter);
        let detail = format!("{} free of {}", size(self.free), size(self.total));
        let state = if current { ", selected" } else { "" };
        let (r, hover) = hit(ui, self.letter, slot, &format!("{name}, {detail}{state}"));
        let down = press(ui, &r);
        let checked = ui
            .ctx
            .animate_bool(r.id.with("checked"), current, Tuning::new(0.24, 0.78));
        let slot = slot.scale_from_center(1. - 0.024 * down, 1. - 0.04 * down);
        let w = slot.width();
        let shade = 0.06 * hover + 0.065 * down;
        ui.painter().fill(slot.shrink(4.), 18., Color::white(shade));
        if active {
            ui.painter()
                .stroke(slot.shrink(3.), 18., 2., Color::hex(0x74adff));
        }
        let disk = sub(slot, 12., 13., 56., 56.).shrink(down * 1.5);
        ui.painter().image(disk, 0., icon, UV, Color::WHITE);
        let title = sub(slot, 78., 10., w - 138., 23.);
        let style = TextStyle::new(16.).weight(Weight::Semibold);
        let name = if ui.layout_text(&name, &style).size.x > title.width() {
            format!("{}:  {}", self.letter, self.name)
        } else {
            name
        };
        text(ui, title, &name, 16., Weight::Semibold, WHITE);
        text(
            ui,
            sub(slot, 78., 33., w - 138., 20.),
            &detail,
            13.5,
            Weight::Medium,
            MUTED,
        );
        meter(
            ui,
            sub(slot, 78., 60., w - 142., 5.),
            self.used() * t,
            self.used(),
        );
        let check = sub(slot, w - 45., 29., 24., 24.);
        ui.painter().stroke(
            check,
            Corner::Capsule,
            1.5,
            Color::white(0.22 * (1. - checked).max(0.)),
        );
        if checked > 0.01 {
            let disc = check.scale_from_center(checked, checked);
            ui.painter().gradient(
                disc,
                Corner::Capsule,
                Color::hex(0x62acff),
                Color::hex(0x2674ff),
                vec2(0., 1.),
            );
            ui.painter()
                .icon(disc.center(), 17. * checked, Icon::Check, Color::WHITE);
        }
        r.clicked()
    }
}

fn meter(ui: &mut Ui, a: Rect, fraction: f32, used: f32) {
    let color = if used >= 0.95 {
        PINK
    } else if used >= 0.9 {
        Color::hex(0xffbf63)
    } else {
        Color::hex(0x689fff)
    };
    let mut p = ui.painter();
    p.fill(a, Corner::Capsule, Color::white(0.13));
    if fraction > 0. {
        p.gradient(
            sub(a, 0., 0., a.width() * fraction.min(1.), a.height()),
            Corner::Capsule,
            color.lerp(ACCENT, 0.42),
            color,
            vec2(1., 0.),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switching_drive_keeps_custom_folders_and_restores_profile() {
        let home = r"C:\Users\Listener\AppData\Local\Programs\Moodify";
        assert_eq!(destination(home, home, 'D'), r"D:\Programs\Moodify");
        assert_eq!(destination(r"D:\Programs\Moodify", home, 'C'), home);
        assert_eq!(
            destination(r"e:\Музыка\Moodify", home, 'D'),
            r"D:\Музыка\Moodify"
        );
        assert_eq!(destination("", home, 'C'), home);
        assert_eq!(letter("Тест"), None);
        assert_eq!(letter(r"\\server\share"), None);
        assert_eq!(size(3 * 1024 * 1024 * 1024), "3.0 GB");
    }

    #[test]
    fn system_drive_has_a_capacity() {
        let system = letter(&std::env::var("SystemDrive").unwrap()).unwrap();
        assert!(scan()
            .iter()
            .any(|d| d.letter == system && d.free <= d.total && d.total > 0));
    }
}
