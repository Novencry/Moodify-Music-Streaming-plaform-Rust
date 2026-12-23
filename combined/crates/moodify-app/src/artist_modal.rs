use super::*;
use rust_glass::context::HostCommand;

impl Desk {
    pub fn open_artist_modal(&mut self, uri: &str, now: f64) {
        if !uri.starts_with("spotify:artist:") {
            return;
        }
        if self.v.artist_modal.as_ref().is_some_and(|m| m.uri == uri) {
            return;
        }
        self.ensure(&Route::item(uri));
        self.v.artist_modal = Some(ArtistModal {
            uri: uri.to_string(),
            gallery: 0,
            pending: None,
            dir: 1.,
            at: 0.,
            opened: now,
            closing_at: None,
        });
    }

    pub fn close_artist_modal(&mut self, now: f64) {
        if let Some(m) = self.v.artist_modal.as_mut() {
            if m.closing_at.is_none() {
                m.closing_at = Some(now);
            }
        }
    }

    fn modal_social_glyph(&self, ui: &mut Ui, a: Rect, name: &str, c: Color) {
        let upper = name.to_ascii_uppercase();
        let size = a.width().min(a.height());
        if upper == "FACEBOOK" {
            let mut p = ui.painter();
            p.fill(a.shrink(1.), Corner::Capsule, c);
            p.icon(a.center(), size, Icon::Facebook, Color::hex(0x08070c));
            return;
        }
        let icon = match upper.as_str() {
            "INSTAGRAM" => Icon::Instagram,
            "TWITTER" | "X" => Icon::BrandX,
            _ => Icon::Link,
        };
        ui.painter().icon(a.center(), size, icon, c);
    }

    fn modal_beta_lines(p: &ArtistPage, year: Option<u32>) -> Vec<(u8, String)> {
        let mut items: Vec<(u8, String)> = Vec::new();
        if p.verified || p.is_registered {
            items.push((
                0,
                "Spotify verified this artist's profile after confirming enough active fans and authentic activity. Learn more…".into(),
            ));
        }
        if p.release_count > 0 {
            let count = if p.release_count > 100 {
                "over 100".to_string()
            } else {
                p.release_count.to_string()
            };
            let text = match year {
                Some(y) => format!(
                    "Releasing music since {y}, with {count} albums, EPs, singles or remixes on Spotify worldwide."
                ),
                None => format!(
                    "With {count} albums, EPs, singles or remixes available on Spotify worldwide."
                ),
            };
            items.push((1, text));
        }
        if !p.editorial_playlists.is_empty() {
            let names = p.editorial_playlists.join(", ");
            items.push((
                2,
                format!("Spotify editors feature this artist on editorial playlists: {names}."),
            ));
        }
        if p.verified || p.is_registered {
            items.push((3, "Profile verified by Spotify for Artists.".into()));
        }
        items
    }

    fn modal_beta(&mut self, ui: &mut Ui, p: &ArtistPage, year: Option<u32>, width: f32) {
        let items = Self::modal_beta_lines(p, year);
        if items.is_empty() {
            return;
        }
        let inner_w = (width - 32.).max(80.);
        let text_w = (inner_w - 32.).max(40.);
        let gap = 10.;
        let head_h = 34.;
        let style = TextStyle::new(13.5).wrap(text_w);
        let mut heights = Vec::new();
        let mut total = 16. + head_h + 8.;
        for (_, text) in &items {
            let h = ui.layout_text(text, &style).size.y.max(20.);
            heights.push(h);
            total += h + gap;
        }
        total = total - gap + 16.;
        let area = row(ui, total);
        surface(ui, area, 18., 0.08);
        ui.in_rect(("artist-beta", &p.uri), area.shrink(16.), |ui| {
            ui.spacing = 0.;
            let head = row(ui, head_h);
            let hw = ui.ctx.measure("Artist information", 16.5, Weight::Bold).x;
            text(
                ui,
                sub(head, 0., 0., hw + 4., head_h),
                "Artist information",
                16.5,
                Weight::Bold,
                WHITE,
            );
            let badge = sub(head, hw + 10., 7., 42., 20.);
            ui.painter().fill(badge, 7., Color::white(0.16));
            center(ui, badge, "Beta", 11.5, Weight::Semibold, MUTED);
            ui.space(8.);
            let count = items.len();
            for (idx, ((kind, line), h)) in items.iter().zip(heights).enumerate() {
                let b = row(ui, h);
                let ic = sub(b, 0., 1., 22., 22.);
                match kind {
                    0 | 3 => verified_badge(ui, ic.center(), 20.),
                    1 => {
                        ui.painter().icon(ic.center(), 18., Icon::Music, ACCENT);
                    }
                    _ => {
                        ui.painter().icon(ic.center(), 18., Icon::Library, ACCENT);
                    }
                }
                ui.in_rect(
                    ("artist-beta-text", idx),
                    sub(b, 30., 0., text_w, h),
                    |ui| {
                        ui.styled_text(line, TextStyle::new(13.5).wrap(text_w), MUTED);
                    },
                );
                if idx + 1 < count {
                    ui.space(gap);
                }
            }
        });
    }

