//! The fullscreen player: the song's video or cover, its title and the controls
//! on the left, karaoke lyrics on the right. Layout, sizes and timings follow
//! the Qt Moodify player.
use super::*;
use playback::active_line;
use rust_glass::{context::Cursor, paint::Feather, text::TextLayout};
use std::rc::Rc;

/// Controls and the mouse pointer hide after this long without movement.
const IDLE: f64 = 2.6;
/// A Canvas lower than this shows too little; the cover stays instead.
const LOWEST_CANVAS: f32 = 240.;
/// Shorter pauses between lines don't count as an instrumental break.
const BREAK_MS: u64 = 3000;

fn out_quint(x: f32) -> f32 {
    1. - (1. - x.clamp(0., 1.)).powi(5)
}

/// A value on its way from one place to another.
#[derive(Clone, Copy, Default)]
struct Glide {
    from: f32,
    to: f32,
    since: f64,
    length: f64,
}
impl Glide {
    fn part(&self, now: f64) -> f32 {
        if self.length <= 0. {
            1.
        } else {
            out_quint(((now - self.since) / self.length) as f32)
        }
    }
    fn at(&self, now: f64) -> f32 {
        self.from + (self.to - self.from) * self.part(now)
    }
    fn moving(&self, now: f64) -> bool {
        now < self.since + self.length
    }
    fn go(&mut self, to: f32, now: f64, length: f64) {
        if self.to != to {
            *self = Self {
                from: self.at(now),
                to,
                since: now,
                length,
            }
        }
    }
    fn set(&mut self, to: f32) {
        *self = Self {
            from: to,
            to,
            ..Default::default()
        }
    }
}

/// A line that has words. Lines without any only end the one before them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Row {
    line: usize,
    start: u64,
    /// When the singing ends, if the lyrics say so.
    end: Option<u64>,
}

fn sung(words: &str) -> bool {
    words.chars().any(|c| !c.is_whitespace() && c != '♪')
}

fn rows(l: &lyrics::Lyrics) -> Vec<Row> {
    let mut out: Vec<Row> = Vec::with_capacity(l.lines.len());
    for (line, x) in l.lines.iter().enumerate() {
        if sung(&x.words) {
            out.push(Row {
                line,
                start: x.start_ms,
                end: x.end_ms.filter(|ms| *ms > x.start_ms),
            });
        } else if let Some(last) = out.last_mut() {
            if x.start_ms > last.start {
                last.end = Some(last.end.unwrap_or(x.start_ms).min(x.start_ms));
            }
        }
    }
    out
}

/// When the next line starts, or the song ends.
fn next_start(rows: &[Row], n: usize, duration: u64) -> u64 {
    rows.get(n + 1).map_or(duration, |r| r.start)
}

/// When the singing of a line ends. Without an end or word times it is
/// estimated from the text, but never before two thirds of the pause.
fn vocal_end(l: &lyrics::Lyrics, rows: &[Row], n: usize, duration: u64) -> u64 {
    let row = rows[n];
    if let Some(end) = row.end {
        return end;
    }
    let line = &l.lines[row.line];
    let next = next_start(rows, n, duration).max(row.start);
    let chars = line.words.chars().count() as u64;
    if let Some(last) = line.syllables.last() {
        let rest = line.words[last.start..].chars().count() as u64;
        let end = last.end_ms.unwrap_or(last.start_ms + (rest * 120).max(300));
        return end.clamp(row.start, next);
    }
    let gap = next - row.start;
    row.start + gap.min((gap * 2 / 3).max(400 + chars * 120))
}

/// The instrumental break at this moment, by the row it follows (`Some(None)`
/// is the intro).
fn gap_after(
    l: &lyrics::Lyrics,
    rows: &[Row],
    active: Option<usize>,
    now: u64,
    duration: u64,
) -> Option<Option<usize>> {
    let Some(n) = active else {
        return (rows.first()?.start >= BREAK_MS).then_some(None);
    };
    let next = next_start(rows, n, duration);
    let end = vocal_end(l, rows, n, duration);
    (now >= end && next.saturating_sub(end) >= BREAK_MS).then_some(Some(n))
}

/// How many characters of the line have been sung.
fn sung_chars(l: &lyrics::Lyrics, rows: &[Row], n: usize, now: u64, duration: u64) -> f32 {
    let row = rows[n];
    let line = &l.lines[row.line];
    let total = line.words.chars().count() as f32;
    let end = vocal_end(l, rows, n, duration);
    let part = |from: u64, to: u64| {
        if to > from {
            (now.saturating_sub(from) as f32 / (to - from) as f32).min(1.)
        } else {
            1.
        }
    };
    let cues = &line.syllables;
    if cues.is_empty() {
        return total * part(row.start, end);
    }
    let Some(k) = cues.partition_point(|c| c.start_ms <= now).checked_sub(1) else {
        return 0.;
    };
    let chars = |byte: usize| line.words[..byte].chars().count() as f32;
    let from = chars(cues[k].start);
    let (to, until) = cues
        .get(k + 1)
        .map_or((total, end), |c| (chars(c.start), c.start_ms));
    from + (to - from) * part(cues[k].start_ms, cues[k].end_ms.unwrap_or(until).min(until))
}

