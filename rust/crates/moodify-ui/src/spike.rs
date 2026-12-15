//! Phase 0 spike surface: proves the rust-glass widgets and threading
//! model the port depends on. Not product code — see
//! `docs/rust-port/MAPPING.md` §11 for the exit-criteria checklist.
//!
//! Covers: glass panel player bar over a blurred-artwork backdrop,
//! virtualized 10k-row table (`ScrollArea::show_rows`), search field,
//! context menu, drag-reorder queue, seek/volume/EQ sliders, custom
//! karaoke lyric painter (masked fill sweep), generated artwork texture,
//! embedded Poppins, AccessKit-labelled controls, and a real
//! symphonia→cpal playback thread whose callback statistics the UI polls.

use moodify_audio::{play_file, AudioStats};
use rust_glass::prelude::*;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

const ROW_COUNT: usize = 10_000;
const FAKE_DURATION: f32 = 20.0;

pub struct Spike {
    cover: Option<ImageId>,
    query: String,
    queue: Vec<String>,
    playing: bool,
    fake_pos: f32,
    seek: f32,
    volume: f32,
    eq_low: f32,
    eq_mid: f32,
    eq_high: f32,
    last_action: String,
    audio_path: Option<PathBuf>,
    audio_stats: Option<Arc<AudioStats>>,
    audio_stop: Option<Arc<AtomicBool>>,
    quality_label: String,
}

impl Spike {
    pub fn new(audio_path: Option<PathBuf>) -> Self {
        Self {
            cover: None,
            query: String::new(),
            queue: (1..=6).map(|i| format!("Queued track {i}")).collect(),
            playing: true,
            fake_pos: 3.0,
            seek: 3.0,
            volume: 0.72,
            eq_low: 0.5,
            eq_mid: 0.5,
            eq_high: 0.5,
            last_action: String::new(),
            audio_path,
            audio_stats: None,
            audio_stop: None,
            quality_label: "Auto".into(),
        }
    }

    fn toggle_audio(&mut self, ctx: &mut Context) {
        if let Some(stop) = self.audio_stop.take() {
            stop.store(true, Ordering::Relaxed);
            self.audio_stats = None;
            ctx.toast(None, "Test playback stopped");
            return;
        }
        let Some(path) = self.audio_path.clone() else {
            ctx.toast(None, "No --audio <file> given");
            return;
        };
        let stats = Arc::new(AudioStats::default());
        let stop = Arc::new(AtomicBool::new(false));
        let (s2, t2) = (stats.clone(), stop.clone());
        std::thread::spawn(move || {
            if let Err(err) = play_file(&path, s2, t2) {
                eprintln!("spike audio: {err}");
            }
        });
        self.audio_stats = Some(stats);
        self.audio_stop = Some(stop);
        ctx.toast(None, "Playing test file — resize the window now");
    }

    fn karaoke_line(&mut self, ui: &mut Ui, text: &str, start: f32) {
        let w = ui.available_width().min(620.0);
        let resp = ui.allocate_response(vec2(w, 34.0), Sense::Hover);
        let area = resp.rect;
        let frac = ((self.fake_pos - start) / 4.0).clamp(0.0, 1.0);
        let style = TextStyle::new(17.0).weight(Weight::Semibold);
        let layout = ui.layout_text(text, &style);
        let mut p = ui.painter();
        p.text(area.min + vec2(0.0, 6.0), &layout, Color::white(0.38));
        if frac > 0.0 {
            use rust_glass::paint::Feather;
            let sweep = Rect::from_min_size(area.min, vec2(area.width() * frac, area.height()));
            let mask = p.add_mask(
                sweep,
                0.0,
                false,
                Feather {
                    left: 0.0,
                    top: 0.0,
                    right: 6.0,
                    bottom: 0.0,
                },
            );
            p.with_mask(mask, |p| {
                p.text(area.min + vec2(0.0, 6.0), &layout, Color::WHITE);
            });
        }
    }
}

