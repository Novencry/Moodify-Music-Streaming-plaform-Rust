use super::*;
use menus::Menu;
const CANVAS_RETRY_DELAYS: [f64; 3] = [1.5, 4., 10.];
fn canvas_retry_delay(failures: u32) -> f64 {
    CANVAS_RETRY_DELAYS[(failures.saturating_sub(1) as usize).min(CANVAS_RETRY_DELAYS.len() - 1)]
}
#[derive(Default)]
pub struct Movie {
    pub uri: String,
    pub available: Option<bool>,
    pub info: Option<canvas::CanvasInfo>,
    pub meta_task: Option<tokio::task::JoinHandle<()>>,
    pub task: Option<tokio::task::JoinHandle<()>>,
    /// The downloaded file, so that opening the panel again needs no network.
    pub clip: Option<Arc<Vec<u8>>>,
    film: Option<film::Film>,
    now: Option<film::Picture>,
    /// When the next picture is to be shown, and how long that is from now.
    due: f64,
    left: f64,
    light: Option<[[f32; 3]; 2]>,
    pub last_visible: f64,
    pub token: u64,
    pub meta_retry_at: f64,
    pub meta_failures: u32,
    pub video_retry_at: f64,
    pub video_failures: u32,
    tex: Option<ImageId>,
}
impl Movie {
    pub fn busy(&self) -> bool {
        self.meta_task.is_some() || self.task.is_some()
    }
    pub fn clear(&mut self, ctx: &mut Context) {
        if let Some(t) = self.meta_task.take() {
            t.abort()
        }
        self.release_video(ctx);
        let token = self.token;
        *self = Self::default();
        self.token = token;
    }
    pub fn release_video(&mut self, ctx: &mut Context) {
        if let Some(t) = self.task.take() {
            t.abort()
        }
        if let Some(id) = self.tex.take() {
            ctx.remove_image(id)
        }
        self.stop_video();
        self.video_retry_at = 0.;
        self.video_failures = 0;
    }
    fn stop_video(&mut self) {
        self.film = None;
        self.now = None;
        self.light = None;
    }
    /// There is a picture to show.
    pub fn ready(&self) -> bool {
        self.now.is_some()
    }
    pub fn next_token(&mut self) -> u64 {
        self.token = self.token.wrapping_add(1).max(1);
        self.token
    }
    pub fn meta_due(&self, now: f64) -> bool {
        now >= self.meta_retry_at
    }
    pub fn video_due(&self, now: f64) -> bool {
        now >= self.video_retry_at
    }
    pub fn meta_loaded(&mut self, info: canvas::CanvasInfo) {
        self.info = Some(info);
        self.available = Some(true);
        self.meta_failures = 0;
        self.meta_retry_at = 0.;
    }
    pub fn meta_missing(&mut self) {
        self.info = None;
        self.available = Some(false);
        self.meta_failures = 0;
        self.meta_retry_at = 0.;
    }
    pub fn meta_failed(&mut self, now: f64) {
        self.info = None;
        self.available = None;
        self.meta_failures = self.meta_failures.saturating_add(1);
        self.meta_retry_at = now + canvas_retry_delay(self.meta_failures);
    }
    pub fn video_loaded(&mut self, now: f64, clip: Arc<Vec<u8>>, mut film: film::Film) {
        self.stop_video();
        self.clip = Some(clip);
        self.available = Some(true);
        self.video_retry_at = 0.;
        if let Some(p) = film.first.take() {
            self.left = p.time;
            self.due = now + p.time;
            self.now = Some(p);
        }
        self.film = Some(film);
    }
    pub fn video_failed(&mut self, now: f64) {
        self.stop_video();
        self.video_failures = self.video_failures.saturating_add(1);
        if self.video_failures >= 3 {
            self.available = Some(false);
            self.video_retry_at = f64::INFINITY;
        } else {
            self.video_retry_at = now + canvas_retry_delay(self.video_failures);
        }
    }
    /// Colors of the left and right half, for the glow around the video.
    pub fn light(&mut self) -> Option<(Color, Color)> {
        let p = self.now.as_ref()?;
        let new = p.layout.light(&p.data);
        // The glow is so faint that smaller steps cannot be seen, and while it
        // stands still only the video itself has to be drawn again.
        let old = self.light.get_or_insert(new);
        if old.iter().flatten().zip(new.iter().flatten()).any(|(a, b)| (a - b).abs() > 3.) {
            *old = new
        }
        let color = |c: [f32; 3]| {
            Color::hex((c[0] as u32) << 16 | (c[1] as u32) << 8 | c[2] as u32)
        };
        Some((color(old[0]), color(old[1])))
    }
    /// Moves on to the picture for this moment. True when it is a new one.
    fn advance(&mut self, now: f64, playing: bool) -> bool {
        if !playing {
            self.due = now + self.left;
            return false;
        }
        let mut new = false;
        while now >= self.due {
            match self.film.as_ref().map(film::Film::next) {
                Some(Ok(Some(p))) => {
                    self.due += p.time;
                    if now - self.due > 0.1 {
                        // Far behind, e.g. a covered window: carry on from here.
                        self.due = now + p.time
                    }
                    self.now = Some(p);
                    new = true
                }
                Some(Ok(None)) => break,
                _ => {
                    self.video_failed(now);
                    return false;
                }
            }
        }
        self.left = (self.due - now).max(0.);
        new
    }
    pub fn draw(&mut self, ui: &mut Ui, a: Rect, playing: bool) {
        let new = self.advance(ui.ctx.time, playing);
        let Some(p) = &self.now else { return };
        if playing {
            ui.ctx
                .request_repaint_after(Duration::from_secs_f64(self.left.max(0.004)))
        }
        let l = p.layout;
        if new || self.tex.is_none() {
            self.tex = ui
                .ctx
                .upload_nv12(self.tex, l.pitch, l.rows, p.data.clone());
        }
        if let Some(id) = self.tex {
            let mut p = ui.painter();
            let mask = p.add_mask(a, 30., false, Default::default());
            p.with_mask(mask, |p| p.video_nv12(a, id, l.crop, l.limited, l.bt601))
        }
    }
}
fn displayed_progress(position_ms: u64, duration_ms: u64, seek: Option<f32>) -> f32 {
    if let Some(seek) = seek {
        return seek.clamp(0., 1.);
    }
    // Match the normal 8 Hz playback tick so a 60 fps lyric sweep does not
    // redraw the distant progress bar and its glass every frame.
    let ms = position_ms / 125 * 125;
    (ms as f32 / duration_ms.max(1) as f32).clamp(0., 1.)
}
pub fn active_line(l: &lyrics::Lyrics, ms: u64) -> Option<usize> {
    if l.sync_type == "UNSYNCED" {
        return None;
    }
    l.lines.partition_point(|x| x.start_ms <= ms).checked_sub(1)
}
impl Desk {
    pub fn progress(&mut self, ui: &mut Ui, a: Rect) {
        let duration = self.audio.duration_ms.max(1);
        let mut pos = displayed_progress(self.audio.position_ms, duration, self.v.seek);
        let pad = if duration >= 3600000 { 62. } else { 46. };
        let b = sub(a, pad, 0., a.width() - 2. * pad, 32.);
        let r = ui.in_rect("seek", b, |ui| {
            ui.add(
                Slider::new(&mut pos, 0.0..=1.0)
                    .tracking()
                    .scale(0.52)
                    .width(b.width())
                    .tint(WHITE)
                    .track_color(Color::white(0.18)),
            )
        });
        if r.held {
            self.v.seek = Some(pos)
        }
        if r.released || r.changed && !r.held {
            self.v.seek = None;
            if duration > 0 {
                self.seek_active((duration as f32 * pos) as u64)
            }
        }
        center(
            ui,
            sub(a, 0., 0., pad, 32.),
            &format_ms((duration as f32 * pos) as u64),
            12.,
            Weight::Medium,
            MUTED,
        );
        center(
            ui,
            sub(a, a.width() - pad, 0., pad, 32.),
            &format_ms(duration),
            12.,
            Weight::Medium,
            MUTED,
        )
    }
    fn remote_volume_locked(&self) -> bool {
        self.remote_target().is_some_and(|id| {
            self.v
                .connect
                .cluster
                .as_ref()
                .and_then(|c| c.active())
                .is_some_and(|d| d.id == id && d.disable_volume)
        })
    }
    pub fn mute(&mut self) {
        if self.remote_volume_locked() {
            return;
        }
        let volume = self.extra.toggle_mute(self.audio.volume);
        self.set_volume_active(volume);
    }
    pub fn volume(&mut self, ui: &mut Ui, a: Rect) {
        let remote = self.remote_target().map(str::to_owned);
        let locked = self.remote_volume_locked();
        let mut v = remote
            .as_deref()
            .and_then(|id| {
                self.v
                    .connect_volume
                    .as_ref()
                    .filter(|rv| rv.target == id)
                    .map(|rv| rv.value)
            })
            .unwrap_or(self.audio.volume);
        let (speaker, label) = if v == 0.0 {
            (Icon::VolumeX, "Unmute  ·  M")
        } else if v < 0.5 {
            (Icon::VolumeLow, "Mute  ·  M")
        } else {
            (Icon::Volume, "Mute  ·  M")
        };
        let mute = ui.add_enabled(!locked, |ui| {
            icon(ui, "mute", sub(a, 0., 0., 34., 34.), speaker, label, false)
        });
        if mute {
            self.mute()
        }
        if a.width() <= 81. {
            return;
        }
        let b = sub(a, 36., 1., a.width() - 36., 32.);
        let changed = ui
            .in_rect("volume", b, |ui| {
                let mut changed = ui
                    .add_enabled(!locked, |ui| {
                        ui.add(
                            Slider::new(&mut v, 0.0..=1.0)
                                .scale(0.59)
                                .width(b.width())
                                .tint(WHITE)
                                .track_color(Color::white(0.18)),
                        )
                    })
                    .changed();
                if !locked {
                    let wheel = ui.scroll_wheel(ui.make_id("volume-wheel"), b, false, true);
                    if wheel.y != 0.0 {
                        let next = (v + wheel.y / 56.0 * 0.05).clamp(0.0, 1.0);
                        if next != v {
                            v = next;
                            changed = true;
                        }
                    }
                }
                changed
            });
        if changed {
            if let Some(target) = remote {
                let now = ui.ctx.time;
                if let Some(rv) = self.v.connect_volume.as_mut() {
                    rv.target = target.clone();
                    rv.value = v;
                    rv.changed_at = now;
                } else {
                    self.v.connect_volume = Some(RemoteVolume {
                        target,
                        value: v,
                        changed_at: now,
                        sent_at: f64::NEG_INFINITY,
                    });
                }
            } else {
                self.player.set_volume(v)
            }
        }
    }
    fn expand_player(&mut self, now: f64) {
        self.v.expanded ^= true;
        if self.v.expanded {
            self.v.stage.reset = true;
            self.v.stage.jump = false;
            if self.v.pane == Pane::Lyrics {
                self.show_mode(1, now)
            }
            self.v.pane = Pane::None;
        } else {
            self.v.fullscreen = false
        }
    }
    pub fn bar(&mut self, ui: &mut Ui, a: Rect) {
        let audio = self.audio.clone();
        let w = a.width();
        let small = w < 930.;
        let x = a.center().x - if small { 13. } else { 0. };
        let width = (w * 0.37).clamp(267., 600.);
        let edge = x - width * 0.5;
        let cover = sub(a, 15., 15., 64., 64.);
        if let Some(t) = &audio.now_playing {
            let old = self.v.bar_old.clone();
            let sign = self.v.bar_sign;
            let ease = if old.is_some() && !self.extra.reduce {
                stage::phase(ui.ctx.time, self.v.bar_since, 0.34)
            } else {
                1.
            };
            let sliding = ease < 1. && old.is_some();
            if sliding {
                ui.ctx.request_repaint();
            }
            if sliding {
                if ease < 0.5 {
                    if let Some(old) = &old {
                        let p = (ease / 0.5).clamp(0., 1.);
                        let ang = p * std::f32::consts::FRAC_PI_2;
                        let c = vec2(
                            cover.center().x - sign * cover.width() * 0.10 * ang.sin(),
                            cover.center().y,
                        );
                        let cb = Rect::from_center_size(
                            c,
                            vec2(
                                cover.width() * ang.cos().max(0.03),
                                cover.height() * (1. - 0.05 * ang.sin()),
                            ),
                        );
                        self.cover_squashed(
                            ui,
                            cb,
                            &old.art,
                            false,
                            Icon::Music,
                            1.,
                            ang.sin() * 0.4,
                        );
                    }
                } else {
                    let q = ((ease - 0.5) / 0.5).clamp(0., 1.);
                    let ang = (1. - q) * std::f32::consts::FRAC_PI_2;
                    let c = vec2(
                        cover.center().x + sign * cover.width() * 0.10 * ang.sin(),
                        cover.center().y,
                    );
                    let cb = Rect::from_center_size(
                        c,
                        vec2(
                            cover.width() * ang.cos().max(0.03),
                            cover.height() * (1. - 0.05 * ang.sin()),
                        ),
                    );
                    self.cover_squashed(ui, cb, &t.art, false, Icon::Music, 1., ang.sin() * 0.32);
                }
            } else if t.narration.is_some() {
                dj::artwork(ui, cover, &audio);
            } else {
                self.cover(ui, cover, &t.art, false, Icon::Music);
            }
            if hit(ui, "full", cover, "Now Playing").0.clicked() {
                self.expand_player(ui.ctx.time)
            }
            let tw = edge - a.left() - if small { 95. } else { 141. };
            let title = sub(a, 92., 17., tw, 28.);
            let ar = sub(a, 92., 45., tw, 26.);
            let mut secondary = false;
            if sliding {
                let clip = ui.clip;
                let base = ui.opacity;
                let dx_old = -sign * 26. * ease;
                let dx_new = sign * 26. * (1. - ease);
                let old_alpha = (1. - ease).clamp(0., 1.);
                let new_alpha = ease.clamp(0., 1.);
                ui.clip = clip.intersect(title);
                if let Some(old) = &old {
                    ui.opacity = base * old_alpha;
                    text(
                        ui,
                        title.translate(vec2(dx_old, 0.)),
                        &old.title,
                        16.,
                        Weight::Semibold,
                        WHITE,
                    );
                }
                ui.opacity = base * new_alpha;
                text(
                    ui,
                    title.translate(vec2(dx_new, 0.)),
                    &t.title,
                    16.,
                    Weight::Semibold,
                    WHITE,
                );
                ui.clip = clip.intersect(ar);
                if let Some(old) = &old {
                    ui.opacity = base * old_alpha;
                    text(
                        ui,
                        ar.translate(vec2(dx_old, 0.)),
                        &old.artist_names,
                        14.,
                        Weight::Regular,
                        MUTED,
                    );
                }
                ui.opacity = base * new_alpha;
                text(
                    ui,
                    ar.translate(vec2(dx_new, 0.)),
                    &t.artist_names,
                    14.,
                    Weight::Regular,
                    MUTED,
                );
                ui.opacity = base;
                ui.clip = clip;
            } else {
                let (r, h) = hit(ui, "title", title, &t.title);
                text(
                    ui,
                    title,
                    &t.title,
                    16.,
                    Weight::Semibold,
                    WHITE.lerp(ACCENT, h),
                );
                if r.clicked() {
                    self.expand_player(ui.ctx.time)
                }
                self.v.right_target(ui.ctx, cover.union(title).union(ar), || {
                    Menu::track(t.clone(), None)
                });
                let mut artist_targets = Vec::new();
                let artist_hit = artist_links(
                    ui,
                    ui.make_id("bar-artists"),
                    ar,
                    &t.artists,
                    &t.artist_names,
                    14.,
                    Weight::Regular,
                    MUTED,
                    &mut artist_targets,
                );
                for (rect, artist) in artist_targets {
                    self.v.right_targets.push((rect, Menu::artist(artist)));
                }
                let mut artist_menu = false;
                if let Some(hit) = artist_hit {
                    if hit.secondary {
                        self.popup(ui.ctx, Menu::artist(hit.artist));
                        artist_menu = true;
                    } else {
                        self.open(ui.ctx, &hit.artist.uri);
                    }
                }
                secondary = self.v.menu.is_none()
                    && !artist_menu
                    && (r.secondary_clicked
                        || ui.ctx.input.secondary_clicked
                            && ui.ctx.input.pointer.is_some_and(|p| {
                                cover.contains(p) || title.contains(p) || ar.contains(p)
                            }));
            }
            if !small
                && t.narration.is_none()
                && !local_files::is_local_uri(&t.uri)
                && icon(
                    ui,
                    "fav",
                    rect(edge - 44., a.top() + 28., 38., 38.),
                    Icon::Heart,
                    "Like",
                    self.saved(&t.uri),
                )
            {
                self.like(ui.ctx, t)
            }
            if secondary && t.narration.is_none() {
                self.popup(ui.ctx, Menu::track(t.clone(), None))
            }
        } else {
            self.cover(ui, cover, &ImageSet::default(), false, Icon::Heart);
            let tw = edge - a.left() - 94.;
            text(
                ui,
                sub(a, 92., 17., tw, 28.),
                "Liked Songs",
                16.,
                Weight::Semibold,
                WHITE,
            );
            text(
                ui,
                sub(a, 92., 45., tw, 26.),
                "Ready to play",
                14.,
                Weight::Regular,
                MUTED,
            );
            if hit(ui, "liked", cover, "Liked Songs").0.clicked() {
                self.go(Route::item(LIKED))
            }
        }
        let y = a.top() + 11.;
        if play(
            ui,
            "play",
            rect(x - 22., y, 44., 44.),
            audio.is_playing(),
            audio.audio_loading || self.v.pending_play.is_some(),
        ) {
            self.toggle()
        }
        for (dx, i, s, on) in [
            (-110., Icon::Shuffle, "Shuffle", audio.shuffle),
            (-57., Icon::Backward, "Previous", false),
            (57., Icon::Forward, "Next", false),
            (
                110.,
                if audio.repeat == RepeatMode::Track {
                    Icon::RepeatOne
                } else {
                    Icon::Repeat
                },
                "Repeat",
                audio.repeat != RepeatMode::Off,
            ),
        ] {
            if audio.context_uri == moodify_spotify::dj::URI
                && matches!(i, Icon::Shuffle | Icon::Repeat | Icon::RepeatOne)
            {
                if dx > 0.
                    && audio
                        .now_playing
                        .as_ref()
                        .is_some_and(|t| t.narration.is_some())
                    && icon(
                        ui,
                        "skip-dj",
                        rect(x + dx - 19., y + 3., 38., 38.),
                        Icon::Music,
                        "Skip speech",
                        false,
                    )
                {
                    self.dj_skip_speech(ui.ctx);
                }
                continue;
            }
            if icon(ui, s, rect(x + dx - 19., y + 3., 38., 38.), i, s, on) {
                match i {
                    Icon::Shuffle => self.toggle_shuffle_active(),
                    Icon::Backward => self.skip(-1),
                    Icon::Forward => self.skip(1),
                    _ => self.cycle_repeat_active(),
                }
            }
        }
        self.progress(ui, rect(edge, a.top() + 55., width, 32.));
        let right = a.right() - 14.;
        let start = x + width * 0.5 + 5.;
        let step = if small { 32. } else { 37. };
        let n = if small { 4. } else { 5. };
        let mut xx = right - step * n;
        let vol = (xx - start - 50.).clamp(34., 193.);
        let start = xx - 6. - vol;
        self.dj_button(rect(start - 43., a.center().y - 19., 38., 38.));
        self.volume(ui, rect(start, a.top() + 30., vol, 34.));
        for (i, s, on) in [
            (
                Icon::TrackDetails,
                "Track details",
                self.v.pane == Pane::Details,
            ),
            (
                Icon::Lyrics,
                "Lyrics",
                self.v.pane == Pane::Lyrics || self.v.expanded && self.v.stage.mode == 1,
            ),
            (Icon::MusicQueue, "Queue", self.v.pane == Pane::Queue),
            (Icon::Connect, "Connect", self.v.pane == Pane::Connect),
            (
                if self.v.expanded {
                    Icon::ArrowsIn
                } else {
                    Icon::ArrowsOut
                },
                "Now Playing",
                self.v.expanded,
            ),
        ] {
            if i == Icon::TrackDetails && small {
                continue;
            }
            let b = rect(xx, a.center().y - step * 0.5, step, step);
            if icon(ui, s, b, i, s, on) {
                match i {
                    Icon::TrackDetails => self.v.pane = if on { Pane::None } else { Pane::Details },
                    Icon::Connect => {
                        self.v.pane = if on {
                            Pane::None
                        } else {
                            self.connect.refresh();
                            Pane::Connect
                        }
                    }
                    Icon::Lyrics if self.v.expanded => {
                        self.show_mode(if self.v.stage.mode == 1 { 0 } else { 1 }, ui.ctx.time)
                    }
                    Icon::Lyrics => self.v.pane = if on { Pane::None } else { Pane::Lyrics },
                    Icon::MusicQueue => self.v.pane = if on { Pane::None } else { Pane::Queue },
                    _ => self.expand_player(ui.ctx.time),
                }
            }
            xx += step;
        }
    }
    pub fn drawer(&mut self, ctx: &mut Context, a: Rect, pane_t: f32) {
        if self.v.pane != Pane::None {
            self.v.last_pane = self.v.pane
        }
        let pane = self.v.last_pane;
        Panel::new("drawer", a)
            .presence(pane_t)
            .order(Order::Window)
            .padding(17.)
            .corner(28.)
            .show(ctx, |ui| {
                ui.clip = a.scale_from_center(0.86 + 0.14 * pane_t, 0.64 + 0.36 * pane_t);
                let b = row(ui, 40.);
                if pane == Pane::Queue {
                    let tabs = sub(b, 0., 1., b.width() - 45., 36.);
                    ui.in_rect("queue-tabs", tabs, |ui| {
                        ui.add(
                            Segmented::new(&mut self.v.history_tab, &["Queue", "Recents"])
                                .width(tabs.width()),
                        )
                    });
                } else if matches!(pane, Pane::Connect | Pane::AudioOutput | Pane::Details) {
                    let title = match pane {
                        Pane::Connect => "Connect",
                        Pane::AudioOutput => "Audio output",
                        _ => "Now Playing",
                    };
                    text(
                        ui,
                        sub(b, 0., 0., b.width() - 45., 40.),
                        title,
                        21.,
                        Weight::Bold,
                        WHITE,
                    );
                } else {
                    text(ui, b, "Lyrics", 23., Weight::Bold, WHITE);
                    if icon(
                        ui,
                        "expand",
                        sub(b, b.width() - 80., 2., 36., 36.),
                        Icon::Expand,
                        "Expand lyrics",
                        false,
                    ) {
                        self.v.pane = Pane::None;
                        self.v.expanded = true;
                        self.show_mode(1, ui.ctx.time)
                    }
                }
                if icon(
                    ui,
                    "close",
                    sub(b, b.width() - 36., 2., 36., 36.),
                    Icon::Close,
                    "Close",
                    false,
                ) {
                    self.v.pane = Pane::None
                }
                let audio = self.audio.clone();
                if pane == Pane::Connect {
                    self.connect_pane(ui);
                    return;
                }
                if pane == Pane::AudioOutput {
                    self.devices(ui);
                    return;
                }
                if pane == Pane::Details {
                    self.companion(ui);
                    return;
                }
                if pane == Pane::Queue {
                    if self.v.history_tab == 1 {
                        self.recent_drawer(ui);
                        return;
                    }
                    if let Some(t) = &audio.now_playing {
                        let b = row(ui, 68.);
                        self.v
                            .right_target(ui.ctx, b, || Menu::track(t.clone(), None));
                        surface(ui, b, 17., 0.3);
                        self.cover(ui, sub(b, 7., 7., 54., 54.), &t.art, false, Icon::Music);
                        text(
                            ui,
                            sub(b, 73., 10., b.width() - 80., 23.),
                            "NOW PLAYING",
                            11.,
                            Weight::Bold,
                            ACCENT,
                        );
                        text(
                            ui,
                            sub(b, 73., 32., b.width() - 80., 25.),
                            &t.title,
                            16.,
                            Weight::Semibold,
                            WHITE,
                        );
                        let current = hit(ui, "current", b, &t.title).0;
                        if current.clicked() {
                            self.v.expanded = true;
                            self.v.pane = Pane::None
                        } else if current.secondary_clicked {
                            self.popup(ui.ctx, Menu::track(t.clone(), None))
                        }
                    }
                    if audio.upcoming.is_empty() {
                        let a = row(ui, 144.);
                        center(ui, a, "Queue is empty", 19., Weight::Semibold, WHITE);
                        center(
                            ui,
                            a.translate(vec2(0., 30.)),
                            "Add a track from its menu.",
                            14.,
                            Weight::Regular,
                            MUTED,
                        );
                        return;
                    }
                    ScrollArea::new().id("songs").fade(6., 24.).show(ui, |ui| {
                        ui.spacing = 3.;
                        let mut prev = None;
                        for (n, item) in audio.upcoming.iter().enumerate() {
                            let kind = match item.source {
                                moodify_playback::UpcomingSource::UserQueue(_) => 1,
                                moodify_playback::UpcomingSource::Autoplay(_) => 2,
                                _ => 0,
                            };
                            if prev != Some(kind) {
                                prev = Some(kind);
                                let b = row(ui, 30.);
                                let label = match kind {
                                    1 => "Next in queue",
                                    2 => "Autoplay",
                                    _ => audio.context_label.as_str(),
                                };
                                text(ui, b, label, 14., Weight::Semibold, ACCENT);
                                if kind == 1
                                    && self.remote_target().is_none()
                                    && pill(
                                        ui,
                                        "clear",
                                        sub(b, b.width() - 75., 0., 75., 30.),
                                        "Clear",
                                        None,
                                        false,
                                    )
                                {
                                    self.player.send(PlayerCommand::ClearQueue)
                                }
                            }
                            let b = row(ui, 58.);
                            if !b.intersects(&ui.clip) {
                                continue;
                            }
                            let t = &item.track;
                            self.v
                                .right_target(ui.ctx, b, || Menu::track(t.clone(), None));
                            let (r, h) = hit(ui, n, b, &t.title);
                            ui.painter().fill(b, 14., Color::white(h * 0.09));
                            self.cover(ui, sub(b, 4., 6., 46., 46.), &t.art, false, Icon::Music);
                            text(
                                ui,
                                sub(b, 61., 4., b.width() - 66., 26.),
                                &t.title,
                                15.,
                                Weight::Semibold,
                                WHITE,
                            );
                            let artists = sub(b, 61., 30., b.width() - 66., 21.);
                            let mut artist_targets = Vec::new();
                            let artist_hit = artist_links(
                                ui,
                                ui.make_id(("queue-artists", n)),
                                artists,
                                &t.artists,
                                &t.artist_names,
                                13.,
                                Weight::Regular,
                                MUTED,
                                &mut artist_targets,
                            );
                            for (rect, artist) in artist_targets {
                                self.v
                                    .right_targets
                                    .push((rect, Menu::artist(artist)));
                            }
                            let mut artist_menu = false;
                            if let Some(hit) = artist_hit {
                                if hit.secondary {
                                    self.popup(ui.ctx, Menu::artist(hit.artist));
                                    artist_menu = true;
                                } else {
                                    self.open(ui.ctx, &hit.artist.uri);
                                }
                            }
                            if r.clicked() {
                                if self.remote_target().is_some() {
                                    ui.ctx.toast(
                                        Some(Icon::Info),
                                        "Queue is controlled on the active device.",
                                    );
                                } else {
                                    self.player.play_upcoming(n)
                                }
                            }
                            if r.secondary_clicked && !artist_menu {
                                self.popup(ui.ctx, Menu::track(t.clone(), None))
                            }
                        }
                    })
                } else {
                    if let Some(song) = &audio.now_playing {
                        self.verse(ui, ui.available(), song, audio.position_ms, false, false)
                    } else {
                        empty(ui, Icon::Mic, "Lyrics", "Select a song from Spotify.")
                    }
                }
            });
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn lyric_boundaries() {
        let mut l = lyrics::Lyrics::default();
        l.lines = vec![
            lyrics::LyricLine {
                start_ms: 600,
                ..Default::default()
            },
            lyrics::LyricLine {
                start_ms: 1400,
                ..Default::default()
            },
        ];
        assert_eq!(active_line(&l, 501), None);
        assert_eq!(active_line(&l, 600), Some(0));
        assert_eq!(active_line(&l, 1400), Some(1));
        l.sync_type = "UNSYNCED".into();
        assert_eq!(active_line(&l, 1400), None)
    }
    #[test]
    fn progress_updates_once_per_playback_tick() {
        assert_eq!(displayed_progress(124, 1000, None), 0.);
        assert_eq!(displayed_progress(125, 1000, None), 0.125);
        assert_eq!(displayed_progress(999, 1000, None), 0.875);
        assert_eq!(displayed_progress(999, 1000, Some(0.42)), 0.42);
    }
    #[test]
    fn canvas_metadata_errors_are_retried_not_cached_missing() {
        let mut m = Movie::default();
        m.meta_failed(10.);
        assert_eq!(m.available, None);
        assert!(!m.meta_due(11.4));
        assert!(m.meta_due(12.));
        m.meta_failed(12.);
        assert!(!m.meta_due(15.9));
        assert!(m.meta_due(16.));
        m.meta_loaded(canvas::CanvasInfo::default());
        assert_eq!(m.available, Some(true));
        assert!(m.info.is_some());
        assert!(m.meta_due(0.));
        m.meta_missing();
        assert_eq!(m.available, Some(false));
        assert!(m.info.is_none());
    }
    #[test]
    fn canvas_tokens_and_video_failures_keep_canvas_known() {
        let mut m = Movie::default();
        let first = m.next_token();
        let second = m.next_token();
        assert!(second > first);
        m.meta_loaded(canvas::CanvasInfo::default());
        m.video_failed(5.);
        assert_eq!(m.available, Some(true));
        assert!(!m.video_due(6.4));
        assert!(m.video_due(6.5));
        m.video_failed(7.);
        assert_eq!(m.available, Some(true));
        m.video_failed(12.);
        assert_eq!(m.available, Some(false));
        assert!(!m.video_due(100.));
        let clip = || Arc::new(vec![0; 288 * 512 * 3 / 2]);
        let film = film::Film::of(vec![clip()], 288, 512, 20.).unwrap();
        m.video_loaded(20., clip(), film);
        assert_eq!(m.available, Some(true));
        assert!(m.ready() && m.clip.is_some());
        assert!(m.video_due(20.));
    }
    #[test]
    fn canvas_keeps_its_own_time() {
        let pictures = (0..4).map(|i| Arc::new(vec![i; 288 * 512 * 3 / 2])).collect();
        let film = film::Film::of(pictures, 288, 512, 20.).unwrap();
        let mut m = Movie::default();
        m.video_loaded(10., Default::default(), film);
        std::thread::sleep(Duration::from_millis(50));
        let shown = |m: &Movie| m.now.as_ref().unwrap().data[0];
        assert!(!m.advance(10.04, true) && shown(&m) == 0);
        assert!(m.advance(10.051, true) && shown(&m) == 1);
        // A pause keeps the picture, however long it takes.
        assert!(!m.advance(10.06, true));
        assert!(!m.advance(99., false) && !m.advance(99.03, true));
        assert!(m.advance(99.05, true) && shown(&m) == 2);
    }
}