    fn modal_bio(
        &mut self,
        ui: &mut Ui,
        p: &ArtistPage,
        width: f32,
        year: Option<u32>,
    ) -> Option<String> {
        let mut clicked = None;
        if !p.bio_html.is_empty() {
            let layout = bio_layout(ui, &p.bio_html, width);
            let area = row(ui, layout.height);
            clicked = draw_bio(
                ui,
                ui.make_id(("artist-bio", &p.uri)),
                area.min,
                &layout,
                MUTED,
            );
        } else if !p.bio.is_empty() {
            ui.styled_text(&p.bio, TextStyle::new(14.).wrap(width), MUTED);
        }
        if p.bio_type.eq_ignore_ascii_case("AUTOBIOGRAPHY") {
            ui.space(6.);
            let b = row(ui, 28.);
            self.cover(ui, sub(b, 0., 2., 24., 24.), &p.art, true, Icon::User);
            text(
                ui,
                sub(b, 34., 0., (b.width() - 34.).max(40.), 28.),
                &format!("Published by {}", p.name),
                13.5,
                Weight::Medium,
                MUTED,
            );
        }
        ui.space(10.);
        self.modal_beta(ui, p, year, width);
        clicked
    }

    fn modal_left(&mut self, ui: &mut Ui, p: &ArtistPage, width: f32) {
        let num_big = |ui: &mut Ui, value: u64, label: &str| {
            let b = row(ui, 62.);
            text(
                ui,
                sub(b, 0., 0., b.width(), 38.),
                &format_count(value),
                30.,
                Weight::Bold,
                WHITE,
            );
            text(
                ui,
                sub(b, 0., 37., b.width(), 22.),
                label,
                13.5,
                Weight::Medium,
                MUTED,
            );
        };
        ui.spacing = 0.;
        if p.followers > 0 {
            num_big(ui, p.followers, "Followers");
            ui.space(12.);
        }
        if p.monthly_listeners > 0 {
            num_big(ui, p.monthly_listeners, "Monthly listeners");
            ui.space(14.);
        }
        if !p.top_cities.is_empty() {
            for city in &p.top_cities {
                let b = row(ui, 44.);
                let place = if city.country.is_empty() {
                    city.city.clone()
                } else {
                    format!("{}, {}", city.city, city.country)
                };
                text(
                    ui,
                    sub(b, 0., 0., b.width(), 22.),
                    &place,
                    14.,
                    Weight::Semibold,
                    WHITE,
                );
                text(
                    ui,
                    sub(b, 0., 21., b.width(), 20.),
                    &format!("{} listeners", format_count(city.listeners)),
                    12.5,
                    Weight::Regular,
                    MUTED,
                );
            }
            ui.space(8.);
        }
        if !p.external_links.is_empty() {
            for link in &p.external_links {
                let label = match link.name.to_ascii_uppercase().as_str() {
                    "FACEBOOK" => "Facebook".to_string(),
                    "INSTAGRAM" => "Instagram".to_string(),
                    "TWITTER" | "X" => "X".to_string(),
                    other => {
                        let lower = other.to_lowercase();
                        let mut c = lower.chars();
                        match c.next() {
                            Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
                            None => other.to_string(),
                        }
                    }
                };
                let b = row(ui, 36.);
                let (r, h) = hit(ui, ("artist-social", &link.url), b, &label);
                let c = WHITE.lerp(ACCENT, h);
                self.modal_social_glyph(ui, sub(b, 0., 5., 24., 24.), &link.name, c);
                text(
                    ui,
                    sub(b, 34., 0., (b.width() - 36.).max(40.), 36.),
                    &label,
                    14.5,
                    Weight::Semibold,
                    c,
                );
                if h > 0.01 {
                    let x = b.left() + 34.;
                    let w = ui.ctx.measure(&label, 14.5, Weight::Semibold).x;
                    ui.painter().line(
                        vec2(x, b.center().y + 12.),
                        vec2(x + w, b.center().y + 12.),
                        1.2,
                        ACCENT.fade(h.min(1.)),
                    );
                }
                if r.clicked() {
                    ui.ctx
                        .host_commands
                        .push(HostCommand::OpenUrl(link.url.clone()));
                }
            }
            ui.space(8.);
        }
        let b = row(ui, 36.);
        if pill(
            ui,
            ("artist-report", &p.uri),
            sub(b, 0., 0., 112., 36.),
            "Report",
            Some(Icon::Warning),
            false,
        ) {
            ui.ctx.host_commands.push(HostCommand::OpenUrl(
                "https://support.spotify.com/content-policy-reporting/".into(),
            ));
        }
        let _ = width;
    }

