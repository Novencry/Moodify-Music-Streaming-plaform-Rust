use super::*;
use menus::Menu;
use rust_glass::animation::Spring;
impl Desk {
    pub fn library_page(&mut self, ui: &mut Ui, l: &LibraryV3) {
        let route = self.route.clone();
        let folder = route.uri();
        let label = self
            .library()
            .iter()
            .find(|x| x.uri == folder)
            .map_or("Your Library", |x| x.name.as_str());
        let a = row(ui, 54.);
        text(
            ui,
            sub(a, 0., 0., a.width() - 150., 54.),
            label,
            33.,
            Weight::Bold,
            WHITE,
        );
        if pill(
            ui,
            "new",
            sub(a, a.width() - 122., 7., 122., 40.),
            "Create",
            Some(Icon::Plus),
            true,
        ) {
            self.popup(ui.ctx, Menu::Create)
        }
        ui.add(
            Segmented::new(
                &mut self.v.filter,
                &[
                    "All",
                    "Playlists",
                    "Albums",
                    "Artists",
                    "Podcasts",
                    "Books",
                    "Folders",
                ],
            )
            .fit()
            .width(650.),
        );
        ui.space(4.);
        let filter = self.v.filter;
        let w = ui.available_width();
        let stride = 73.;
        let mut next_slot = 0usize;
        let mut max_h = 0f32;
        let mut rows: Vec<(usize, f32, f32, bool)> = Vec::new();
        for (i, item) in l.items.iter().enumerate() {
            use LibraryKind::*;
            let k = match item.kind {
                Playlist | LikedSongs => 1,
                Album => 2,
                Artist => 3,
                Show | YourEpisodes => 4,
                Audiobook => 5,
                Folder => 6,
                _ => 0,
            };
            let visible = filter == 0 || filter == k;
            let prev = self.v.lib_pos.get(&item.uri).copied();
            if !visible && prev.is_none() {
                continue;
            }
            let target_y = if visible {
                let y = next_slot as f32 * stride;
                next_slot += 1;
                self.v.lib_pos.insert(item.uri.clone(), y);
                y
            } else {
                prev.unwrap_or(0.)
            };
            let id = ui.make_id(("librow", &item.uri));
            if visible && prev.is_none() {
                ui.ctx.set(id.with("vis"), Spring::new(0.0));
            }
            let y = ui
                .ctx
                .animate(id.with("y"), target_y, Tuning::new(0.36, 0.9));
            let vis = ui
                .ctx
                .animate_bool(id.with("vis"), visible, Tuning::new(0.24, 1.0));
            if visible || vis > 0.01 {
                max_h = max_h.max(y.max(target_y) + 69.);
            }
            if vis > 0.01 || visible {
                rows.push((i, y, vis, visible));
            }
        }
        ui.spacing = 0.;
        let area = ui.allocate(vec2(w, max_h.max(if next_slot > 0 { 69. } else { 0. })));
        let base_alpha = ui.opacity;
        for &(i, y, vis, visible) in &rows {
            let item = &l.items[i];
            use LibraryKind::*;
            let (label, ic) = match item.kind {
                Playlist => ("Playlist", Icon::Music),
                Album => ("Album", Icon::Music),
                Artist => ("Artist", Icon::User),
                Show => ("Podcast", Icon::Mic),
                Audiobook => ("Audiobook", Icon::Library),
                Folder => ("Folder", Icon::Folder),
                LikedSongs => ("Collection", Icon::Heart),
                YourEpisodes => ("Episodes", Icon::Mic),
                _ => ("Saved", Icon::Star),
            };
            let b = rect(area.left(), area.top() + y, w, 69.);
            if !b.intersects(&ui.clip) || vis <= 0.01 {
                continue;
            }
            ui.opacity = base_alpha * vis.clamp(0., 1.);
            let interactive = visible && vis > 0.04;
            let (clicked, secondary, h) = if interactive {
                let (r, h) = hit(ui, ("lib", &item.uri), b, &item.name);
                (r.clicked(), r.secondary_clicked, h)
            } else {
                (false, false, 0.)
            };
            if interactive {
                self.v.right_target(ui.ctx, b, || Menu::library_item(item));
            }
            ui.painter().fill(b, 14., Color::white(0.035 + h * 0.075));
            self.cover(
                ui,
                sub(b, 9., 8., 53., 53.),
                &item.art,
                item.kind == Artist,
                ic,
            );
            text(
                ui,
                sub(b, 78., 8., w - 232., 27.),
                &item.name,
                16.,
                Weight::Semibold,
                WHITE,
            );
            let subtitle = if item.subtitle.is_empty() {
                label.into()
            } else {
                format!("{label}   ·   {}", item.subtitle)
            };
            text(
                ui,
                sub(b, 78., 35., w - 232., 24.),
                &subtitle,
                14.,
                Weight::Regular,
                MUTED,
            );
            if item.pinned {
                ui.painter()
                    .icon(vec2(b.right() - 134., b.center().y), 18., Icon::Pin, ACCENT)
            }
            let u = match item.kind {
                LikedSongs => LIKED,
                YourEpisodes => "spotify:playlist:37i9dQZF1FgnTBfUlzkeKt",
                _ => &item.uri,
            };
            if item.kind != Folder {
                let pb = sub(b, w - 100., 16., 37., 37.);
                if interactive {
                    if play(ui, ("libplay", &item.uri), pb, self.playing(u), false) {
                        self.play_route(ui.ctx, Route::item(u))
                    }
                } else {
                    ui.painter().fill(pb, Corner::Capsule, Color::white(0.13));
                    ui.painter().icon(pb.center(), 18., Icon::Play, INK);
                }
            }
            if interactive {
                if secondary
                    || icon(
                        ui,
                        ("libmore", &item.uri),
                        sub(b, w - 53., 14., 41., 41.),
                        Icon::Ellipsis,
                        "Options",
                        false,
                    )
                {
                    self.popup(ui.ctx, Menu::library_item(item))
                }
                if clicked {
                    if item.kind == Folder {
                        self.go(Route::Library(u.into()))
                    } else {
                        self.open(ui.ctx, u)
                    }
                }
            } else {
                ui.painter().icon(
                    sub(b, w - 53., 14., 41., 41.).center(),
                    20.,
                    Icon::Ellipsis,
                    MUTED,
                );
            }
            ui.opacity = base_alpha;
        }
        let any_visible = next_slot > 0 || rows.iter().any(|(_, _, vis, _)| *vis > 0.01);
        if !any_visible {
            empty(
                ui,
                Icon::Library,
                "Nothing saved here yet",
                "Find something you like in Search.",
            )
        }
    }
    pub fn current(&self, u: &str) -> bool {
        self.audio.now_playing.as_ref().is_some_and(|t| t.uri == u)
    }
    pub fn playing(&self, u: &str) -> bool {
        self.audio.is_playing() && (self.current(u) || self.audio.is_context_active(u))
    }
    pub fn play_index(&mut self, name: &str, u: &str, ts: &[Track], idx: usize) {
        if ts.get(idx).is_some_and(|t| self.track_blocked(t)) {
            return;
        }
        if self.current(&ts[idx].uri)
            && self.audio.context_uri == u
            && self.audio.context_index == idx
        {
            self.toggle()
        } else {
            self.start(name, u, ts, idx)
        }
    }
    pub fn tracks(
        &mut self,
        ui: &mut Ui,
        name: &str,
        u: &str,
        ts: &[Track],
        editable: Option<&PlaylistPage>,
        limit: Option<usize>,
    ) {
        if ts.is_empty() {
            empty(
                ui,
                Icon::Music,
                "No tracks yet",
                "Open a song’s menu to add it to a playlist.",
            );
            return;
        }
        let w = ui.available_width();
        let album = w > 680.
            && !u.starts_with("spotify:album:")
            && ts
                .iter()
                .take(30)
                .any(|t| t.album.as_ref().is_some_and(|al| !al.name.is_empty()));
        let has_plays = ts.iter().any(|t| t.playcount.is_some());
        let plays = has_plays && if album { w >= 900. } else { w >= 700. };
        let title_w = if album {
            (w * 0.43 - 36.).max(120.)
        } else {
            w - 267. - if plays { 151. } else { 0. }
        };
        let head = row(ui, 28.);
        text(
            ui,
            sub(head, 14., 0., 20., 28.),
            "#",
            13.,
            Weight::Medium,
            FAINT,
        );
        text(
            ui,
            sub(head, 46., 0., 160., 28.),
            "Title",
            13.,
            Weight::Medium,
            FAINT,
        );
        if album {
            text(
                ui,
                sub(head, title_w + 119., 0., 120., 28.),
                "Album",
                13.,
                Weight::Medium,
                FAINT,
            )
        }
        if plays {
            center(
                ui,
                sub(head, w - 302., 0., 126., 28.),
                "Plays",
                13.,
                Weight::Medium,
                FAINT,
            );
        }
        ui.painter().icon(
            vec2(head.right() - 84., head.center().y),
            16.,
            Icon::Clock,
            FAINT,
        );
        ui.painter().fill(
            rect(head.left(), head.bottom(), w, 1.),
            0.,
            Color::white(0.1),
        );
        let n = limit.unwrap_or(ts.len()).min(ts.len());
        let area = row(ui, 60. * n as f32);
        let first = ((ui.clip.top() - area.top()) / 60.).floor().max(0.) as usize;
        let last = (((ui.clip.bottom() - area.top()) / 60.).ceil().max(0.) as usize).min(n);
        for i in first..last {
            let t = &ts[i];
            let b = sub(area, 0., 60. * i as f32, w, 58.);
            let id = ui.make_id(("track", limit, i, &t.uri));
            let source = || {
                editable.and_then(|l| {
                    l.uids
                        .get(i)
                        .filter(|x| !x.is_empty())
                        .map(|x| (u.to_owned(), x.clone()))
                })
            };
            self.v
                .right_target(ui.ctx, b, || Menu::track(t.clone(), source()));
            let (r, _) = hit(ui, id, b, &t.title);
            let on = self.current(&t.uri);
            let inside = r.hovered
                || ui
                    .ctx
                    .input
                    .pointer
                    .is_some_and(|p| b.contains(p) && ui.clip.contains(p));
            let hover = ui
                .ctx
                .animate_bool(id.with("row-hover"), inside, Tuning::new(0.26, 1.0));
            let active = ui
                .ctx
                .animate_bool(id.with("row-active"), on, Tuning::new(0.34, 1.0));
            ui.painter().fill(
                b,
                13.,
                Color::white(0.075 * hover).lerp(ACCENT.fade(0.115), active),
            );
            let index = sub(b, 0., 0., 39., 58.);
            let vis = hover.max(active).clamp(0., 1.);
            if vis > 0.01 {
                ui.painter().icon(
                    index.center(),
                    18.,
                    if on && self.audio.is_playing() {
                        Icon::Pause
                    } else {
                        Icon::Play
                    },
                    ACCENT.fade(vis),
                );
            }
            if vis < 0.99 {
                center(
                    ui,
                    index,
                    &(i + 1).to_string(),
                    13.,
                    Weight::Regular,
                    FAINT.fade(1. - vis),
                );
            }
            self.cover(ui, sub(b, 44., 7., 44., 44.), &t.art, false, Icon::Music);
            text(
                ui,
                sub(b, 102., 4., title_w, 26.),
                &t.title,
                15.5,
                Weight::Semibold,
                WHITE.lerp(ACCENT, active),
            );
            let artists = sub(b, 102., 29., title_w, 22.);
            let mut artist_targets = Vec::new();
            let artist_hit = artist_links(
                ui,
                id.with("artists"),
                artists,
                &t.artists,
                &t.artist_names,
                13.5,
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
            if let Some(al) = t.album.as_ref().filter(|_| album) {
                let album_w = (w - title_w - 295. - if plays { 140. } else { 0. }).max(60.);
                let a = sub(b, title_w + 119., 0., album_w, 58.);
                let (link, h) = hit(ui, id.with("album"), a, &al.name);
                text(ui, a, &al.name, 14., Weight::Regular, MUTED.lerp(WHITE, h));
                if link.clicked() && !al.uri.is_empty() {
                    self.open(ui.ctx, &al.uri)
                }
            }
            if plays {
                if let Some(n) = t.playcount {
                    center(
                        ui,
                        sub(b, w - 302., 0., 126., 58.),
                        &format_count(n),
                        13.,
                        Weight::Regular,
                        MUTED,
                    );
                }
            }
            if !local_files::is_local_uri(&t.uri)
                && icon(
                    ui,
                    id.with("like"),
                    sub(b, w - 164., 11., 36., 36.),
                    Icon::Heart,
                    "Save",
                    self.saved(&t.uri),
                )
            {
                self.like(ui.ctx, t)
            }
            center(
                ui,
                sub(b, w - 123., 0., 75., 58.),
                &format_ms(t.duration_ms),
                13.,
                Weight::Regular,
                MUTED,
            );
            let menu_open = matches!(
                &self.v.menu,
                Some(menus::Menu::Song(song, _)) if song.uri == t.uri
            );
            let dots_vis = ui
                .ctx
                .animate_bool(id.with("dots-vis"), inside || menu_open, Tuning::new(0.22, 1.0))
                .clamp(0., 1.);
            let old_opacity = ui.opacity;
            ui.opacity = old_opacity * dots_vis;
            let dots_clicked = icon(
                ui,
                id.with("dots"),
                sub(b, w - 42., 11., 36., 36.),
                Icon::Ellipsis,
                "Song options",
                false,
            );
            ui.opacity = old_opacity;
            if dots_clicked || (r.secondary_clicked && !artist_menu) {
                self.popup(ui.ctx, Menu::track(t.clone(), source()))
            }
            if r.clicked() {
                if let Route::Search(q) = &self.route {
                    let q = q.clone();
                    self.extra.remember(&q);
                    self.remember_history(recent_item_from_track(t));
                }
                if self.track_blocked(t) {
                    ui.ctx.toast(Some(Icon::Warning), "This artist is blocked.");
                } else {
                    self.play_index(name, u, ts, i)
                }
            }
        }
    }
    pub fn files(&mut self, ui: &mut Ui, ts: &[Track]) {
        title(ui, "Offline");
        para(
            ui,
            "MP3, M4A, AAC, FLAC, Ogg and WAV. Drop a folder here or choose one below.",
        );
        ui.horizontal(|ui| {
            if action(ui, "Add folder", Icon::Plus, true) {
                self.jobs.pick_folder()
            }
            if action(
                ui,
                if self.v.scanning {
                    "Scanning…"
                } else {
                    "Rescan"
                },
                Icon::Repeat,
                false,
            ) {
                self.scan()
            }
        });
        for (i, path) in self.prefs.local_folders.clone().iter().enumerate() {
            let a = row(ui, 36.);
            text(
                ui,
                sub(a, 0., 0., a.width() - 47., 36.),
                path,
                14.,
                Weight::Medium,
                MUTED,
            );
            if !self.v.scanning
                && icon(
                    ui,
                    ("remove", i),
                    sub(a, a.width() - 34., 1., 34., 34.),
                    Icon::Close,
                    "Remove folder from library",
                    false,
                )
            {
                self.prefs.local_folders.retain(|p| p != path);
                self.save();
                let root = PathBuf::from(path);
                let jobs = self.jobs.clone();
                self.v.scanning = true;
                let keep: Vec<_> = self.prefs.local_folders.iter().map(PathBuf::from).collect();
                tokio::task::spawn_blocking(move || {
                    let mut files = local_files::load_registry();
                    files.retain(|f| {
                        !f.path.starts_with(&root) || keep.iter().any(|k| f.path.starts_with(k))
                    });
                    jobs.send(Event::Scanned(local_files::save_registry(&files).is_ok()))
                });
            }
        }
        self.v.editing |= ui
            .search_field(&mut self.v.local_filter, "Filter offline songs")
            .focused;
        let q = self.v.local_filter.trim().to_lowercase();
        let filter: Vec<Track> = if q.is_empty() {
            vec![]
        } else {
            ts.iter()
                .filter(|t| {
                    t.title.to_lowercase().contains(&q)
                        || t.artist_names.to_lowercase().contains(&q)
                })
                .cloned()
                .collect()
        };
        let songs = if q.is_empty() { ts } else { &filter };
        if songs.is_empty() {
            empty(
                ui,
                Icon::Folder,
                "No matching files",
                "Add a music folder or adjust your search.",
            )
        } else {
            self.tracks(ui, "Offline", LOCAL, songs, None, None)
        }
    }
    pub fn settings(&mut self, ui: &mut Ui) {
        title(ui, "Settings");
        let a = row(ui, 94.);
        surface(ui, a, 23., 0.);
        if let Some(p) = self.pages.get(&Route::Profile).cloned() {
            if let Page::Profile(user) = p.as_ref() {
                self.cover(
                    ui,
                    sub(a, 15., 14., 66., 66.),
                    &user.avatar,
                    true,
                    Icon::User,
                );
                text(
                    ui,
                    sub(a, 98., 14., a.width() - 255., 36.),
                    &user.display_name,
                    22.,
                    Weight::Bold,
                    WHITE,
                );
                let status = if self.v.plan.is_empty() {
                    "Signed in with Spotify".into()
                } else {
                    format!(
                        "Spotify   ·   {}   ·   {}",
                        self.v.plan.to_uppercase(),
                        self.v.market
                    )
                };
                text(
                    ui,
                    sub(a, 98., 49., a.width() - 255., 25.),
                    &status,
                    14.,
                    Weight::Regular,
                    MUTED,
                )
            }
        } else {
            text(
                ui,
                a.shrink(18.),
                "Spotify account",
                19.,
                Weight::Semibold,
                WHITE,
            )
        }
        if pill(
            ui,
            "exit",
            sub(a, a.width() - 137., 28., 118., 38.),
            "Sign out",
            None,
            false,
        ) {
            self.popup(ui.ctx, Menu::Logout)
        }
        heading(ui, "Playback");
        let a = self.setting(ui, "Volume");
        self.volume(ui, a);
        let b = self.setting(ui, "Audio output");
        if pill(ui, "output", b, "Choose device", Some(Icon::Devices), false) {
            self.v.pane = Pane::AudioOutput;
            self.jobs.outputs()
        }
        self.equalizer(ui);
        let enabled = ui.enabled;
        if self.audio.context_uri == moodify_spotify::dj::URI {
            para(ui, "DJ controls the order of this set. Your playback settings return when you play something else.");
            ui.enabled = false;
        }
        let mut mode = match self.audio.repeat {
            RepeatMode::Off => 0,
            RepeatMode::Context => 1,
            RepeatMode::Track => 2,
        };
        let b = self.setting(ui, "Repeat");
        if ui
            .in_rect("rep", b, |ui| {
                ui.add(Segmented::new(&mut mode, &["Off", "All", "One"]).width(b.width()))
            })
            .changed()
        {
            self.set_repeat_active(
                [RepeatMode::Off, RepeatMode::Context, RepeatMode::Track][mode],
            )
        }
        if self.setting_switch(ui, "Shuffle", self.audio.shuffle) {
            self.toggle_shuffle_active()
        }
        if self.setting_switch(ui, "Auto-advance", self.audio.auto_advance) {
            self.player.set_auto_advance(!self.audio.auto_advance)
        }
        ui.enabled = enabled;
        // Where it cannot work it is off, whatever is saved.
        let blocked = self.no_canvas(ui.ctx);
        let enabled = ui.enabled;
        ui.enabled &= blocked.is_none();
        let on = self.extra.canvas && blocked.is_none();
        if self.setting_switch(ui, "Canvas in Now Playing and full screen", on) {
            self.extra.canvas ^= true;
            self.save();
        }
        ui.enabled = enabled;
        if let Some(why) = blocked {
            para(ui, why);
        }
        if self.setting_switch(ui, "Media keys", !self.extra.no_keys) {
            self.extra.no_keys ^= true
        }
        if !self.extra.no_keys {
            para(
                ui,
                if self.media.is_some() && !self.v.media_error {
                    "Media session ready"
                } else {
                    "Media session unavailable. Toggle to retry."
                },
            )
        }
        // Without an account it cannot be on, whatever is saved.
        let guest = self.jobs.guest;
        let on = !self.extra.no_connect && !guest;
        let enabled = ui.enabled;
        ui.enabled &= !guest;
        if self.setting_switch(ui, "Spotify Connect (beta)", on) {
            self.extra.no_connect ^= true;
            self.connect.enable(!self.extra.no_connect);
            self.save();
        }
        ui.enabled = enabled;
        if guest {
            para(ui, "Sign in with Spotify to use Connect.");
        } else if on {
            para(ui, &self.connect.status());
            para(
                ui,
                "Connect uses a private Spotify session, so Discord shows only Moodify.",
            );
        }
        heading(ui, "Appearance");
        if self.setting_switch(ui, "Blurred artwork", !self.extra.plain) {
            self.extra.plain ^= true
        }
        if self.setting_switch(ui, "Energy saver · 30 fps", self.extra.eco) {
            self.extra.eco ^= true
        }
        if self.setting_switch(ui, "Reduce motion", self.extra.reduce) {
            self.extra.reduce ^= true
        }
        if self.setting_switch(ui, "Compact sidebar", self.extra.compact) {
            self.extra.compact ^= true
        }
        heading(ui, "Lyrics");
        let b = self.setting(ui, "Text size");
        ui.in_rect("text-size", b, |ui| {
            ui.add(
                Segmented::new(&mut self.extra.lyric_size, &["Small", "Normal", "Large"])
                    .width(b.width()),
            )
        });
        if self.setting_switch(ui, "Progressive highlight", !self.extra.no_sweep) {
            self.extra.no_sweep ^= true
        }
        let b = self.setting(ui, "Timing adjustment");
        if icon(
            ui,
            "earlier",
            sub(b, 0., 0., 34., 34.),
            Icon::Minus,
            "Delay by 100 ms",
            false,
        ) {
            self.extra.offset = (self.extra.offset - 100).max(-5000)
        }
        if icon(
            ui,
            "later",
            sub(b, b.width() - 34., 0., 34., 34.),
            Icon::Plus,
            "Advance by 100 ms",
            false,
        ) {
            self.extra.offset = (self.extra.offset + 100).min(5000)
        }
        if pill(
            ui,
            "offset-reset",
            b.shrink2(vec2(42., 0.)),
            &format!("{:+} ms", self.extra.offset),
            None,
            false,
        ) {
            self.extra.offset = 0
        }
        heading(ui, "Discord Rich Presence");
        if self.setting_switch(ui, "Share listening activity", self.extra.discord) {
            self.extra.discord ^= true;
            // The connection stays: Discord answers a new one only after a while.
            if !self.extra.discord {
                if let Some(p) = &self.presence {
                    p.clear()
                }
            } else if self.presence.is_none() {
                self.presence = discord::spawn()
            }
            self.v.last_presence = None;
            self.save();
        }
        para(
            ui,
            if !self.extra.discord {
                "Sharing is off."
            } else if self.presence.as_ref().is_some_and(|p| p.connected()) {
                "Discord shows what you are listening to."
            } else if self.v.last_presence.is_none() {
                "Ready to share when you play music."
            } else {
                "Waiting for the Discord desktop app. It can take half a minute to answer."
            },
        );
        para(
            ui,
            "Uses the Moodify Discord application. The GitHub button is visible to other viewers; Discord hides it from your own profile.",
        );
        heading(ui, "Storage");
        let a = self.setting(ui, "Cache limit after restart");
        let limits = [128, 256, 512, 1024, 2048];
        let mut i = limits
            .iter()
            .position(|v| *v == self.prefs.audio_cache_limit_mb)
            .unwrap_or(2);
        if ui
            .in_rect("limit", a, |ui| {
                ui.add(Segmented::new(&mut i, &["128", "256", "512", "1G", "2G"]).width(a.width()))
            })
            .changed()
        {
            self.prefs.audio_cache_limit_mb = limits[i]
        }
        ui.horizontal(|ui| {
            if action(
                ui,
                &format!(
                    "Clear cache  ·  {} MB",
                    self.v.cache_bytes.unwrap_or(0) / 1048576
                ),
                Icon::Trash,
                false,
            ) {
                self.popup(ui.ctx, Menu::Clear)
            }
            if action(ui, "Offline", Icon::Folder, false) {
                self.go(Route::Files)
            }
        });
        heading(ui, "About Moodify");
        para(ui,"Space   Play / pause        Ctrl + ← / →   Previous / next        Ctrl + F   Search        L   Lyrics        Q   Queue        F11   Full screen        Esc   Close");
        let about = format!(
            "Moodify {} — a desktop music player. Not affiliated with Spotify AB, YouTube or Discord. PlayPlay resources by SpotiRip-Lossless, CC BY-NC-SA 4.0.",
            updater::CURRENT_VERSION
        );
        para(ui, &about);
        let u = row(ui, 42.);
        text(
            ui,
            sub(u, 2., 0., u.width() - 180., 42.),
            &self.updater.summary(),
            14.,
            Weight::Medium,
            MUTED,
        );
        if pill(
            ui,
            "check-update",
            sub(u, u.width() - 176., 2., 176., 38.),
            "Check for updates",
            Some(Icon::Download),
            false,
        ) {
            self.updater.check_now();
        }
        #[cfg(windows)]
        crate::setup::portable_action(ui, &mut self.setup_child);
        ui.hyperlink(
            "Licenses and credits",
            "https://github.com/Novencry/Moodify-Music-Streaming-plaform-Rust/blob/main/THIRD_PARTY.md",
        );
    }
    fn setting(&self, ui: &mut Ui, label: &str) -> Rect {
        let a = row(ui, 48.);
        let w = a.width();
        let size = (w * 0.47).min(266.);
        ui.painter().fill(a, 13., Color::white(0.044));
        text(
            ui,
            sub(a, 15., 0., w - size - 35., 48.),
            label,
            15.,
            Weight::Medium,
            WHITE,
        );
        sub(a, w - size - 14., 7., size, 34.)
    }
    fn setting_switch(&self, ui: &mut Ui, label: &str, mut value: bool) -> bool {
        let a = self.setting(ui, label);
        ui.in_rect(label, sub(a, a.width() - 56., 1., 56., 32.), |ui| {
            ui.add(Toggle::new(&mut value).scale(0.86))
        })
        .changed()
    }
}
