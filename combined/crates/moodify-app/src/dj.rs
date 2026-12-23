use super::*;
use rust_glass::geometry::{lerp, smoothstep};
use moodify_spotify::dj::{self, URI};
use std::f32::consts::TAU;

const MINT: Color = Color::hex(0x19e68c);
const ICE: Color = Color::hex(0xd2e6ff);
const BLUE: Color = Color::hex(0x2860ba);
const DEEP: Color = Color::hex(0x153f82);
const PICK: &str = "Let DJ pick";
const SUGGESTIONS: &[&str] = &[
    "Melodic techno for a morning workout",
    "Play my old favorites",
    "Late night synthwave",
    "Find new artists I might like",
    "Chill jazz for cooking",
];

struct Job {
    rx: mpsc::Receiver<Result<dj::Page, &'static str>>,
    append: bool,
    revision: u64,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.task.abort()
    }
}

#[derive(Clone, PartialEq)]
enum Feed {
    Line(String),
    Thinking,
}

pub struct PanelState {
    pub open: bool,
    pub editing: bool,
    pub anchor: Rect,
    pub bounds: Rect,
    draft: String,
    job: Option<Job>,
    applying: Option<(u64, Option<usize>)>,
    next: Option<dj::Cursor>,
    refill_for: Option<(u64, String)>,
    advance_from: Option<(String, usize)>,
    skip_pending: bool,
    segment: Option<usize>,
    prompt: String,
    old_prompt: Option<String>,
    prompt_at: f64,
    feed: Feed,
    old_feed: Option<Feed>,
    feed_at: f64,
    last_clip: String,
    suggestion: usize,
}

impl Default for PanelState {
    fn default() -> Self {
        Self {
            open: false,
            editing: false,
            anchor: Rect::default(),
            bounds: Rect::default(),
            draft: String::new(),
            job: None,
            applying: None,
            next: None,
            refill_for: None,
            advance_from: None,
            skip_pending: false,
            segment: None,
            prompt: String::new(),
            old_prompt: None,
            prompt_at: -1.,
            feed: Feed::Line("DJ X here. What can I play for you?".into()),
            old_feed: None,
            feed_at: -1.,
            last_clip: String::new(),
            suggestion: 0,
        }
    }
}

