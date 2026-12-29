use super::*;
pub fn extras_path() -> PathBuf {
    user_data::data_dir().join("interface.json")
}

fn restore_for_account(saved: &str, current: &str) -> bool {
    saved.is_empty() || current.is_empty() || saved.eq_ignore_ascii_case(current)
}

fn merge_search_history(
    local: &[RecentItem],
    server: &[RecentItem],
    hidden: &[String],
) -> Vec<RecentItem> {
    let hidden: HashSet<&str> = hidden.iter().map(String::as_str).collect();
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for item in local.iter().chain(server) {
        if item.uri.is_empty()
            || hidden.contains(item.uri.as_str())
            || !seen.insert(item.uri.clone())
        {
            continue;
        }
        out.push(item.clone());
    }
    out.truncate(80);
    out
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn remote_image_url(raw: &str) -> Option<String> {
    if let Some(id) = raw.strip_prefix("spotify:image:") {
        return Some(format!("https://i.scdn.co/image/{id}"));
    }
    if raw.starts_with("https://") || raw.starts_with("http://") {
        return Some(raw.into());
    }
    if raw.len() >= 32 && raw.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Some(format!("https://i.scdn.co/image/{raw}"));
    }
    None
}

fn remote_track_fallback(rt: &connect::RemoteTrackView, duration_ms: u64) -> Track {
    let meta = &rt.metadata;
    let pick = |keys: &[&str]| {
        keys.iter()
            .find_map(|k| meta.get(*k).filter(|v| !v.is_empty()).cloned())
    };
    let title = pick(&["title", "name", "track_name"]).unwrap_or_else(|| "Loading track…".into());
    let artist_names = pick(&["artist_name", "artist_names", "artist"]).unwrap_or_default();
    let album_title = pick(&["album_title", "album_name"]).unwrap_or_default();
    let album_uri = if rt.album_uri.is_empty() {
        pick(&["album_uri"]).unwrap_or_default()
    } else {
        rt.album_uri.clone()
    };
    let artist_uri = if rt.artist_uri.is_empty() {
        pick(&["artist_uri"]).unwrap_or_default()
    } else {
        rt.artist_uri.clone()
    };
    let album = (!album_uri.is_empty()).then(|| AlbumRef {
        uri: album_uri,
        name: album_title,
    });
    let artists = if !artist_uri.is_empty() && !artist_names.is_empty() {
        vec![ArtistRef {
            uri: artist_uri,
            name: artist_names.clone(),
        }]
    } else {
        Vec::new()
    };
    let mut art = ImageSet::default();
    if let Some(url) = pick(&["image_url", "image_uri", "image"]).and_then(|u| remote_image_url(&u)) {
        art.sources.push(ImageSource {
            url,
            width: Some(640),
            height: Some(640),
        });
    }
    let duration = pick(&["duration"])
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(duration_ms);
    Track {
        uri: rt.uri.clone(),
        title,
        artists,
        artist_names,
        album,
        duration_ms: duration,
        art,
        playable: true,
        ..Default::default()
    }
}

fn connect_toast(message: &str) -> String {
    match message {
        "Connect access denied" => "Spotify Connect access denied. Check your account.".into(),
        "Rate limited" => "Spotify Connect is rate limited. Try again in a minute.".into(),
        "Refreshing session" => "Refreshing Spotify session…".into(),
        "Connect request timed out" | "Connect unavailable" => {
            "Couldn't reach Spotify Connect. Check your connection.".into()
        }
        _ => "Spotify Connect request failed.".into(),
    }
}

