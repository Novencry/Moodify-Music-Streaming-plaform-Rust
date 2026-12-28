use super::*;
use changes::Change;
use menus::Menu;
const SEARCH_FILTERS: &[&str] = &[
    "All",
    "Tracks",
    "Albums",
    "Playlists",
    "Profiles",
    "Artists",
    "Podcasts & Shows",
    "Audiobooks",
    "Authors",
];
impl Desk {
    fn search_filters(&mut self, ui: &mut Ui) {
        let full = ui.available_width();
        let gap = 8.;
        let mut lines: Vec<Vec<(usize, f32)>> = Vec::new();
        let mut line = Vec::new();
        let mut used = 0.;
        for (i, label) in SEARCH_FILTERS.iter().enumerate() {
            let w = ui.ctx.measure(label, 13.5, Weight::Semibold).x + 26.;
            if !line.is_empty() && used + w > full {
                lines.push(std::mem::take(&mut line));
                used = 0.;
            }
            used += w + gap;
            line.push((i, w));
        }
        if !line.is_empty() {
            lines.push(line);
        }
        for line in lines {
            let r = row(ui, 34.);
            let mut x = r.left();
            for (i, w) in line {
                let b = rect(x, r.top() + 1., w, 32.);
                if pill(
                    ui,
                    ("search-filter", i),
                    b,
                    SEARCH_FILTERS[i],
                    None,
                    self.v.search_filter == i,
                ) {
                    self.v.search_filter = i;
                }
                x += w + gap;
            }
        }
        ui.space(2.);
    }
    pub fn page(&mut self, ui: &mut Ui, route: &Route, p: Option<&Page>) {
        if *route == Route::Settings {
            self.settings(ui);
            return;
        }
        if *route == Route::Downloads {
            // The queue is usable while the saved songs are still loading.
            self.downloads_page(ui, match p {
                Some(Page::Files(ts)) => ts,
                _ => &[],
            });
            return;
        }
        let Some(p) = p else {
            if let Some(err) = self.errors.get(route) {
                empty(ui, Icon::Wifi, "Couldn’t open this page", err);
                if action(ui, "Try again", Icon::Repeat, true) {
                    self.reload(route.clone())
                }
            } else if matches!(route, Route::Home(_)) {
                if let Some(prev) = self.v.home_prev.clone() {
                    self.home_header(ui, &prev);
                }
            }
            return;
        };
        match p {
            Page::Home(h) => self.home(ui, h),
            Page::Browse(cards) => {
                title(ui, "Search");
                heading(ui, "Browse all");
                let cols = (ui.available_width() / 220.).floor().max(2.) as usize;
                for chunk in cards.chunks(cols) {
                    let a = row(ui, 104.);
                    if !a.intersects(&ui.clip) {
                        continue;
                    }
                    let w = (a.width() + 12.) / cols as f32 - 12.;
                    for (i, c) in chunk.iter().enumerate() {
                        let b = sub(a, i as f32 * (w + 12.), 0., w, 104.);
                        let (r, h) = hit(ui, (&c.uri, &c.title), b, &c.title);
                        let col = Color::hex(c.color);
                        ui.painter().gradient(
                            b,
                            20.,
                            col.lerp(WHITE, 0.12 * h),
                            col.lerp(INK, 0.65),
                            vec2(0.6, 1.),
                        );
                        self.cover(
                            ui,
                            sub(b, w - 79., 19., 66., 66.),
                            &c.art,
                            false,
                            Icon::Music,
                        );
                        text(
                            ui,
                            sub(b, 14., 8., w - 96., 44.),
                            &c.title,
                            18.,
                            Weight::Bold,
                            WHITE,
                        );
                        if r.clicked() {
                            self.go(Route::Search(c.title.clone()))
                        }
                    }
                }
            }
            Page::Search(s, _spoken) => {
                self.search_filters(ui);
                let filter = self.v.search_filter.min(SEARCH_FILTERS.len() - 1);
                let mut any = false;
                match filter {
                    0 => {
                        if let Some(top) = &s.top {
                            any = true;
                            heading(ui, "Top result");
                            let a = row(ui, 94.);
                            match top {
                                TopResult::Card(c) => self.quick(ui, a, c),
                                TopResult::Track(t) => self.quick(ui, a, &as_card(t)),
                            }
                        }
                        if !s.tracks.is_empty() {
                            any = true;
                            heading(ui, "Songs");
                            self.tracks(ui, "Search", "", &s.tracks, None, Some(5))
                        }
                        for (n, (label, cards)) in [
                            ("Podcasts & shows", &s.podcasts),
                            ("Episodes", &s.episodes),
                            ("Audiobooks", &s.audiobooks),
                            ("Artists", &s.artists),
                            ("Albums", &s.albums),
                            ("Playlists", &s.playlists),
                            ("Profiles", &s.profiles),
                            ("Authors", &s.authors),
                        ]
                        .into_iter()
                        .enumerate()
                        {
                            if !cards.is_empty() {
                                any = true;
                                self.shelf(ui, label, cards, n + 1)
                            }
                        }
                        if s.tracks.len() > 5 {
                            heading(ui, "All songs");
                            self.tracks(ui, "Search", "", &s.tracks, None, None)
                        }
                    }
                    1 => {
                        if s.tracks.is_empty() {
                            empty(
                                ui,
                                Icon::Search,
                                "No tracks found",
                                "Try another filter or query.",
                            )
                        } else {
                            any = true;
                            heading(ui, &format!("Tracks  ·  {}", s.tracks.len()));
                            self.tracks(ui, "Search", "", &s.tracks, None, None)
                        }
                    }
                    2 => {
                        any = !s.albums.is_empty();
                        self.shelf(ui, &format!("Albums  ·  {}", s.albums.len()), &s.albums, 1)
                    }
                    3 => {
                        any = !s.playlists.is_empty();
                        self.shelf(ui, "Playlists", &s.playlists, 2)
                    }
                    4 => {
                        any = !s.profiles.is_empty();
                        self.shelf(ui, "Profiles", &s.profiles, 3)
                    }
                    5 => {
                        any = !s.artists.is_empty();
                        self.shelf(ui, "Artists", &s.artists, 4)
                    }
                    6 => {
                        any = !s.podcasts.is_empty() || !s.episodes.is_empty();
                        self.shelf(ui, "Podcasts & shows", &s.podcasts, 5);
                        self.shelf(ui, "Episodes", &s.episodes, 6)
                    }
                    7 => {
                        any = !s.audiobooks.is_empty();
                        self.shelf(ui, "Audiobooks", &s.audiobooks, 7)
                    }
                    _ => {
                        any = !s.authors.is_empty();
                        self.shelf(ui, "Authors", &s.authors, 8)
                    }
                }
                if !any && filter != 0 {
                    if filter == 2
                        || filter == 3
                        || filter == 4
                        || filter == 5
                        || filter == 6
                        || filter == 7
                        || filter == 8
                    {
                        let label = SEARCH_FILTERS[filter];
                        empty(
                            ui,
                            Icon::Search,
                            &format!("No results in {label}"),
                            "Try another filter or query.",
                        )
                    }
                }
                if filter == 0
                    && !any
                    && s.top.is_none()
                    && s.tracks.is_empty()
                    && s.artists.is_empty()
                    && s.albums.is_empty()
                    && s.playlists.is_empty()
                    && s.profiles.is_empty()
                    && s.podcasts.is_empty()
                    && s.audiobooks.is_empty()
                    && s.episodes.is_empty()
                    && s.authors.is_empty()
                {
                    empty(
                        ui,
                        Icon::Search,
                        "No results",
                        "Try another title or paste a Spotify link.",
                    )
                }
            }
            Page::Library(l) => self.library_page(ui, l),
            Page::List(l) => {
                let liked = l.uri == LIKED || route.uri() == LIKED;
                let meta = format!(
                    "{}   ·   {} songs   ·   {}",
                    l.owner,
                    l.total_tracks,
                    format_duration_long(l.total_ms)
                );
                self.hero(
                    ui,
                    if liked { "Collection" } else { "Playlist" },
                    &l.title,
                    &meta,
                    &l.art,
                    false,
                    false,
                    liked,
                );
                if !liked {
                    self.description(ui, &l.description)
                }
                self.controls(
                    ui,
                    &l.title,
                    &l.uri,
                    &l.tracks,
                    if liked {
                        None
                    } else {
                        Some(LibraryKind::Playlist)
                    },
                    &l.art,
                    l.owner == "You",
                );
                if !liked
                    && l.owner != "You"
                    && !l.owner.is_empty()
                    && l.owner != "Unknown"
                    && ui.link(&format!("View owner  ·  {}", l.owner)).clicked()
                {
                    self.go(Route::User(format!("spotify:user:{}", l.owner)))
                }
                self.tracks(
                    ui,
                    &l.title,
                    &l.uri,
                    &l.tracks,
                    (!liked && l.owner == "You").then_some(l),
                    None,
                )
            }
            Page::Album(a) => {
                self.hero(
                    ui,
                    "Album",
                    &a.title,
                    &format!(
                        "{}   ·   {}   ·   {} songs   ·   {}",
                        a.artist_names,
                        a.year,
                        a.tracks.len(),
                        format_duration_long(a.total_ms)
                    ),
                    &a.art,
                    false,
                    false,
                    false,
                );
                self.controls(
                    ui,
                    &a.title,
                    &a.uri,
                    &a.tracks,
                    Some(LibraryKind::Album),
                    &a.art,
                    false,
                );
                if !a.artists.is_empty() {
                    let ar = row(ui, 24.);
                    let mut targets = Vec::new();
                    let hit = artist_links(
                        ui,
                        ui.make_id(("album-artists", &a.uri)),
                        ar,
                        &a.artists,
                        &a.artist_names,
                        14.,
                        Weight::Medium,
                        MUTED,
                        &mut targets,
                    );
                    for (rect, artist) in targets {
                        self.v
                            .right_targets
                            .push((rect, Menu::artist(artist)));
                    }
                    if let Some(hit) = hit {
                        if hit.secondary {
                            self.popup(ui.ctx, Menu::artist(hit.artist));
                        } else {
                            self.open(ui.ctx, &hit.artist.uri);
                        }
                    }
                }
                self.tracks(ui, &a.title, &a.uri, &a.tracks, None, None);
                para(ui, &a.copyright)
            }
            Page::Artist(a) => {
                self.hero(
                    ui,
                    "Artist",
                    &a.name,
                    &format!(
                        "{} monthly listeners   ·   {} followers",
                        format_count(a.monthly_listeners),
                        format_count(a.followers)
                    ),
                    &a.art,
                    true,
                    a.verified,
                    false,
                );
                self.controls(
                    ui,
                    &a.name,
                    &a.uri,
                    &a.top_tracks,
                    Some(LibraryKind::Artist),
                    &a.art,
                    false,
                );
                heading(ui, "Popular");
                self.tracks(ui, &a.name, &a.uri, &a.top_tracks, None, None);
                self.shelf(ui, "Albums", &a.albums, 0);
                self.shelf(ui, "Singles & EPs", &a.singles, 1);
                if !a.bio.is_empty() {
                    heading(ui, "About");
                    para(ui, &strip_html(&a.bio))
                }
            }
            Page::Track(t) => {
                self.hero(
                    ui,
                    "Song",
                    &t.title,
                    &t.artist_names,
                    &t.art,
                    false,
                    false,
                    false,
                );
                self.controls(
                    ui,
                    &t.title,
                    &t.uri,
                    std::slice::from_ref(t),
                    None,
                    &t.art,
                    false,
                );
                self.tracks(ui, &t.title, &t.uri, std::slice::from_ref(t), None, None)
            }
            Page::Show(s, tracks) => {
                let a = &s.show;
                let book = a.is_audiobook;
                self.hero(
                    ui,
                    if book { "Audiobook" } else { "Podcast" },
                    &a.name,
                    &a.publisher,
                    &a.art,
                    false,
                    false,
                    false,
                );
                self.description(ui, &a.description);
                self.media_mode(ui);
                if self.v.video == 0 {
                    self.controls(
                        ui,
                        &a.name,
                        &a.uri,
                        tracks,
                        Some(if book {
                            LibraryKind::Audiobook
                        } else {
                            LibraryKind::Show
                        }),
                        &a.art,
                        false,
                    )
                }
                heading(
                    ui,
                    &format!(
                        "{}  ·  {}",
                        if book { "Chapters" } else { "Episodes" },
                        s.total_episodes
                    ),
                );
                for (i, e) in s.episodes.iter().enumerate() {
                    let b = row(ui, 82.);
                    if !ui.clip.intersects(&b) {
                        continue;
                    }
                    if let Some(track) = tracks.get(i) {
                        self.v
                            .right_target(ui.ctx, b, || Menu::track(track.clone(), None));
                    }
                    let (r, h) = hit(ui, &e.uri, b, &e.name);
                    surface(ui, b, 18., h);
                    self.cover(ui, sub(b, 9., 9., 64., 64.), &e.art, false, Icon::Mic);
                    text(
                        ui,
                        sub(b, 90., 10., b.width() - 162., 29.),
                        &e.name,
                        16.,
                        Weight::Semibold,
                        WHITE,
                    );
                    text(
                        ui,
                        sub(b, 90., 42., b.width() - 162., 24.),
                        &format!(
                            "{}   ·   {}   {}",
                            e.release_date.split('T').next().unwrap_or(""),
                            format_duration_long(e.duration_ms),
                            if e.is_video { "Audio + video" } else { "" }
                        ),
                        13.,
                        Weight::Regular,
                        MUTED,
                    );
                    if self.v.video == 0
                        && play(
                            ui,
                            ("play", i),
                            sub(b, b.width() - 57., 21., 40., 40.),
                            self.playing(&e.uri),
                            false,
                        )
                    {
                        self.play_index(&a.name, &a.uri, tracks, i)
                    }
                    if r.clicked() {
                        self.open(ui.ctx, &e.uri)
                    }
                    if r.secondary_clicked {
                        self.popup(ui.ctx, Menu::track(tracks[i].clone(), None))
                    }
                }
                self.paging(ui, s.next_offset, 40);
            }
            Page::Episode(e) => {
                self.hero(
                    ui,
                    "Episode / Chapter",
                    &e.name,
                    &format!(
                        "{}   ·   {}",
                        e.show_name,
                        format_duration_long(e.duration_ms)
                    ),
                    &e.art,
                    false,
                    false,
                    false,
                );
                if ui.link(&e.show_name).clicked() {
                    self.open(ui.ctx, &e.show_uri)
                }
                self.media_mode(ui);
                if self.v.video == 0 {
                    let t = e.as_track();
                    ui.horizontal(|ui| {
                        if action(
                            ui,
                            if self.playing(&e.uri) {
                                "Pause"
                            } else {
                                "Play audio"
                            },
                            if self.playing(&e.uri) {
                                Icon::Pause
                            } else {
                                Icon::Play
                            },
                            true,
                        ) {
                            if self.current(&e.uri) {
                                self.toggle()
                            } else {
                                self.single(&t)
                            }
                        }
                        if action(ui, "Add to queue", Icon::Queue, false) {
                            self.queue_track_active(&t, false);
                            ui.ctx.toast(Some(Icon::Check), "Added to queue")
                        }
                    });
                    if self.current(&e.uri) {
                        let b = row(ui, 36.);
                        self.progress(ui, b)
                    }
                    if !e.playable {
                        para(
                            ui,
                            "Access to this title may require a separate purchase or subscription.",
                        )
                    }
                }
                para(ui, &strip_html(&e.description))
            }
            Page::Recent(s) => {
                title(ui, "Recents");
                for (n, item) in s.items.iter().enumerate() {
                    let a = row(ui, 63.);
                    if !a.intersects(&ui.clip) {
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
                    self.v.right_target(ui.ctx, a, menu);
                    let (r, h) = hit(ui, ("recent", n), a, &item.title);
                    ui.painter().fill(a, 14., Color::white(0.08 * h));
                    self.cover(
                        ui,
                        sub(a, 6., 6., 51., 51.),
                        &item.art,
                        item.kind == EntityKind::Artist,
                        Icon::Music,
                    );
                    text(
                        ui,
                        sub(a, 72., 4., a.width() - 260., 28.),
                        &item.title,
                        16.,
                        Weight::Semibold,
                        WHITE,
                    );
                    text(
                        ui,
                        sub(a, 72., 32., a.width() - 260., 22.),
                        &item.subtitle,
                        14.,
                        Weight::Regular,
                        MUTED,
                    );
                    text(
                        ui,
                        sub(a, a.width() - 171., 0., 106., 63.),
                        item.added_at.split('T').next().unwrap_or(""),
                        13.,
                        Weight::Medium,
                        MUTED,
                    );
                    if play(
                        ui,
                        ("recent-play", n),
                        sub(a, a.width() - 47., 12., 38., 38.),
                        self.playing(&item.uri),
                        false,
                    ) {
                        self.play_route(ui.ctx, Route::item(&item.uri))
                    }
                    if r.clicked() {
                        self.open(ui.ctx, &item.uri)
                    }
                    if r.secondary_clicked {
                        self.popup(ui.ctx, menu())
                    }
                }
                self.paging(ui, s.next_offset, 50)
            }
            Page::Files(ts) => self.files(ui, ts),
            Page::User(p) => self.user_page(ui, p),
            _ => (),
        }
    }
    fn user_page(&mut self, ui: &mut Ui, p: &UserProfileView) {
        let w = ui.available_width();
        let z = (w * 0.17).clamp(118., 178.);
        let hero = row(ui, z + 16.);
        if hero.intersects(&ui.clip) {
            let pic = rect(hero.left() + 3., hero.top() + 4., z, z);
            if !self.v.rendering_old {
                self.v.hero_current = Some((self.route.clone(), pic));
                if let Some(b) = self.v.morph_back.as_mut() {
                    if b.dest == self.route && b.hero.is_none() {
                        b.hero = Some(pic);
                    }
                }
            }
            if !self.morph_hides_hero(ui.ctx.time) {
                let draw = self.reveal_hero_rect(ui, pic);
                self.cover(ui, draw, &p.image, true, Icon::User);
            }
            let x = pic.right() + 26.;
            let iw = (hero.right() - x).max(120.);
            text(
                ui,
                rect(x, pic.top(), iw, 22.),
                "PROFILE",
                12.,
                Weight::Bold,
                ACCENT,
            );
            let name = if p.display_name.is_empty() {
                p.username.as_str()
            } else {
                p.display_name.as_str()
            };
            text(
                ui,
                rect(x, pic.top() + 23., iw, 54.),
                name,
                38.,
                Weight::Bold,
                WHITE,
            );
            text(
                ui,
                rect(x, pic.top() + 80., iw, 24.),
                &format!(
                    "{} public playlists   ·   {} followers   ·   {} following",
                    format_count(
                        p.total_public_playlists
                            .max(p.public_playlists.len() as u64)
                    ),
                    format_count(p.followers),
                    format_count(p.following)
                ),
                14.5,
                Weight::Medium,
                MUTED,
            );
            let mut extra = String::new();
            if !p.pronouns.is_empty() {
                extra.push_str(&p.pronouns);
            }
            if !p.location.is_empty() {
                if !extra.is_empty() {
                    extra.push_str("   ·   ");
                }
                extra.push_str(&p.location);
            }
            if !extra.is_empty() {
                text(
                    ui,
                    rect(x, pic.top() + 108., iw, 22.),
                    &extra,
                    13.5,
                    Weight::Regular,
                    MUTED,
                );
            }
            if !p.is_current_user {
                let on = p.is_following;
                if pill(
                    ui,
                    ("user-follow", &p.uri),
                    rect(x, pic.top() + 136., 126., 38.),
                    if on { "Following" } else { "Follow" },
                    Some(if on { Icon::Check } else { Icon::Plus }),
                    on,
                ) {
                    let uri = if !p.uri.is_empty() {
                        p.uri.clone()
                    } else if let Route::User(u) = &self.route {
                        u.clone()
                    } else {
                        String::new()
                    };
                    if !uri.is_empty() {
                        self.change(ui.ctx, Change::Follow(uri, !on));
                    }
                }
            }
        }
        let bio = strip_html(&p.bio);
        if !bio.is_empty() {
            ui.styled_text(&bio, TextStyle::new(14.).wrap(w.min(860.)), MUTED);
            ui.space(4.);
        }
        if p.public_playlists.is_empty() {
            heading(ui, "Public playlists");
            para(ui, "No public playlists to show.");
        } else {
            self.shelf(
                ui,
                &format!(
                    "Public playlists  ·  {}",
                    p.total_public_playlists
                        .max(p.public_playlists.len() as u64)
                ),
                &p.public_playlists,
                0,
            );
        }
        if !p.followers_list.is_empty() {
            self.shelf(ui, "Followers", &p.followers_list, 1);
        }
        if !p.following_list.is_empty() {
            self.shelf(ui, "Following", &p.following_list, 2);
        }
        if !p.recent_artists.is_empty() {
            self.shelf(ui, "Recently played", &p.recent_artists, 3);
        }
    }
    fn paging(&mut self, ui: &mut Ui, next: Option<u64>, size: u64) {
        let (u, n) = match &self.route {
            Route::Item(u, n) => (u.clone(), *n),
            Route::Recents(n) => (String::new(), *n),
            _ => return,
        };
        let route = |i| {
            if u.is_empty() {
                Route::Recents(i)
            } else {
                Route::Item(u.clone(), i)
            }
        };
        ui.horizontal(|ui| {
            if n > 0 && action(ui, "Previous", Icon::ChevronLeft, false) {
                self.go(route(n.saturating_sub(size)))
            }
            if let Some(k) = next.filter(|k| *k > n) {
                if action(ui, "Next page", Icon::ChevronRight, true) {
                    self.go(route(k))
                }
            }
        });
    }
    fn media_mode(&mut self, ui: &mut Ui) {
        ui.add(Segmented::new(&mut self.v.video, &["Audio", "Video"]).width(216.));
        if self.v.video == 1 {
            empty(
                ui,
                Icon::Camera,
                "Video stream unavailable",
                "Widevine video isn’t supported. Choose Audio to listen.",
            )
        }
    }
    fn description(&mut self, ui: &mut Ui, html: &str) {
        if html.is_empty() {
            return;
        }
        let id = ui.make_id("details");
        let desc = strip_html(html);
        let open = self.v.descriptions.contains(&id);
        let long = desc.chars().count() > 174;
        para(ui, &if open { desc } else { ellipsize(&desc, 174) });
        if long
            && ui
                .link(if open { "Show less" } else { "Read more" })
                .clicked()
        {
            if open {
                self.v.descriptions.remove(&id);
            } else {
                self.v.descriptions.insert(id);
            }
        }
    }
    fn hero(
        &mut self,
        ui: &mut Ui,
        kind: &str,
        name: &str,
        meta: &str,
        art: &ImageSet,
        round: bool,
        verified: bool,
        liked: bool,
    ) {
        let z = (ui.available_width() * 0.22).clamp(136., 213.);
        let a = row(ui, z + 16.);
        if !ui.clip.intersects(&a) {
            return;
        }
        let cover = sub(a, 3., 6., z, z);
        if !self.v.rendering_old {
            self.v.hero_current = Some((self.route.clone(), cover));
            if let Some(b) = self.v.morph_back.as_mut() {
                if b.dest == self.route && b.hero.is_none() {
                    b.hero = Some(cover);
                }
            }
        }
        if !self.morph_hides_hero(ui.ctx.time) {
            let draw = self.reveal_hero_rect(ui, cover);
            self.cover(
                ui,
                draw,
                art,
                round,
                if liked { Icon::Heart } else { Icon::Music },
            );
        }
        let b = sub(
            a,
            z + 30.,
            a.height() * 0.5 - 62.,
            a.width() - z - 42.,
            124.,
        );
        text(
            ui,
            sub(b, 0., 0., b.width(), 22.),
            &kind.to_uppercase(),
            12.,
            Weight::Bold,
            ACCENT,
        );
        let fs = (b.width() / 13.)
            .clamp(26., 50.)
            .min((b.width() / ui.ctx.measure(name, 40., Weight::Bold).x * 40.).max(26.));
        text(
            ui,
            sub(b, 0., 23., b.width(), 68.),
            name,
            fs,
            Weight::Bold,
            WHITE,
        );
        if verified {
            let name_w = ui.ctx.measure(name, fs, Weight::Bold).x;
            if name_w + fs * 1.3 <= b.width() {
                verified_badge(
                    ui,
                    vec2(b.left() + name_w + fs * 0.55, b.top() + 23. + 34.),
                    fs * 0.86,
                );
            }
        }
        text(
            ui,
            sub(b, 0., 94., b.width(), 26.),
            meta,
            15.,
            Weight::Medium,
            MUTED,
        )
    }
    fn controls(
        &mut self,
        ui: &mut Ui,
        name: &str,
        u: &str,
        ts: &[Track],
        kind: Option<LibraryKind>,
        art: &ImageSet,
        own: bool,
    ) {
        let on = self.audio.is_context_active(u);
        let a = row(ui, 58.);
        if !ts.is_empty() {
            if play(
                ui,
                "context",
                sub(a, 0., 4., 50., 50.),
                on && self.audio.is_playing(),
                on && self.audio.audio_loading,
            ) {
                if on {
                    self.toggle()
                } else {
                    self.start(name, u, ts, 0)
                }
            }
            if icon(
                ui,
                "random",
                sub(a, 62., 7., 44., 44.),
                Icon::Shuffle,
                "Shuffle",
                self.audio.shuffle,
            ) {
                if on {
                    self.toggle_shuffle_active()
                } else {
                    self.player.set_shuffle(true);
                    self.start(name, u, ts, ui.ctx.frame as usize % ts.len())
                }
            }
            // Download whole album/playlist for offline listening.
            let dl_x = if own { 118. } else { 262. };
            if matches!(kind, Some(LibraryKind::Album | LibraryKind::Playlist))
                && icon(
                    ui,
                    "download-all",
                    sub(a, dl_x, 7., 44., 44.),
                    Icon::Download,
                    "Download for offline listening",
                    false,
                )
            {
                self.download(ui.ctx, name, ts);
            }
        }
        if let Some(k) = kind {
            if !own {
                let saved = self.saved(u);
                let follow = matches!(k, LibraryKind::Artist | LibraryKind::Show);
                let label = match (follow, saved) {
                    (true, true) => "Following",
                    (true, false) => "Follow",
                    (false, true) => "Saved",
                    (false, false) => "Save",
                };
                if pill(
                    ui,
                    "save",
                    sub(a, 118., 10., 132., 38.),
                    label,
                    Some(if saved { Icon::Check } else { Icon::Plus }),
                    saved,
                ) {
                    self.change(
                        ui.ctx,
                        Change::Save(
                            LibraryItem {
                                name: name.into(),
                                uri: u.into(),
                                kind: k,
                                art: art.clone(),
                                ..Default::default()
                            },
                            !saved,
                        ),
                    )
                }
            }
        }
        if icon(
            ui,
            "more",
            sub(a, a.width() - 46., 7., 44., 44.),
            Icon::Ellipsis,
            "More options",
            false,
        ) {
            self.popup(ui.ctx, Menu::Details(u.into(), name.into(), own))
        }
    }
    fn home_header(&mut self, ui: &mut Ui, h: &HomeData) {
        let a = row(ui, 52.);
        let titlew = ui.ctx.measure(&h.greeting, 35., Weight::Bold).x;
        let compact = titlew + 390. > a.width();
        text(ui, a, &h.greeting, 35., Weight::Bold, WHITE);
        let b = if compact { row(ui, 36.) } else { a };
        let mut right = b.right();
        let active = match &self.route {
            Route::Home(f) => f.clone(),
            _ => String::new(),
        };
        let mut chips: Vec<_> = h
            .chips
            .iter()
            .map(|c| (c.id.as_str(), c.label.as_str()))
            .collect();
        if !chips
            .iter()
            .any(|(id, label)| id.is_empty() || label.eq_ignore_ascii_case("All"))
        {
            chips.insert(0, ("", "All"))
        }
        let old_idx = chips
            .iter()
            .position(|(id, label)| *id == active || (active.is_empty() && *label == "All"));
        let mut pick: Option<(String, f32)> = None;
        for (idx, (id, label)) in chips.iter().enumerate().rev() {
            let w = ui.ctx.measure(label, 14., Weight::Semibold).x + 32.;
            if right - w < b.left() + if compact { 0. } else { titlew + 15. } {
                break;
            }
            let on = active == *id || (active.is_empty() && *label == "All");
            if pill(
                ui,
                ("chip", *id),
                rect(right - w, b.center().y - 17., w, 34.),
                label,
                None,
                on,
            ) && !on
            {
                let dir = if old_idx.is_none_or(|old| idx >= old) {
                    1.
                } else {
                    -1.
                };
                pick = Some(((*id).to_string(), dir));
            }
            right -= w + 8.;
        }
        if let Some((id, dir)) = pick {
            let target = Route::Home(id);
            let wait_for_load = !self.pages.contains_key(&target);
            self.v.home_prev = Some(h.clone());
            self.v.home_dir = dir;
            self.v.home_fade_only = wait_for_load;
            // Start at zero progress for the rest of this frame, otherwise the
            // old body keeps drawing with ease=1 and clears `home_prev` before
            // the new facet ever gets its transition frame.
            self.v.home_at = ui.ctx.time;
            self.v.home_pending = true;
            self.v.next_transition = Some(Transition::None);
            self.go(target);
        }
    }
    fn home_sections(&mut self, ui: &mut Ui, h: &HomeData) {
        let width = ui.available_width();
        let first = &h.sections[0];
        let cols = (width / 285.).floor().clamp(2., 4.) as usize;
        let cols = cols.min(first.cards.len().max(1));
        let n = first.cards.len().min(cols * 2);
        let w = (width + 12.) / cols as f32 - 12.;
        for chunk in first.cards[..n].chunks(cols) {
            let b = row(ui, 65.);
            if ui.clip.intersects(&b) {
                for (i, c) in chunk.iter().enumerate() {
                    self.quick(ui, sub(b, i as f32 * (w + 12.), 0., w, 65.), c)
                }
            }
        }
        ui.space(5.);
        for (i, s) in h.sections.iter().enumerate().skip(1) {
            self.shelf(ui, &s.title, &s.cards, i)
        }
    }
    fn home_layer(
        &mut self,
        ui: &mut Ui,
        h: &HomeData,
        off: Vec2,
        alpha: f32,
        top: f32,
        w: f32,
        tag: u8,
    ) -> f32 {
        let (layer, id, clip, mask, opacity, surface) =
            (ui.layer, ui.id, ui.clip, ui.mask, ui.opacity, ui.surface);
        let mut dui = Ui::new(
            ui.ctx,
            layer,
            id.with(("home-layer", tag)),
            rect(ui.max_rect.min.x + off.x, top + off.y, w, 6000.),
        );
        dui.clip = clip;
        dui.mask = mask;
        dui.opacity = opacity * alpha;
        dui.surface = surface;
        dui.spacing = ui.spacing;
        dui.enabled = tag == 1;
        // The outgoing body only crossfades/slides; a fresh-facet page-load
        // reveal must not re-hide the old cards while they fade out.
        let entered = self.v.entered;
        if tag == 0 {
            self.v.entered = f64::NEG_INFINITY;
        }
        if !h.sections.is_empty() {
            self.home_sections(&mut dui, h);
        }
        self.v.entered = entered;
        dui.used().height()
    }
    fn morph_hides_hero(&self, now: f64) -> bool {
        self.v.cover_morph.as_ref().is_some_and(|m| {
            if m.reverse {
                self.v.rendering_old
            } else if !self.v.rendering_old && m.dest_route == self.route {
                let x = if m.at >= 0. {
                    ((now - m.at).max(0.) / MORPH_DURATION).clamp(0., 1.) as f32
                } else {
                    0.
                };
                let fade = if self.v.page_in_at > 0. {
                    ((now - self.v.page_in_at) / MORPH_DURATION).clamp(0., 1.) as f32
                } else {
                    x
                };
                fade < 0.999
            } else {
                false
            }
        })
    }
    fn morph_target_rect(body: Rect, route: &Route) -> Rect {
        if matches!(route, Route::User(_)) {
            let z = (body.width() * 0.17).clamp(118., 178.);
            rect(body.left() + 3., body.top() + 26. + 4., z, z)
        } else {
            let z = (body.width() * 0.22).clamp(136., 213.);
            rect(body.left() + 3., body.top() + 26. + 6., z, z)
        }
    }
    pub(crate) fn morph_open(
        &mut self,
        route: Route,
        art: ImageSet,
        round: bool,
        fallback: Icon,
        from: Rect,
    ) -> bool {
        if !matches!(route, Route::Item(_, _) | Route::User(_)) || route == self.route {
            return false;
        }
        let origin = self.route.clone();
        self.v.cover_morph = Some(CoverMorph {
            art: art.clone(),
            round,
            fallback,
            from,
            to: Rect::default(),
            dest_route: route.clone(),
            at: -1.,
            reverse: false,
        });
        self.v.morph_back = Some(MorphBack {
            origin,
            dest: route.clone(),
            art,
            round,
            fallback,
            card: from,
            hero: None,
        });
        self.v.next_transition = Some(Transition::Morph);
        self.go(route);
        true
    }
    fn morph_card(
        &mut self,
        _ctx: &mut Context,
        c: &Card,
        cover: Rect,
        fallback: Icon,
    ) -> bool {
        if c.track.is_some() {
            return false;
        }
        let Some(route) = Route::link(&c.uri) else {
            return false;
        };
        if !matches!(route, Route::Item(_, _) | Route::User(_)) || route == self.route {
            return false;
        }
        if let Route::Search(q) = &self.route {
            let q = q.clone();
            self.extra.remember(&q);
            self.remember_history(recent_item_from_card(c));
        }
        self.morph_open(route, c.art.clone(), c.round, fallback, cover)
    }
    fn reveal_hero_rect(&self, ui: &mut Ui, a: Rect) -> Rect {
        if self.v.rendering_old
            || self.extra.reduce
            || !matches!(self.v.transition, Transition::Reveal)
            || self.v.entered < 0.
        {
            return a;
        }
        let age = (ui.ctx.time - self.v.entered) as f32;
        let v = (age / SPINNER_FADE as f32).clamp(0., 1.);
        let e = 1. - (1. - v).powi(3);
        if e < 1. {
            ui.ctx.request_repaint();
        }
        let scale = 0.94 + 0.06 * e;
        let c = a.center() + vec2(16. * (1. - e), 0.);
        Rect::from_center_size(c, vec2(a.width() * scale, a.height() * scale))
    }
    pub(crate) fn draw_cover_morph(&mut self, ui: &mut Ui, body: Rect, page_ready: bool) {
        if self.extra.reduce {
            self.v.cover_morph = None;
            return;
        }
        if let Some(m) = &mut self.v.cover_morph {
            if m.at < 0. {
                m.at = ui.ctx.time;
            }
            if !m.reverse && m.to.width() < 1. {
                m.to = Self::morph_target_rect(body, &m.dest_route);
            }
        } else {
            return;
        }
        let m = self.v.cover_morph.clone().unwrap();
        let target = m.to;
        let x = ((ui.ctx.time - m.at).max(0.) / MORPH_DURATION).clamp(0., 1.) as f32;
        let late_page = self.v.page_in_at > 0.0;
        let fade_t = if page_ready {
            if late_page {
                ((ui.ctx.time - self.v.page_in_at) / MORPH_DURATION).clamp(0., 1.) as f32
            } else {
                x
            }
        } else {
            0.
        };
        if page_ready && late_page && fade_t < 1. {
            ui.ctx.request_repaint();
        }
        if x < 1. {
            ui.ctx.request_repaint();
        }
        let e = 1. - (1. - x).powi(3);
        let lerp = |a: f32, b: f32| a + (b - a) * e;
        let a = Rect {
            min: vec2(lerp(m.from.min.x, target.min.x), lerp(m.from.min.y, target.min.y)),
            max: vec2(lerp(m.from.max.x, target.max.x), lerp(m.from.max.y, target.max.y)),
        };
        let _ = fade_t;
        self.morph_cover(ui, a, &m.art, m.round, m.fallback, 1.);
    }
    fn home(&mut self, ui: &mut Ui, h: &HomeData) {
        if self.v.home_pending {
            self.v.home_at = if self.v.home_fade_only {
                self.v.loading_done.unwrap_or(ui.ctx.time)
            } else {
                ui.ctx.time
            };
            self.v.home_pending = false;
        }
        self.home_header(ui, h);
        if h.sections.is_empty() {
            self.v.home_prev = None;
            empty(
                ui,
                Icon::Music,
                "Nothing here yet",
                "Explore Search or refresh Home.",
            );
            return;
        }
        let w = ui.available_width();
        let top = ui.next_pos().y;
        let reduce = self.extra.reduce;
        let switching = self.v.home_prev.is_some();
        let fade_only = switching && self.v.home_fade_only;
        let t = if switching && !reduce {
            ((ui.ctx.time - self.v.home_at) / 0.24).clamp(0., 1.) as f32
        } else {
            1.
        };
        if t < 1. {
            ui.ctx.request_repaint();
        }
        let dir = if self.v.home_dir == 0. {
            1.
        } else {
            self.v.home_dir
        };
        let ease_out = |x: f32| {
            let x = x.clamp(0., 1.);
            1. - (1. - x).powi(3)
        };
        let eased = ease_out(t);
        // Never draw the previous facet body under the new facet header:
        // a cached facet swaps immediately (with a slight slide), while a
        // facet that had to load fades in only after the spinner finishes.
        let new_alpha = if switching && !reduce {
            if fade_only {
                ease_out(t)
            } else {
                0.84 + 0.16 * eased
            }
        } else {
            1.
        };
        let new_off = if switching && !reduce && !fade_only {
            dir * 12. * (1. - eased)
        } else {
            0.
        };
        let entered = self.v.entered;
        if switching {
            // The whole facet animates; skip the per-card page reveal on top.
            self.v.entered = f64::NEG_INFINITY;
        }
        let new_h = self.home_layer(ui, h, vec2(new_off, 0.), new_alpha, top, w, 1);
        self.v.entered = entered;
        ui.allocate(vec2(w, new_h));
        if t >= 1. {
            self.v.home_prev = None;
            self.v.home_fade_only = false;
        }
    }
    fn choose(&mut self, ctx: &mut Context, c: &Card, autoplay: bool) {
        if let Route::Search(q) = &self.route {
            let q = q.clone();
            self.extra.remember(&q);
            self.remember_history(recent_item_from_card(c));
        }
        if let Some(t) = &c.track {
            if self.current(&t.uri) {
                self.toggle()
            } else if self.track_blocked(t) {
                ctx.toast(Some(Icon::Warning), "This artist is blocked.");
            } else {
                let page = self.pages.get(&self.route).cloned();
                let context =
                    page.as_deref()
                        .and_then(Page::playback)
                        .and_then(|(label, uri, tracks)| {
                            let idx = tracks.iter().position(|x| x.uri == t.uri)?;
                            (tracks.len() > 1)
                                .then(|| (label.to_string(), uri.to_string(), tracks.to_vec(), idx))
                        });
                if let Some((label, uri, ts, idx)) = context {
                    self.start(&label, &uri, &ts, idx);
                } else {
                    self.single(t);
                }
            }
        } else if autoplay {
            if let Some(r) = Route::link(&c.uri) {
                self.play_route(ctx, r)
            } else if c.uri.starts_with("spotify:author:") || c.uri.starts_with("spotify:genre:") {
                self.go(Route::Search(c.title.clone()))
            } else {
                self.open(ctx, &c.uri)
            }
        } else if c.uri.starts_with("spotify:author:") || c.uri.starts_with("spotify:genre:") {
            self.go(Route::Search(c.title.clone()));
        } else {
            self.open(ctx, &c.uri)
        }
    }
    fn card_menu(&mut self, ctx: &mut Context, c: &Card) {
        let menu = Self::card_target(c);
        self.popup(ctx, menu)
    }
    fn reveal(&self, ui: &mut Ui, a: Rect) -> f32 {
        if self.extra.reduce {
            return 1.;
        }
        let age = (ui.ctx.time - self.v.entered) as f32;
        let dx = ((a.center().x - ui.clip.center().x) / ui.clip.width().max(1.)).abs();
        let dy = ((a.center().y - ui.clip.top()) / ui.clip.height().max(1.)).clamp(0., 1.);
        let f = 1. - (1. - ((age - dx * 0.18 - dy * 0.10) / 0.31).clamp(0., 1.)).powi(3);
        if f < 1. {
            ui.ctx.request_repaint();
            ui.opacity *= f
        }
        f
    }
    fn card_play(&self, ui: &mut Ui, id: Id, b: Rect, c: &Card, h: f32) -> bool {
        // Register the same target on every frame, even when the overlay is transparent.
        let u = if c.uri == LIKED_SONGS_URI {
            LIKED
        } else {
            &c.uri
        };
        let on = self.playing(u);
        let busy = self.v.pending_play.as_ref().is_some_and(|r| r.uri() == u);
        let old = ui.opacity;
        let key = id.with("play-overlay");
        if !busy && !on && !ui.ctx.shows_focus(ui.make_id(key)) {
            ui.opacity *= h
        }
        let clicked = play(ui, key, b, on, busy);
        ui.opacity = old;
        clicked
    }
    fn card_target(c: &Card) -> Menu {
        if let Some(t) = &c.track {
            Menu::track(t.clone(), None)
        } else if c.kind == EntityKind::Artist || c.uri.starts_with("spotify:artist:") {
            Menu::artist(ArtistRef {
                uri: c.uri.clone(),
                name: c.title.clone(),
            })
        } else {
            Menu::Details(c.uri.clone(), c.title.clone(), false)
        }
    }

    fn quick(&mut self, ui: &mut Ui, a: Rect, c: &Card) {
        self.v.right_target(ui.ctx, a, || Self::card_target(c));
        let (r, _) = hit(ui, ("quick", &c.uri), a, &c.title);
        let h = card_hover(ui, &r);
        let d = press(ui, &r);
        let opacity = ui.opacity;
        let reveal = self.reveal(ui, a);
        let b = a.translate(vec2(0., d - 2. * h + 8. * (1. - reveal)));
        surface(ui, b, 17., h);
        let z = b.height() - 10.;
        let fallback = if c.uri == COLLECTION_TRACKS_URI || c.uri == LIKED_SONGS_URI {
            Icon::Heart
        } else {
            Icon::Music
        };
        self.cover(ui, sub(b, 5., 5., z, z), &c.art, c.round, fallback);
        let width = b.width() - z - 34. - 35.;
        text(
            ui,
            sub(b, z + 17., b.height() * 0.5 - 22., width, 25.),
            &c.title,
            15.5,
            Weight::Semibold,
            WHITE,
        );
        let subtitle = if c.subtitle.is_empty() {
            format!("{:?}", c.kind)
        } else {
            strip_html(&c.subtitle)
        };
        text(
            ui,
            sub(b, z + 17., b.height() * 0.5 + 3., width, 20.),
            &subtitle,
            13.,
            Weight::Regular,
            MUTED,
        );
        if self.card_play(
            ui,
            r.id,
            sub(a, a.width() - 43., a.height() * 0.5 - 17., 34., 34.),
            c,
            h.max(0.82),
        ) {
            self.choose(ui.ctx, c, true)
        }
        ui.opacity = opacity;
        if r.clicked()
            && !self.morph_card(ui.ctx, c, sub(b, 5., 5., z, z), fallback)
        {
            self.choose(ui.ctx, c, false)
        }
        if r.secondary_clicked {
            self.card_menu(ui.ctx, c)
        }
    }
    fn shelf<C: std::borrow::Borrow<Card>>(
        &mut self,
        ui: &mut Ui,
        label: &str,
        cards: &[C],
        number: usize,
    ) {
        if cards.is_empty() {
            return;
        }
        let header = row(ui, 41.);
        let count = (header.width() / 166.).floor().clamp(3., 10.) as usize;
        let gap = 18.;
        let w = (header.width() + gap) / count as f32 - gap;
        let a = row(ui, w + 59.);
        if !header.union(a).intersects(&ui.clip) {
            return;
        }
        let id = ui.make_id(("shelf", number));
        text(
            ui,
            sub(header, 0., 0., header.width() - 96., 41.),
            label,
            23.,
            Weight::Bold,
            WHITE,
        );
        let index = self.v.shelves.entry(id).or_default();
        let max = cards.len().saturating_sub(count);
        *index = (*index).min(max);
        if max > 0 {
            for (i, ic) in [Icon::ChevronLeft, Icon::ChevronRight]
                .into_iter()
                .enumerate()
            {
                let b = sub(header, header.width() - 76. + i as f32 * 41., 3., 34., 34.);
                surface(ui, b, 17., 0.);
                if icon(
                    ui,
                    (id, i),
                    b,
                    ic,
                    if i == 0 { "Previous" } else { "Next" },
                    false,
                ) {
                    *index = if i == 0 {
                        index.saturating_sub(count)
                    } else {
                        (*index + count).min(max)
                    }
                }
            }
        }
        let scroll = ui
            .ctx
            .animate(id.with("swipe"), *index as f32, Tuning::new(0.42, 0.96))
            .clamp(0., max as f32);
        let clip = ui.clip;
        ui.clip = clip.intersect(a.expand2(vec2(34., 30.)));
        for (i, c) in cards
            .iter()
            .enumerate()
            .skip(scroll.floor() as usize)
            .take(count + 1)
        {
            let c: &Card = c.borrow();
            let b = sub(a, (i as f32 - scroll) * (w + gap), 0., w, a.height());
            if !b.intersects(&a.shrink(1.)) {
                continue;
            }
            self.v.right_target(ui.ctx, b, || Self::card_target(c));
            let (r, _) = hit(ui, (id, "card", i), b, &c.title);
            let h = card_hover(ui, &r);
            let d = press(ui, &r);
            let opacity = ui.opacity;
            let reveal = self.reveal(ui, b);
            let cover = sub(b, 0., -4. * h, w, w).shrink(d * 2. + (1. - reveal) * w * 0.044);
            let fallback = if c.uri == COLLECTION_TRACKS_URI || c.uri == LIKED_SONGS_URI {
                Icon::Heart
            } else {
                Icon::Music
            };
            self.cover(ui, cover, &c.art, c.round, fallback);
            text(
                ui,
                sub(b, 1., w + 9., w - 3., 23.),
                &c.title,
                15.5,
                Weight::Semibold,
                WHITE,
            );
            let subtitle = if c.subtitle.is_empty() {
                format!("{:?}", c.kind)
            } else {
                strip_html(&c.subtitle)
            };
            text(
                ui,
                sub(b, 1., w + 32., w - 3., 20.),
                &subtitle,
                13.5,
                Weight::Medium,
                MUTED,
            );
            if self.card_play(ui, r.id, sub(b, w - 55., w - 57., 42., 42.), c, h) {
                self.choose(ui.ctx, c, true)
            }
            ui.opacity = opacity;
            if r.clicked()
                && !self.morph_card(ui.ctx, c, cover, fallback)
            {
                self.choose(ui.ctx, c, false)
            }
            if r.secondary_clicked {
                self.card_menu(ui.ctx, c)
            }
        }
        ui.clip = clip
    }
}
fn card_hover(ui: &mut Ui, r: &Response) -> f32 {
    let inside = ui
        .ctx
        .input
        .pointer
        .is_some_and(|p| r.rect.contains(p) && ui.clip.contains(p));
    ui.ctx
        .animate_bool(
            r.id.with("inside"),
            inside || r.held,
            Tuning::new(0.28, 0.83),
        )
        .clamp(0., 1.)
}
#[test]
fn play_target_survives_hover_and_press() {
    use rust_glass::input::Event::*;
    let mut ctx = Context::new();
    let mut clicks = 0;
    for n in 0..90 {
        let events = match n {
            1 => vec![PointerMoved(vec2(60., 50.))],
            21 => vec![PointerMoved(vec2(170., 50.))],
            60 => vec![PointerDown],
            70 => vec![PointerUp],
            _ => vec![],
        };
        ctx.begin_frame(vec2(400., 200.), 1., n as f64 / 60., &events);
        let a = rect(20., 20., 180., 60.);
        region(&mut ctx, "page", a, |ui| {
            let (r, _) = hit(ui, "song", a, "Song");
            let h = card_hover(ui, &r);
            assert!(!r.clicked());
            if n > 22 {
                assert!(h > 0.95)
            }
            if play(
                ui,
                r.id.with("play-overlay"),
                rect(150., 30., 40., 40.),
                false,
                false,
            ) {
                clicks += 1
            }
        });
        ctx.end_frame()
    }
    assert_eq!(clicks, 1)
}