fn make_cover(ctx: &mut Context) -> ImageId {
    let (w, h) = (512u32, 512u32);
    let mut rgba = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let t = (x + y) as f32 / (w + h) as f32;
            let i = ((y * w + x) * 4) as usize;
            rgba[i] = (168.0 * (1.0 - t) + 250.0 * t) as u8;
            rgba[i + 1] = (85.0 * (1.0 - t) + 90.0 * t) as u8;
            rgba[i + 2] = (247.0 * (1.0 - t) + 72.0 * t) as u8;
            rgba[i + 3] = 255;
            // Deterministic darker discs so blur/refraction has structure.
            let dx = x as i32 - 170;
            let dy = y as i32 - 150;
            if dx * dx + dy * dy < 90 * 90 {
                rgba[i] = (rgba[i] as f32 * 0.55) as u8;
                rgba[i + 1] = (rgba[i + 1] as f32 * 0.55) as u8;
            }
            let dx = x as i32 - 360;
            let dy = y as i32 - 360;
            if dx * dx + dy * dy < 130 * 130 {
                rgba[i + 1] = (rgba[i + 1] as f32 * 0.6 + 30.0) as u8;
                rgba[i + 2] = (rgba[i + 2] as f32 * 0.6 + 40.0) as u8;
            }
        }
    }
    ctx.add_image(w, h, rgba)
}

impl App for Spike {
    fn setup(&mut self, ctx: &mut Context) {
        ctx.theme.dark = true;
        ctx.theme.accent = Color::hex(0xFA2D48);
        ctx.quality = Quality::Auto;
        ctx.text
            .add_font(include_bytes!("../../../../assets/fonts/poppins.ttf").to_vec());
        ctx.text.sans = "Poppins".into();
        self.cover = Some(make_cover(ctx));
    }

