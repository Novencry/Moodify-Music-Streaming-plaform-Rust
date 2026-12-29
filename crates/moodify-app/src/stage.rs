//! Center aperture and independent horizontal transitions for the listening view.
use super::*;
use changes::Change;
use menus::Menu;
use rust_glass::widgets::scroll::{scroll_offset, scroll_to, set_scroll_offset};
use std::sync::atomic::Ordering;
#[derive(Default)]
pub struct Stage {
    pub mode: usize,
    pub reset: bool,
    pub jump: bool,
    old: Option<(Track, u64)>,
    since: f64,
    mode_since: f64,
    sign: f32,
    requested: i8,
}
pub(crate) fn phase(time: f64, start: f64, duration: f64) -> f32 {
    let x = ((time - start) / duration).clamp(0., 1.) as f32;
    1. - (1. - x).powi(3) * (1. + 3. * x)
}
fn card_bg(ui: &mut Ui, r: Rect) {
    ui.painter().fill(r, 24., Color::black(0.20));
    surface(ui, r, 24., 0.28);
}
fn device_icon(kind: connect::DeviceKind) -> Icon {
    use connect::DeviceKind as K;
    match kind {
        K::Computer | K::Chromebook | K::Observer => Icon::Desktop,
        K::Phone | K::Tablet | K::Smartwatch => Icon::Smartphone,
        K::Tv | K::CastVideo | K::CastAudio | K::Stb => Icon::Cast,
        K::Speaker | K::Avr | K::AudioDongle | K::HomeThing => Icon::Volume,
        K::GameConsole => Icon::Grid,
        K::Automobile | K::CarThing => Icon::PointerArrow,
        _ => Icon::Devices,
    }
}
fn draw_connect_active(
    ui: &mut Ui,
    card: Rect,
    dev: &connect::DeviceView,
    alpha: f32,
    dy: f32,
) {
    if alpha <= 0.002 {
        return;
    }
    let old = ui.opacity;
    ui.opacity = old * alpha;
    ui.painter().icon(
        vec2(card.left() + 34., card.center().y + dy),
        34.,
        device_icon(dev.kind),
        ACCENT,
    );
    let tx = card.left() + 68.;
    let tw = (card.right() - tx - 16.).max(60.);
    text(
        ui,
        rect(tx, card.top() + 16. + dy, tw, 24.),
        &ellipsize(&dev.name, 30),
        18.,
        Weight::Bold,
        ACCENT,
    );
    text(
        ui,
        rect(tx, card.top() + 41. + dy, tw, 20.),
        &ellipsize(&dev.subtitle(), 42),
        13.,
        Weight::Medium,
        ACCENT.lerp(MUTED, 0.45),
    );
    ui.opacity = old;
}
#[derive(Clone, Copy)]
struct ArtFx {
    shift_x: f32,
    sx: f32,
    sy: f32,
    shade: f32,
}
impl Default for ArtFx {
    fn default() -> Self {
        Self {
            shift_x: 0.,
            sx: 1.,
            sy: 1.,
            shade: 0.,
        }
    }
}
impl Desk {
    pub fn skip(&mut self, step: i8) {
        self.v.stage.requested = step;
        if let Some(id) = self.remote_target().map(str::to_owned) {
            self.connect.skip(&id, step);
        } else if step < 0 {
            self.player.previous()
        } else {
            self.player.next()
        }
    }
    pub fn show_mode(&mut self, mode: usize, now: f64) {
        if mode != self.v.stage.mode {
            self.v.stage.mode_since = now;
            self.v.stage.mode = mode
        }
        if self.v.pane == Pane::Lyrics {
            self.v.pane = Pane::None
        }
    }
    pub fn track_transition(&mut self, ctx: &Context, next: &PlayerState) {
        if let Some(media) = &self.media {
            let step = media.direction.swap(0, Ordering::Relaxed);
            if step != 0 {
                self.v.stage.requested = step
            }
        }
        if self.audio.now_playing.as_ref().map(|t| &t.uri)
            != next.now_playing.as_ref().map(|t| &t.uri)
        {
            let sign = if self.v.stage.requested < 0 { -1. } else { 1. };
            self.v.stage.sign = sign;
            self.v.stage.requested = 0;
            self.v.stage.old = if self.v.expanded && !self.extra.reduce {
                self.audio
                    .now_playing
                    .clone()
                    .map(|t| (t, self.audio.position_ms))
            } else {
                None
            };
            self.v.stage.since = ctx.time;
            self.v.bar_old = self.audio.now_playing.clone();
            self.v.bar_sign = sign;
            self.v.bar_since = ctx.time;
            self.v.seek = None
        } else if self.audio.position_ms > 2000 && next.position_ms < 500 {
            self.v.stage.requested = 0
        }
        if ctx.time - self.v.stage.since > 0.5 {
            self.v.stage.old = None
        }
    }
    pub fn full(&mut self, ctx: &mut Context, area: Rect, t: f32) {
        let audio = self.audio.clone();
        let id = Id::new("stage");
        let layer = ctx.layer(id, Order::Window);
        let mut ui = Ui::new(ctx, layer, id, area);
        let ui = &mut ui;
        let aperture = area.scale_from_center(t.sqrt(), t);
        ui.clip = aperture;
        ui.opacity = t;
        ui.interact(id.with("shield"), area, Sense::Hover);
        let glow = if self.extra.canvas
            && !self.extra.reduce
            && !self.extra.plain
            && self.v.stage.mode == 0
        {
            self.movie.light()
        } else {
            None
        };
        let (left, right) = glow
            .map(|(l, r)| (l.fade(0.32), r.fade(0.28)))
            .unwrap_or((Color::black(0.03), Color::black(0.15)));
        let lyrics_dim = ui
            .ctx
            .animate_bool(
                id.with("lyrics-dim"),
                self.v.stage.mode == 1,
                Tuning::SMOOTH,
            )
            .clamp(0., 1.);
        {
            let mut p = ui.painter();
            p.gradient(
                aperture,
                32.,
                left.lerp(Color::black(0.38), lyrics_dim),
                right.lerp(Color::black(0.42), lyrics_dim),
                vec2(1., 0.26),
            );
            p.stroke(aperture, 32., 1., Color::white(0.14));
        }
        let top = area.shrink(12.);
        if icon(
            ui,
            "down",
            sub(top, 0., 0., 40., 40.),
            Icon::ChevronDown,
            "Back to library",
            false,
        ) {
            self.v.expanded = false;
            self.v.fullscreen = false
        }
        let r = top.right() - 40.;
        let Some(song) = &audio.now_playing else {
            empty(
                ui,
                Icon::Music,
                "Choose a song",
                "Press Space for Liked Songs.",
            );
            return;
        };
        let last_scroll = scroll_offset(ui, "now").y;
        let scrolled = last_scroll > 24.;
        let canvas_ready = self.movie.available == Some(true) && self.movie.uri == song.uri;
        let label = sub(top, 52., 0., (top.width() - 330.).max(40.), 40.);
        text(
            ui,
            label,
            &audio.context_label,
            16.,
            Weight::Semibold,
            WHITE,
        );
        if hit(ui, "ctx", label, "Open context").0.clicked() && !audio.context_uri.is_empty() {
            self.open(ui.ctx, &audio.context_uri)
        }
        for (n, (i, s, on, enabled)) in [
            (
                Icon::Music,
                "Artwork",
                self.v.stage.mode == 0 && (!self.extra.canvas || !canvas_ready) && !scrolled,
                true,
            ),
            (
                Icon::Photo,
                "Canvas",
                self.extra.canvas && self.v.stage.mode == 0 && canvas_ready && !scrolled,
                canvas_ready,
            ),
            (
                Icon::User,
                "Artist & credits",
                self.v.stage.mode == 0 && scrolled,
                true,
            ),
            (Icon::Mic, "Lyrics", self.v.stage.mode == 1, true),
            (Icon::Ellipsis, "Track options", false, true),
            (Icon::Expand, "Full screen  ·  F11", self.v.fullscreen, true),
        ]
        .into_iter()
        .enumerate()
        {
            let b = rect(r - (5 - n) as f32 * 43., top.top(), 40., 40.);
            let clicked = ui.add_enabled(enabled, |ui| icon(ui, n, b, i, s, on));
            if clicked {
                match n {
                    0 => {
                        self.extra.canvas = false;
                        self.save();
                        self.show_mode(0, ui.ctx.time);
                        scroll_to(ui, "now", vec2(0., 0.));
                    }
                    1 => {
                        self.extra.canvas = true;
                        self.save();
                        self.show_mode(0, ui.ctx.time);
                        scroll_to(ui, "now", vec2(0., 0.));
                    }
                    2 => {
                        self.show_mode(0, ui.ctx.time);
                        self.v.stage.jump = true;
                    }
                    3 => self.show_mode(if self.v.stage.mode == 1 { 0 } else { 1 }, ui.ctx.time),
                    4 => self.popup(ui.ctx, Menu::track(song.clone(), None)),
                    _ => self.v.fullscreen ^= true,
                }
            }
        }
        let a = sub(area, 18., 60., area.width() - 36., area.height() - 76.);
        let mode = self.v.stage.mode;
        let m = if self.extra.reduce {
            1.
        } else {
            phase(ui.ctx.time, self.v.stage.mode_since, 0.38)
        };
        let f = if self.v.stage.old.is_none() || self.extra.reduce {
            1.
        } else {
            phase(ui.ctx.time, self.v.stage.since, 0.48)
        };
        if f < 1. || m < 1. {
            ui.ctx.request_repaint()
        }
        if std::mem::take(&mut self.v.stage.reset) {
            set_scroll_offset(ui, "now", vec2(0., 0.));
        }
        let spacer = a.height() + 10.;
        let jump_y = (spacer - a.height() * 0.52).max(0.);
        if std::mem::take(&mut self.v.stage.jump) {
            scroll_to(ui, "now", vec2(0., jump_y));
        }
        let target = scroll_offset(ui, "now").y;
        let scroll = ui
            .ctx
            .animate(ui.make_id("now-scroll"), target, Tuning::new(0.17, 1.0));
        let progress = (scroll / (a.height() * 0.92).max(1.)).clamp(0., 1.);
        let eased = progress * progress * (3. - 2. * progress);
        let art_scale = 1. - 0.20 * eased;
        let art_alpha = 1. - 0.58 * eased;
        let art_shift = scroll * 0.78;
        let dx = self.v.stage.sign * a.width() * 0.72;
        ui.clip = aperture.intersect(a.scale_from_center(0.85 + m * 0.15, 0.66 + m * 0.34));
        if mode == 1 {
            if f < 1. {
                if let Some((old, pos)) = self.v.stage.old.clone() {
                    ui.opacity = t * (1. - f);
                    let b = a.translate(vec2(-dx * f, 0.));
                    self.verse(ui, b, &old, pos, true, true);
                }
            }
            ui.opacity = t * m * f;
            let a = a.translate(vec2(dx * (1. - f), 0.));
            self.verse(ui, a, song, audio.position_ms, true, false);
        } else {
            // Let the shadow dissipate outside the scrolling content, without
            // extending the scroll hit area or drawing over the toolbar.
            let content_clip = ui.clip;
            let content_mask = ui.mask;
            let bounds = aperture.intersect(content_clip.expand2(vec2(0., 16. * m)));
            ui.clip = bounds;
            let feather = rust_glass::paint::Feather {
                top: 28.,
                bottom: 28.,
                ..Default::default()
            };
            ui.mask = ui.painter().add_mask(bounds, 0., false, feather);
            let art_w = (a.height() - 43.).min(a.width() * 0.87).max(85.);
            if f < 1. && self.v.stage.old.is_some() {
                if f < 0.5 {
                    if let Some((old, _)) = self.v.stage.old.clone() {
                        let p = (f / 0.5).clamp(0., 1.);
                        let ang = p * std::f32::consts::FRAC_PI_2;
                        let fx = ArtFx {
                            shift_x: -self.v.stage.sign * art_w * 0.10 * ang.sin(),
                            sx: ang.cos().max(0.02),
                            sy: 1. - 0.05 * ang.sin(),
                            shade: ang.sin() * 0.42,
                        };
                        ui.opacity = t * m;
                        self.artwork(
                            ui, a, &old, true, art_scale, art_shift, art_alpha, false, fx,
                        );
                    }
                } else {
                    let q = ((f - 0.5) / 0.5).clamp(0., 1.);
                    let ang = (1. - q) * std::f32::consts::FRAC_PI_2;
                    let fx = ArtFx {
                        shift_x: self.v.stage.sign * art_w * 0.10 * ang.sin(),
                        sx: ang.cos().max(0.02),
                        sy: 1. - 0.05 * ang.sin(),
                        shade: ang.sin() * 0.36,
                    };
                    ui.opacity = t * m;
                    self.artwork(
                        ui,
                        a,
                        song,
                        false,
                        (0.94 + 0.06 * q) * art_scale,
                        art_shift,
                        art_alpha,
                        false,
                        fx,
                    );
                }
            } else {
                ui.opacity = t * m;
                self.artwork(
                    ui,
                    a,
                    song,
                    false,
                    (0.93 + 0.07 * f) * art_scale,
                    art_shift,
                    art_alpha,
                    scroll < 12. && f >= 0.98 && m >= 0.98,
                    ArtFx::default(),
                );
            }
            ui.clip = content_clip;
            ui.mask = content_mask;
            ui.opacity = t * m * (0.35 + 0.65 * f);
            let ad = a.translate(vec2(dx * 0.32 * (1. - f), 0.));
            self.details(ui, ad, song, spacer);
        }
    }
    fn artwork(
        &mut self,
        ui: &mut Ui,
        a: Rect,
        song: &Track,
        old: bool,
        k: f32,
        shift: f32,
        alpha: f32,
        interactive: bool,
        fx: ArtFx,
    ) {
        let playing = self.audio.is_playing();
        let canvas = !old
            && self.extra.canvas
            && self.movie.available == Some(true)
            && self.movie.uri == song.uri
            && song.uri.starts_with("spotify:track:")
            && !ui.ctx.software_renderer();
        let video = canvas && self.movie.ready();
        let lift = ui
            .ctx
            .animate_bool(ui.make_id("lift"), playing, Tuning::new(0.46, 0.76));
        let show = ui
            .ctx
            .animate_bool(ui.make_id("film"), video, Tuning::new(0.44, 0.94))
            .clamp(0., 1.);
        let z = (a.height() - if canvas { 34. } else { 43. })
            .min(a.width() * 0.87)
            .max(85.)
            * (0.94 + lift * 0.06)
            * k;
        let mid = a.center() + vec2(fx.shift_x, -shift - if canvas { 0. } else { 8. });
        let b = Rect::from_center_size(mid, vec2(z * fx.sx, z * fx.sy));
        let page_alpha = ui.opacity;
        ui.opacity = page_alpha * alpha;
        if !video || show < 1. {
            let opacity = ui.opacity;
            if video {
                ui.opacity *= 1. - show
            }
            let cb = b.scale_from_center(1. - 0.24 * show, 1. - 0.24 * show);
            if song.narration.is_some() {
                dj::artwork(ui, cb, &self.audio);
            } else if (fx.sx - 1.).abs() > 0.001 || fx.shade > 0.001 {
                self.cover_squashed(ui, cb, &song.art, false, Icon::Music, 1., fx.shade);
            } else {
                self.cover(ui, cb, &song.art, false, Icon::Music);
            }
            ui.opacity = opacity
        }
        let active = if video {
            let v = b.scale_from_center(film::SHAPE, 1.);
            let opacity = ui.opacity;
            ui.opacity *= show;
            let mut p = ui.painter();
            p.shadow(v, 30., 25., Color::black(0.48));
            self.movie.draw(ui, v, playing);
            ui.painter().stroke(v, 30., 1., Color::white(0.2));
            ui.opacity = opacity;
            v
        } else {
            b
        };
        ui.opacity = page_alpha;
        if !old && interactive {
            self.v
                .right_target(ui.ctx, active, || Menu::track(song.clone(), None));
            let (r, _) = hit(ui, "toggle", active, "Play or pause");
            if r.clicked() {
                self.toggle()
            }
            if r.secondary_clicked {
                self.popup(ui.ctx, Menu::track(song.clone(), None))
            }
        }
    }
    fn details(&mut self, ui: &mut Ui, a: Rect, song: &Track, spacer: f32) {
        let col = a.width().min(1120.);
        let (layer, id, clip, mask, opacity, surface) =
            (ui.layer, ui.id, ui.clip, ui.mask, ui.opacity, ui.surface);
        let mut dui = Ui::new(ui.ctx, layer, id, a);
        dui.clip = clip;
        dui.mask = mask;
        dui.opacity = opacity;
        dui.surface = surface;
        ScrollArea::new()
            .id("now")
            .height(a.height())
            .content_width(col)
            .fade(10., 32.)
            .show(&mut dui, |ui| {
                ui.spacing = 0.;
                ui.space(spacer);
                self.details_cards(ui, song);
                ui.space(34.);
            });
    }
    fn details_cards(&mut self, ui: &mut Ui, song: &Track) {
        let col = ui.available_width();
        let about_key = song
            .artists
            .iter()
            .map(|a| a.uri.as_str())
            .find(|u| u.starts_with("spotify:artist:"))
            .map(Route::item);
        if let Some(key) = &about_key {
            self.ensure(key);
        }
        let about = about_key.as_ref().and_then(|k| self.pages.get(k).cloned());
        let artist = song
            .artists
            .iter()
            .find(|a| a.uri.starts_with("spotify:artist:"))
            .or_else(|| song.artists.first());
        let gap: f32 = 16.;
        let credits_h: f32 = 36. + 34. + song.artists.len().max(1) as f32 * 54.;
        let next_h: f32 = 132.;
        let about_w = if col >= 860. { (col - gap) * 0.49 } else { col };
        let bio = match about.as_deref() {
            Some(Page::Artist(p)) => strip_html(&p.bio),
            _ => String::new(),
        };
        let preview = if bio.chars().count() > 240 {
            ellipsize(&bio, 240)
        } else {
            bio
        };
        let bio_h = if preview.is_empty() {
            0.
        } else {
            ui.layout_text(
                &preview,
                &TextStyle::new(14.).wrap((about_w - 36.).max(10.)),
            )
            .size
            .y
        };
        let about_h: f32 = if bio_h > 0. {
            (330. + bio_h).max(428.)
        } else {
            428.
        };
        ui.spacing = 0.;
        if col >= 860. {
            let left_w = about_w;
            let right_w = col - gap - left_w;
            let right_h = credits_h + gap + next_h;
            let row_h = about_h.max(right_h);
            let grid = ui.allocate(vec2(col, row_h));
            let left = rect(grid.left(), grid.top(), left_w, row_h);
            let top = rect(grid.left() + left_w + gap, grid.top(), right_w, credits_h);
            let next = rect(top.left(), top.bottom() + gap, right_w, next_h);
            self.about_card(ui, left, song, artist, about.as_deref());
            self.credits_card(ui, top, song);
            self.next_card(ui, next, song);
        } else {
            let a = ui.allocate(vec2(col, about_h));
            self.about_card(ui, a, song, artist, about.as_deref());
            ui.space(gap);
            let c = ui.allocate(vec2(col, credits_h));
            self.credits_card(ui, c, song);
            ui.space(gap);
            let n = ui.allocate(vec2(col, next_h));
            self.next_card(ui, n, song);
        }
    }
    fn about_card(
        &mut self,
        ui: &mut Ui,
        card: Rect,
        song: &Track,
        artist: Option<&ArtistRef>,
        page: Option<&Page>,
    ) {
        card_bg(ui, card);
        let detail = match page {
            Some(Page::Artist(p)) => Some(p),
            _ => None,
        };
        let (open_r, hover) = hit(ui, ("about-open", &song.uri), card, "Open artist details");
        if hover > 0.01 {
            ui.painter().fill(card, 24., Color::white(0.035 * hover));
        }
        let mut open_uri: Option<String> = None;
        ui.in_rect(("about", &song.uri), card.shrink(18.), |ui| {
            ui.spacing = 4.;
            let w = ui.available_width();
            if let Some(p) = detail {
                open_uri = Some(p.uri.clone());
                let img = ui.allocate(vec2(w, 190.));
                let art = if p.header_art.sources.is_empty() {
                    &p.art
                } else {
                    &p.header_art
                };
                self.cover(ui, img, art, false, Icon::User);
                ui.space(8.);
                let b = row(ui, 40.);
                let name_a = sub(b, 0., 0., (b.width() - 112.).max(80.), 40.);
                let name_w = ui
                    .ctx
                    .measure(&p.name, 22., Weight::Bold)
                    .x
                    .min(name_a.width());
                text(ui, name_a, &p.name, 22., Weight::Bold, WHITE);
                if p.verified && name_w + 26. <= name_a.width() {
                    verified_badge(
                        ui,
                        vec2(name_a.left() + name_w + 13., name_a.center().y),
                        20.,
                    );
                }
                let on = self.saved(&p.uri);
                if pill(
                    ui,
                    ("about-follow", &p.uri),
                    sub(b, b.width() - 104., 2., 104., 36.),
                    if on { "Following" } else { "Follow" },
                    None,
                    on,
                ) {
                    self.change(
                        ui.ctx,
                        Change::Save(
                            LibraryItem {
                                name: p.name.clone(),
                                uri: p.uri.clone(),
                                kind: LibraryKind::Artist,
                                art: p.art.clone(),
                                ..Default::default()
                            },
                            !on,
                        ),
                    );
                }
                let l = row(ui, 20.);
                text(
                    ui,
                    l,
                    &format!("{} monthly listeners", format_count(p.monthly_listeners)),
                    13.5,
                    Weight::Medium,
                    MUTED,
                );
                let bio = strip_html(&p.bio);
                let preview = if bio.chars().count() > 240 {
                    ellipsize(&bio, 240)
                } else {
                    bio
                };
                if !preview.is_empty() {
                    ui.styled_text(&preview, TextStyle::new(14.).wrap(w), MUTED);
                    let rb = row(ui, 20.);
                    text(ui, rb, "Read more", 13.5, Weight::Semibold, ACCENT);
                }
            } else {
                open_uri = artist
                    .filter(|a| a.uri.starts_with("spotify:artist:"))
                    .map(|a| a.uri.clone());
                let img = ui.allocate(vec2(w, 190.));
                self.cover(ui, img, &song.art, false, Icon::User);
                ui.space(8.);
                let b = row(ui, 40.);
                text(
                    ui,
                    b,
                    artist.map(|a| a.name.as_str()).unwrap_or("Artist"),
                    22.,
                    Weight::Bold,
                    WHITE,
                );
                let l = row(ui, 24.);
                text(
                    ui,
                    l,
                    if artist.is_some() {
                        "Loading artist details…"
                    } else {
                        "No artist details available"
                    },
                    13.5,
                    Weight::Medium,
                    MUTED,
                );
            }
        });
        if open_r.clicked() {
            if let Some(uri) = open_uri {
                self.open_artist_modal(&uri, ui.ctx.time);
            }
        }
    }
    fn credits_card(&mut self, ui: &mut Ui, card: Rect, song: &Track) {
        card_bg(ui, card);
        ui.in_rect(("credits", &song.uri), card.shrink(18.), |ui| {
            ui.spacing = 4.;
            let h = row(ui, 34.);
            text(ui, h, "Credits", 20., Weight::Bold, WHITE);
            if song.artists.is_empty() {
                let b = row(ui, 54.);
                text(
                    ui,
                    sub(b, 0., 10., b.width(), 24.),
                    "No credits available",
                    14.,
                    Weight::Regular,
                    MUTED,
                );
                return;
            }
            for (n, ar) in song.artists.iter().enumerate() {
                let b = row(ui, 50.);
                let tw = (b.width() - 106.).max(80.);
                let name_a = sub(b, 0., 4., tw, 22.);
                let role = if n == 0 {
                    "Main artist"
                } else {
                    "Featured artist"
                };
                if !ar.uri.is_empty() {
                    let link_w = ui
                        .ctx
                        .measure(&ar.name, 15.5, Weight::Semibold)
                        .x
                        .min(name_a.width());
                    self.v.right_targets.push((
                        rect(name_a.left(), name_a.top(), link_w, name_a.height()),
                        Menu::artist(ar.clone()),
                    ));
                    let (clicked, secondary) = link_text_ex(
                        ui,
                        ("credit-artist", n),
                        name_a,
                        &ar.name,
                        15.5,
                        Weight::Semibold,
                        WHITE,
                    );
                    if secondary {
                        self.popup(ui.ctx, Menu::artist(ar.clone()));
                    } else if clicked {
                        self.v.expanded = false;
                        self.open(ui.ctx, &ar.uri);
                    }
                } else {
                    text(ui, name_a, &ar.name, 15.5, Weight::Semibold, WHITE);
                }
                text(
                    ui,
                    sub(b, 0., 28., tw, 18.),
                    role,
                    12.5,
                    Weight::Regular,
                    MUTED,
                );
                if !ar.uri.is_empty() {
                    let on = self.saved(&ar.uri);
                    if pill(
                        ui,
                        ("credit-follow", n),
                        sub(b, b.width() - 100., 7., 100., 34.),
                        if on { "Following" } else { "Follow" },
                        None,
                        on,
                    ) {
                        self.change(
                            ui.ctx,
                            Change::Save(
                                LibraryItem {
                                    name: ar.name.clone(),
                                    uri: ar.uri.clone(),
                                    kind: LibraryKind::Artist,
                                    ..Default::default()
                                },
                                !on,
                            ),
                        );
                    }
                }
            }
        });
    }
    fn next_card(&mut self, ui: &mut Ui, card: Rect, song: &Track) {
        card_bg(ui, card);
        let next = self.audio.upcoming.first().cloned();
        ui.in_rect(("next", &song.uri), card.shrink(18.), |ui| {
            ui.spacing = 4.;
            let h = row(ui, 34.);
            text(
                ui,
                sub(h, 0., 0., (h.width() - 64.).max(80.), 34.),
                "Next in queue",
                20.,
                Weight::Bold,
                WHITE,
            );
            let more = sub(h, h.width() - 58., 3., 58., 28.);
            let (r, hover) = hit(ui, "queue-open", more, "Queue");
            center(
                ui,
                more,
                "Queue",
                13.5,
                Weight::Semibold,
                MUTED.lerp(WHITE, hover),
            );
            if r.clicked() {
                self.v.pane = Pane::Queue;
            }
            if let Some(item) = next {
                let b = row(ui, 58.);
                let t = &item.track;
                self.v
                    .right_target(ui.ctx, b, || Menu::track(t.clone(), None));
                let (resp, hover) = hit(ui, "next-track", b, &t.title);
                ui.painter().fill(b, 14., Color::white(hover * 0.08));
                self.cover(ui, sub(b, 0., 3., 52., 52.), &t.art, false, Icon::Music);
                text(
                    ui,
                    sub(b, 62., 4., b.width() - 66., 24.),
                    &t.title,
                    15.5,
                    Weight::Semibold,
                    WHITE,
                );
                let artists = sub(b, 62., 29., b.width() - 66., 20.);
                let mut targets = Vec::new();
                let hit = artist_links(
                    ui,
                    ui.make_id(("next-artists", &song.uri)),
                    artists,
                    &t.artists,
                    &t.artist_names,
                    13.,
                    Weight::Regular,
                    MUTED,
                    &mut targets,
                );
                for (rect, artist) in targets {
                    self.v.right_targets.push((rect, Menu::artist(artist)));
                }
                let mut artist_menu = false;
                if let Some(hit) = hit {
                    if hit.secondary {
                        self.popup(ui.ctx, Menu::artist(hit.artist));
                        artist_menu = true;
                    } else {
                        self.v.expanded = false;
                        self.open(ui.ctx, &hit.artist.uri);
                    }
                }
                if resp.clicked() {
                    if let Some(id) = self.remote_target().map(str::to_owned) {
                        self.connect.skip(&id, 1);
                    } else {
                        self.player.play_upcoming(0);
                    }
                }
                if resp.secondary_clicked && !artist_menu {
                    self.popup(ui.ctx, Menu::track(t.clone(), None));
                }
            } else {
                let b = row(ui, 58.);
                text(ui, b, "Queue is empty", 14., Weight::Regular, MUTED);
            }
        });
    }
    pub fn recent_drawer(&mut self, ui: &mut Ui) {
        let key = Route::Recents(0);
        self.ensure(&key);
        if let Some(page) = self.pages.get(&key).cloned() {
            if let Page::Recent(s) = page.as_ref() {
                ScrollArea::new().id("recent").fade(6., 24.).show(ui, |ui| {
                    for (n, item) in s.items.iter().enumerate() {
                        let b = row(ui, 55.);
                        if !ui.clip.intersects(&b) {
                            continue;
                        }
                        let menu = || {
                            if item.kind == EntityKind::Artist
                                || item.uri.starts_with("spotify:artist:")
                            {
                                Menu::artist(ArtistRef {
                                    uri: item.uri.clone(),
                                    name: item.title.clone(),
                                })
                            } else {
                                Menu::Details(item.uri.clone(), item.title.clone(), false)
                            }
                        };
                        self.v.right_target(ui.ctx, b, menu);
                        let (r, h) = hit(ui, ("recent", n), b, &item.title);
                        ui.painter().fill(b, 14., Color::white(h * 0.08));
                        self.cover(
                            ui,
                            sub(b, 5., 5., 45., 45.),
                            &item.art,
                            item.kind == EntityKind::Artist,
                            Icon::Music,
                        );
                        text(
                            ui,
                            sub(b, 60., 3., b.width() - 65., 25.),
                            &item.title,
                            15.,
                            Weight::Semibold,
                            WHITE,
                        );
                        text(
                            ui,
                            sub(b, 60., 28., b.width() - 65., 21.),
                            &item.subtitle,
                            13.,
                            Weight::Regular,
                            MUTED,
                        );
                        if r.clicked() {
                            self.v.pane = Pane::None;
                            self.open(ui.ctx, &item.uri)
                        }
                        if r.secondary_clicked {
                            self.popup(ui.ctx, menu())
                        }
                    }
                })
            }
        } else if self.errors.contains_key(&key) {
            if action(ui, "Retry", Icon::Repeat, false) {
                self.reload(key)
            }
        } else {
            spinner(ui, ui.available().center(), 1.)
        }
    }
}
impl Desk {
    pub fn devices(&mut self, ui: &mut Ui) {
        let a = row(ui, 54.);
        surface(ui, a, 16., 0.);
        ui.painter().icon(
            vec2(a.left() + 25., a.center().y),
            23.,
            Icon::Devices,
            ACCENT,
        );
        text(
            ui,
            sub(a, 47., 0., a.width() - 96., 54.),
            "This computer",
            16.,
            Weight::Bold,
            WHITE,
        );
        if icon(
            ui,
            "refresh-outputs",
            sub(a, a.width() - 45., 8., 38., 38.),
            Icon::Repeat,
            "Refresh outputs",
            false,
        ) {
            self.v.outputs = None;
            self.jobs.outputs()
        }
        let Some(devices) = &self.v.outputs else {
            spinner(ui, ui.available().center(), 1.);
            return;
        };
        if self
            .extra
            .output
            .as_ref()
            .is_some_and(|id| !devices.iter().any(|(d, _)| d == id))
        {
            para(ui, "Output unavailable. Choose a connected device.")
        }
        let mut change = None;
        ScrollArea::new()
            .id("outputs")
            .fade(6., 20.)
            .show(ui, |ui| {
                for (id, name) in std::iter::once((None, "System default"))
                    .chain(devices.iter().map(|(d, name)| (Some(d), name.as_str())))
                {
                    let b = row(ui, 54.);
                    let on = self.extra.output.as_ref() == id;
                    let (r, h) = hit(ui, id, b, name);
                    ui.painter()
                        .fill(b, 14., Color::white(if on { 0.12 } else { 0.07 * h }));
                    text(
                        ui,
                        sub(b, 11., 0., b.width() - 50., 54.),
                        name,
                        14.,
                        Weight::Semibold,
                        if on { ACCENT } else { WHITE },
                    );
                    if on {
                        ui.painter().icon(
                            vec2(b.right() - 21., b.center().y),
                            20.,
                            Icon::Check,
                            ACCENT,
                        )
                    }
                    if r.hovered {
                        tooltip(ui.ctx, r.id, b, name)
                    }
                    if r.clicked() && !on {
                        change = Some(id.cloned());
                    }
                }
            });
        if let Some(output) = change {
            self.extra.switch_eq_output(output);
            self.v.eq = Default::default();
            self.player.equalizer().configure(self.extra.eq_config());
            self.player
                .send(PlayerCommand::SetOutput(self.extra.output.clone()));
            self.save();
        }
    }
    pub fn connect_pane(&mut self, ui: &mut Ui) {
        let snap = self.v.connect.clone();
        if self.extra.no_connect || !snap.enabled {
            let a = row(ui, 156.);
            ui.painter()
                .icon(vec2(a.center().x, a.top() + 38.), 34., Icon::Devices, ACCENT);
            center(
                ui,
                sub(a, 0., 74., a.width(), 28.),
                "Connect is off",
                19.,
                Weight::Semibold,
                WHITE,
            );
            center(
                ui,
                sub(a, 8., 104., a.width() - 16., 22.),
                "Turn it on to control playback from another device.",
                13.,
                Weight::Regular,
                MUTED,
            );
            let b = row(ui, 44.);
            if pill(
                ui,
                "connect-enable",
                Rect::from_center_size(b.center(), vec2(166., 38.)),
                "Turn on Connect",
                Some(Icon::Devices),
                true,
            ) {
                self.extra.no_connect = false;
                self.connect.enable(true);
                self.save();
            }
            return;
        }
        let Some(cluster) = snap.cluster.clone() else {
            let a = row(ui, 170.);
            spinner(ui, a.center(), 1.);
            center(
                ui,
                sub(a, 0., 96., a.width(), 24.),
                if snap.status.is_empty() {
                    "Connecting…"
                } else {
                    &snap.status
                },
                14.,
                Weight::Medium,
                MUTED,
            );
            let b = row(ui, 42.);
            if !snap.connected
                && pill(
                    ui,
                    "connect-retry",
                    Rect::from_center_size(b.center(), vec2(126., 36.)),
                    "Try again",
                    Some(Icon::Repeat),
                    false,
                )
            {
                self.connect.refresh();
            }
            return;
        };
        let connected = snap.connected;
        let local_id = snap.local_id.clone();
        let active = cluster
            .active()
            .cloned()
            .or_else(|| cluster.device(&local_id).cloned())
            .or_else(|| {
                Some(connect::DeviceView {
                    id: local_id.clone(),
                    name: "Moodify".into(),
                    kind: connect::DeviceKind::Computer,
                    is_self: true,
                    can_play: true,
                    ..Default::default()
                })
            });
        let active_id = active.as_ref().map(|d| d.id.as_str()).unwrap_or_default();
        if self
            .v
            .connect_active
            .as_ref()
            .map(|d| d.id.as_str())
            != Some(active_id)
        {
            self.v.connect_prev_active = self.v.connect_active.take();
            if self.v.connect_prev_active.is_some() {
                self.v.connect_switch_at = ui.ctx.time;
            }
            self.v.connect_active = active.clone();
        } else {
            self.v.connect_active = active.clone();
        }
        let swap = phase(ui.ctx.time, self.v.connect_switch_at, 0.36);
        if swap < 1. {
            ui.ctx.request_repaint();
        }
        let prev_active = if swap < 1. {
            self.v.connect_prev_active.clone()
        } else {
            self.v.connect_prev_active = None;
            None
        };
        let body = ui.available();
        let footer_h = 32.;
        let footer_bottom = 6.;
        let content_h = (body.height() - footer_h - footer_bottom).max(120.);
        let mut transfer: Option<(String, String, bool)> = None;
        let mut open_help = false;
        let content_rect = ui.allocate(vec2(body.width(), content_h));
        ui.in_rect("connect-body", content_rect, |ui| {
            ScrollArea::new()
                .id("connect-scroll")
                .height(content_h)
                .fade(6., 18.)
                .show(ui, |ui| {
                    ui.spacing = 8.;
                    if !connected {
                        let b = row(ui, 30.);
                        surface(ui, b, 12., 0.12);
                        spinner(ui, vec2(b.left() + 19., b.center().y), 0.9);
                        text(
                            ui,
                            sub(b, 40., 0., b.width() - 48., 30.),
                            if snap.status.is_empty() {
                                "Reconnecting to Connect…"
                            } else {
                                &snap.status
                            },
                            12.5,
                            Weight::Medium,
                            MUTED,
                        );
                    }
                    if let Some(dev) = &active {
                        let card = row(ui, 78.);
                        surface(ui, card, 20., 0.18);
                        ui.painter().fill(card, 20., ACCENT.fade(0.10));
                        ui.painter().stroke(card, 20., 1., ACCENT.fade(0.36));
                        if let Some(prev) = &prev_active {
                            if swap < 1. {
                                draw_connect_active(ui, card, prev, 1. - swap, -4. * swap);
                            }
                        }
                        draw_connect_active(ui, card, dev, swap, (1. - swap) * 6.);
                    }
                    let others: Vec<connect::DeviceView> = cluster
                        .devices
                        .iter()
                        .filter(|d| active.as_ref().is_none_or(|a| a.id != d.id))
                        .cloned()
                        .collect();
                    if !others.is_empty() {
                        ui.space(4.);
                        let h = row(ui, 24.);
                        text(
                            ui,
                            sub(h, 4., 0., h.width() - 8., 24.),
                            "DEVICES",
                            11.5,
                            Weight::Bold,
                            FAINT,
                        );
                        for dev in others {
                            let b = row(ui, 58.);
                            let pending = self
                                .v
                                .connect_pending
                                .as_ref()
                                .is_some_and(|(id, _)| id == &dev.id);
                            let available =
                                connected && dev.can_play && !dev.is_offline && dev.can_transfer;
                            let anim_id = ui.make_id(("connect-row", &dev.id));
                            let sel = ui
                                .ctx
                                .animate_bool(
                                    anim_id.with("sel"),
                                    pending,
                                    Tuning::new(0.34, 0.88),
                                )
                                .clamp(0., 1.);
                            let spin = ui
                                .ctx
                                .animate_bool(anim_id.with("spin"), pending, Tuning::SMOOTH)
                                .clamp(0., 1.);
                            let (r, h) =
                                hit(ui, ("connect-device", &dev.id), b, &dev.name);
                            let hv = if available { h } else { h * 0.35 };
                            ui.painter().fill(
                                b,
                                15.,
                                Color::white(0.075 * hv).lerp(ACCENT.fade(0.19), sel),
                            );
                            if hv > 0.1 || sel > 0.01 {
                                ui.painter().stroke(
                                    b,
                                    15.,
                                    1.,
                                    Color::white(0.08 * hv).lerp(ACCENT.fade(0.42), sel),
                                );
                            }
                            let base_icon = if dev.is_offline {
                                FAINT
                            } else {
                                MUTED.lerp(WHITE, hv)
                            };
                            ui.painter().icon(
                                vec2(b.left() + 33., b.center().y),
                                28.,
                                device_icon(dev.kind),
                                base_icon.lerp(ACCENT, sel),
                            );
                            text(
                                ui,
                                sub(b, 64., 5., b.width() - 120., 24.),
                                &dev.name,
                                15.5,
                                Weight::Semibold,
                                (if dev.is_offline { MUTED } else { WHITE }).lerp(ACCENT, sel),
                            );
                            text(
                                ui,
                                sub(b, 64., 29., b.width() - 120., 20.),
                                &dev.subtitle(),
                                12.5,
                                Weight::Regular,
                                MUTED.lerp(ACCENT, sel * 0.75),
                            );
                            if spin > 0.01 {
                                spinner(ui, vec2(b.right() - 28., b.center().y), 0.9 * spin);
                            }
                            if spin < 0.99 {
                                let old = ui.opacity;
                                ui.opacity = old * (1. - spin);
                                if dev.is_offline {
                                    center(
                                        ui,
                                        sub(b, b.width() - 86., 0., 74., 58.),
                                        "Offline",
                                        12.,
                                        Weight::Medium,
                                        FAINT,
                                    );
                                } else if available && hv > 0.05 {
                                    ui.painter().icon(
                                        vec2(b.right() - 22., b.center().y),
                                        16.,
                                        Icon::ChevronRight,
                                        MUTED.lerp(WHITE, hv),
                                    );
                                }
                                ui.opacity = old;
                            }
                            if r.clicked() && !pending {
                                if !connected {
                                    ui.ctx.toast(Some(Icon::Warning), "Spotify Connect is offline.");
                                } else if dev.is_offline || !available {
                                    ui.ctx.toast(
                                        Some(Icon::Info),
                                        "This device can't receive playback.",
                                    );
                                } else if cluster.active_device_id.is_empty() {
                                    ui.ctx.toast(
                                        Some(Icon::Info),
                                        "There is no active playback to transfer.",
                                    );
                                } else {
                                    let paused = if cluster.active_device_id == local_id {
                                        self.local.paused || !self.local.is_playing()
                                    } else {
                                        cluster.player.is_paused
                                            || !cluster.player.is_active_playing()
                                    };
                                    transfer = Some((
                                        cluster.active_device_id.clone(),
                                        dev.id.clone(),
                                        paused,
                                    ));
                                }
                            }
                        }
                    }
                });
        });
        let f = rect(
            body.left(),
            body.bottom() - footer_bottom - footer_h,
            body.width(),
            footer_h,
        );
        let (r, h) = hit(ui, "connect-help", f, "Don't see your device?");
        let c = MUTED.lerp(WHITE, h);
        text(
            ui,
            sub(f, 4., 0., f.width() - 34., footer_h),
            "Don't see your device?",
            13.,
            Weight::Medium,
            c,
        );
        ui.painter().icon(
            vec2(f.right() - 13., f.center().y),
            16.,
            Icon::Link,
            c,
        );
        if r.clicked() {
            open_help = true;
        }
        if open_help {
            ui.ctx
                .host_commands
                .push(rust_glass::context::HostCommand::OpenUrl(
                    "https://support.spotify.com/us/article/spotify-connect/".into(),
                ));
        }
        if let Some((from, to, paused)) = transfer {
            self.connect_transfer(ui.ctx, &from, &to, paused);
        }
    }
    pub fn companion(&mut self, ui: &mut Ui) {
        let audio = self.audio.clone();
        let Some(song) = &audio.now_playing else {
            empty(
                ui,
                Icon::Music,
                "Nothing playing",
                "Choose a song to begin.",
            );
            return;
        };
        let canvas_ready = self.movie.available == Some(true) && self.movie.uri == song.uri;
        let video = self.extra.canvas
            && canvas_ready
            && song.uri.starts_with("spotify:track:")
            && !ui.ctx.software_renderer();
        let ar = song
            .artists
            .first()
            .filter(|a| a.uri.starts_with("spotify:artist:"));
        if let Some(ar) = ar {
            self.ensure(&Route::item(&ar.uri))
        }
        ScrollArea::new().id("about").fade(8., 22.).show(ui, |ui| {
            let w = ui.available_width();
            let a = row(ui, w);
            if video && self.movie.ready() {
                let clip = Rect::from_center_size(a.center(), vec2(w * 9. / 16., w));
                surface(ui, a, 24., 0.);
                self.movie.draw(ui, clip, audio.is_playing())
            } else {
                self.cover(ui, a, &song.art, false, Icon::Music)
            }
            if hit(ui, "show", a, "Expand artwork").0.clicked() {
                self.v.expanded = true;
                self.v.stage.reset = true;
                self.v.stage.jump = false;
                self.v.pane = Pane::None;
                self.show_mode(0, ui.ctx.time)
            }
            let c_old = self.v.bar_old.clone();
            let c_sign = self.v.bar_sign;
            let c_ease = if c_old.is_some() && !self.extra.reduce {
                stage::phase(ui.ctx.time, self.v.bar_since, 0.34)
            } else {
                1.
            };
            if c_ease < 1. {
                ui.ctx.request_repaint();
                let clip = ui.clip;
                let base = ui.opacity;
                let title_rect = row(ui, 35.);
                let artist_line = row(ui, 22.);
                let dx_old = -c_sign * 24. * c_ease;
                let dx_new = c_sign * 24. * (1. - c_ease);
                if let Some(old) = &c_old {
                    ui.opacity = base * (1. - c_ease);
                    ui.clip = clip.intersect(title_rect);
                    text(
                        ui,
                        title_rect.translate(vec2(dx_old, 0.)),
                        &old.title,
                        22.,
                        Weight::Bold,
                        WHITE,
                    );
                    ui.clip = clip.intersect(artist_line);
                    text(
                        ui,
                        artist_line.translate(vec2(dx_old, 0.)),
                        &old.artist_names,
                        14.,
                        Weight::Regular,
                        MUTED,
                    );
                }
                ui.opacity = base * c_ease;
                ui.clip = clip.intersect(title_rect);
                text(
                    ui,
                    title_rect.translate(vec2(dx_new, 0.)),
                    &song.title,
                    22.,
                    Weight::Bold,
                    WHITE,
                );
                ui.clip = clip.intersect(artist_line);
                text(
                    ui,
                    artist_line.translate(vec2(dx_new, 0.)),
                    &song.artist_names,
                    14.,
                    Weight::Regular,
                    MUTED,
                );
                ui.opacity = base;
                ui.clip = clip;
            } else {
                heading(ui, &song.title);
                let artist_line = row(ui, 22.);
                let mut targets = Vec::new();
                let hit = artist_links(
                    ui,
                    ui.make_id(("companion-artists", &song.uri)),
                    artist_line,
                    &song.artists,
                    &song.artist_names,
                    14.,
                    Weight::Regular,
                    MUTED,
                    &mut targets,
                );
                for (rect, artist) in targets {
                    self.v.right_targets.push((rect, Menu::artist(artist)));
                }
                if let Some(hit) = hit {
                    if hit.secondary {
                        self.popup(ui.ctx, Menu::artist(hit.artist));
                    } else {
                        self.v.expanded = false;
                        self.open(ui.ctx, &hit.artist.uri);
                        self.v.pane = Pane::None;
                    }
                }
            }
            let b = row(ui, 40.);
            if pill(ui, "text", b, "Lyrics", Some(Icon::Mic), false) {
                self.v.pane = Pane::Lyrics
            }
            if let Some(ar) = ar {
                if let Some(page) = self.pages.get(&Route::item(&ar.uri)).cloned() {
                    if let Page::Artist(p) = page.as_ref() {
                        heading(ui, "About the artist");
                        let b = row(ui, 64.);
                        let pic = sub(b, 0., 0., 60., 60.);
                        self.cover(ui, pic, &p.art, true, Icon::User);
                        if hit(ui, "about-artist-img", pic, "Open artist details")
                            .0
                            .clicked()
                        {
                            self.open_artist_modal(&p.uri, ui.ctx.time);
                        }
                        let name_rect = sub(b, 72., 0., w - 76., 32.);
                        let name_w = ui
                            .ctx
                            .measure(&p.name, 18., Weight::Bold)
                            .x
                            .min(name_rect.width());
                        let link_w = name_w.min(name_rect.width());
                        self.v.right_targets.push((
                            rect(name_rect.left(), name_rect.top(), link_w, name_rect.height()),
                            Menu::artist(ArtistRef {
                                uri: p.uri.clone(),
                                name: p.name.clone(),
                            }),
                        ));
                        let (clicked, secondary) = link_text_ex(
                            ui,
                            "artist",
                            name_rect,
                            &p.name,
                            18.,
                            Weight::Bold,
                            WHITE,
                        );
                        if secondary {
                            self.popup(
                                ui.ctx,
                                Menu::artist(ArtistRef {
                                    uri: p.uri.clone(),
                                    name: p.name.clone(),
                                }),
                            );
                        } else if clicked {
                            self.v.expanded = false;
                            self.open(ui.ctx, &p.uri);
                            self.v.pane = Pane::None
                        }
                        if p.verified && name_w + 24. <= name_rect.width() {
                            verified_badge(
                                ui,
                                vec2(name_rect.left() + name_w + 12., name_rect.center().y),
                                17.,
                            );
                        }
                        text(
                            ui,
                            sub(b, 72., 30., w - 76., 26.),
                            &format!("{} monthly listeners", format_count(p.monthly_listeners)),
                            13.,
                            Weight::Medium,
                            MUTED,
                        );
                        let bio = strip_html(&p.bio);
                        if !bio.is_empty() {
                            let preview = if bio.chars().count() > 170 {
                                ellipsize(&bio, 170)
                            } else {
                                bio
                            };
                            para(ui, &preview);
                        }
                        if action(ui, "Read more", Icon::Info, false) {
                            self.open_artist_modal(&p.uri, ui.ctx.time);
                        }
                        if action(ui, "Artist & credits", Icon::User, false) {
                            self.v.expanded = true;
                            self.show_mode(0, ui.ctx.time);
                            self.v.stage.jump = true;
                            self.v.pane = Pane::None
                        }
                    }
                }
            }
            if let Some(item) = audio.upcoming.first() {
                heading(ui, "Up next");
                let b = row(ui, 55.);
                self.cover(
                    ui,
                    sub(b, 0., 0., 52., 52.),
                    &item.track.art,
                    false,
                    Icon::Music,
                );
                text(
                    ui,
                    sub(b, 64., 0., w - 68., 52.),
                    &item.track.title,
                    16.,
                    Weight::Semibold,
                    WHITE,
                );
                if hit(ui, "next", b, &item.track.title).0.clicked() {
                    self.player.play_upcoming(0)
                }
            }
        })
    }
}