    pub fn artist_modal(&mut self, ctx: &mut Context) {
        let Some(mut m) = self.v.artist_modal.clone() else {
            return;
        };
        let screen = ctx.screen;
        let w = (screen.width() - 96.).clamp(540., 880.);
        let h = (screen.height() - 76.).clamp(480., 760.);
        let area = Rect::from_center_size(screen.center(), vec2(w, h));
        let reduce = self.extra.reduce;
        let now = ctx.time;
        let closing = m.closing_at.is_some();
        let t = if reduce {
            if closing {
                0.
            } else {
                1.
            }
        } else if let Some(closed) = m.closing_at {
            (1. - stage::phase(now, closed, 0.20)).clamp(0., 1.)
        } else {
            stage::phase(now, m.opened, 0.24)
        };
        if closing && t <= 0.001 {
            self.v.artist_modal = None;
            return;
        }
        if t < 1. {
            ctx.request_repaint();
        }
        let block = ctx.layer(Id::new("artist-modal-scrim"), Order::Modal);
        ctx.interact(
            Id::new("artist-modal-block"),
            screen,
            screen,
            block,
            Sense::Click,
        );
        {
            let mut p = ctx.painter(block, screen);
            if !reduce && t > 0.01 {
                p.blur(screen, 0., 16. * t);
            }
            p.fill(screen, 0., Color::black(0.46 * t));
        }
        let outside = !closing && ctx.pressed_outside(area);
        let mut close = outside;
        let mut nav: Option<String> = None;
        let panel_rect = area.scale_from_center(1. - 0.05 * (1. - t), 1. - 0.05 * (1. - t));
        Panel::new(("artist-modal", m.opened.to_bits()), panel_rect)
            .presence(t)
            .order(Order::Popup)
            .padding(0.)
            .corner(30.)
            .show(ctx, |ui| {
                ui.opacity = t;
                let full = ui.available();
                ui.painter().gradient(
                    full,
                    30.,
                    Color::hex(0x17161e).fade(0.78),
                    Color::hex(0x050507).fade(0.86),
                    vec2(0.18, 1.),
                );
                ui.painter().stroke(full, 30., 1., Color::white(0.14));
                let route = Route::item(&m.uri);
                let page = self.pages.get(&route).cloned();
                let artist = match page.as_deref() {
                    Some(Page::Artist(p)) => Some(p),
                    _ => None,
                };
                // Header strip: artist name + verified badge on the left,
                // red traffic-light close button on the right (outside photos).
                let head = rect(full.left() + 26., full.top() + 9., full.width() - 96., 34.);
                if let Some(p) = artist {
                    let name_w = ui
                        .ctx
                        .measure(&p.name, 16.5, Weight::Bold)
                        .x
                        .min(head.width() - 8.);
                    text(
                        ui,
                        sub(head, 0., 0., name_w + 4., 34.),
                        &p.name,
                        16.5,
                        Weight::Bold,
                        WHITE,
                    );
                    if p.verified && name_w + 26. <= head.width() {
                        verified_badge(ui, vec2(head.left() + name_w + 13., head.center().y), 18.);
                    }
                }
                let xb = rect(full.right() - 46., full.top() + 9., 34., 34.);
                let (xr, xh) = hit(ui, "artist-modal-close", xb, "Close");
                let xd = press(ui, &xr);
                {
                    let mut p = ui.painter();
                    p.fill(
                        xb.shrink(9. - 2. * xh.min(1.) + xd),
                        Corner::Capsule,
                        Color::hex(0xff6968),
                    );
                    if xh > 0.02 {
                        p.icon(xb.center(), 12., Icon::Close, INK.fade(xh.min(1.)));
                    }
                }
                if xr.clicked() && !closing {
                    close = true;
                }
                let image_h = (full.height() * 0.43).clamp(220., 340.);
                let img_area = rect(
                    full.left() + 20.,
                    full.top() + 52.,
                    full.width() - 40.,
                    (image_h - 52.).max(120.),
                );
                ui.painter().fill(img_area, 22., Color::black(0.98));
                ui.painter().stroke(img_area, 22., 1., Color::white(0.07));
                ui.clip = img_area;
                if let Some(p) = artist {
                    if p.release_count > 8 && !self.v.artist_years.contains_key(&p.uri) {
                        self.v.artist_years.insert(p.uri.clone(), None);
                        self.jobs.artist_year(p.uri.clone(), p.release_count);
                    }
                    let mut images: Vec<ImageSet> = p.gallery.clone();
                    if images.is_empty() {
                        if !p.header_art.sources.is_empty() {
                            images.push(p.header_art.clone());
                        } else {
                            images.push(p.art.clone());
                        }
                    }
                    let count = images.len().max(1);
                    if let Some(target) = m.pending.take() {
                        m.gallery = target % count;
                    }
                    m.gallery %= count;
                    let now = ui.ctx.time;
                    let ease = if reduce {
                        1.
                    } else {
                        stage::phase(now, m.at, 0.26)
                    };
                    if ease < 1. {
                        ui.ctx.request_repaint();
                    }
                    let old_idx = if m.dir > 0. {
                        (m.gallery + count - 1) % count
                    } else {
                        (m.gallery + 1) % count
                    };
                    let saved = ui.clip;
                    if ease < 1. && count > 1 {
                        ui.clip = saved.intersect(img_area);
                        let prev = ui.opacity;
                        ui.opacity = prev * (1. - ease);
                        self.cover_plain(
                            ui,
                            img_area.translate(vec2(-m.dir * 52. * ease, 0.)),
                            &images[old_idx],
                            Icon::User,
                        );
                        ui.opacity = prev * ease;
                        self.cover_plain(
                            ui,
                            img_area.translate(vec2(m.dir * 52. * (1. - ease), 0.)),
                            &images[m.gallery],
                            Icon::User,
                        );
                        ui.opacity = prev;
                    } else {
                        self.cover_plain(ui, img_area, &images[m.gallery], Icon::User);
                    }
                    ui.clip = saved;
                } else {
                    spinner(ui, img_area.center(), t);
                    ui.clip = full;
                }
                ui.clip = full;
                if let Some(p) = artist {
                    // Gallery arrows — dark glass capsules; hidden at the ends
                    // and animated in/out as neighbouring screenshots exist.
                    let count = p.gallery.len().max(1);
                    if count > 1 {
                        let current = m.pending.unwrap_or(m.gallery).min(count - 1);
                        let available = [current > 0, current + 1 < count];
                        for (i, ic, side, x) in [
                            (0usize, Icon::ChevronLeft, img_area.left() + 30., -1f32),
                            (1, Icon::ChevronRight, img_area.right() - 30., 1f32),
                        ] {
                            let live = available[i];
                            let vis = ui
                                .ctx
                                .animate_bool(
                                    ui.make_id(("artist-gallery-arrow", i)),
                                    live,
                                    Tuning::new(0.20, 1.0),
                                )
                                .clamp(0., 1.);
                            if live || (vis > 0.01 && vis < 0.999) {
                                ui.ctx.request_repaint();
                            }
                            if vis <= 0.01 {
                                continue;
                            }
                            let center = vec2(side + x * 10. * (1. - vis), img_area.center().y);
                            let b = Rect::from_center_size(
                                center,
                                Vec2::splat(42. * (0.72 + 0.28 * vis)),
                            );
                            let mut r = None;
                            let mut h = 0f32;
                            if live {
                                let (resp, hv) = hit(
                                    ui,
                                    ("artist-gallery", i),
                                    b,
                                    if i == 0 {
                                        "Previous photo"
                                    } else {
                                        "Next photo"
                                    },
                                );
                                r = Some(resp);
                                h = hv;
                            }
                            let base_opacity = ui.opacity;
                            ui.opacity = base_opacity * vis;
                            let _ = ui.glass(
                                ui.make_id(("artist-gallery-glass", i)),
                                b,
                                Corner::Capsule,
                                ui.ctx.theme.thick,
                                false,
                            );
                            {
                                let mut p = ui.painter();
                                p.fill(b, Corner::Capsule, Color::black(0.16));
                                p.stroke(b, Corner::Capsule, 1., Color::white(0.20 + h * 0.12));
                                p.icon(b.center(), 19., ic, WHITE);
                            }
                            ui.opacity = base_opacity;
                            if r.is_some_and(|r| r.clicked()) && !closing {
                                let n = current as i32 + if i == 0 { -1 } else { 1 };
                                if n >= 0 && (n as usize) < count {
                                    m.pending = Some(n as usize);
                                    m.dir = if i == 0 { -1. } else { 1. };
                                    m.at = ui.ctx.time;
                                }
                            }
                        }
                    }
                }
                // Details body with a clear gap under the gallery.
                let body_top = img_area.bottom() + 20.;
                let body = rect(
                    full.left() + 26.,
                    body_top,
                    full.width() - 52.,
                    (full.bottom() - body_top - 18.).max(80.),
                );
                ui.in_rect(("artist-modal-body", &m.uri), body, |ui| {
                    ScrollArea::new()
                        .id("artist-modal-scroll")
                        .fade(6., 20.)
                        .show(ui, |ui| {
                            let w = ui.available_width();
                            ui.spacing = 0.;
                            if let Some(p) = artist {
                                let year = self
                                    .v
                                    .artist_years
                                    .get(&p.uri)
                                    .and_then(|y| *y)
                                    .or(p.early_year);
                                if w >= 620. {
                                    let left_w = 188.;
                                    let gap = 26.;
                                    let right_w = w - left_w - gap;
                                    let (layer, id, clip, mask, opacity, surface) =
                                        (ui.layer, ui.id, ui.clip, ui.mask, ui.opacity, ui.surface);
                                    let top = ui.next_pos().y;
                                    let mut lui = Ui::new(
                                        ui.ctx,
                                        layer,
                                        id.with("artist-modal-left"),
                                        rect(ui.max_rect.min.x, top, left_w, 4000.),
                                    );
                                    lui.clip = clip;
                                    lui.mask = mask;
                                    lui.opacity = opacity;
                                    lui.surface = surface;
                                    self.modal_left(&mut lui, p, left_w);
                                    let left_h = lui.used().height();
                                    let mut rui = Ui::new(
                                        ui.ctx,
                                        layer,
                                        id.with("artist-modal-right"),
                                        rect(ui.max_rect.min.x + left_w + gap, top, right_w, 4000.),
                                    );
                                    rui.clip = clip;
                                    rui.mask = mask;
                                    rui.opacity = opacity;
                                    rui.surface = surface;
                                    if let Some(u) = self.modal_bio(&mut rui, p, right_w, year) {
                                        if !closing {
                                            nav = Some(u);
                                        }
                                    }
                                    let right_h = rui.used().height();
                                    ui.allocate(vec2(w, left_h.max(right_h) + 8.));
                                } else {
                                    if let Some(u) = self.modal_bio(ui, p, w, year) {
                                        if !closing {
                                            nav = Some(u);
                                        }
                                    }
                                    ui.space(18.);
                                    self.modal_left(ui, p, w);
                                }
                            } else if !self.loading.contains_key(&Route::item(&m.uri)) {
                                self.ensure(&Route::item(&m.uri));
                                spinner(ui, ui.available().center(), t);
                            } else {
                                spinner(ui, ui.available().center(), t);
                            }
                        });
                });
            });
        if let Some(uri) = nav {
            self.v.artist_modal = None;
            self.v.pane = Pane::None;
            self.v.expanded = false;
            self.open(ctx, &uri);
        } else {
            if close && m.closing_at.is_none() {
                m.closing_at = Some(now);
            }
            self.v.artist_modal = Some(m);
        }
    }
}