impl Desk {
    pub fn new(s: AuthSession) -> Self {
        let prefs = user_data::load_preferences();
        let mut extra: Extras = std::fs::read(extras_path())
            .ok()
            .and_then(|x| serde_json::from_slice(&x).ok())
            .unwrap_or_else(|| Extras {
                lyric_size: 1,
                ..Default::default()
            });
        let discord_migrated = extra.migrate_discord_default();
        let canvas_migrated = extra.migrate_canvas_default();
        let search_history_migrated = !extra.search_history_v2;
        if search_history_migrated {
            extra.local_recent.clear();
            extra.search_history_v2 = true;
        }
        extra.validate_eq();
        let cached_access = extra.dj_access;
        let account = s.username().unwrap_or_default();
        // Guest (unpaired) mode: Spotify-backed loads degrade to
        // Moodify/local sources; Connect stays off entirely.
        let guest = s.is_guest();
        let (tx, rx) = mpsc::channel();
        let jobs = Jobs {
            api: ApiClient::from_session(&s),
            user: account.clone(),
            tx,
            limit: Arc::new(tokio::sync::Semaphore::new(6)),
            tracks: Default::default(),
            guest,
        };
        let cache = AudioCache::new(
            AudioCache::default_dir().dir(),
            prefs.audio_cache_limit_mb.clamp(64, 16384) * 1024 * 1024,
        );
        let player = Player::spawn_with(s.clone(), cache);
        let audio = player.snapshot();
        player.set_volume(prefs.volume);
        player.send(PlayerCommand::SkipDjSpeech(extra.skip_dj_speech));
        player.equalizer().configure(extra.eq_config());
        player.set_dsp(
            extra.dsp_loudnorm_target,
            extra.dsp_pitch_semitones,
            extra.dsp_crossfade_ms,
        );
        player.send(PlayerCommand::SetOutput(extra.output.clone()));
        player.set_auto_advance(prefs.auto_advance);
        player.set_blocked_artists(extra.blocked_artists.clone());
        player.set_shuffle(prefs.shuffle);
        player.set_repeat(match prefs.repeat.as_str() {
            "track" => RepeatMode::Track,
            "context" => RepeatMode::Context,
            _ => RepeatMode::Off,
        });
        let device_id = moodify_spotify::user_data::stable_device_id();
        let new_id = extra.connect_id != device_id;
        if new_id {
            extra.connect_id = device_id;
        }
        let mut d = Self {
            #[cfg(windows)]
            setup_child: None,
            dj: Default::default(),
            dj_access: if cfg!(test) {
                Some(true)
            } else {
                cached_access
            },
            connect: connect::Receiver::spawn(
                s,
                jobs.clone(),
                player.clone(),
                extra.connect_id.clone(),
                !extra.no_connect && !guest && !cfg!(test),
            ),
            media: None,
            jobs,
            rx,
            player,
            audio: audio.clone(),
            local: audio,
            prefs,
            extra,
            presence: None,
            route: if guest { Route::library() } else { Route::home() },
            pages: Pages::new(),
            loading: HashMap::new(),
            errors: HashMap::new(),
            serial: 0,
            likes: HashSet::new(),
            pending: None,
            art: Art::default(),
            movie: Default::default(),
            updater: Default::default(),
            downloads: Default::default(),
            news: updater::News::startup(),
            v: View::default(),
        };
        d.v.connect = d.connect.snapshot();
        if discord_migrated || canvas_migrated || new_id || search_history_migrated {
            d.save();
        }
        if !cfg!(test) && !guest {
            d.jobs.dj_access();
        }
        if d.extra.discord && !cfg!(test) {
            d.presence = discord::spawn()
        }
        if guest {
            // Unpaired: land on the library (Spotify part degrades to
            // empty; Moodify items still merge in).
            d.reload(Route::library())
        } else {
            for r in [
                Route::home(),
                Route::Profile,
                Route::library(),
                Route::item(LIKED),
            ] {
                d.reload(r)
            }
        }
        if restore_for_account(&d.prefs.last_account, &account)
            && !d.prefs.last_track_uri.is_empty()
        {
            let r = if local_files::is_local_uri(&d.prefs.last_track_uri) {
                Some(Route::Files)
            } else {
                Route::link(&d.prefs.last_context_uri)
                    .or_else(|| Route::link(&d.prefs.last_track_uri))
            };
            if let Some(r) = r {
                d.ensure(&r);
                d.v.restore = Some(r)
            }
        }
        d.v.history_loading = true;
        d.v.transition = Transition::Reveal;
        d.v.transition_at = -1.;
        d.v.entered = -1.;
        d.jobs.history();
        d.updater.check(false);
        d
    }
    pub fn history_items(&self) -> Vec<RecentItem> {
        merge_search_history(
            &self.extra.local_recent,
            &self.v.history_searches,
            &self.extra.hidden_recent,
        )
    }
    pub fn refresh_history(&mut self, now: f64, force: bool) {
        if self.v.history_loading || (!force && now - self.v.history_at < 30.) {
            return;
        }
        self.v.history_loading = true;
        self.v.history_at = now;
        self.jobs.history();
    }
    pub fn remember_history(&mut self, item: RecentItem) {
        if item.uri.is_empty() || local_files::is_local_uri(&item.uri) {
            return;
        }
        self.extra.hidden_recent.retain(|u| u != &item.uri);
        self.extra.local_recent.retain(|x| x.uri != item.uri);
        self.extra.local_recent.insert(0, item.clone());
        self.extra.local_recent.truncate(80);
        self.jobs.save_recent_search(item.uri);
        self.save();
    }
    pub fn remove_history_item(&mut self, uri: &str) {
        let mut was_search = false;
        if let Some(pos) = self.v.history_searches.iter().position(|x| x.uri == uri) {
            self.v.history_searches.remove(pos);
            was_search = true;
        }
        if let Some(pos) = self.extra.local_recent.iter().position(|x| x.uri == uri) {
            self.extra.local_recent.remove(pos);
            was_search = true;
        }
        if !self.extra.hidden_recent.iter().any(|u| u == uri) {
            self.extra.hidden_recent.push(uri.to_string());
        }
        self.save();
        if was_search {
            self.jobs.remove_recent_searches(vec![uri.to_string()]);
        }
    }
    pub fn clear_history(&mut self) {
        let mut search_uris: Vec<String> = self
            .v
            .history_searches
            .iter()
            .chain(&self.extra.local_recent)
            .map(|it| it.uri.clone())
            .collect();
        search_uris.sort();
        search_uris.dedup();
        for it in self.history_items() {
            if !self.extra.hidden_recent.iter().any(|u| u == &it.uri) {
                self.extra.hidden_recent.push(it.uri);
            }
        }
        self.extra.hidden_recent.truncate(500);
        self.extra.local_recent.clear();
        self.extra.history.clear();
        self.v.history_searches.clear();
        self.save();
        if !search_uris.is_empty() {
            self.jobs.remove_recent_searches(search_uris);
        }
    }
    pub fn save(&mut self) {
        // Headless playback tests use a muted player and a temporary queue.
        if cfg!(test) {
            return;
        }
        let a = self.player.snapshot();
        let p = &mut self.prefs;
        if self.v.snapshot_ready {
            p.volume = a.volume;
            if a.context_uri != moodify_spotify::dj::URI {
                p.shuffle = a.shuffle;
                p.auto_advance = a.auto_advance;
                p.repeat = format!("{:?}", a.repeat).to_lowercase();
            }
        }
        if let Some(t) = a.now_playing.as_ref().filter(|t| t.narration.is_none()) {
            if !self.jobs.user.is_empty() {
                p.last_account = self.jobs.user.clone();
            }
            p.last_track_uri = t.uri.clone();
            p.last_context_uri = if a.context_uri == moodify_spotify::dj::URI {
                t.uri.clone()
            } else {
                a.context_uri.clone()
            };
            p.last_context_label = a.context_label.clone();
            p.last_position_ms = if a.position_ms >= a.duration_ms {
                0
            } else {
                a.position_ms
            };
        }
        user_data::save_preferences(p);
        if let Ok(bytes) = serde_json::to_vec(&self.extra) {
            let path = extras_path();
            let tmp = path.with_extension("tmp");
            if std::fs::write(&tmp, bytes).is_ok() {
                let _ = std::fs::rename(tmp, path);
            }
        }
    }
    pub fn shutdown(&mut self, ctx: &mut Context) {
        // Signing out stops playback but keeps the listening position for the
        // same account, just like closing and reopening the app.
        self.save();
        self.downloads.cancel(None);
        self.connect.close();
        self.player.stop();
        if let Some(p) = self.presence.take() {
            p.clear()
        }
        self.movie.clear(ctx);
        self.art.clear(ctx);
        self.extra.history.clear();
        if let Ok(b) = serde_json::to_vec(&self.extra) {
            let _ = std::fs::write(extras_path(), b);
        }
    }
    pub fn reload(&mut self, r: Route) {
        if r == Route::Settings {
            self.jobs.cache(false);
            if self.extra.output.is_some() && self.v.outputs.is_none() {
                self.jobs.outputs();
            }
            self.reload(Route::Profile);
            return;
        }
        self.serial += 1;
        self.errors.remove(&r);
        self.loading.insert(r.clone(), self.serial);
        self.jobs.load(r, self.serial)
    }
    pub fn ensure(&mut self, r: &Route) {
        if *r != Route::Settings
            && !self.pages.contains_key(r)
            && !self.loading.contains_key(r)
            && !self.errors.contains_key(r)
        {
            self.reload(r.clone())
        }
    }
    pub fn go(&mut self, r: Route) {
        if r.uri() == moodify_spotify::dj::URI {
            self.open_dj();
            return;
        }
        if r != self.route {
            self.v.past.push(self.route.clone());
            self.v.forward.clear();
            self.switch(r)
        } else {
            self.v.expanded = false
        }
    }
    pub fn switch(&mut self, r: Route) {
        self.v.loading_done = None;
        self.v.menu = None;
        self.v.search_history_open = false;
        self.v.editing = false;
        self.v.expanded = false;
        self.v.video = 0;
        self.v.search_at = None;
        self.v.filter = 0;
        self.v.query = if let Route::Search(q) = &r {
            q.clone()
        } else {
            String::new()
        };
        let old_route = self.route.clone();
        let old_page = self.pages.get(&old_route).cloned();
        let keep_home_nav = matches!(r, Route::Home(_)) && matches!(old_route, Route::Home(_));
        let leave_home = matches!(old_route, Route::Home(_)) && !matches!(r, Route::Home(_));
        if !keep_home_nav {
            self.v.home_prev = None;
            self.v.home_pending = false;
            self.v.home_fade_only = false;
        }
        let transition = self
            .v
            .next_transition
            .take()
            .unwrap_or(Transition::Reveal);
        self.v.transition = transition;
        self.v.transition_at = -1.;
        self.v.loading_since = None;
        self.v.loading_out_from = 0.;
        self.v.page_in_at = 0.;
        self.v.hero_current = None;
        self.v.rendering_old = false;
        if !keep_home_nav
            && matches!(
                transition,
                Transition::Slide(_) | Transition::SlideX(_) | Transition::Morph
            )
        {
            self.v.prev_route = Some(old_route.clone());
            self.v.prev_page = old_page;
        } else {
            self.v.prev_route = None;
            self.v.prev_page = None;
        }
        if !matches!(transition, Transition::Morph) {
            self.v.cover_morph = None;
            self.v.morph_back = None;
        }
        if matches!(transition, Transition::Reveal) {
            self.v.entered = -1.;
        }
        if let Some(index) = sidebar_index(&r) {
            self.v.side_index = index;
        }
        if r == Route::Settings {
            self.jobs.cache(false)
        }
        self.ensure(&r);
        self.route = r;
        // Refresh Home in the background while the user is on another page,
        // so returning to it never swaps the visible feed in place.
        if leave_home
            && self.pages.contains_key(&old_route)
            && !self.loading.contains_key(&old_route)
            && !self.errors.contains_key(&old_route)
        {
            self.reload(old_route);
        }
    }
    /// Switching from the sidebar moves the page vertically in the direction
    /// of the sidebar item (`1.0` from below, `-1.0` from above).
    pub fn navigate_side(&mut self, r: Route, index: usize) {
        if r == self.route {
            self.v.next_transition = None;
            self.go(r);
            return;
        }
        let same_home = matches!((&self.route, &r), (Route::Home(_), Route::Home(_)));
        if same_home {
            self.v.home_prev = None;
            self.v.home_pending = false;
            self.v.home_fade_only = false;
        }
        let old = self.v.side_index;
        let dir = if index > old {
            1.
        } else if index < old {
            -1.
        } else {
            1.
        };
        self.v.side_index = index;
        self.v.next_transition = Some(if same_home {
            Transition::None
        } else {
            Transition::Slide(dir)
        });
        self.go(r);
    }
    fn reverse_morph_for(&self, target: &Route, old: &Route) -> Option<CoverMorph> {
        let b = self
            .v
            .morph_back
            .as_ref()
            .filter(|b| b.dest == *old && b.origin == *target)?
            .clone();
        let from = self
            .v
            .hero_current
            .as_ref()
            .filter(|(r, _)| *r == *old)
            .map(|(_, r)| *r)
            .or(b.hero)?;
        Some(CoverMorph {
            art: b.art,
            round: b.round,
            fallback: b.fallback,
            from,
            to: b.card,
            dest_route: target.clone(),
            at: -1.,
            reverse: true,
        })
    }
    fn forward_morph_for(&self, target: &Route, old: &Route) -> Option<CoverMorph> {
        let b = self
            .v
            .morph_back
            .as_ref()
            .filter(|b| b.origin == *old && b.dest == *target)?
            .clone();
        Some(CoverMorph {
            art: b.art,
            round: b.round,
            fallback: b.fallback,
            from: b.card,
            to: Rect::default(),
            dest_route: target.clone(),
            at: -1.,
            reverse: false,
        })
    }
    pub fn history_back(&mut self) {
        let Some(r) = self.v.past.pop() else {
            return;
        };
        self.v.forward.push(self.route.clone());
        let old = self.v.side_index;
        let target = sidebar_index(&r);
        if let Some(index) = target {
            self.v.side_index = index;
        }
        let dir = match target {
            Some(index) if index < old => -1.,
            Some(index) if index > old => 1.,
            _ => -1.,
        };
        let same_home = matches!((&self.route, &r), (Route::Home(_), Route::Home(_)));
        let reverse = self.reverse_morph_for(&r, &self.route).filter(|_| !same_home);
        self.v.next_transition = Some(if same_home {
            Transition::None
        } else if let Some(m) = reverse {
            self.v.cover_morph = Some(m);
            Transition::Morph
        } else {
            Transition::Slide(dir)
        });
        self.switch(r);
    }
    pub fn history_forward(&mut self) {
        let Some(r) = self.v.forward.pop() else {
            return;
        };
        self.v.past.push(self.route.clone());
        let old = self.v.side_index;
        let target = sidebar_index(&r);
        if let Some(index) = target {
            self.v.side_index = index;
        }
        let dir = match target {
            Some(index) if index < old => -1.,
            Some(index) if index > old => 1.,
            _ => 1.,
        };
        let same_home = matches!((&self.route, &r), (Route::Home(_), Route::Home(_)));
        let forward = self.forward_morph_for(&r, &self.route).filter(|_| !same_home);
        self.v.next_transition = Some(if same_home {
            Transition::None
        } else if let Some(m) = forward {
            self.v.cover_morph = Some(m);
            Transition::Morph
        } else {
            Transition::Slide(dir)
        });
        self.switch(r);
    }
    pub fn open(&mut self, ctx: &mut Context, u: &str) {
        if let Some(r) = Route::link(u) {
            self.go(r)
        } else if u == LOCAL {
            self.go(Route::Files)
        } else {
            ctx.toast(Some(Icon::Info), "This link isn’t available in the catalog")
        }
    }
    pub fn library(&self) -> &[LibraryItem] {
        match self.pages.get(&Route::library()).map(AsRef::as_ref) {
            Some(Page::Library(l)) => &l.items,
            _ => &[],
        }
    }
    pub fn saved(&self, u: &str) -> bool {
        if let Some(value) = self.v.membership.get(u) {
            return *value;
        }
        if u.starts_with("spotify:track:") {
            self.likes.contains(u)
        } else {
            self.pages.iter().any(|(r, p)| {
                matches!(r, Route::Library(_))
                    && matches!(p.as_ref(),Page::Library(l) if l.items.iter().any(|i|i.uri==u))
            })
        }
    }
    pub fn artist_blocked(&self, uri: &str) -> bool {
        self.extra.blocked_artists.iter().any(|u| u == uri)
    }
    pub fn track_blocked(&self, track: &Track) -> bool {
        track.artists.iter().any(|a| self.artist_blocked(&a.uri))
    }
    pub fn sleep_status(&self) -> Option<String> {
        match self.v.sleep.as_ref()? {
            SleepTimer::Minutes { until, .. } => {
                let secs = until
                    .saturating_duration_since(Instant::now())
                    .as_secs()
                    .max(1);
                Some(format!("{}:{:02}", secs / 60, secs % 60))
            }
            SleepTimer::EndOfTrack { .. } => Some("End of track".into()),
        }
    }
    pub fn set_sleep_minutes(&mut self, ctx: &mut Context, minutes: u64) {
        let until = Instant::now() + Duration::from_secs(minutes * 60);
        self.v.sleep = Some(SleepTimer::Minutes { until, minutes });
        self.player.send(PlayerCommand::StopAfterTrack(false));
        ctx.toast(
            Some(Icon::Clock),
            &format!(
                "Sleep timer set for {} minute{}",
                minutes,
                if minutes == 1 { "" } else { "s" }
            ),
        );
        ctx.request_repaint();
    }
    pub fn set_sleep_end_of_track(&mut self, ctx: &mut Context) {
        let Some(uri) = self.audio.now_playing.as_ref().map(|t| t.uri.clone()) else {
            ctx.toast(Some(Icon::Info), "Nothing is playing.");
            return;
        };
        let finished = self.player.snapshot().finished_serial;
        self.v.sleep = Some(SleepTimer::EndOfTrack { uri, finished });
        self.player.send(PlayerCommand::StopAfterTrack(true));
        ctx.toast(Some(Icon::Clock), "Sleep timer set for the end of this track");
        ctx.request_repaint();
    }
    pub fn clear_sleep(&mut self, ctx: Option<&mut Context>) {
        self.v.sleep = None;
        self.player.send(PlayerCommand::StopAfterTrack(false));
        if let Some(c) = ctx {
            c.toast(Some(Icon::Clock), "Sleep timer turned off");
            c.request_repaint();
        }
    }
    pub fn remote_target(&self) -> Option<&str> {
        (!self.v.connect_remote.is_empty()).then_some(self.v.connect_remote.as_str())
    }
    fn active_remote_id(&self, local: &PlayerState) -> Option<String> {
        if self.extra.no_connect || !self.v.connect.enabled || !self.v.connect.connected {
            return None;
        }
        let cluster = self.v.connect.cluster.as_ref()?;
        if !cluster.active_is_remote(&self.extra.connect_id) {
            return None;
        }
        if local.is_playing() || local.audio_loading {
            return None;
        }
        cluster.active().map(|_| cluster.active_device_id.clone())
    }
    fn pause_active(&mut self) {
        if let Some(id) = self.remote_target().map(str::to_owned) {
            self.connect.set_paused(&id, true);
        } else {
            self.player.send(PlayerCommand::SetPaused(true));
        }
    }
    pub fn seek_active(&mut self, ms: u64) {
        if let Some(id) = self.remote_target().map(str::to_owned) {
            self.connect.seek(&id, ms);
        } else {
            self.player.seek_ms(ms);
        }
    }
    pub fn set_volume_active(&mut self, volume: f32) {
        if let Some(id) = self.remote_target().map(str::to_owned) {
            let locked = self
                .v
                .connect
                .cluster
                .as_ref()
                .and_then(|c| c.active())
                .is_some_and(|d| d.id == id && d.disable_volume);
            if !locked {
                self.connect.set_volume(&id, volume);
            }
        } else {
            self.player.set_volume(volume);
        }
    }
    pub fn toggle_shuffle_active(&mut self) {
        let on = !self.audio.shuffle;
        if let Some(id) = self.remote_target().map(str::to_owned) {
            self.connect.set_shuffle(&id, on);
        } else {
            self.player.set_shuffle(on);
        }
    }
    pub fn set_repeat_active(&mut self, mode: RepeatMode) {
        if let Some(id) = self.remote_target().map(str::to_owned) {
            self.connect
                .set_repeat(&id, mode == RepeatMode::Track, mode == RepeatMode::Context);
        } else {
            self.player.set_repeat(mode);
        }
    }
    pub fn cycle_repeat_active(&mut self) {
        let mode = match self.audio.repeat {
            RepeatMode::Off => RepeatMode::Context,
            RepeatMode::Context => RepeatMode::Track,
            RepeatMode::Track => RepeatMode::Off,
        };
        self.set_repeat_active(mode);
    }
    pub fn queue_track_active(&mut self, track: &Track, next: bool) {
        if let Some(id) = self.remote_target().map(str::to_owned) {
            self.connect.queue(&id, &track.uri, next);
        } else if next {
            self.player.play_next(track.clone());
        } else {
            self.player.add_to_queue(track.clone());
        }
    }
    pub fn connect_transfer(&mut self, ctx: &mut Context, from: &str, to: &str, paused: bool) {
        if !self.v.connect.connected {
            ctx.toast(Some(Icon::Warning), "Spotify Connect is offline.");
            return;
        }
        if from.is_empty() || to.is_empty() || from == to {
            return;
        }
        self.v.connect_pending = Some((to.into(), ctx.time));
        self.connect.transfer(from, to, paused);
        ctx.request_repaint();
    }
    fn build_remote_state(
        &self,
        cluster: &connect::ClusterView,
        local: &PlayerState,
        now: u64,
    ) -> PlayerState {
        let remote = &cluster.player;
        let device = cluster.active();
        let cache = &self.v.remote_tracks;
        let track_for = |rt: &connect::RemoteTrackView, duration_ms: u64| {
            cache
                .get(&rt.uri)
                .cloned()
                .unwrap_or_else(|| remote_track_fallback(rt, duration_ms))
        };
        let duration = if remote.duration_ms > 0 {
            remote.duration_ms as u64
        } else {
            track_for(&remote.track, 0).duration_ms
        };
        let mut now_playing = if remote.track.uri.is_empty() {
            None
        } else {
            Some(track_for(&remote.track, duration))
        };
        if let Some(t) = now_playing.as_mut() {
            if t.duration_ms == 0 {
                t.duration_ms = duration;
            }
        }
        let upcoming: Vec<moodify_playback::UpcomingItem> = remote
            .next
            .iter()
            .take(64)
            .enumerate()
            .map(|(i, rt)| {
                let track = track_for(rt, 0);
                let source = match rt.provider.as_str() {
                    "queue" => moodify_playback::UpcomingSource::UserQueue(i),
                    "autoplay" => moodify_playback::UpcomingSource::Autoplay(i),
                    _ => moodify_playback::UpcomingSource::Context(i),
                };
                moodify_playback::UpcomingItem { source, track }
            })
            .collect();
        let context_label = remote
            .context_metadata
            .get("context_description")
            .or_else(|| remote.context_metadata.get("context_title"))
            .or_else(|| remote.page_metadata.get("context_description"))
            .cloned()
            .or_else(|| {
                match self.pages.get(&Route::item(&remote.context_uri)).map(AsRef::as_ref) {
                    Some(Page::List(p)) => Some(p.title.clone()),
                    Some(Page::Album(a)) => Some(a.title.clone()),
                    Some(Page::Artist(a)) => Some(a.name.clone()),
                    Some(Page::Show(s, _)) => Some(s.show.name.clone()),
                    Some(Page::Track(t)) => Some(t.title.clone()),
                    _ => None,
                }
            })
            .or_else(|| {
                device.map(|d| {
                    if d.is_self {
                        "This computer".into()
                    } else {
                        format!("Playing on {}", d.name)
                    }
                })
            })
            .unwrap_or_else(|| "Connect".into());
        let mut volume = device.map(|d| d.volume()).unwrap_or(local.volume);
        if let Some(rv) = &self.v.connect_volume {
            if Some(rv.target.as_str()) == device.map(|d| d.id.as_str()) {
                volume = rv.value;
            }
        }
        let mut state = PlayerState::default();
        state.now_playing = now_playing;
        state.context_uri = remote.context_uri.clone();
        state.context_label = context_label;
        state.context_len = remote.index_track as usize + 1 + upcoming.len();
        state.context_revision = cluster.changed_timestamp_ms.max(0) as u64;
        state.context_index = remote.index_track as usize;
        state.shuffle = remote.shuffle;
        state.repeat = if remote.repeat_track {
            RepeatMode::Track
        } else if remote.repeat_context {
            RepeatMode::Context
        } else {
            RepeatMode::Off
        };
        state.auto_advance = local.auto_advance;
        state.audio_loading = remote.is_buffering;
        state.playing = remote.is_active_playing() && state.now_playing.is_some();
        state.paused = remote.is_paused;
        state.position_ms = remote.position_at(now);
        state.duration_ms = duration;
        state.volume = volume.clamp(0., 1.);
        state.error_serial = local.error_serial;
        state.format_label.clear();
        state.upcoming = Arc::new(upcoming);
        state
    }
    fn sync_connect(&mut self, ctx: &mut Context) {
        if let Some(snapshot) = self.connect.changed() {
            let error_changed = snapshot.error_seq != self.v.connect.error_seq;
            let error = snapshot.error.clone();
            self.v.connect = snapshot;
            if error_changed {
                if let Some(message) = error {
                    ctx.toast(Some(Icon::Warning), connect_toast(&message));
                }
            }
        }
        let mut send_volume = None;
        if let Some(rv) = self.v.connect_volume.as_mut() {
            if ctx.time - rv.changed_at > 1.2 {
                self.v.connect_volume = None;
            } else if ctx.time - rv.sent_at >= 0.06 {
                rv.sent_at = ctx.time;
                send_volume = Some((rv.target.clone(), rv.value));
            }
        }
        if let Some((target, value)) = send_volume {
            let locked = self
                .v
                .connect
                .cluster
                .as_ref()
                .and_then(|c| c.device(&target))
                .is_some_and(|d| d.disable_volume);
            if !locked {
                self.connect.set_volume(&target, value);
            } else {
                self.v.connect_volume = None;
            }
        }
        if let Some((target, at)) = self.v.connect_pending.clone() {
            let active = self
                .v
                .connect
                .cluster
                .as_ref()
                .map(|c| c.active_device_id.as_str())
                .unwrap_or_default();
            if active == target || ctx.time - at > 8. {
                self.v.connect_pending = None;
            }
        }
        if !self.extra.no_connect && self.v.connect.enabled && self.v.connect.connected {
            if let Some(cluster) = self.v.connect.cluster.clone() {
                if cluster.active_is_remote(&self.extra.connect_id) {
                    let current = cluster.player.track.uri.as_str();
                    if current.starts_with("spotify:track:")
                        && cluster.player.duration_ms <= 10 * 60 * 1000
                        && self.v.connect_prefetched != current
                    {
                        self.v.connect_prefetched = current.to_string();
                        self.player.prefetch(current);
                    }
                    let uris: Vec<String> = std::iter::once(&cluster.player.track)
                        .chain(cluster.player.next.iter())
                        .take(24)
                        .map(|rt| rt.uri.clone())
                        .filter(|u| {
                            (u.starts_with("spotify:track:") || u.starts_with("spotify:episode:"))
                                && !self.v.remote_tracks.contains_key(u)
                                && !self.v.connect_fetching.contains(u)
                                && !self.v.connect_skipped.contains(u)
                        })
                        .collect();
                    if !uris.is_empty() && ctx.time - self.v.connect_fetch_at >= 0.8 {
                        self.v.connect_fetch_at = ctx.time;
                        for uri in &uris {
                            self.v.connect_fetching.insert(uri.clone());
                        }
                        self.jobs.connect_tracks(uris);
                    }
                }
            }
        }
    }
    pub fn sleep_poll(&mut self, ctx: Option<&mut Context>) {
        let Some(timer) = self.v.sleep.take() else {
            return;
        };
        let mut ended = false;
        match timer {
            SleepTimer::Minutes { until, minutes } => {
                if Instant::now() >= until {
                    if self.audio.is_playing() {
                        self.pause_active();
                    }
                    ended = true;
                } else {
                    self.v.sleep = Some(SleepTimer::Minutes { until, minutes });
                }
            }
            SleepTimer::EndOfTrack { uri, finished } => {
                let now_uri = self.audio.now_playing.as_ref().map(|t| t.uri.clone());
                if self.remote_target().is_none() && now_uri.is_some() {
                    // The player stops by itself where the song really ends.
                    if self.player.snapshot().finished_serial != finished {
                        ended = true;
                    } else {
                        self.v.sleep = Some(SleepTimer::EndOfTrack { uri, finished });
                    }
                } else if now_uri.as_deref() == Some(uri.as_str()) {
                    if self.audio.is_playing()
                        && self.audio.duration_ms > 0
                        && self.audio.position_ms + 900 >= self.audio.duration_ms
                    {
                        self.pause_active();
                        ended = true;
                    } else {
                        self.v.sleep = Some(SleepTimer::EndOfTrack { uri, finished });
                    }
                } else if let Some(uri) = now_uri {
                    self.v.sleep = Some(SleepTimer::EndOfTrack { uri, finished });
                } else {
                    ended = true;
                }
            }
        }
        if ended {
            self.player.send(PlayerCommand::StopAfterTrack(false));
            if let Some(c) = ctx {
                c.toast(Some(Icon::Moon), "Sleep timer ended");
                c.request_repaint();
            }
        }
    }
    pub fn check_saved(&mut self, u: &str) {
        if self.v.membership.contains_key(u) || self.pending.is_some() {
            return;
        }
        self.v.membership.insert(u.into(), self.saved(u));
        let j = self.jobs.clone();
        let rev = self.v.revision;
        let u = u.to_string();
        tokio::spawn(async move {
            if let Ok(data) = actions::are_in_library(&j.api, std::slice::from_ref(&u)).await {
                if let Some((_, saved)) = data.first() {
                    j.send(Event::Saved(u, rev, *saved))
                }
            }
        });
    }
    pub fn scan(&mut self) {
        if !self.v.scanning {
            self.v.scanning = true;
            self.jobs.scan(self.prefs.local_folders.clone())
        }
    }
    pub fn add_folder(&mut self, path: String) {
        if self.v.scanning {
            self.v.rescan = true
        }
        if !self
            .prefs
            .local_folders
            .iter()
            .any(|x| x.eq_ignore_ascii_case(&path))
        {
            self.prefs.local_folders.push(path);
            self.save()
        }
        self.scan()
    }
    pub fn sync_discord(&mut self) {
        if !self.extra.discord {
            return;
        }
        let Some(p) = &self.presence else { return };
        let a = &self.audio;
        if let Some(t) = a.now_playing.as_ref().filter(|_| a.playing || a.paused) {
            let stamp = if a.paused {
                a.position_ms as i64
            } else {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as i64
                    - a.position_ms as i64
            };
            // A loading song stands still: not a new start every second.
            if self.v.last_presence.as_ref().is_some_and(|(u, paused, s)| {
                *u == t.uri
                    && *paused == a.paused
                    && (a.audio_loading || (s - stamp).abs() < 1100)
            }) {
                return;
            }
            self.v.last_presence = Some((t.uri.clone(), a.paused, stamp));
            let duration = if a.duration_ms > 0 { a.duration_ms } else { t.duration_ms };
            let activity = discord::DiscordActivity::for_track(t, a.position_ms, duration, a.paused);
            if a.paused {
                p.set_paused(activity)
            } else {
                p.set(activity)
            }
        } else if self.v.last_presence.take().is_some() {
            p.clear()
        }
    }
    pub fn sync_tray(&mut self) {
        let a = &self.audio;
        let tip = match a.now_playing.as_ref().filter(|_| a.playing || a.paused) {
            Some(t) => {
                let artists = t.artist_names.trim();
                if artists.is_empty() {
                    format!("Moodify — {}", t.title)
                } else {
                    format!("Moodify — {} — {}", t.title, artists)
                }
            }
            None => "Moodify".into(),
        };
        tray::status(&tip, a.is_playing());
    }
    pub fn start(&mut self, label: &str, uri: &str, ts: &[Track], idx: usize) {
        if ts.is_empty() {
            return;
        }
        let tracks: Vec<Track> = if self.extra.blocked_artists.is_empty() {
            ts.to_vec()
        } else {
            ts.iter().filter(|t| !self.track_blocked(t)).cloned().collect()
        };
        self.dj.cancel();
        self.v.started = true;
        self.v.pending_play = None;
        self.v.restore = None;
        if tracks.is_empty() {
            return;
        }
        let start = ts
            .get(idx)
            .and_then(|t| tracks.iter().position(|x| x.uri == t.uri))
            .unwrap_or(0);
        self.player
            .play_context(label.into(), uri.into(), tracks, start)
    }
    pub fn single(&mut self, t: &Track) {
        if self.track_blocked(t) {
            return;
        }
        self.dj.cancel();
        self.v.started = true;
        self.v.pending_play = None;
        self.v.restore = None;
        self.player.play_track(t.clone())
    }
    pub fn play_route(&mut self, ctx: &mut Context, r: Route) {
        if r.uri() == moodify_spotify::dj::URI {
            self.open_dj();
            self.dj_pick(ctx);
            return;
        }
        self.dj.cancel();
        if self.audio.is_context_active(r.uri()) && self.audio.error.is_none() {
            self.toggle();
            return;
        }
        self.v.restore = None;
        self.v.pending_play = Some(r.clone());
        if self.errors.contains_key(&r) {
            self.reload(r.clone())
        } else {
            self.ensure(&r)
        }
        self.resolve(ctx)
    }
    pub fn toggle(&mut self) {
        if let Some(id) = self.remote_target().map(str::to_owned) {
            let pause = self.audio.is_playing();
            self.connect.set_paused(&id, pause);
            return;
        }
        if self.audio.now_playing.is_some() {
            self.player.toggle_pause()
        } else if let Some(p) = self.pages.get(&Route::item(LIKED)).cloned() {
            if let Some((l, u, ts)) = p.playback() {
                self.start(l, u, ts, 0)
            }
        }
    }
    fn resolve(&mut self, ctx: &mut Context) {
        if self.v.restore.is_some() && self.player.snapshot().now_playing.is_some() {
            self.v.restore = None;
        }
        let restore = self.v.restore.is_some() && !self.v.started;
        let Some(r) = self
            .v
            .pending_play
            .clone()
            .or_else(|| self.v.restore.clone())
        else {
            return;
        };
        if self.loading.contains_key(&r) {
            return;
        }
        self.v.pending_play = None;
        self.v.restore = None;
        let p = self.pages.get(&r).cloned();
        let ep = p.as_deref().and_then(|p| {
            if let Page::Episode(e) = p {
                Some(e.as_track())
            } else {
                None
            }
        });
        let data = p.as_deref().and_then(Page::playback).or_else(|| {
            ep.as_ref()
                .map(|t| (t.title.as_str(), t.uri.as_str(), std::slice::from_ref(t)))
        });
        if restore {
            if let Some((label, uri, ts)) = data {
                if let Some(idx) = ts.iter().position(|t| t.uri == self.prefs.last_track_uri) {
                    self.player.send(PlayerCommand::Restore {
                        label: label.into(),
                        uri: uri.into(),
                        tracks: ts.to_vec(),
                        index: idx,
                        position_ms: self.prefs.last_position_ms.min(ts[idx].duration_ms),
                        volume: self.prefs.volume,
                    });
                    return;
                }
            }
            if let Some(other) = Route::link(&self.prefs.last_track_uri).filter(|k| *k != r) {
                self.ensure(&other);
                self.v.restore = Some(other)
            }
        } else if let Some((l, u, ts)) = data.filter(|x| !x.2.is_empty()) {
            self.start(l, u, ts, 0)
        } else {
            ctx.toast(
                Some(Icon::Info),
                self.errors
                    .get(&r)
                    .copied()
                    .unwrap_or("No audio available for this item"),
            )
        }
    }
    pub fn tick(&mut self, ctx: &mut Context) {
        #[cfg(windows)]
        setup::handoff(ctx, &mut self.setup_child);
        if self.v.loading_since.is_none() && self.loading.contains_key(&self.route) {
            self.v.loading_since = Some(ctx.time);
        }
        self.sync_connect(ctx);
        let local = self.player.snapshot();
        self.local = local.clone();
        let remote_id = self.active_remote_id(local.as_ref());
        self.v.connect_remote = remote_id.unwrap_or_default();
        let display = if !self.v.connect_remote.is_empty() {
            if let Some(cluster) = self.v.connect.cluster.as_ref() {
                Arc::new(self.build_remote_state(cluster, local.as_ref(), now_ms()))
            } else {
                local.clone()
            }
        } else {
            local.clone()
        };
        self.track_transition(ctx, &display);
        self.audio = display;
        self.dj_tick(ctx);
        self.sleep_poll(Some(ctx));
        ctx.quality = if self.extra.eco {
            Quality::Low
        } else {
            Quality::Reduced
        };
        ctx.theme.reduce_motion = self.extra.reduce;
        for _ in 0..10 {
            let Ok(evt) = self.rx.try_recv() else { break };
            match evt {
                Event::Outputs(list) => self.v.outputs = Some(list),
                Event::Account(plan, market) => {
                    self.v.plan = plan;
                    self.v.market = market;
                    if self.dj_access != Some(true) && !cfg!(test) {
                        self.jobs.dj_access()
                    }
                }
                Event::DjAccess(value) => {
                    if let Some(allowed) = value {
                        self.set_dj_access(allowed);
                    }
                }
                Event::Saved(u, rev, value) => {
                    if rev == self.v.revision {
                        self.v.membership.insert(u, value);
                    }
                }
                Event::Page(r, id, result) => {
                    if self.loading.get(&r) != Some(&id) {
                        continue;
                    }
                    self.loading.remove(&r);
                    match result {
                        Ok(p) => {
                            if r == self.route && self.pages.contains_key(&r) && matches!(r, Route::Home(_)) {
                                self.v.loading_since = None;
                                continue;
                            }
                            if matches!(
                                p.as_ref(),
                                Page::Artist(_)
                                    | Page::Album(_)
                                    | Page::Show(..)
                                    | Page::Episode(_)
                            ) {
                                self.check_saved(r.uri())
                            }
                            if let Page::List(l) = p.as_ref() {
                                if l.owner != "You" && l.uri != LIKED {
                                    self.check_saved(&l.uri)
                                }
                            }
                            if let Page::Profile(user) = p.as_ref() {
                                self.art.preload_avatar(&self.jobs, &user.avatar, ctx.time);
                                if self.jobs.user != user.username && !user.username.is_empty() {
                                    self.jobs.user = user.username.clone();
                                    self.reload(Route::library())
                                }
                            }
                            if r.uri() == LIKED {
                                if let Page::List(l) = p.as_ref() {
                                    self.likes = l.tracks.iter().map(|t| t.uri.clone()).collect()
                                }
                            }
                            if self.pages.len() > 48 {
                                self.pages.retain(|k, _| {
                                    *k == self.route
                                        || *k == Route::Profile
                                        || matches!(k, Route::Home(_) | Route::Library(_))
                                        || k.uri() == LIKED
                                        || Some(k) == self.v.restore.as_ref()
                                        || Some(k) == self.v.pending_play.as_ref()
                                });
                            }
                            if self.v.edit_when_ready.as_deref() == Some(r.uri()) && self.route == r
                            {
                                if let Page::List(l) = p.as_ref() {
                                    if l.owner == "You" {
                                        self.popup(
                                            ctx,
                                            menus::Menu::Edit {
                                                uri: l.uri.clone(),
                                                name: l.title.clone(),
                                                desc: l.description.clone(),
                                                folder: false,
                                            },
                                        );
                                    }
                                }
                                self.v.edit_when_ready = None;
                            }
                            if r == self.route {
                                if !self.pages.contains_key(&r) {
                                    let out = self.v.loading_since.map_or(0., |t| {
                                        let v = ((ctx.time - t) / SPINNER_FADE).clamp(0., 1.) as f32;
                                        1. - (1. - v).powi(3)
                                    });
                                    self.v.entered = ctx.time;
                                    self.v.page_in_at = ctx.time;
                                    self.v.loading_done = Some(ctx.time);
                                    self.v.loading_out_from = out;
                                }
                                self.v.loading_since = None;
                            }
                            let facets = if let Page::Home(h) = p.as_ref() {
                                h.chips
                                    .iter()
                                    .filter(|c| !c.id.is_empty())
                                    .map(|c| Route::Home(c.id.clone()))
                                    .collect::<Vec<_>>()
                            } else {
                                Vec::new()
                            };
                            self.pages.insert(r, p);
                            for facet in facets {
                                if facet != self.route
                                    && !self.pages.contains_key(&facet)
                                    && !self.loading.contains_key(&facet)
                                    && !self.errors.contains_key(&facet)
                                {
                                    self.reload(facet);
                                }
                            }
                        }
                        Err(e) => {
                            if self.pages.contains_key(&r) {
                                ctx.toast(
                                    Some(Icon::Warning),
                                    "Couldn’t refresh. Showing the previous result.",
                                )
                            }
                            if r == self.route {
                                let out = self.v.loading_since.map_or(0., |t| {
                                    let v = ((ctx.time - t) / SPINNER_FADE).clamp(0., 1.) as f32;
                                    1. - (1. - v).powi(3)
                                });
                                self.v.loading_since = None;
                                self.v.loading_done = Some(ctx.time);
                                self.v.loading_out_from = out;
                            }
                            self.errors.insert(r, e);
                        }
                    }
                }
                Event::Art(u, img) => self.art.insert(ctx, u, img),
                Event::Canvas(u, token, result) => {
                    if self.movie.uri == u
                        && self.movie.token == token
                        && self.movie.meta_task.is_some()
                    {
                        self.movie.meta_task = None;
                        match result {
                            Ok(Some(info)) => self.movie.meta_loaded(info),
                            Ok(None) => self.movie.meta_missing(),
                            Err(()) => self.movie.meta_failed(ctx.time),
                        }
                    }
                }
                Event::Movie(u, token, movie) => {
                    if self.movie.uri == u
                        && self.movie.token == token
                        && self.movie.task.is_some()
                    {
                        self.movie.task = None;
                        match movie {
                            Some((clip, film)) => self.movie.video_loaded(ctx.time, clip, film),
                            None => self.movie.video_failed(ctx.time),
                        }
                    }
                }
                Event::History(searches) => {
                    if let Some(s) = searches {
                        self.v.history_searches = s;
                    }
                    self.v.history_loading = false;
                    self.v.history_at = ctx.time;
                }
                Event::Download(id, status) => self.downloads.update(id, status),
                Event::DownloadInstead(label, tracks) => {
                    let n = tracks.len();
                    ctx.toast(
                        Some(Icon::Download),
                        &format!(
                            "{label}: getting {n} {} from YouTube instead",
                            if n == 1 { "song" } else { "songs" }
                        ),
                    );
                    self.download_instead(&label, &tracks);
                }
                Event::Downloaded(label, done, total) => {
                    ctx.toast(
                        Some(Icon::Download),
                        &format!("{label}: {done}/{total} tracks downloaded"),
                    );
                    self.reload(Route::Files);
                    self.reload(Route::Downloads);
                }
                Event::Suggestions(q, songs, queries) => {
                    // Drop stale replies for a query the user has moved past.
                    if self.v.query.trim() == q {
                        self.v.suggest_query = q;
                        self.v.suggest_songs = songs;
                        self.v.suggest_queries = queries;
                        self.v.suggest_loading = false;
                        ctx.request_repaint();
                    }
                }
                Event::Changed(result) => self.finish_change(ctx, result),
                Event::Picked(Some(path)) => self.add_folder(path),
                Event::Picked(None) => (),
                Event::Scanned(ok) => {
                    self.v.scanning = false;
                    if std::mem::take(&mut self.v.rescan) {
                        self.scan()
                    } else if ok {
                        self.reload(Route::Files);
                        self.reload(Route::Downloads);
                        ctx.toast(Some(Icon::Check), "Local files updated")
                    } else {
                        ctx.toast(
                            Some(Icon::Warning),
                            "Scan failed. Check your music folders.",
                        )
                    }
                }
                Event::Cache(b) => {
                    self.v.cache_bytes = b;
                    if b.is_none() {
                        ctx.toast(Some(Icon::Warning), "Couldn’t access the audio cache")
                    }
                }
                Event::ArtistYear(uri, year) => {
                    self.v.artist_years.insert(uri, year);
                }
                Event::Radio(label, context, result) => match result {
                    Ok(tracks) => {
                        let tracks: Vec<Track> = tracks
                            .into_iter()
                            .filter(|t| !self.track_blocked(t))
                            .collect();
                        if tracks.is_empty() {
                            ctx.toast(Some(Icon::Warning), "No playable tracks for this radio.");
                        } else {
                            self.start(&label, &context, &tracks, 0);
                        }
                    }
                    Err(msg) => ctx.toast(Some(Icon::Warning), msg),
                },
                Event::LibraryFolder(folder, request, result) => {
                    if let Some(menus::Submenu::Pick(pick)) = self.v.submenu.as_mut() {
                        if pick.request == request
                            && pick
                                .folder
                                .as_ref()
                                .is_some_and(|f| f.uri == folder)
                        {
                            pick.loading = false;
                            match result {
                                Ok(items) => pick.items = Some(items),
                                Err(msg) => {
                                    pick.items = Some(Vec::new());
                                    ctx.toast(Some(Icon::Warning), msg);
                                }
                            }
                        }
                    }
                }
                Event::Credits(uri, result) => {
                    if let Some(m) = self
                        .v
                        .credits
                        .as_mut()
                        .filter(|m| m.track.uri == uri)
                    {
                        match result {
                            Ok(data) => m.data = Some(data),
                            Err(_) => m.error = true,
                        }
                        ctx.request_repaint();
                    }
                }
                Event::ConnectTracks(requested, tracks) => {
                    self.v.connect_fetching.clear();
                    for track in tracks {
                        self.v.remote_tracks.insert(track.uri.clone(), track);
                    }
                    for uri in requested {
                        if !self.v.remote_tracks.contains_key(&uri) {
                            self.v.connect_skipped.insert(uri);
                        }
                    }
                    if self.v.remote_tracks.len() > 400 {
                        self.v.remote_tracks.clear();
                    }
                }
            }
        }
        self.art.trim(ctx);
        self.sync_canvas(ctx);
        self.resolve(ctx);
        if self.local.error_serial != self.v.error_serial {
            self.v.error_serial = self.local.error_serial;
            ctx.toast(
                Some(Icon::Warning),
                friendly(self.local.error.as_deref().unwrap_or_default()),
            );
        }
        if self.local.finished_serial != self.v.finished {
            self.v.finished = self.local.finished_serial;
            self.v.seek = None
        }
        self.sync_discord();
        self.sync_tray();
        if ctx.time > 0.5 {
            self.v.snapshot_ready = true
        }
        if ctx.time - self.v.saved_at > 6. && self.local.is_playing() {
            self.save();
            self.v.saved_at = ctx.time
        }
        let busy = self.movie.busy()
            || self.dj.busy()
            || !self.loading.is_empty()
            || self.pending.is_some()
            || !self.art.idle()
            || self.v.pending_play.is_some()
            || self.v.history_loading
            || self.downloads.pending() > 0
            || self.audio.audio_loading;
        let delay = if !ctx.input.keys.is_empty() || ctx.input.released {
            20
        } else if busy {
            35
        } else if self.audio.is_playing() {
            125
        } else {
            420
        };
        ctx.request_repaint_after(Duration::from_millis(delay))
    }
    /// Why no song can show its video here, if that is so.
    pub fn no_canvas(&self, ctx: &Context) -> Option<&'static str> {
        if !cfg!(windows) {
            Some("Canvas is available on Windows only.")
        } else if ctx.software_renderer() {
            Some("Canvas needs a graphics card.")
        } else if self.jobs.guest {
            Some("Sign in with Spotify to see Canvas.")
        } else {
            None
        }
    }
    fn sync_canvas(&mut self, ctx: &mut Context) {
        let able = self.no_canvas(ctx).is_none();
        let uri = self
            .audio
            .now_playing
            .as_ref()
            .map(|t| t.uri.as_str())
            .unwrap_or_default();
        if uri != self.movie.uri {
            self.movie.clear(ctx);
            self.movie.uri = uri.to_owned();
            if !able || !uri.starts_with("spotify:track:") {
                self.movie.available = Some(false);
            }
        }
        let can_canvas = able && uri.starts_with("spotify:track:");
        // Switching it on again starts over where it did not work.
        if can_canvas
            && !self.extra.canvas
            && self.movie.available != Some(true)
            && (self.movie.available.is_some()
                || self.movie.meta_task.is_some()
                || self.movie.meta_failures > 0)
        {
            self.movie.clear(ctx);
            self.movie.uri = uri.to_owned();
        }
        let panel = (self.v.pane == Pane::Details || self.v.expanded)
            && !ctx.software_renderer() && !uri.is_empty();
        // Look up Canvas metadata as soon as a track starts, so opening Now Playing does not
        // depend on the first request completing. Failures are retried instead of cached as
        // "unavailable", which used to last until the next track change.
        if can_canvas
            && self.extra.canvas
            && self.movie.available.is_none()
            && self.movie.meta_task.is_none()
            && self.movie.meta_due(ctx.time)
        {
            let token = self.movie.next_token();
            self.movie.meta_task = Some(self.jobs.canvas_meta(uri.to_owned(), token));
        }
        let cinema = self.in_cinema() && !ctx.software_renderer() && !uri.is_empty();
        let visible =
            cinema || panel && (self.v.pane == Pane::Details || self.v.stage.mode == 0);
        if !visible || !self.extra.canvas {
            // Let the closing animation finish and avoid decoding again on a quick reopen.
            if !self.extra.canvas || ctx.time - self.movie.last_visible > 1. {
                self.movie.release_video(ctx);
            }
            return;
        }
        self.movie.last_visible = ctx.time;
        if self.movie.available == Some(true)
            && !self.movie.ready()
            && self.movie.task.is_none()
            && self.movie.video_due(ctx.time)
        {
            if let Some(info) = self.movie.info.clone() {
                let token = self.movie.next_token();
                let clip = self.movie.clip.clone();
                self.movie.task = Some(self.jobs.movie(uri.to_owned(), info, clip, token));
            }
        }
    }
    pub fn windows(&mut self, win: Option<&Window>) {
        let Some(w) = win else { return };
        if self.extra.no_keys {
            self.media = None;
            self.v.media_tries = 0
        } else if self.media.is_none()
            && self.v.media_tries < 4
            && self.v.media_at.is_none_or(|at| self.v.media_tries == 0 || at.elapsed().as_secs() >= 5)
        {
            // Windows may not be ready for it right after signing in.
            self.v.media_tries += 1;
            self.v.media_at = Some(std::time::Instant::now());
            self.media = media::Media::start(w, &self.player)
        }
        if let Some(m) = &mut self.media {
            self.v.media_error = m.sync(&self.audio).is_err()
        }
        if std::mem::take(&mut self.v.cinema.minimize) {
            w.set_minimized(true)
        }
        let awake = self.in_cinema();
        if awake != self.v.cinema.awake {
            self.v.cinema.awake = awake;
            chrome::keep_awake(awake)
        }
        if self.v.fullscreen != w.fullscreen().is_some() {
            chrome::native_frame(w, !self.v.fullscreen);
            w.set_fullscreen(self.v.fullscreen.then_some(Fullscreen::Borderless(None)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{merge_search_history, restore_for_account, RecentItem};

    fn recent(uri: &str) -> RecentItem {
        RecentItem {
            uri: uri.into(),
            title: uri.into(),
            ..Default::default()
        }
    }

    #[test]
    fn playback_snapshot_follows_the_same_account() {
        assert!(restore_for_account("listener", "listener"));
        assert!(restore_for_account("Listener", "listener"));
        assert!(restore_for_account("", "listener"));
        assert!(restore_for_account("listener", ""));
        assert!(!restore_for_account("first", "second"));
    }

    #[test]
    fn search_history_keeps_only_local_and_server_searches() {
        let local = vec![recent("spotify:track:clicked"), recent("spotify:album:x")];
        let server = vec![
            recent("spotify:track:clicked"),
            recent("spotify:artist:y"),
            recent("spotify:track:hidden"),
        ];
        let hidden = vec!["spotify:track:hidden".to_string()];
        let items = merge_search_history(&local, &server, &hidden);
        let uris: Vec<_> = items.iter().map(|item| item.uri.as_str()).collect();
        assert_eq!(
            uris,
            vec![
                "spotify:track:clicked",
                "spotify:album:x",
                "spotify:artist:y"
            ]
        );
    }
}