/// Strength of a line by its distance from the active one.
fn depth(distance: Option<usize>) -> f32 {
    match distance {
        None => 150.,
        Some(0) => 255.,
        Some(1) => 148.,
        Some(2) => 89.,
        Some(3) => 56.,
        Some(_) => 36.,
    }
}

/// The part of a line that is lit: its finished rows and the row the edge is in.
fn lit(layout: &TextLayout, words: &str, chars: f32, rtl: bool) -> (Rect, Rect) {
    let byte = |n: usize| words.char_indices().nth(n).map_or(words.len(), |c| c.0);
    let n = chars.floor().max(0.) as usize;
    let (x0, top, height) = layout.caret(byte(n));
    let (x1, top1, _) = layout.caret(byte(n + 1));
    let x = if top1 == top {
        x0 + (x1 - x0) * chars.fract()
    } else {
        x0
    };
    let wide = layout.size.x + 80.;
    let above = rect(-40., -height, wide, top + height);
    // The last row keeps room for letters that reach below the line.
    let below = if top + height >= layout.size.y - 1. {
        height
    } else {
        0.
    };
    let edge = if rtl {
        rect(x, top, wide - 40. - x, height + below)
    } else {
        rect(-40., top, 40. + x, height + below)
    };
    (above, edge)
}

/// CSS `ease`, close enough for the loader's blocks.
fn ease(x: f32) -> f32 {
    let (mut lo, mut hi, mut t) = (0f32, 1f32, x);
    for _ in 0..12 {
        t = (lo + hi) * 0.5;
        let u = 1. - t;
        if 0.75 * u * u * t + 0.75 * u * t * t + t * t * t < x {
            lo = t
        } else {
            hi = t
        }
    }
    let u = 1. - t;
    0.3 * u * u * t + 3. * u * t * t + t * t * t
}

/// Four blocks dropping in a wave while nobody sings.
fn wave(ui: &mut Ui, mid: Vec2, alpha: f32) {
    let cycle = (ui.ctx.time / 2.).fract() as f32;
    let left = mid.x - 39.;
    for i in 0..4 {
        let phase = (cycle + i as f32 * 0.1).fract();
        let t = if phase < 0.5 {
            ease(phase * 2.)
        } else {
            1. - ease((phase - 0.5) * 2.)
        };
        ui.painter().fill(
            rect(left + i as f32 * 22., mid.y - 21. + 30. * t, 12., 12.),
            3.,
            Color::white(alpha * (1. - 0.8 * t)),
        );
    }
    ui.ctx.request_repaint_after(Duration::from_millis(16));
}

#[derive(Default)]
pub struct Cinema {
    /// The window is large enough for the song's video.
    pub canvas_fits: bool,
    art: ImageSet,
    art_old: Option<ImageSet>,
    art_since: f64,
    color: u32,
    vignette: Option<ImageId>,
    pointer: Option<Vec2>,
    /// The last time the mouse or a key was used.
    pub poked: f64,
    chrome: Glide,
    pub minimize: bool,
    pub awake: bool,
    /// Where the arrow keys last went, in which song and when.
    pub aim: Option<(String, u64, f64)>,
    /// The last reported position and when it arrived.
    clock: (u64, f64),
    lines: Lines,
}
impl Cinema {
    /// Called while the view is closed, so that it opens fresh.
    pub fn rest(&mut self) {
        self.poked = 0.;
        self.lines.ready = false;
    }
    /// The position between two reports of the player, for a steady fill.
    fn position(&mut self, reported: u64, playing: bool, now: f64) -> u64 {
        if self.clock.0 != reported {
            self.clock = (reported, now)
        }
        if !playing {
            return reported;
        }
        reported + ((now - self.clock.1) * 1000.).clamp(0., 250.) as u64
    }
}

#[derive(Default)]
struct Lines {
    song: String,
    ready: bool,
    size: u32,
    active: Option<usize>,
    before: Option<usize>,
    turn: Glide,
    scroll: Glide,
    /// The mouse wheel was used; follow the song again after this.
    manual: f64,
    first: Option<usize>,
    entrance: Glide,
    gap: Option<Option<usize>>,
    gap_open: Glide,
}

impl Desk {
    /// The fullscreen player replaces everything else while it is up.
    pub fn in_cinema(&self) -> bool {
        self.v.fullscreen && self.audio.now_playing.is_some()
    }

    pub fn cinema_keys(&mut self, ctx: &mut Context) {
        let back = ctx.input.take_key(Key::Left);
        let ahead = ctx.input.take_key(Key::Right);
        if back != ahead {
            let song = self.audio.now_playing.as_ref().map_or("", |t| &t.uri);
            // The player reports a seek late, above all while a song loads.
            // Quick presses add up from the last target instead.
            let pos = match &self.v.cinema.aim {
                Some((uri, ms, at))
                    if uri == song && (self.audio.audio_loading || ctx.time - at < 0.6) =>
                {
                    *ms
                }
                _ => self.audio.position_ms,
            };
            let end = self.audio.duration_ms.saturating_sub(500).max(pos);
            let to = if back {
                pos.saturating_sub(5000)
            } else {
                (pos + 5000).min(end)
            };
            self.v.cinema.aim = Some((song.to_owned(), to, ctx.time));
            self.seek_active(to)
        }
        if ctx.input.take_key(Key::Up) {
            self.set_volume_active((self.audio.volume + 0.05).min(1.))
        }
        if ctx.input.take_key(Key::Down) {
            self.set_volume_active((self.audio.volume - 0.05).max(0.))
        }
    }