impl PanelState {
    pub fn busy(&self) -> bool {
        self.job.is_some() || self.applying.is_some()
    }
    pub(crate) fn waiting(&self) -> bool {
        matches!(self.applying, Some((_, None))) || self.job.as_ref().is_some_and(|j| !j.append)
    }
    pub fn cancel(&mut self) {
        if self.feed == Feed::Thinking {
            self.feed = Feed::Line("Request canceled.".into());
            self.old_feed = None;
            self.feed_at = -1.;
        }
        self.job = None;
        self.applying = None;
        self.next = None;
        self.refill_for = None;
        self.advance_from = None;
        self.skip_pending = false;
        self.segment = None;
    }
    fn show_feed(&mut self, now: f64, feed: Feed) {
        if self.feed == feed {
            return;
        }
        self.old_feed = Some(std::mem::replace(&mut self.feed, feed));
        self.feed_at = now;
    }
    fn show_prompt(&mut self, now: f64, text: &str) {
        if text.is_empty() {
            return;
        }
        let old = std::mem::replace(&mut self.prompt, text.to_owned());
        self.old_prompt = (!old.is_empty()).then_some(old);
        self.prompt_at = now;
    }
    fn spoken(&mut self, now: f64, track: &Track) {
        if let Some(clip) = &track.narration {
            if track.uri != self.last_clip || self.feed == Feed::Thinking {
                self.show_feed(now, Feed::Line(clip.text.to_string()));
                self.last_clip = track.uri.clone();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancel_clears_thinking_and_keeps_draft() {
        let mut panel = PanelState {
            draft: "Next request".into(),
            applying: Some((1, None)),
            ..Default::default()
        };
        panel.show_feed(1., Feed::Thinking);
        assert!(panel.waiting());
        panel.cancel();
        assert!(!panel.busy() && panel.feed != Feed::Thinking);
        assert_eq!(panel.draft, "Next request");
    }
}

impl Desk {
    fn dj_load(&mut self, ctx: &mut Context, more: bool, prompt: Option<String>) {
        let cursor = if more { self.dj.next.clone() } else { None };
        if !more {
            if prompt
                .as_ref()
                .is_some_and(|p| p.chars().count() > 500 || p.chars().any(char::is_control))
            {
                self.dj.show_feed(
                    ctx.time,
                    Feed::Line("Enter a request of up to 500 characters.".into()),
                );
                return;
            }
            self.dj
                .show_prompt(ctx.time, prompt.as_deref().unwrap_or(PICK));
            if prompt.is_some() {
                self.dj.draft.clear();
            }
            self.dj.show_feed(ctx.time, Feed::Thinking);
            self.v.pending_play = None;
            self.v.restore = None;
            self.dj.skip_pending = false;
            self.dj.advance_from = None;
        }
        let api = self.jobs.api.clone();
        let market = self.v.market.clone();
        let (tx, rx) = mpsc::channel();
        let task = tokio::spawn(async move {
            let result = tokio::time::timeout(Duration::from_secs(40), async {
                if let Some(page) = cursor {
                    page.load(&api).await
                } else if let Some(q) = prompt {
                    dj::request(&api, &market, &q).await
                } else {
                    dj::start(&api).await
                }
            })
            .await
            .unwrap_or(Err("Spotify DJ timed out. Try again."));
            let _ = tx.send(result);
        });
        let revision = self
            .dj
            .applying
            .map_or(self.audio.context_revision, |(n, _)| n.wrapping_add(1));
        self.dj.job = Some(Job {
            rx,
            append: more,
            revision,
            task,
        });
    }

    pub fn dj_tick(&mut self, ctx: &mut Context) {
        let active = self.remote_target().is_none() && self.audio.context_uri == URI;
        if self.local.empty_next_serial != self.v.empty_next_serial {
            self.v.empty_next_serial = self.local.empty_next_serial;
            if active {
                let current = self
                    .audio
                    .now_playing
                    .as_ref()
                    .map(|t| (t.uri.clone(), self.audio.context_index));
                if !self.dj.waiting() && current.is_some() {
                    self.dj.advance_from = current.clone();
                    self.dj.refill_for = current.map(|(uri, _)| (self.audio.context_revision, uri));
                    self.dj_load(ctx, true, None);
                } else if self.dj.waiting() {
                    self.dj.advance_from = current;
                }
                ctx.toast(Some(Icon::Info), "Loading more music from DJ…");
            } else if self.remote_target().is_none() {
                ctx.toast(Some(Icon::Info), "No more tracks in the queue.");
            }
        }
        // A fade can leave the previous queue visible for several UI frames.
        if let Some((revision, added)) = self.dj.applying {
            if revision == self.audio.context_revision {
                return;
            }
            self.dj.applying = None;
            if !active || self.audio.context_revision != revision.wrapping_add(1) {
                self.dj.cancel();
                return;
            }
            self.dj.segment = added.map(|n| self.audio.context_len.saturating_sub(n));
            if let Some((uri, index)) = self.dj.advance_from.take() {
                // A track that ended while the page loaded is already advancing
                // inside the player; only skip here if the current track is still playing.
                if self.audio.context_index == index
                    && self
                        .audio
                        .now_playing
                        .as_ref()
                        .is_some_and(|t| t.uri == uri)
                {
                    if self.audio.upcoming.is_empty() {
                        ctx.toast(Some(Icon::Info), "DJ found no playable tracks.");
                    } else {
                        self.player.next();
                    }
                }
            }
        }
        if active && !self.dj.waiting() {
            if let Some(t) = self.audio.now_playing.as_ref() {
                self.dj.spoken(ctx.time, t)
            }
        }
        if let Some(job) = &self.dj.job {
            if job.revision != self.audio.context_revision || (job.append && !active) {
                self.dj.cancel();
                return;
            }
            let result = match job.rx.try_recv() {
                Ok(r) => r,
                Err(mpsc::TryRecvError::Empty) => return,
                Err(_) => Err("DJ stopped responding. Try again."),
            };
            let append = job.append;
            let revision = job.revision;
            self.dj.job = None;
            match result {
                Ok(page) => {
                    self.dj.applying = Some((revision, append.then_some(page.tracks.len())));
                    self.dj.next = page.next;
                    self.dj.refill_for = None;
                    if page.missed_voice && !self.extra.skip_dj_speech {
                        ctx.toast(
                            Some(Icon::Info),
                            "Some DJ speech is unavailable. Music will continue.",
                        )
                    }
                    if append {
                        self.player.send(PlayerCommand::AppendDj {
                            revision,
                            tracks: page.tracks,
                        });
                    } else {
                        self.v.started = true;
                        self.dj.segment = None;
                        if self.extra.skip_dj_speech {
                            if let Some(t) = page.tracks.iter().find(|t| t.narration.is_some()) {
                                self.dj.spoken(ctx.time, t);
                            }
                        }
                        if page.tracks.first().is_some_and(|t| t.narration.is_none()) {
                            self.dj
                                .show_feed(ctx.time, Feed::Line("Your set is ready.".into()));
                        }
                        self.player
                            .play_context("Spotify DJ".into(), URI.into(), page.tracks, 0);
                    }
                }
                Err(e) => {
                    if append {
                        self.dj.next = None
                    }
                    if e == dj::UNAVAILABLE {
                        self.set_dj_access(false);
                    }
                    self.dj.show_feed(ctx.time, Feed::Line(e.to_owned()));
                    self.dj.skip_pending = false;
                    self.dj.advance_from = None;
                    if !self.dj.open {
                        ctx.toast(Some(Icon::Warning), e)
                    }
                }
            }
            return;
        }
        if !active {
            self.dj.cancel();
            return;
        }
        if self.dj.skip_pending
            && self
                .audio
                .upcoming
                .iter()
                .any(|u| u.track.narration.is_none())
        {
            self.dj.skip_pending = false;
            if self
                .audio
                .now_playing
                .as_ref()
                .is_some_and(|t| t.narration.is_some())
            {
                self.dj_skip_speech(ctx)
            }
        }
        // A transferred DJ queue has no local page cursor. Start one continuation
        // when it runs out, keeping the current track and any transferred songs.
        let current = self
            .audio
            .now_playing
            .as_ref()
            .map(|t| t.uri.clone())
            .unwrap_or_default();
        if self.dj.refill_for.as_ref().is_some_and(|(revision, uri)| {
            *revision != self.audio.context_revision || *uri != current
        }) {
            self.dj.refill_for = None;
        }
        let low = self
            .audio
            .context_len
            .saturating_sub(self.audio.context_index)
            <= 7;
        if self.dj.next.is_some() && self.audio.playing && low {
            self.dj_load(ctx, true, None);
        } else if self.dj.next.is_none()
            && self.dj.advance_from.is_none()
            && !self.dj.waiting()
            && !self.audio.paused
            && !self.audio.audio_loading
            && self.audio.now_playing.is_some()
            && self.audio.upcoming.is_empty()
            && self.dj.refill_for.is_none()
        {
            self.dj.refill_for = Some((self.audio.context_revision, current));
            self.dj_load(ctx, true, None);
        }
    }
    pub fn set_dj_access(&mut self, allowed: bool) {
        if self.dj_access == Some(allowed) {
            return;
        }
        if !allowed {
            self.dj_close();
        }
        self.dj_access = Some(allowed);
        self.extra.dj_access = Some(allowed);
        self.save();
    }
    pub fn open_dj(&mut self) {
        self.dj.open = true;
        self.v.search_history_open = false;
        self.v.menu = None;
    }
    fn dj_close(&mut self) {
        self.dj.open = false;
        self.dj.editing = false;
    }
    pub fn dj_escape(&mut self, ctx: &mut Context) {
        self.dj_close();
        ctx.set_focus(None);
    }
    pub fn dj_skip_speech(&mut self, ctx: &mut Context) {
        if let Some(i) = self
            .audio
            .upcoming
            .iter()
            .position(|u| u.track.narration.is_none())
        {
            self.player.play_upcoming(i)
        } else if self.dj.job.is_some() || self.dj.applying.is_some() || self.dj.next.is_some() {
            self.dj.skip_pending = true;
            if self.dj.job.is_none() && self.dj.applying.is_none() {
                self.dj_load(ctx, true, None)
            }
        } else {
            self.dj_load(ctx, false, None)
        }
    }
    pub fn dj_pick(&mut self, ctx: &mut Context) {
        if self.dj.waiting() {
            return;
        }
        if let Some(segment) = self
            .dj
            .segment
            .filter(|i| self.audio.context_uri == URI && *i > self.audio.context_index)
        {
            if let Some(index) = self.audio.upcoming.iter().position(
                |u| matches!(u.source,moodify_playback::UpcomingSource::Context(n) if n>=segment),
            ) {
                let voice = self
                    .audio
                    .upcoming
                    .get(index)
                    .is_some_and(|u| u.track.narration.is_some());
                self.dj.show_prompt(ctx.time, PICK);
                self.dj.show_feed(
                    ctx.time,
                    if voice {
                        Feed::Thinking
                    } else {
                        Feed::Line("Your set is ready.".into())
                    },
                );
                self.player.play_upcoming(index);
                return;
            }
        }
        self.dj_load(ctx, false, None)
    }
    pub fn dj_button(&mut self, a: Rect) {
        self.dj.anchor = a.shrink(2.);
    }
    pub fn dj_panel(&mut self, ctx: &mut Context) {
        if self.dj_access != Some(true) {
            return;
        }
        let id = Id::new("dj-chat");
        let t = if self.extra.reduce {
            self.dj.open as u8 as f32
        } else {
            let tuning = if self.dj.open {
                Tuning::new(0.60, 0.88)
            } else {
                Tuning::new(0.48, 0.90)
            };
            ctx.animate_bool(id.with("split"), self.dj.open, tuning)
                .clamp(0., 1.)
        };
        let home = self.dj.anchor;
        let layer = ctx.layer(id, Order::Popover);
        let w = 452.;
        let h = (ctx.screen.height() - 171.).clamp(340., 404.);
        let x = (home.center().x - w * 0.5).clamp(14., (ctx.screen.right() - w - 14.).max(14.));
        let target = rect(x, home.center().y - 62. - h, w, h);
        // The small drop leaves the button first, then expands from its lower edge.
        let spread = smoothstep(0.17, 1., t);
        let rise = smoothstep(0., 0.76, t);
        let size = vec2(23., 23.).lerp(vec2(w, h), spread);
        let bottom = lerp(home.center().y + 11.5, target.bottom(), rise);
        let a = rect(
            lerp(home.center().x, target.center().x, spread) - size.x / 2.,
            bottom - size.y,
            size.x,
            size.y,
        );
        if self.dj.open {
            self.dj.bounds = a;
        }
        let radius = (30. + 26. * (1. - spread)).min(size.y * 0.5);
        let mut shapes = vec![
            GlassShape::new(home, Corner::Capsule).tint(Some(Color::hex(0x095bb5).fade(0.88)))
        ];
        if t > 0.001 {
            shapes.push(GlassShape::new(a, radius).tint(Some(BLUE.fade(0.94))));
        }
        let fuse = 29. * smoothstep(0., 0.21, t) * (1. - smoothstep(0.49, 0.83, t));
        let mut glass = Glass::group(shapes, ctx.theme.regular).fuse(fuse);
        ctx.prepare_glass(id, &mut glass, false);
        let mut ui = Ui::new(ctx, layer, id, a);
        ui.surface = Surface::Glass { dark: 1. };
        ui.painter().glass(&glass);
        let speaking = self
            .audio
            .now_playing
            .as_ref()
            .is_some_and(|t| t.narration.is_some());
        let live = speaking && self.audio.is_playing();
        let level = ui.ctx.animate(
            id.with("voice"),
            if speaking && !self.extra.reduce {
                self.audio.dj_level
            } else {
                0.
            },
            Tuning::new(0.095, 1.),
        );
        if !self.extra.reduce && (live || self.dj.waiting()) {
            ui.ctx.request_repaint_after(Duration::from_millis(32));
        }
        let motion = if self.extra.reduce {
            0.
        } else if self.dj.waiting() {
            ui.ctx.time as f32
        } else if speaking {
            self.audio.position_ms as f32 / 1000.
        } else {
            0.
        };
        if t > 0.001 {
            ui.interact(id.with("block"), a, Sense::Hover);
            ui.painter().gradient(
                a,
                radius,
                BLUE.fade(0.66 * spread),
                Color::hex(0x1e4f9b).fade(0.86 * spread),
                vec2(0.24, 1.),
            );
            // The content is already laid out inside the liquid; the moving glass
            // outline reveals it instead of crossfading the whole panel in.
            let mask =
                ui.painter()
                    .add_mask(a, radius, false, rust_glass::paint::Feather::default());
            ui.mask = mask;
            ui.opacity = 1.;
            ui.enabled = true;
            ui.clip = a.shrink(4.);
            let area = rect(a.center().x - w / 2., a.bottom() - h, w, h);
            let head = sub(area, 18., 13., w - 36., 36.);
            jellyfish(
                &mut ui,
                vec2(head.left() + 18., head.center().y),
                31.,
                motion,
                level,
            );
            text(
                &mut ui,
                sub(head, 44., 0., 86., 36.),
                "DJ X",
                17.,
                Weight::Bold,
                WHITE,
            );
            if ui
                .in_rect("auto", sub(head, w - 260., 5., 176., 30.), |ui| {
                    ui.add(
                        Toggle::new(&mut self.extra.skip_dj_speech)
                            .label("Auto-skip voice")
                            .tint(MINT)
                            .scale(0.76),
                    )
                })
                .changed()
            {
                if self.extra.skip_dj_speech && speaking {
                    self.dj_skip_speech(ui.ctx)
                }
                self.player
                    .send(PlayerCommand::SkipDjSpeech(self.extra.skip_dj_speech));
                self.save();
            }
            if icon(
                &mut ui,
                "fold",
                sub(head, head.width() - 36., 0., 36., 36.),
                Icon::ChevronDown,
                "Collapse DJ",
                false,
            ) {
                self.dj_escape(ui.ctx)
            }
            let chat = sub(area, 20., 58., w - 40., h - 221.);
            self.dj_messages(&mut ui, chat);
            let actions = sub(area, 18., h - 151., w - 36., 70.);
            self.dj_actions(&mut ui, actions, speaking);
            self.dj_input(&mut ui, sub(area, 12., h - 66., w - 24., 54.));
            if !self.dj.open {
                // Content stays fully painted while the liquid recedes, but
                // blocks its own widgets so a hidden control cannot fire.
                ui.interact(id.with("closing"), a, Sense::Hover);
            }
        }
        // The anchor is the topmost, stable hit on the DJ layer. This keeps
        // rapid open/close clicks reliable throughout the liquid motion.
        ui.enabled = true;
        ui.clip = Rect::EVERYTHING;
        ui.mask = 0;
        ui.opacity = 1.;
        let (r, hov) = hit(&mut ui, "dj", home, "Spotify DJ");
        let down = press(&mut ui, &r);
        let visual = home.shrink(down * 2.);
        ui.painter().gradient(
            visual,
            Corner::Capsule,
            Color::hex(0x398dff).fade(0.36 * (1. - fuse / 29.)),
            Color::hex(0x0350aa).fade(0.55 * (1. - fuse / 29.)),
            vec2(0.3, 1.),
        );
        if hov > 0.002 {
            ui.painter()
                .fill(visual, Corner::Capsule, Color::white(0.09 * hov));
        }
        jellyfish(
            &mut ui,
            visual.center(),
            visual.width() * 0.74,
            motion,
            level,
        );
        if r.hovered && !self.dj.open {
            tooltip(ui.ctx, r.id, home, "Spotify DJ");
        }
        if r.clicked() {
            if self.dj.open {
                self.dj_escape(ui.ctx)
            } else {
                ui.ctx.set_focus(None);
                self.open_dj()
            }
        }
    }
    fn dj_messages(&mut self, ui: &mut Ui, a: Rect) {
        let now = ui.ctx.time;
        let reduce = ui.ctx.theme.reduce_motion;
        let prompt_x = if reduce || self.dj.prompt_at < 0. {
            1.
        } else {
            ((now - self.dj.prompt_at) / 0.32).clamp(0., 1.) as f32
        };
        let feed_x = if reduce || self.dj.feed_at < 0. {
            1.
        } else {
            ((now - self.dj.feed_at) / 0.38).clamp(0., 1.) as f32
        };
        let prompt_out = smoothstep(0., 0.32, prompt_x);
        let prompt_in = if self.dj.prompt_at < 0. {
            1.
        } else {
            smoothstep(0.05, 0.55, prompt_x)
        };
        let feed_out = smoothstep(0., 0.30, feed_x);
        let feed_in = if self.dj.feed_at < 0. {
            1.
        } else {
            smoothstep(0.06, 0.58, feed_x)
        };
        if prompt_x < 1. || feed_x < 1. {
            ui.ctx.request_repaint();
        }
        if !reduce && matches!(self.dj.feed, Feed::Thinking) {
            ui.ctx.request_repaint_after(Duration::from_millis(16));
        }
        let has_prompt = !self.dj.prompt.is_empty() || self.dj.old_prompt.is_some();
        let prompt_y = if has_prompt { 38. } else { 0. };
        ui.in_rect("messages", a, |ui| {
            ui.clip = ui.clip.intersect(a);
            let prompt_area = sub(a, 0., 0., a.width(), 34.);
            if prompt_out < 1. {
                if let Some(old) = &self.dj.old_prompt {
                    draw_prompt(
                        ui,
                        prompt_area,
                        old,
                        1. - prompt_out,
                        10. * prompt_out,
                        -4. * prompt_out,
                    );
                }
            }
            if !self.dj.prompt.is_empty() {
                draw_prompt(
                    ui,
                    prompt_area,
                    &self.dj.prompt,
                    prompt_in,
                    14. * (1. - prompt_in),
                    5. * (1. - prompt_in),
                );
            }
            let reply = sub(a, 0., prompt_y, a.width(), a.height() - prompt_y);
            if feed_out < 1. {
                if let Some(old) = &self.dj.old_feed {
                    draw_feed(ui, reply, old, 1. - feed_out, -10. * feed_out, now, reduce);
                }
            }
            draw_feed(
                ui,
                reply,
                &self.dj.feed,
                feed_in,
                12. * (1. - feed_in),
                now,
                reduce,
            );
        });
        if reduce || prompt_x >= 1. {
            self.dj.old_prompt = None;
        }
        if reduce || feed_x >= 1. {
            self.dj.old_feed = None;
        }
    }
    fn dj_actions(&mut self, ui: &mut Ui, a: Rect, speaking: bool) {
        let first = sub(a, 0., 0., 121., a.height());
        let skip = speaking && !self.extra.skip_dj_speech;
        let label = if skip { "Skip speech" } else { PICK };
        let (r, hover) = hit(ui, "pick", first, label);
        let d = press(ui, &r);
        ui.painter().fill(
            first.shrink(d * 2.),
            16.,
            Color::white(0.135 + hover * 0.09),
        );
        jellyfish(ui, vec2(first.center().x, first.top() + 21.), 23., 0., 0.);
        center(
            ui,
            sub(first, 0., 37., 121., 24.),
            label,
            14.,
            Weight::Bold,
            WHITE,
        );
        if r.clicked() {
            if skip {
                self.dj_skip_speech(ui.ctx)
            } else {
                self.dj_pick(ui.ctx)
            }
        }
        let next = sub(a, a.width() - 35., 16., 36., 38.);
        if icon(
            ui,
            "suggestions",
            next,
            Icon::ChevronRight,
            "More requests",
            false,
        ) {
            self.dj.suggestion = (self.dj.suggestion + 1) % SUGGESTIONS.len();
        }
        let card = sub(a, 131., 0., a.width() - 170., a.height());
        let query = SUGGESTIONS[self.dj.suggestion];
        let (r, h) = hit(ui, ("suggestion", self.dj.suggestion), card, query);
        let ease = ui.ctx.animate_bool(
            ui.make_id(("suggest", self.dj.suggestion)),
            true,
            Tuning::SMOOTH,
        );
        ui.painter().fill(card, 16., Color::white(0.035 + h * 0.08));
        ui.painter()
            .stroke(card, 16., 1., Color::white(0.24 + h * 0.16));
        let layout = ui.layout_text(
            query,
            &TextStyle::new(15.)
                .weight(Weight::Medium)
                .wrap(card.width() - 28.),
        );
        ui.painter().text(
            vec2(
                card.left() + 14. + (1. - ease) * 10.,
                card.center().y - layout.size.y / 2.,
            ),
            &layout,
            ICE,
        );
        if r.clicked() && !self.dj.waiting() {
            self.dj_load(ui.ctx, false, Some(query.into()))
        }
    }
    fn dj_input(&mut self, ui: &mut Ui, a: Rect) {
        let busy = self.dj.waiting();
        let enter = self.dj.open
            && self.dj.editing
            && !busy
            && ui.ctx.input.key(Key::Enter)
            && ui.ctx.input.preedit.is_none();
        ui.painter().fill(a, Corner::Capsule, DEEP.fade(0.96));
        let field = sub(a, 7., 9., a.width() - 61., 38.);
        let accent = ui.ctx.theme.accent;
        ui.ctx.theme.accent = MINT;
        let r = ui.in_rect("prompt", field, |ui| {
            ui.add(
                TextEdit::new(&mut self.dj.draft)
                    .hint("Ask DJ for music…")
                    .width(field.width()),
            )
        });
        ui.ctx.theme.accent = accent;
        self.dj.editing = self.dj.open && r.focused;
        let ready = !busy && !self.dj.draft.trim().is_empty();
        let t = ui
            .ctx
            .animate_bool(ui.make_id("to-send"), ready, Tuning::new(0.18, 0.87))
            .clamp(0., 1.);
        let button = sub(a, a.width() - 47., 7., 40., 40.);
        let label = if busy {
            "DJ is choosing music"
        } else {
            "Send request"
        };
        let (r, h) = hit(ui, "action", button, label);
        let d = press(ui, &r);
        let b = button.expand((h - 2. * d) * t);
        if busy {
            ui.painter().fill(b, Corner::Capsule, Color::white(0.15));
            ui.painter()
                .stroke(b, Corner::Capsule, 1., Color::white(0.16));
            let c = b.center();
            let spin = if ui.ctx.theme.reduce_motion {
                0.
            } else {
                ((ui.ctx.time * 1.65) % 1.) as f32 * TAU
            };
            ui.painter()
                .arc(c, 9.5, 2.4, 0., TAU, Color::white(0.16), Color::white(0.16));
            ui.painter()
                .arc(c, 9.5, 2.4, spin, 1.85, MINT, Color::hex(0xc1e7ff));
        } else {
            ui.painter()
                .fill(b, Corner::Capsule, Color::white(0.18).lerp(MINT, t));
            ui.painter().icon(
                b.center(),
                21. + h * t,
                Icon::ArrowUp,
                Color::white(0.65).lerp(DEEP, t),
            );
        }
        if ready && (enter || r.clicked()) {
            self.dj_load(ui.ctx, false, Some(self.dj.draft.trim().to_owned()));
        } else if r.hovered && (ready || busy) {
            tooltip(ui.ctx, r.id, button, label)
        }
    }
    /// Closes the panel when a click lands outside it. The click that hit a
    /// player control is allowed to complete first.
    pub fn dj_dismiss(&mut self, ctx: &mut Context) {
        if self.dj.open
            && ctx.input.released
            && ctx
                .input
                .pointer
                .is_some_and(|p| !self.dj.bounds.contains(p) && !self.dj.anchor.contains(p))
        {
            self.dj_close()
        }
    }
}

fn draw_prompt(ui: &mut Ui, area: Rect, s: &str, alpha: f32, dx: f32, dy: f32) {
    if alpha <= 0.002 || area.width() < 1. {
        return;
    }
    let style = TextStyle::new(15.).weight(Weight::Medium);
    let layout = ui.layout_text(s, &style);
    let width = (layout.size.x.min(area.width() - 64.) + 26.).max(34.);
    let bubble = rect(area.right() - width + dx, area.top() + 3. + dy, width, 30.);
    let base = ui.opacity;
    ui.opacity = base * alpha;
    ui.painter().fill(bubble, 15., Color::black(0.20));
    ui.painter().stroke(bubble, 15., 1., Color::white(0.10));
    text(
        ui,
        sub(bubble, 13., 0., width - 26., 30.),
        s,
        15.,
        Weight::Medium,
        WHITE,
    );
    ui.opacity = base;
}

fn draw_feed(ui: &mut Ui, a: Rect, feed: &Feed, alpha: f32, dy: f32, now: f64, reduce: bool) {
    if alpha <= 0.002 || a.height() < 1. {
        return;
    }
    let base = ui.opacity;
    ui.opacity = base * alpha;
    match feed {
        Feed::Thinking => draw_thinking(ui, a.translate(vec2(0., dy)), now, reduce),
        Feed::Line(s) => {
            let inner = rect(
                a.left() + 3.,
                a.top(),
                (a.width() - 22.).max(10.),
                a.height(),
            );
            let mut layout = ui.layout_text(
                s,
                &TextStyle::new(16.).weight(Weight::Bold).wrap(inner.width()),
            );
            for size in [27., 25., 23., 21., 19., 18., 17.] {
                let candidate = ui.layout_text(
                    s,
                    &TextStyle::new(size)
                        .weight(Weight::Bold)
                        .wrap(inner.width()),
                );
                if candidate.size.y <= inner.height() {
                    layout = candidate;
                    break;
                }
            }
            let old_clip = ui.clip;
            ui.clip = ui.clip.intersect(a);
            ui.painter().text(
                vec2(
                    inner.left().round(),
                    (inner.center().y - layout.size.y * 0.5 + dy).round(),
                ),
                &layout,
                WHITE,
            );
            ui.clip = old_clip;
        }
    }
    ui.opacity = base;
}

fn draw_thinking(ui: &mut Ui, a: Rect, now: f64, reduce: bool) {
    let time = if reduce { 0.35 } else { (now % 24.) as f32 };
    let phase = time * TAU / 2.4;
    let c = a.center() - vec2(0., 14.);
    let width = a.width().min(252.);
    let height = (a.height() * 0.23).min(26.);
    let mut p = ui.painter();
    for (i, color) in [Color::hex(0x69bdff), Color::hex(0x45f4ed), MINT]
        .into_iter()
        .enumerate()
    {
        let k = i as f32;
        let offset = k * TAU / 3.;
        let pulse = 0.78 + 0.22 * (phase * 1.5 + offset).sin();
        let head = (time / 2. + k / 3.).fract();
        let point = |u: f32| {
            let envelope = (u * TAU * 0.5).sin().powi(2);
            let wave = (u * TAU * 1.6 - phase + offset).sin()
                + 0.24 * (u * TAU * 3. + phase * 0.5 + offset).sin();
            c + vec2((u - 0.5) * width, wave * envelope * height * pulse)
        };
        let mut last = point(0.);
        for n in 1..=80 {
            let u = n as f32 / 80.;
            let next = point(u);
            let light = (1. - (u - head).abs() * 5.).max(0.).powi(2);
            let fade = (u * TAU * 0.5).sin().max(0.);
            p.line(
                last,
                next,
                2.4 + light * 1.8,
                color.lerp(WHITE, light).fade(fade),
            );
            last = next;
        }
        let pos = point(head);
        let fade = (head * TAU * 0.5).sin();
        for (size, tone) in [
            (22., color.fade(0.12)),
            (12., color.fade(0.32)),
            (6., WHITE),
        ] {
            p.fill(
                Rect::from_center_size(pos, Vec2::splat(size)),
                Corner::Capsule,
                tone.fade(fade),
            );
        }
    }
    let label = Rect::from_center_size(c + vec2(0., height + 16.), vec2(width, 22.));
    center(ui, label, "Thinking…", 15., Weight::Medium, ICE);
}

fn jellyfish(ui: &mut Ui, c: Vec2, size: f32, time: f32, level: f32) {
    let mut p = ui.painter();
    // At rest the silhouette leans right like the DJ mark. Speech opens the
    // crease and lets the back layers ripple out from behind it.
    let segments = if size > 80. { 104 } else { 44 };
    let width = (size * 0.074).max(1.75);
    let radius = (size - width) * 0.5;
    let fold = -0.88 + 0.26 * (time * 1.65).sin() + 0.10 * (time * 2.35 + 0.6).sin();
    let swell = 0.38 + 0.22 * (time * 1.15 + 0.7).sin();
    for (i, color) in [Color::hex(0x1e95d7), Color::hex(0x1ed7bc), MINT]
        .into_iter()
        .enumerate()
    {
        let k = i as f32;
        let phase = time * 2.35 + k * 0.62;
        let dent_depth = 0.065 + 0.07 * k + level * 0.068;
        let swell_depth = 0.19 - 0.04 * k + level * 0.045;
        let mut last = None;
        for n in 0..=segments {
            let angle = n as f32 / segments as f32 * TAU;
            let dent = (5.2 * ((angle - fold - 0.05 * k).cos() - 1.)).exp();
            let swell = (2.9 * ((angle - swell - 0.05 * k).cos() - 1.)).exp();
            let r = radius
                * (1. - dent_depth * dent
                    + swell_depth * swell
                    + 0.020 * (angle * 2. + phase - 0.8).sin()
                    + level
                        * ((angle * 3. - phase * 1.45).sin() * 0.052
                            + (angle * 2. + phase).sin() * 0.038));
            let v = c + vec2(angle.cos(), angle.sin()) * r;
            if let Some(from) = last {
                p.line(from, v, width, color)
            }
            last = Some(v)
        }
    }
}

pub fn artwork(ui: &mut Ui, a: Rect, audio: &PlayerState) {
    let size = a.width().min(a.height());
    ui.painter().fill(a, size * 0.09, Color::hex(0x0b59b4));
    let (time, level) = if ui.ctx.theme.reduce_motion {
        (0., 0.)
    } else {
        (
            audio.position_ms as f32 / 1000.,
            ui.ctx.animate(
                ui.make_id("dj-amplitude"),
                audio.dj_level,
                Tuning::new(0.10, 1.),
            ),
        )
    };
    jellyfish(ui, a.center(), size * 0.74, time, level);
}