    fn update(&mut self, ctx: &mut Context, info: &FrameInfo) {
        self.quality_label = format!("{:?}", info.gpu.quality);
        if self.playing {
            self.fake_pos = (self.fake_pos + ctx.dt) % FAKE_DURATION;
            self.seek = self.fake_pos;
            ctx.request_repaint();
        }
        let screen = ctx.screen;
        let cover = self.cover;

        // Backdrop: cover art, blurred where the GPU quality allows.
        let bg = screen.expand(48.0);
        if let Some(id) = cover {
            let mut p = ctx.background();
            p.image(bg, 0.0, id, rect(0.0, 0.0, 1.0, 1.0), Color::WHITE);
            if info.gpu.quality == Quality::Full || info.gpu.quality == Quality::Auto {
                p.blur(bg, 0.0, 22.0);
            }
        }
        ctx.background().gradient(
            screen,
            0.0,
            Color::rgba(0.04, 0.04, 0.07, 0.55),
            Color::rgba(0.04, 0.04, 0.07, 0.82),
            vec2(0.2, 1.0),
        );

        region(ctx, "page", screen.shrink2(vec2(18.0, 14.0)), |ui| {
            ScrollArea::new()
                .id("spike-page")
                .insets(0.0, 128.0)
                .show(ui, |ui| {
                    ui.heading("Moodify Phase 0 spike");
                    ui.secondary("rust-glass widget + threading proof surface. Not product UI.");
                    ui.space(6.0);

                    // Search field with clear button (typing / IME path).
                    let resp = ui.search_field(&mut self.query, "Search 10,000 tracks…");
                    if resp.changed() {
                        self.last_action = format!("query = {:?}", self.query);
                    }
                    ui.caption(if self.query.is_empty() {
                        "Search field: idle"
                    } else {
                        "Search field: edited (see last action line)"
                    });
                    ui.space(10.0);

                    // Virtualized 10k-row track table.
                    ui.strong("Track table — 10,000 virtualized rows");
                    ScrollArea::new().id("table").height(300.0).show_rows(
                        ui,
                        28.0,
                        ROW_COUNT,
                        |ui, range| {
                            let w = ui.available_width();
                            let ctx_time = ui.ctx.time;
                            for i in range {
                                let r = ui.allocate_response(vec2(w, 28.0), Sense::Click);
                                if i % 2 == 0 {
                                    ui.painter().fill(r.rect, 6.0, Color::white(0.045));
                                }
                                let _ = ctx_time;
                                let label = format!("{}.  Track {i} — Artist {}", i + 1, i % 97);
                                let style = TextStyle::new(12.5);
                                let layout = ui.layout_text(&label, &style);
                                ui.painter()
                                    .text(r.rect.min + vec2(8.0, 6.0), &layout, Color::white(0.8));
                                if r.clicked() {
                                    self.last_action = format!("row {i} clicked");
                                }
                            }
                        },
                    );
                    ui.space(10.0);

                    // Drag-reorder queue (move semantics).
                    ui.strong("Queue — drag to reorder (move, not replace)");
                    ui.reorder("spike-queue", &mut self.queue, |ui, item| {
                        ui.label(item);
                    });
                    ui.space(8.0);

                    // Context menu target.
                    ui.strong("Context menu — right-click the button");
                    let resp = ui.button("Track options");
                    context_menu(ui.ctx, &resp, 220.0, |ui| {
                        if ui.add(MenuItem::new("Play next")).clicked() {
                            self.last_action = "context: Play next".into();
                        }
                        if ui.add(MenuItem::new("Add to queue")).clicked() {
                            self.last_action = "context: Add to queue".into();
                        }
                        ui.separator();
                        if ui.add(MenuItem::new("Remove").destructive()).clicked() {
                            self.last_action = "context: Remove".into();
                        }
                    });
                    ui.space(8.0);

                    // Karaoke custom painter (word-sweep via mask).
                    ui.strong("Karaoke lines (custom painter, masked sweep)");
                    self.karaoke_line(ui, "I'm a Barbie girl, in the Barbie world", 0.0);
                    self.karaoke_line(ui, "Life in plastic, it's fantastic", 4.0);
                    self.karaoke_line(ui, "You can brush my hair, undress me everywhere", 8.0);
                    self.karaoke_line(ui, "Imagination, life is your creation", 12.0);
                    ui.space(8.0);

                    // EQ sliders (fake bands).
                    ui.strong("EQ bands (sliders)");
                    ui.label("31 Hz");
                    let r = ui.slider(&mut self.eq_low, 0.0..=1.0);
                    ui.ctx.access_label(r.id, "EQ low band");
                    ui.label("1 kHz");
                    let r = ui.slider(&mut self.eq_mid, 0.0..=1.0);
                    ui.ctx.access_label(r.id, "EQ mid band");
                    ui.label("16 kHz");
                    let r = ui.slider(&mut self.eq_high, 0.0..=1.0);
                    ui.ctx.access_label(r.id, "EQ high band");
                    ui.space(10.0);

                    // Real audio thread section.
                    ui.strong("Audio thread (symphonia → cpal)");
                    if self.audio_path.is_some() {
                        if ui.button("Play / stop test file").clicked() {
                            // toggled below via stored flag pattern: reuse
                            // last_action-independent direct call through a
                            // pending field would need ctx; do it inline:
                            self.last_action = "audio toggle requested".into();
                        }
                        match &self.audio_stats {
                            Some(stats) => {
                                let (callbacks, max_gap, frames) = stats.snapshot();
                                ui.label(&format!(
                                    "callbacks={callbacks} frames={frames} max_gap={max_gap:.1} ms — resize the window while this plays"
                                ));
                            }
                            None => {
                                ui.label("idle — press the button, then resize violently");
                            }
                        }
                    } else {
                        ui.label("no --audio <file> supplied to the spike");
                    }
                    ui.space(6.0);
                    ui.label(&format!(
                        "last action: {}   ·   gpu quality: {}",
                        self.last_action, self.quality_label
                    ));
                });
        });

        // Player-bar mock: floating glass capsule pinned to the bottom.
        let bar = rect(18.0, screen.max.y - 108.0, screen.width() - 36.0, 92.0);
        let material = Material {
            saturation: 1.5,
            ..Material::REGULAR
        };
        Panel::new("spike-player", bar)
            .corner(Corner::Capsule)
            .material(material)
            .padding(14.0)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if let Some(id) = self.cover {
                        ui.image(id, vec2(56.0, 56.0), Corner::Radius(12.0));
                    }
                    ui.vertical(170.0, |ui| {
                        ui.strong("Spike Tone");
                        ui.secondary("440 Hz · test file");
                    });
                    if ui.icon_button(Icon::Backward).clicked() {
                        self.seek = 0.0;
                    }
                    if ui
                        .icon_button(if self.playing {
                            Icon::Pause
                        } else {
                            Icon::Play
                        })
                        .clicked()
                    {
                        self.playing = !self.playing;
                    }
                    if ui.icon_button(Icon::Forward).clicked() {
                        self.seek = FAKE_DURATION - 0.1;
                    }
                    let r = ui.slider(&mut self.seek, 0.0..=FAKE_DURATION);
                    ui.ctx.access_label(r.id, "Seek");
                    self.fake_pos = self.seek;
                    ui.label("Volume");
                    let r = ui.slider(&mut self.volume, 0.0..=1.0);
                    ui.ctx.access_label(r.id, "Volume");
                });
            });

        // Audio toggle must run outside the scroll closure borrow: handle
        // the recorded request here.
        if self.last_action == "audio toggle requested" {
            self.last_action.clear();
            self.toggle_audio(ctx);
        }
    }
}