    pub fn cinema(&mut self, ctx: &mut Context, glow: ImageId, show: f32) {
        let Some(song) = self.audio.now_playing.clone() else {
            return;
        };
        let now = ctx.time;
        let area = ctx.screen;
        let still = self.extra.reduce;
        let color = song.color.or_else(|| self.art.color(&song.art));
        let c = &mut self.v.cinema;
        if let Some(color) = color {
            c.color = color
        }
        if c.art.sources.first().map(|s| &s.url) != song.art.sources.first().map(|s| &s.url) {
            c.art_old = Some(std::mem::replace(&mut c.art, song.art.clone()));
            c.art_since = now;
        }
        // Any use of the mouse or keyboard brings the controls back.
        let used = ctx.input.pointer != c.pointer
            || ctx.input.down
            || ctx.input.secondary_clicked
            || !ctx.input.keys.is_empty()
            || c.poked == 0.;
        c.pointer = ctx.input.pointer;
        if used || self.v.seek.is_some() {
            c.poked = now
        }
        let awake = now - c.poked < IDLE;
        c.chrome
            .go(if awake { 1. } else { 0. }, now, if still { 0. } else { 0.32 });
        let chrome = c.chrome.at(now);
        if c.chrome.moving(now) {
            ctx.request_repaint()
        }
        if awake {
            ctx.request_repaint_after(Duration::from_secs_f64(IDLE - (now - c.poked) + 0.01))
        }

        let id = Id::new("cinema");
        let layer = ctx.layer(id, Order::Window);
        let mut ui = Ui::new(ctx, layer, id, area);
        let ui = &mut ui;
        ui.opacity = show;
        ui.interact(id.with("shield"), area, Sense::Hover);
        self.backdrop(ui, area, glow);

        let inner = Rect {
            min: area.min + vec2(36., 14.),
            max: area.max - vec2(36., 26.),
        };
        ui.opacity = show * chrome;
        self.cinema_top(ui, sub(inner, 0., 0., inner.width(), 32.), awake);
        let body = Rect {
            min: inner.min + vec2(0., 32.),
            max: inner.max,
        };
        let half = ((body.width() - 24.) * 0.5).max(100.);
        self.cinema_music(ui, sub(body, 0., 0., half, body.height()), &song, show, chrome, awake);
        ui.opacity = show;
        self.cinema_lyrics(ui, sub(body, half + 24., 0., half, body.height()), &song);
        if !awake {
            ui.ctx.cursor = Cursor::Hidden
        }
    }

    /// Blurred artwork, moving as fast as the song, under a shade of its own
    /// color, with slow glows.
    fn backdrop(&mut self, ui: &mut Ui, area: Rect, glow: ImageId) {
        let now = ui.ctx.time;
        let still = self.extra.reduce;
        let (hue, sat, value) = Color::hex(self.v.cinema.color).to_hsv();
        let gray = sat < 0.04;
        let sat = if gray { sat } else { sat.max(0.32) };
        let seed = Color::from_hsv(hue, sat, value.clamp(0.15, 0.58));
        ui.painter().fill(area, 0., seed.lerp(Color::black(1.), 0.56));

        // The app keeps blurred covers for its wallpaper already.
        let image = self.art.blurred(&self.v.cinema.art, ui.ctx.frame);
        let c = &mut self.v.cinema;
        if image.is_none() && c.art_old.is_some() {
            // Keep the previous picture until the new one has loaded.
            c.art_since = now
        }
        let t = if still {
            1.
        } else {
            out_quint((now - c.art_since) as f32)
        };
        if t >= 1. {
            c.art_old = None
        }
        let old = c.art_old.clone();
        let old = old.and_then(|a| self.art.blurred(&a, ui.ctx.frame));
        let uv = rect(0., 0., 1., 1.);
        // Those covers are brightened for the wallpaper; undo that here.
        let tint = |a: f32| Color::gray(0.84).alpha(a);
        let grow = |k: f32| {
            let side = area.width().max(area.height());
            Rect::from_center_size(area.center(), vec2(side, side) * k)
        };
        let turns = (!still && !ui.ctx.software_renderer()).then(|| self.v.drift.turns());
        if let (Some(turns), Some(old)) = (turns, old) {
            ui.painter().drift(area, old, turns, tint(1.));
        } else if let Some(old) = old {
            ui.painter().image(grow(1.1), 0., old, uv, tint(1.));
        }
        if let (Some(turns), Some(new)) = (turns, image) {
            ui.painter().drift(area, new, turns, tint(t));
        } else if let Some(new) = image {
            let fresh = old.is_none() && t < 1.;
            let k = if fresh { 1.1 } else { 1.06 + 0.04 * t };
            ui.painter().image(grow(k), 0., new, uv, tint(t));
        }
        if t < 1. {
            ui.ctx.request_repaint()
        }

        // Shade: stops at 0, .2, .5, .8 and 1.
        let dark = Color::black(1.);
        let (c1, c2) = (seed.lerp(dark, 0.30), seed.lerp(dark, 0.60));
        let stops = [
            (0., seed.alpha(0.55)),
            (0.2, seed.lerp(c1, 0.3).alpha(0.48)),
            (0.5, c1.alpha(0.42)),
            (0.8, c1.lerp(c2, 0.6).alpha(0.38)),
            (1., c2.alpha(0.35)),
        ];
        let h = area.height();
        for w in stops.windows(2) {
            let (a, b) = ((w[0].0 * h).round(), (w[1].0 * h).round());
            ui.painter()
                .gradient(rect(area.left(), area.top() + a, area.width(), b - a), 0., w[0].1, w[1].1, vec2(0., 1.));
        }
        ui.painter().fill(area, 0., Color::black(0.05));

        // Three glows drifting on slow paths that never quite repeat, in step
        // with the cover. Between two steps only the lyrics and the time bar
        // are drawn again.
        let time = if still { 0. } else { self.v.drift.time() as f32 };
        let lift = |hue: f32, s: f32, v: f32| {
            Color::from_hsv(hue, if gray { sat } else { s }, v)
        };
        let (c1, c2) = (
            lift(hue, sat.clamp(0.4, 0.8), 0.74),
            lift(hue + 0.07, sat.clamp(0.4, 0.8), 0.52),
        );
        let far = area.width().max(h);
        for (color, alpha, x, y, r) in [
            (c2, 0.45, 0.30 + 0.28 * (time * 0.11).sin(), 0.32 + 0.22 * (time * 0.09).cos(), 0.55),
            (c1, 0.41, 0.72 + 0.24 * (time * 0.07 + 2.1).sin(), 0.68 + 0.20 * (time * 0.13 + 1.3).cos(), 0.48),
            (c1.lerp(WHITE, 0.25), 0.27, 0.55 + 0.30 * (time * 0.05 + 4.).sin(), 0.18 + 0.20 * (time * 0.08 + 0.7).cos(), 0.38),
        ] {
            let mid = area.min + vec2(area.width() * x, h * y);
            ui.painter().image(
                Rect::from_center_size(mid, Vec2::splat(far * r * 2.)),
                0.,
                glow,
                uv,
                color.alpha(alpha),
            );
        }
        let c = &mut self.v.cinema;
        let vignette = *c.vignette.get_or_insert_with(|| {
            let mut pixels = Vec::with_capacity(128 * 128 * 4);
            for i in 0..128 * 128 {
                let x = (i % 128) as f32 / 63.5 - 1.;
                let y = (i / 128) as f32 / 63.5 - 1.;
                let r = (x * x + y * y).sqrt();
                let a = ((r - 0.55) / 0.45).clamp(0., 1.) * 100.;
                pixels.extend_from_slice(&[0, 0, 0, a as u8])
            }
            ui.ctx.add_image(128, 128, pixels)
        });
        ui.painter().image(
            Rect::from_center_size(area.center(), Vec2::splat(far * 1.5)),
            0.,
            vignette,
            uv,
            Color::white(1.),
        );
    }

    fn cinema_top(&mut self, ui: &mut Ui, a: Rect, live: bool) {
        if ui.opacity < 0.005 {
            return;
        }
        for (n, (i, label)) in [
            (Icon::Close, "Exit fullscreen view"),
            (Icon::Minus, "Minimize"),
            (Icon::Expand, "Toggle fullscreen  ·  F11"),
        ]
        .into_iter()
        .enumerate()
        {
            let b = sub(a, n as f32 * 36., 0., 32., 32.);
            if tile(ui, label, b, 16., 0., i, 14., WHITE, label) && live {
                match n {
                    0 => {
                        self.v.fullscreen = false;
                        self.v.expanded = false
                    }
                    1 => self.v.cinema.minimize = true,
                    _ => {
                        // The same song view, in a window.
                        self.v.fullscreen = false;
                        self.v.expanded = true;
                        self.v.stage.reset = true;
                        self.v.stage.jump = false;
                        let now = ui.ctx.time;
                        self.show_mode(1, now)
                    }
                }
            }
        }
        center(ui, a, "Moodify", 15., Weight::Semibold, Color::white(0.75));
        // Between the artwork and the song's video, where there is one.
        let on = self.extra.canvas;
        let song = self.audio.now_playing.as_ref().map_or("", |t| &t.uri);
        let offered = self.no_canvas(ui.ctx).is_none()
            && song.starts_with("spotify:track:")
            && self.v.cinema.canvas_fits
            && (!on || self.has_canvas(song));
        if offered {
            let b = sub(a, a.width() - 32., 0., 32., 32.);
            let (i, label) = if on {
                (Icon::Music, "Show artwork")
            } else {
                (Icon::Photo, "Show Canvas")
            };
            if tile(ui, "canvas", b, 16., 0., i, 16., WHITE, label) && live {
                self.extra.canvas = !on;
                self.save()
            }
        }
    }

    fn has_canvas(&self, song: &str) -> bool {
        self.extra.canvas && self.movie.available == Some(true) && self.movie.uri == song
    }

    fn cinema_music(
        &mut self,
        ui: &mut Ui,
        a: Rect,
        song: &Track,
        show: f32,
        chrome: f32,
        live: bool,
    ) {
        let audio = self.audio.clone();
        let screen = ui.ctx.screen;
        let size = match song.title.chars().count() {
            56.. => 30.,
            41.. => 36.,
            27.. => 42.,
            _ => 48f32,
        }
        .min(a.width() * 0.12);
        let title = ui.layout_text(
            &song.title,
            &TextStyle::new(size)
                .weight(Weight::Bold)
                .wrap(a.width())
                .align(TextAlign::Center),
        );
        let rest = 32. + title.size.y + 10. + 28. + 22. + 32. + 12. + 72. + 16. + 34.;
        let side = (screen.width() / 5.)
            .min(screen.height() - 500.)
            .clamp(150., 400.)
            .min((a.height() - rest).max(72.));
        // The song's video is taller than its cover; the rest moves down.
        let tall = (a.height() - rest - 16.)
            .min(screen.height() * 0.62)
            .min(a.width() / film::SHAPE);
        self.v.cinema.canvas_fits = tall >= LOWEST_CANVAS;
        let video = self.v.cinema.canvas_fits
            && !ui.ctx.software_renderer()
            && self.has_canvas(&song.uri)
            && self.movie.ready();
        let film = ui
            .ctx
            .animate_bool(ui.make_id("film"), video, Tuning::new(0.44, 0.94))
            .clamp(0., 1.);
        let height = side + (tall - side).max(0.) * film;
        let mid = a.center().x;
        let mut y = a.top() + ((a.height() - rest - height) * 0.5).max(0.);
        // Without the controls, the song alone is centred from top to bottom.
        let alone = height + 32. + title.size.y + 10. + 28.;
        y += (screen.center().y - alone * 0.5 - y) * (1. - chrome);

        let place = vec2(mid, y + height * 0.5);
        if film < 1. {
            ui.opacity = show * (1. - film);
            let art = Rect::from_center_size(place, Vec2::splat(side * (1. - 0.24 * film)));
            ui.painter().shadow(
                art.translate(vec2(0., 10.)),
                16.,
                48.,
                Color::black(0.59),
            );
            self.cover(ui, art, &song.art, false, Icon::Music);
        }
        if video {
            ui.opacity = show * film;
            let v = Rect::from_center_size(place, vec2(height * film::SHAPE, height));
            ui.painter().shadow(
                v.translate(vec2(0., 10.)),
                30.,
                48.,
                Color::black(0.59),
            );
            self.movie.draw(ui, v, audio.is_playing());
            ui.painter().stroke(v, 30., 1., Color::white(0.2));
        }
        ui.opacity = show;
        y += height + 32.;
        ui.painter()
            .text(vec2(mid - title.size.x * 0.5, y), &title, WHITE);
        y += title.size.y + 10.;
        center(
            ui,
            rect(a.left(), y, a.width(), 28.),
            &song.artist_names,
            21.,
            Weight::Semibold,
            Color::white(0.80),
        );
        y += 28. + 22.;

        ui.opacity = show * chrome;
        if ui.opacity < 0.005 {
            return;
        }
        let w = a.width().min(652.);
        let row = rect(mid - w * 0.5, y, w, 32.);
        y += 32. + 12.;
        let play = rect(mid - 36., y, 72., 72.);
        let line = y + 36.;
        y += 72. + 16.;
        let w = a.width().min(296.);
        let volume = rect(mid - w * 0.5, y, w, 34.);
        self.progress(ui, row);
        self.volume(ui, volume);

        // The corners tighten while a song plays.
        let on = audio.is_playing();
        let corner = 36. - 10. * ui.ctx.animate_bool(ui.make_id("corner"), on, Tuning::SNAP);
        let busy = audio.audio_loading || self.v.pending_play.is_some();
        let (r, _) = hit(ui, "play", play, if on { "Pause" } else { "Play" });
        let d = press(ui, &r);
        ui.painter().fill(play, corner, Color::white(1. - 0.22 * d));
        if busy {
            let tick = (ui.ctx.time * 5.) as f32;
            ui.painter().arc(play.center(), 14., 3.5, tick, 4.2, INK, INK.fade(0.2));
            ui.ctx.request_repaint_after(Duration::from_millis(16));
        } else {
            let i = if on { Icon::Pause } else { Icon::Play };
            ui.painter().icon(play.center(), 34., i, Color::black(1.));
        }
        if r.clicked() && live {
            self.toggle()
        }
        let small = Color::white(0.6);
        let repeat = audio.repeat != RepeatMode::Off;
        for (dx, extent, radius, alpha, i, z, color, label) in [
            (-144., 44., 16., if audio.shuffle { 51. } else { 20. }, Icon::Shuffle, 20., if audio.shuffle { WHITE } else { small }, "Shuffle"),
            (-86., 52., 18., 38., Icon::Backward, 26., WHITE, "Previous"),
            (86., 52., 18., 38., Icon::Forward, 26., WHITE, "Next"),
            (
                144.,
                44.,
                16.,
                if repeat { 51. } else { 20. },
                if audio.repeat == RepeatMode::Track {
                    Icon::RepeatOne
                } else {
                    Icon::Repeat
                },
                20.,
                if repeat { WHITE } else { small },
                "Repeat",
            ),
        ] {
            let b = Rect::from_center_size(vec2(mid + dx * (a.width() / 332.).min(1.), line), Vec2::splat(extent));
            if tile(ui, label, b, radius, alpha, i, z, color, label) && live {
                match label {
                    "Shuffle" => self.toggle_shuffle_active(),
                    "Previous" => self.skip(-1),
                    "Next" => self.skip(1),
                    _ => self.cycle_repeat_active(),
                }
            }
        }
    }

    fn cinema_lyrics(&mut self, ui: &mut Ui, a: Rect, song: &Track) {
        let key = Route::lyrics(song);
        let station = song.uri.starts_with("moodify:radio:");
        if !station {
            self.ensure(&key)
        }
        let page = self.pages.get(&key).cloned();
        let l = match page.as_deref() {
            Some(Page::Lyrics(l)) if l.lines.iter().any(|x| sung(&x.words)) => l,
            Some(Page::Lyrics(_)) => {
                center(ui, a, "Instrumental", 28., Weight::Bold, Color::white(0.6));
                return;
            }
            _ if self.loading.contains_key(&key) => {
                wave(ui, a.center(), 1.);
                return;
            }
            _ => {
                let text = if station {
                    "Live radio has no lyrics"
                } else {
                    "No lyrics for this song"
                };
                center(ui, a, text, 28., Weight::Bold, Color::white(0.6));
                return;
            }
        };
        let now = ui.ctx.time;
        let still = self.extra.reduce;
        let synced = l.sync_type != "UNSYNCED";
        let duration = song.duration_ms.max(self.audio.duration_ms);
        let pos = self
            .v
            .cinema
            .position(self.audio.position_ms, self.audio.is_playing(), now)
            .saturating_add_signed(self.extra.offset as i64);
        let rows = rows(l);
        let active = active_line(l, pos)
            .and_then(|n| rows.partition_point(|r| r.line <= n).checked_sub(1));
        let gap = if synced {
            gap_after(l, &rows, active, pos, duration)
        } else {
            None
        };

        let size = (a.width() / 16.).clamp(32., 62.) * [0.85, 1., 1.16][self.extra.lyric_size.min(2)];
        let width = a.width().min(820.);
        let left = a.left() + (a.width() - width) / 9.;
        let mid = left + width * 0.5;
        // The active line grows by 5% and must still fit.
        let style = TextStyle::new(size)
            .weight(Weight::Bold)
            .wrap(width / 1.05 - 4.)
            .align(TextAlign::Center);
        let spacing = (size * 0.5).floor();
        let pad = (size * 0.42).max(18.);
        let layouts: Vec<Rc<TextLayout>> = rows
            .iter()
            .map(|r| ui.layout_text(l.lines[r.line].words.trim(), &style))
            .collect();

        let s = &mut self.v.cinema.lines;
        let metric = size.to_bits() ^ width.to_bits();
        let fresh = !s.ready || s.song != song.uri;
        let jump = fresh || s.size != metric;
        if fresh {
            *s = Lines {
                song: song.uri.clone(),
                ready: true,
                active,
                ..Default::default()
            };
            s.turn.set(1.);
            s.entrance = Glide {
                from: 0.,
                to: 1.,
                since: now,
                length: if still { 0. } else { 0.76 },
            };
        }
        s.size = metric;
        let turned = s.active != active;
        if turned {
            s.before = std::mem::replace(&mut s.active, active);
            s.turn = Glide {
                from: 0.,
                to: 1.,
                since: now,
                length: if still { 0. } else { 0.4 },
            };
        }
        let gap_moved = gap != s.gap && gap.is_some();
        if gap_moved {
            // A new break opens at its own place.
            s.gap = gap;
            s.gap_open.set(0.);
        }
        s.gap_open
            .go(if gap.is_some() { 1. } else { 0. }, now, if still { 0. } else { 0.32 });
        let open = s.gap_open.at(now);
        if gap.is_none() && open <= 0. {
            s.gap = None
        }

        // Where everything sits, now and once the loader has opened or closed.
        let loader = 42. + spacing;
        let place = |open: f32, gap: Option<Option<usize>>| {
            let mut y = 40.;
            let mut wave = 0.;
            if gap == Some(None) {
                wave = y + 21.;
                y += loader * open;
            }
            let mut tops = Vec::with_capacity(rows.len());
            for (i, t) in layouts.iter().enumerate() {
                tops.push(y);
                y += t.size.y + pad + spacing;
                if gap == Some(Some(i)) {
                    wave = y + 21.;
                    y += loader * open;
                }
            }
            (tops, wave, y - spacing + 120.)
        };
        let (tops, wave_y, total) = place(open, s.gap);
        let (goal_tops, goal_wave, goal_total) = place(if gap.is_some() { 1. } else { 0. }, gap);
        let bottom = (goal_total - a.height()).max(0.);
        let centered = |y: f32| (y - a.height() * 0.5).clamp(0., bottom);

        let over = ui.ctx.input.pointer.is_some_and(|p| a.contains(p));
        if ui.ctx.input.scroll.y != 0. && over {
            s.manual = now + 3.;
            let y = s.scroll.at(now) - ui.ctx.input.scroll.y;
            s.scroll.set(y.clamp(0., bottom));
            ui.ctx.input.scroll = vec2(0., 0.);
        }
        let resumed = s.manual > 0. && now >= s.manual;
        if s.manual > now {
            ui.ctx
                .request_repaint_after(Duration::from_secs_f64(s.manual - now + 0.01))
        } else {
            let goal = if !synced {
                let part = pos as f32 / duration.max(1) as f32;
                let y = bottom * part.clamp(0., 1.);
                ((y - s.scroll.to).abs() > 24. || jump).then_some(y)
            } else if gap.is_some() {
                Some(centered(goal_wave))
            } else if let Some(n) = active {
                Some(centered(goal_tops[n] + (layouts[n].size.y + pad) * 0.5))
            } else {
                Some(0.)
            };
            if let Some(y) = goal {
                if jump || still {
                    s.scroll.set(y)
                } else if (s.scroll.to - y).abs() > 0.5 || resumed {
                    // Longer trips take longer; a single step settles quickly.
                    let trip = (y - s.scroll.at(now)).abs();
                    s.scroll.go(y, now, (trip as f64 * 0.0016).clamp(0.24, 0.62));
                }
            }
            s.manual = 0.
        }
        let scroll = s.scroll.at(now).clamp(0., (total - a.height()).max(bottom).max(0.));
        let turn = s.turn.at(now);
        let entered = s.entrance.at(now);
        let (before, gap_shown) = (s.before, s.gap);
        let first = *s.first.get_or_insert_with(|| {
            tops.iter()
                .zip(&layouts)
                .position(|(y, t)| y + t.size.y + pad > scroll)
                .unwrap_or(0)
        });
        if s.turn.moving(now)
            || s.scroll.moving(now)
            || s.entrance.moving(now)
            || s.gap_open.moving(now)
        {
            ui.ctx.request_repaint()
        }

        let (clip, mask, opacity) = (ui.clip, ui.mask, ui.opacity);
        ui.clip = clip.intersect(a);
        let feather = Feather {
            top: 36.,
            bottom: 36.,
            ..Default::default()
        };
        let bounds = ui.clip;
        ui.mask = ui.painter().add_mask(bounds, 0., false, feather);
        let mut seek = None;
        for (i, row) in rows.iter().enumerate() {
            let layout = &layouts[i];
            let box_h = layout.size.y + pad;
            let r = rect(left, a.top() + tops[i] - scroll, width, box_h);
            if !a.intersects(&r) {
                continue;
            }
            let words = l.lines[row.line].words.trim();
            let mut hover = 0.;
            if synced {
                let (response, h) = hit(ui, ("line", i), r, words);
                hover = h;
                if response.clicked() {
                    seek = Some(row.start)
                }
            }
            let near = |n: Option<usize>| depth(n.map(|n| i.abs_diff(n)));
            let on = synced && active == Some(i);
            let alpha = if synced {
                let (from, to) = (near(before), near(active));
                from + (to - from) * turn
            } else {
                160.
            } / 255.;
            let grown = if on {
                turn
            } else if synced && before == Some(i) {
                1. - turn
            } else {
                0.
            };
            let enter = (entered * 1.7 - i.saturating_sub(first) as f32 * 0.02).clamp(0., 1.);
            ui.opacity = opacity * (0.10 + 0.90 * enter);
            let origin = r.center() + vec2(0., (1. - enter) * 14.);
            let at = vec2(mid, origin.y) - layout.size * 0.5;
            let origin = vec2(mid, origin.y);
            let scale = if still { 1. } else { 1. + 0.05 * grown };
            let color = Color::white(alpha + (1. - alpha) * hover);
            if on && !self.extra.no_sweep {
                ui.painter()
                    .text_scaled(at, layout, color.fade(0.45), scale, origin);
                // The syllable offsets count from the untrimmed line.
                let raw = &l.lines[row.line].words;
                let lead = raw.chars().take_while(|c| c.is_whitespace()).count() as f32;
                let chars = (sung_chars(l, &rows, i, pos, duration) - lead).max(0.);
                let (above, edge) = lit(layout, words, chars, l.is_rtl);
                let base = ui.clip;
                for part in [above, edge] {
                    let part = part.translate(at);
                    let part = Rect {
                        min: origin + (part.min - origin) * scale,
                        max: origin + (part.max - origin) * scale,
                    };
                    if part.width() <= 0. || part.height() <= 0. {
                        continue;
                    }
                    ui.clip = base.intersect(part);
                    ui.painter().text_scaled(at, layout, color, scale, origin);
                }
                ui.clip = base;
                if self.audio.is_playing() {
                    ui.ctx.request_repaint_after(Duration::from_millis(if self.extra.eco {
                        33
                    } else {
                        16
                    }))
                }
            } else {
                // Lines next to the active one look slightly out of focus.
                let soft = match active.map(|n| i.abs_diff(n)) {
                    Some(1) if synced => 1.,
                    Some(2) if synced => 1.8,
                    Some(3) if synced => 2.6,
                    _ => 0.,
                } * (1. - hover);
                if soft > 0.2 {
                    for step in 0..8 {
                        let turn = step as f32 * std::f32::consts::FRAC_PI_4;
                        let d = vec2(turn.cos(), turn.sin()) * soft;
                        ui.painter()
                            .text_scaled(at + d, layout, color.fade(0.13), scale, origin + d);
                    }
                }
                let core = if soft > 0.2 { 1. - soft * 0.12 } else { 1. };
                ui.painter()
                    .text_scaled(at, layout, color.fade(core), scale, origin);
            }
        }
        ui.opacity = opacity;
        if gap_shown.is_some() && open > 0.01 {
            wave(ui, vec2(mid, a.top() + wave_y - scroll), open)
        }
        ui.clip = clip;
        ui.mask = mask;
        // Wake up for the next line or break even with the fill turned off.
        if synced && self.audio.is_playing() {
            ui.ctx.request_repaint_after(Duration::from_millis(60))
        }
        if let Some(ms) = seek {
            self.v.cinema.lines.manual = 0.;
            self.seek_active(ms.saturating_add_signed(-(self.extra.offset as i64)))
        }
    }
}

/// A translucent button with an icon.
#[allow(clippy::too_many_arguments)]
fn tile(
    ui: &mut Ui,
    key: &str,
    a: Rect,
    radius: f32,
    alpha: f32,
    i: Icon,
    size: f32,
    color: Color,
    label: &str,
) -> bool {
    let (r, h) = hit(ui, key, a, label);
    let d = press(ui, &r);
    let mut p = ui.painter();
    p.fill(a, radius, Color::white((alpha + 30. * h + 25. * d) / 255.));
    p.icon(a.center(), size, i, color);
    r.clicked()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn song(text: &str) -> lyrics::Lyrics {
        lyrics::Lyrics::parse_lrc(text, "Test").unwrap()
    }

    #[test]
    fn breaks_follow_the_qt_rules() {
        // Intro of 5 s, a normal pause, then a marked end and a 9 s break.
        let l = song("[00:05.00]One two\n[00:07.00]Three four\n[00:10.00]\n[00:19.00]Five\n[00:21.00]Six");
        let r = rows(&l);
        assert_eq!(r.len(), 4);
        assert_eq!(r[1].end, Some(10_000));
        assert_eq!(gap_after(&l, &r, None, 1000, 30_000), Some(None));
        assert_eq!(gap_after(&l, &r, Some(0), 6900, 30_000), None);
        assert_eq!(gap_after(&l, &r, Some(1), 9900, 30_000), None);
        assert_eq!(gap_after(&l, &r, Some(1), 10_000, 30_000), Some(Some(1)));
        let short = song("[00:02.00]One\n[00:04.00]Two");
        assert_eq!(gap_after(&short, &rows(&short), None, 0, 9000), None);
    }

    #[test]
    fn the_fill_tracks_words_and_estimates_the_rest() {
        let l = song("[00:01.00]<00:01.00>ab <00:02.00>cd<00:03.00>\n[00:10.00]abcd");
        let r = rows(&l);
        assert_eq!(sung_chars(&l, &r, 0, 1500, 20_000), 1.5);
        assert_eq!(sung_chars(&l, &r, 0, 2500, 20_000), 4.);
        assert_eq!(sung_chars(&l, &r, 0, 9000, 20_000), 5.);
        // No word times: two thirds of a 10 s pause.
        assert_eq!(vocal_end(&l, &r, 1, 20_000), 16_666);
        assert_eq!(sung_chars(&l, &r, 1, 10_000, 20_000), 0.);
        assert_eq!(sung_chars(&l, &r, 1, 17_000, 20_000), 4.);
        let quick = song("[00:01.00]a longer line of words\n[00:02.00]b");
        assert_eq!(vocal_end(&quick, &rows(&quick), 0, 9000), 2000);
    }

    #[test]
    fn glides_start_where_they_are() {
        let mut g = Glide::default();
        g.go(100., 1., 0.5);
        assert_eq!(g.at(1.), 0.);
        let half = g.at(1.2);
        assert!(half > 50. && half < 100.);
        g.go(0., 1.2, 0.5);
        assert!((g.at(1.2) - half).abs() < 0.01);
        assert_eq!(g.at(3.), 0.);
        assert!((ease(0.) - 0.).abs() < 0.01 && (ease(1.) - 1.).abs() < 0.01);
        assert!((ease(0.5) - 0.802).abs() < 0.01);
    }
}
