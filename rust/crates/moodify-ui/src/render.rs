//! Rendering for `MoodifyApp`: Liquid Glass shell, pages, player bar
//! and Now Playing panel. All page data comes from cached snapshots on
//! the App struct; expensive work was spawned from `app.rs`.

use crate::app::{format_time_ms, placeholder_rgba, single_move, MoodifyApp, Page, RowAction};
use moodify_core::{format_duration, track_key, RepeatMode, Track};
use rust_glass::prelude::*;

const NAV_ICONS: [Icon; 11] = [
    Icon::Home,
    Icon::Search,
    Icon::Grid,
    Icon::Heart,
    Icon::Star,
    Icon::Music,
    Icon::Wifi,
    Icon::Calendar,
    Icon::User,
    Icon::Sliders,
    Icon::Gear,
];

const NAV_SOURCES: [&str; 11] = [
    "Home",
    "Search",
    "Library",
    "Liked Songs",
    "Charts",
    "Podcasts",
    "Radio",
    "Wrapped",
    "Profile",
    "Equalizer",
    "Settings",
];

const QUALITY_LABELS: [&str; 5] = ["Automatic", "Low", "Normal", "High", "Best"];

fn ellipsize(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let keep = max_chars.saturating_sub(1);
    text.chars().take(keep).collect::<String>() + "…"
}

fn format_freq(hz: f64) -> String {
    if hz >= 1000.0 {
        format!("{} kHz", hz / 1000.0)
    } else {
        format!("{hz:.0} Hz")
    }
}

impl MoodifyApp {
    fn ensure_placeholder(&mut self, ctx: &mut Context, key: &str) -> ImageId {
        if let Some(id) = self.textures.get(key) {
            return *id;
        }
        let (w, h, rgba) = placeholder_rgba(key);
        let id = ctx.add_image(w, h, rgba);
        self.textures.insert(key.to_string(), id);
        id
    }

    fn texture_for_track(&mut self, ctx: &mut Context, track: &Track) -> ImageId {
        let url = track.artwork_url.trim();
        if !url.is_empty() {
            if let Some(id) = self.textures.get(url) {
                return *id;
            }
        }
        let key = if track.cover_key.is_empty() {
            track_key(track)
        } else {
            track.cover_key.clone()
        };
        let placeholder_key = format!("ph-{key}");
        self.ensure_placeholder(ctx, &placeholder_key)
    }

    pub(crate) fn render_backdrop(&mut self, ctx: &mut Context, info: &FrameInfo) {
        let pending = std::mem::take(&mut self.pending_textures);
        let current_art_url = self
            .current_track()
            .map(|t| t.artwork_url.trim().to_string())
            .unwrap_or_default();
        for artwork in pending {
            self.artwork_pixels.insert(
                artwork.url.clone(),
                (artwork.width, artwork.height, artwork.rgba.clone()),
            );
            if artwork.url == current_art_url && !current_art_url.is_empty() {
                self.smtc_artwork_dirty = true;
            }
            let id = ctx.add_image(artwork.width, artwork.height, artwork.rgba);
            self.textures.insert(artwork.url.clone(), id);
        }

        let (desired_key, desired_id) = match self.current_track() {
            Some(track) => {
                let url = track.artwork_url.trim().to_string();
                if !url.is_empty() && self.textures.contains_key(&url) {
                    (url.clone(), self.textures[&url])
                } else {
                    let key = if track.cover_key.is_empty() {
                        track_key(&track)
                    } else {
                        track.cover_key.clone()
                    };
                    let placeholder_key = format!("ph-{key}");
                    let id = self.ensure_placeholder(ctx, &placeholder_key);
                    (placeholder_key, id)
                }
            }
            None => (
                "ph-default".to_string(),
                self.ensure_placeholder(ctx, "ph-default"),
            ),
        };
        if desired_key != self.backdrop_key {
            self.backdrop_previous = self.backdrop_current;
            self.backdrop_current = Some(desired_id);
            self.backdrop_key = desired_key;
            self.backdrop_fade_start = ctx.time;
        }
        // 1000 ms artwork crossfade (matches the C++ backdrop timing).
        let fade_t = if self.backdrop_previous.is_some() {
            ((ctx.time - self.backdrop_fade_start) / 1.0).clamp(0.0, 1.0)
        } else {
            1.0
        };
        if fade_t < 1.0 {
            ctx.request_repaint();
        }

        let screen = ctx.screen;
        let bg = screen.expand(48.0);
        let mut painter = ctx.background();
        if fade_t < 1.0 {
            if let Some(previous) = self.backdrop_previous {
                painter.image(
                    bg,
                    0.0,
                    previous,
                    rect(0.0, 0.0, 1.0, 1.0),
                    Color::rgba(1.0, 1.0, 1.0, 1.0 - fade_t as f32),
                );
            }
        }
        if let Some(current) = self.backdrop_current {
            painter.image(
                bg,
                0.0,
                current,
                rect(0.0, 0.0, 1.0, 1.0),
                Color::rgba(1.0, 1.0, 1.0, fade_t as f32),
            );
        }
        if info.gpu.quality == Quality::Full || info.gpu.quality == Quality::Auto {
            painter.blur(bg, 0.0, 22.0);
        }
        painter.gradient(
            screen,
            0.0,
            Color::rgba(0.04, 0.04, 0.07, 0.55),
            Color::rgba(0.04, 0.04, 0.07, 0.82),
            vec2(0.2, 1.0),
        );
    }

    pub(crate) fn render_sidebar(&mut self, ctx: &mut Context, area: Rect) {
        Panel::new("sidebar", area)
            .corner(Corner::Radius(18.0))
            .material(Material::REGULAR)
            .padding(12.0)
            .show(ctx, |ui| {
                ui.heading("Moodify");
                ui.space(4.0);
                let resp = ui.search_field(&mut self.search_query, "Search songs, artists…");
                if resp.changed() {
                    self.set_page(Page::Search, 1);
                }
                ui.space(8.0);
                let before = self.nav_selected;
                let nav_labels: Vec<String> =
                    NAV_SOURCES.iter().map(|source| self.tr(source)).collect();
                let nav_items: Vec<(Icon, &str)> = NAV_ICONS
                    .iter()
                    .zip(nav_labels.iter())
                    .map(|(icon, label)| (*icon, label.as_str()))
                    .collect();
                if nav_list(ui, &mut self.nav_selected, &nav_items) && self.nav_selected != before {
                    let page = match self.nav_selected {
                        0 => Page::Home,
                        1 => Page::Search,
                        2 => Page::Library,
                        3 => Page::Liked,
                        4 => Page::Charts,
                        5 => Page::Podcasts,
                        6 => Page::Radio,
                        7 => Page::Wrapped,
                        8 => Page::Profile,
                        9 => Page::Equalizer,
                        _ => Page::Settings,
                    };
                    self.set_page(page, self.nav_selected);
                }
                ui.space(10.0);
                ui.separator();
                ui.caption(&self.tr("Playlists"));
                ui.space(4.0);
                let height = (ui.available_height() - 78.0).max(60.0);
                let playlists = self.playlists.clone();
                ScrollArea::new()
                    .id("side-playlists")
                    .height(height)
                    .show(ui, |ui| {
                        if playlists.is_empty() {
                            ui.caption("No playlists yet");
                        }
                        for playlist in &playlists {
                            let label = format!("{} · {}", playlist.name, playlist.track_count);
                            if ui.button(&label).clicked() {
                                self.selected_playlist = Some(playlist.id);
                                self.set_page(Page::Playlist, 2);
                            }
                        }
                    });
                ui.space(6.0);
                let notif_count = self.notifications.unread_count();
                let notif_label = if notif_count > 0 {
                    format!("{} ({})", self.tr("Notifications"), notif_count)
                } else {
                    self.tr("Notifications")
                };
                let nav = self.nav_selected;
                if ui.button(&notif_label).clicked() {
                    self.set_page(Page::Notifications, nav);
                }
            });
    }

    pub(crate) fn render_content(&mut self, ctx: &mut Context, area: Rect) {
        region(ctx, "content", area, |ui| {
            // 250 ms page fade on navigation.
            let elapsed = ui.ctx.time - self.page_fade_start;
            ui.opacity = ((elapsed / 0.25).clamp(0.18, 1.0)) as f32;
            ScrollArea::new()
                .id("page-scroll")
                .show(ui, |ui| match self.page {
                    Page::Home => self.render_home(ui),
                    Page::Search => self.render_search(ui),
                    Page::Library => self.render_library(ui),
                    Page::Playlist => self.render_playlist(ui),
                    Page::Liked => self.render_liked(ui),
                    Page::Charts => self.render_charts(ui),
                    Page::Podcasts => self.render_podcasts(ui),
                    Page::Radio => self.render_radio(ui),
                    Page::Wrapped => self.render_wrapped(ui),
                    Page::Profile => self.render_profile(ui),
                    Page::Equalizer => self.render_equalizer_page(ui),
                    Page::Artist => self.render_artist(ui),
                    Page::Fullscreen => self.render_fullscreen(ui),
                    Page::Notifications => self.render_notifications(ui),
                    Page::Settings => self.render_settings(ui),
                });
        });
    }

    fn playlist_buttons(&mut self, ui: &mut Ui) {
        let playlists = self.playlists.clone();
        if playlists.is_empty() {
            ui.caption("No playlists yet — create one from the Library page.");
            return;
        }
        for playlist in &playlists {
            let label = format!("{} · {} songs", playlist.name, playlist.track_count);
            if ui.button(&label).clicked() {
                self.selected_playlist = Some(playlist.id);
                self.set_page(Page::Playlist, 2);
            }
        }
    }

    fn render_home(&mut self, ui: &mut Ui) {
        ui.heading(&self.tr("Home"));
        if !self.library_loaded {
            ui.caption("Loading your library…");
        }
        ui.space(8.0);

        if !self.history.is_empty() {
            ui.strong(&self.tr("Recently played"));
            ui.space(4.0);
            let recent: Vec<Track> = self.history.iter().take(8).cloned().collect();
            let height = (recent.len() as f32 * 46.0).min(46.0 * 8.0);
            if let Some(action) = self.track_list(ui, "home-recent", &recent, height, None) {
                self.handle_row_action(action, recent, None);
            }
            ui.space(12.0);
        }

        if !self.top_tracks_cache.is_empty() {
            ui.strong(&self.tr("Your top tracks"));
            ui.space(4.0);
            let top: Vec<Track> = self
                .top_tracks_cache
                .iter()
                .map(|t| t.track.clone())
                .take(8)
                .collect();
            let height = (top.len() as f32 * 46.0).min(46.0 * 8.0);
            if let Some(action) = self.track_list(ui, "home-top", &top, height, None) {
                self.handle_row_action(action, top, None);
            }
            ui.space(12.0);
        }

        let liked_label = format!("Liked Songs · {} songs", self.liked_tracks.len());
        if ui.button(&liked_label).clicked() {
            self.set_page(Page::Liked, 3);
        }
        ui.space(12.0);
        ui.strong("Your playlists");
        ui.space(4.0);
        self.playlist_buttons(ui);
    }

    fn render_search(&mut self, ui: &mut Ui) {
        ui.heading(&self.tr("Search"));
        let _resp = ui.search_field(&mut self.search_query, "Songs, artists, albums…");
        ui.space(6.0);
        if self.searching_online {
            ui.caption("Searching online…");
        } else if ui.button("Search online with yt-dlp").clicked() {
            let query = self.search_query.clone();
            self.spawn_online_search(query);
        }
        ui.space(10.0);

        if self.search_query.trim().is_empty() {
            ui.caption("Results from your library will appear as you type.");
            return;
        }
        let local = self.local_search_results();
        ui.strong("In your library");
        ui.space(4.0);
        if local.is_empty() {
            ui.caption("No matches in your library.");
        } else {
            let height = (local.len() as f32 * 46.0).min(46.0 * 10.0);
            if let Some(action) = self.track_list(ui, "search-local", &local, height, None) {
                self.handle_row_action(action, local, None);
            }
        }
        ui.space(12.0);
        if !self.online_results.is_empty() {
            ui.strong("Online results");
            ui.space(4.0);
            let online = self.online_results.clone();
            let height = (online.len() as f32 * 46.0).min(46.0 * 10.0);
            if let Some(action) = self.track_list(ui, "search-online", &online, height, None) {
                self.handle_row_action(action, online, None);
            }
        }
    }

    fn render_library(&mut self, ui: &mut Ui) {
        ui.heading(&self.tr("Library"));
        ui.space(6.0);
        ui.horizontal(|ui| {
            let _name = ui.search_field(&mut self.new_playlist_name, "New playlist name");
            if ui.button("Create playlist").clicked() {
                let name = self.new_playlist_name.trim().to_string();
                let name = if name.is_empty() {
                    "New playlist".to_string()
                } else {
                    name
                };
                self.new_playlist_name.clear();
                self.spawn_library_write(move |library| {
                    library.create_playlist(&name, "");
                });
            }
        });
        ui.space(10.0);
        let liked_label = format!("Liked Songs · {} songs", self.liked_tracks.len());
        if ui.button(&liked_label).clicked() {
            self.set_page(Page::Liked, 3);
        }
        ui.space(12.0);
        ui.strong("Playlists");
        ui.space(4.0);
        self.playlist_buttons(ui);
        ui.space(12.0);
        ui.strong("Import from share link");
        ui.space(4.0);
        ui.horizontal(|ui| {
            let _link = ui.search_field(
                &mut self.share_import_text,
                "Paste a moodify:// playlist link",
            );
            if ui.button("Import").clicked() {
                let link = self.share_import_text.trim().to_string();
                if !link.is_empty() {
                    self.share_import_text.clear();
                    self.handle_share_link(&link);
                }
            }
        });
        ui.space(10.0);
        ui.strong(&self.tr("Import folder"));
        ui.space(4.0);
        ui.horizontal(|ui| {
            let hint = self.tr("Path to a folder of audio files");
            let _folder = ui.search_field(&mut self.local_import_path, &hint);
            if ui.button(&self.tr("Import folder")).clicked() {
                let folder = self.local_import_path.trim().to_string();
                if !folder.is_empty() {
                    self.local_import_path.clear();
                    self.spawn_local_import(folder);
                }
            }
        });
    }

    fn render_playlist(&mut self, ui: &mut Ui) {
        let name = self.current_playlist_name();
        ui.heading(if name.is_empty() { "Playlist" } else { &name });
        let tracks = self.current_playlist_tracks();
        ui.caption(&format!("{} songs", tracks.len()));
        ui.space(6.0);
        ui.horizontal(|ui| {
            if ui.button("Play").clicked() && !tracks.is_empty() {
                self.play_context(tracks.clone(), 0);
            }
            if ui.button("Shuffle play").clicked() && !tracks.is_empty() {
                self.set_shuffle(true);
                self.play_context(tracks.clone(), 0);
            }
        });
        ui.space(8.0);
        if tracks.is_empty() {
            ui.caption("No songs in this playlist yet.");
            return;
        }
        let height = (tracks.len() as f32 * 46.0).min(46.0 * 14.0);
        let playlist_id = self.selected_playlist;
        if let Some(action) = self.track_list(ui, "playlist-tracks", &tracks, height, playlist_id) {
            self.handle_row_action(action, tracks, playlist_id);
        }
    }

    fn render_liked(&mut self, ui: &mut Ui) {
        ui.heading("Liked Songs");
        let tracks = self.liked_tracks.clone();
        ui.caption(&format!("{} songs", tracks.len()));
        ui.space(6.0);
        ui.horizontal(|ui| {
            if ui.button("Play").clicked() && !tracks.is_empty() {
                self.play_context(tracks.clone(), 0);
            }
            if ui.button("Shuffle play").clicked() && !tracks.is_empty() {
                self.set_shuffle(true);
                self.play_context(tracks.clone(), 0);
            }
        });
        ui.space(8.0);
        if tracks.is_empty() {
            ui.caption("Songs you like will live here.");
            return;
        }
        let height = (tracks.len() as f32 * 46.0).min(46.0 * 14.0);
        if let Some(action) = self.track_list(ui, "liked-tracks", &tracks, height, None) {
            self.handle_row_action(action, tracks, None);
        }
    }

    fn render_settings(&mut self, ui: &mut Ui) {
        ui.heading(&self.tr("Settings"));
        ui.space(6.0);

        ui.label(&self.tr("Language"));
        let saved_language = self
            .settings
            .get_string("moodify/language")
            .unwrap_or_default();
        let mut language_idx = crate::i18n::UI_LANGUAGES
            .iter()
            .position(|code| *code == saved_language)
            .unwrap_or(0);
        if ui
            .segmented(&mut language_idx, &crate::i18n::LANGUAGE_LABELS)
            .changed()
        {
            let code = crate::i18n::UI_LANGUAGES[language_idx];
            self.set_language(code);
        }
        ui.caption(&self.tr("Moodify's interface language - applies immediately"));
        ui.space(10.0);

        ui.strong(&self.tr("Playback"));
        ui.space(4.0);
        ui.label(&format!("Volume · {}%", self.volume_percent));
        let resp = ui.slider(&mut self.volume_slider, 0.0..=100.0);
        ui.ctx.access_label(resp.id, "Volume");
        if resp.changed() {
            self.set_volume(self.volume_slider);
        }
        ui.space(4.0);

        let mut shuffle_on = self.shuffle;
        if ui.toggle(&mut shuffle_on, "Shuffle").changed() {
            self.set_shuffle(shuffle_on);
        }
        ui.caption("Shuffle");
        ui.space(4.0);

        ui.label("Repeat");
        let mut repeat_idx = match self.repeat {
            RepeatMode::Off => 0usize,
            RepeatMode::One => 1,
            RepeatMode::All => 2,
        };
        if ui
            .segmented(&mut repeat_idx, &["Off", "One", "All"])
            .changed()
        {
            self.set_repeat(match repeat_idx {
                1 => RepeatMode::One,
                2 => RepeatMode::All,
                _ => RepeatMode::Off,
            });
        }
        ui.space(4.0);

        ui.label("Streaming quality");
        let mut quality_idx = self.quality_index.clamp(0, 4) as usize;
        if ui.segmented(&mut quality_idx, &QUALITY_LABELS).changed() {
            self.quality_index = quality_idx as i32;
            self.settings
                .set_i32("moodify/settings/streamingQuality", self.quality_index);
        }
        ui.space(4.0);

        let mut offline = self.offline_only;
        if ui.toggle(&mut offline, "Offline mode").changed() {
            self.offline_only = offline;
            self.settings.set_bool("moodify/offlineOnly", offline);
        }
        ui.caption("Offline mode — only local and already-downloaded songs play");
        ui.space(10.0);

        ui.strong("Crossfade");
        let mut crossfade_on = self.crossfade;
        if ui
            .toggle(&mut crossfade_on, "Blend the end of one song into the next")
            .changed()
        {
            self.crossfade = crossfade_on;
            self.settings
                .set_bool("moodify/settings/crossfade", crossfade_on);
            self.apply_mix();
        }
        let mut secs = self.crossfade_secs as f32;
        let resp = ui.slider(&mut secs, 1.0..=12.0);
        ui.ctx.access_label(resp.id, "Crossfade seconds");
        ui.caption(&format!("{}s", secs.round() as i32));
        if resp.changed() {
            self.crossfade_secs = (secs.round() as i32).clamp(1, 12);
            self.settings
                .set_i32("moodify/settings/crossfadeSeconds", self.crossfade_secs);
            self.apply_mix();
        }
        ui.space(10.0);
        self.eq_controls(ui);
        ui.space(10.0);
        ui.strong("Updates");
        ui.caption(&format!(
            "Moodify {}",
            moodify_clients::updates::current_version()
        ));
        if !self.update_status.is_empty() {
            ui.caption(&self.update_status.clone());
        }
        ui.horizontal(|ui| {
            if self.update_busy {
                ui.caption("Working…");
            } else if self.downloaded_update.is_some() {
                if ui.button("Install update").clicked() {
                    self.pending_install = true;
                }
            } else if self.update_available.is_some() {
                if ui.button("Download update").clicked() {
                    self.spawn_update_download();
                }
            } else if ui.button("Check for updates").clicked() {
                self.spawn_update_check();
            }
        });
        let mut auto_update = self
            .settings
            .get_bool("moodify/autoUpdateCheck")
            .unwrap_or(true);
        if ui
            .toggle(&mut auto_update, "Check for updates automatically")
            .changed()
        {
            self.settings
                .set_bool("moodify/autoUpdateCheck", auto_update);
        }
        ui.space(10.0);

        ui.strong("Discord rich presence");
        let mut discord_on = self.discord_enabled;
        if ui
            .toggle(&mut discord_on, "Show what you're listening to on Discord")
            .changed()
        {
            self.set_discord_enabled(discord_on);
        }
        ui.caption("Discord Application ID");
        let resp = ui.search_field(&mut self.discord_app_id, "Discord Application ID");
        if resp.changed() {
            let value = self.discord_app_id.trim().to_string();
            self.settings.set_string("discord/applicationId", &value);
            if self.discord_enabled {
                self.set_discord_enabled(false);
                self.set_discord_enabled(true);
            }
        }
        ui.horizontal(|ui| {
            if self.discord_account.is_empty() {
                if ui.button("Sign in with Discord").clicked() {
                    if let Some(url) = self.prepare_discord_auth() {
                        ui.ctx
                            .host_commands
                            .push(rust_glass::context::HostCommand::OpenUrl(url));
                    }
                }
            } else {
                ui.caption(&format!("Signed in as {}", self.discord_account.clone()));
                if ui.button("Sign out").clicked() {
                    self.sign_out_discord();
                }
            }
        });
        if !self.discord_status.is_empty() {
            ui.caption(&self.discord_status.clone());
        }
        ui.space(10.0);

        ui.strong("Notifications");
        let mut silent = self
            .settings
            .get_bool("moodify/notifications/silent")
            .unwrap_or(true);
        if ui.toggle(&mut silent, "Silent notifications").changed() {
            self.settings
                .set_bool("moodify/notifications/silent", silent);
        }
        ui.caption("Silent toasts don't ping — they appear without sound");
        ui.space(10.0);

        ui.strong("Voice");
        if ui.button("Test voice").clicked() {
            crate::platform::speak_text_async(
                "Moodify voice test. Your DJ lines will play here.".into(),
            );
        }
        ui.space(10.0);

        ui.strong(&self.tr("JS modules (.arch)"));
        ui.caption(&self.tr("Import .arch packages or .js files by path; modules can provide search, lyrics and stream URLs"));
        let modules = self.arch_modules.clone();
        if modules.is_empty() {
            ui.caption(&self.tr("No modules imported."));
        }
        for info in &modules {
            let mut enabled = info.enabled;
            let label = format!("{} · {}", info.name, info.version);
            if ui.toggle(&mut enabled, &label).changed() {
                self.arch.set_module_enabled(&info.id, enabled);
                self.arch_modules = self.arch.modules();
            }
            if !info.author.is_empty() || !info.description.is_empty() {
                ui.caption(&format!("{} — {}", info.author, info.description));
            }
            if !info.load_error.is_empty() {
                ui.caption(&format!("{}: {}", self.tr("Load error"), info.load_error));
            }
        }
        ui.horizontal(|ui| {
            let hint = self.tr("Path to .arch or .js file");
            let _path = ui.search_field(&mut self.arch_import_path, &hint);
            if ui.button(&self.tr("Import")).clicked() {
                let path = self.arch_import_path.trim().to_string();
                if !path.is_empty() {
                    self.arch_import_path.clear();
                    self.spawn_arch_import(path);
                }
            }
            if ui.button(&self.tr("Reload modules")).clicked() {
                self.spawn_arch_reload();
            }
        });
        ui.space(10.0);
        ui.caption("Diagnostics are anonymous (counts only) and queue locally until an endpoint is configured.");
    }

    fn eq_controls(&mut self, ui: &mut Ui) {
        ui.strong(&self.tr("Equalizer"));
        let mut eq_on = self.eq_enabled;
        if ui
            .toggle(&mut eq_on, &self.tr("Enable equalizer"))
            .changed()
        {
            self.eq_enabled = eq_on;
            self.settings.set_bool("eq/enabled", eq_on);
            self.apply_mix();
        }
        let mut preamp = self.preamp_db as f32;
        ui.label("Preamp");
        let resp = ui.slider(&mut preamp, -12.0..=12.0);
        ui.ctx.access_label(resp.id, "EQ preamp");
        if resp.changed() {
            self.preamp_db = f64::from(preamp);
            self.settings.set_f64("eq/preamp", self.preamp_db);
            self.apply_mix();
        }
        for i in 0..moodify_audio::dsp::BAND_COUNT {
            let freq = moodify_audio::dsp::BAND_FREQS[i];
            ui.label(&format_freq(freq));
            let mut gain = self.eq_bands[i] as f32;
            let resp = ui.slider(&mut gain, -12.0..=12.0);
            ui.ctx
                .access_label(resp.id, format!("EQ band {}", format_freq(freq)));
            if resp.changed() {
                self.eq_bands[i] = f64::from(gain);
                self.settings
                    .set_f64(&format!("eq/band{i}"), self.eq_bands[i]);
                self.apply_mix();
            }
        }
    }

    fn render_equalizer_page(&mut self, ui: &mut Ui) {
        ui.heading(&self.tr("Equalizer"));
        ui.space(6.0);
        self.eq_controls(ui);
    }

    fn render_charts(&mut self, ui: &mut Ui) {
        ui.heading(&self.tr("Charts"));
        ui.space(6.0);
        ui.horizontal(|ui| {
            let _country = ui.search_field(&mut self.charts_country_input, "US");
            if ui.button(&self.tr("Load chart")).clicked() {
                self.spawn_charts_load();
            }
        });
        if self.charts_loading {
            ui.caption(&self.tr("Loading chart…"));
        }
        ui.space(8.0);
        if self.charts_tracks.is_empty() {
            ui.caption(&self.tr("The country top-songs chart will appear here."));
            return;
        }
        let tracks = self.charts_tracks.clone();
        let height = (tracks.len() as f32 * 46.0).min(46.0 * 14.0);
        if let Some(action) = self.track_list(ui, "charts-tracks", &tracks, height, None) {
            self.handle_row_action(action, tracks, None);
        }
    }

    fn render_podcasts(&mut self, ui: &mut Ui) {
        ui.heading(&self.tr("Podcasts"));
        ui.space(6.0);
        ui.horizontal(|ui| {
            let hint = self.tr("Podcast RSS URL");
            let _url = ui.search_field(&mut self.podcast_url_input, &hint);
            if ui.button(&self.tr("Subscribe")).clicked() {
                let url = self.podcast_url_input.trim().to_string();
                if !url.is_empty() {
                    self.podcast_url_input.clear();
                    self.spawn_podcast_fetch(url);
                }
            }
        });
        if self.podcast_loading {
            ui.caption(&self.tr("Loading feed…"));
        }
        ui.space(8.0);
        if self.podcast_subscriptions.is_empty() {
            ui.caption(&self.tr("No podcast subscriptions yet. Paste an RSS feed URL above."));
            return;
        }
        let subscriptions = self.podcast_subscriptions.clone();
        for subscription in &subscriptions {
            ui.strong(&subscription.title);
            ui.space(2.0);
            ui.horizontal(|ui| {
                if ui.button(&self.tr("Refresh")).clicked() {
                    self.spawn_podcast_fetch(subscription.feed_url.clone());
                }
            });
            let episodes = self
                .podcast_episodes
                .get(&subscription.feed_url)
                .cloned()
                .unwrap_or_default();
            if episodes.is_empty() {
                ui.caption(&self.tr("No episodes loaded."));
            } else {
                let tracks: Vec<Track> = episodes
                    .iter()
                    .map(|episode| Track {
                        title: episode.title.clone(),
                        artist: subscription.title.clone(),
                        duration_sec: episode.duration_sec,
                        local_file: if episode.local_file.is_empty() {
                            episode.audio_url.clone()
                        } else {
                            episode.local_file.clone()
                        },
                        ..Default::default()
                    })
                    .collect();
                let height = (tracks.len() as f32 * 46.0).min(46.0 * 8.0);
                if let Some(action) = self.track_list(ui, "podcast-episodes", &tracks, height, None)
                {
                    self.handle_row_action(action, tracks, None);
                }
            }
            ui.space(10.0);
        }
    }

    fn render_radio(&mut self, ui: &mut Ui) {
        ui.heading(&self.tr("Radio"));
        ui.space(6.0);
        match self.current_track() {
            Some(track) => {
                ui.caption(&format!(
                    "{}: {} — {}",
                    self.tr("Seeded from"),
                    track.artist,
                    track.title
                ));
            }
            None => {
                ui.caption(&self.tr("Radio builds a queue from your library taste (likes, skips, listening history)."));
            }
        }
        ui.space(6.0);
        if ui.button(&self.tr("Build radio")).clicked() {
            self.spawn_radio_build();
        }
        if self.radio_loading {
            ui.caption(&self.tr("Building radio…"));
        }
        ui.space(8.0);
        if !self.radio_tracks.is_empty() {
            let tracks = self.radio_tracks.clone();
            let height = (tracks.len() as f32 * 46.0).min(46.0 * 12.0);
            if let Some(action) = self.track_list(ui, "radio-tracks", &tracks, height, None) {
                self.handle_row_action(action, tracks, None);
            }
        }
    }

    fn render_wrapped(&mut self, ui: &mut Ui) {
        ui.heading(&self.tr("Wrapped"));
        ui.space(6.0);
        if !self.library_loaded {
            ui.caption(&self.tr("Loading your library…"));
        }
        let listened = self.stats_total_listened_sec;
        ui.label(&format!(
            "{}: {} · {} {} {}m",
            self.tr("Total plays"),
            self.stats_total_plays,
            self.tr("Listened"),
            listened / 3600,
            (listened % 3600) / 60
        ));
        ui.space(10.0);
        if !self.top_tracks_cache.is_empty() {
            ui.strong(&self.tr("Your top tracks"));
            ui.space(4.0);
            let top: Vec<Track> = self
                .top_tracks_cache
                .iter()
                .map(|top| top.track.clone())
                .collect();
            let height = (top.len() as f32 * 46.0).min(46.0 * 10.0);
            if let Some(action) = self.track_list(ui, "wrapped-top", &top, height, None) {
                self.handle_row_action(action, top, None);
            }
            ui.space(10.0);
        }
        if !self.top_artists_cache.is_empty() {
            ui.strong(&self.tr("Your top artists"));
            ui.space(4.0);
            for artist in self.top_artists_cache.clone() {
                ui.label(&format!("{} · {}", artist.name, artist.plays));
            }
        }
    }

    fn render_profile(&mut self, ui: &mut Ui) {
        ui.heading(&self.tr("Profile"));
        ui.space(6.0);
        ui.strong(&self.profile.display_name());
        ui.space(6.0);
        ui.label(&self.tr("Display name"));
        let name_hint = self.tr("Display name");
        let _name = ui.search_field(&mut self.profile_name_input, &name_hint);
        ui.label(&self.tr("Bio"));
        let bio_hint = self.tr("Bio");
        let _bio = ui.search_field(&mut self.profile_bio_input, &bio_hint);
        if ui.button(&self.tr("Save profile")).clicked() {
            let name = self.profile_name_input.trim().to_string();
            let bio = self.profile_bio_input.trim().to_string();
            self.profile.set_display_name(&name);
            self.profile.set_bio(&bio);
            self.pending_toast = Some(self.tr("Profile saved"));
        }
        ui.space(10.0);
        ui.label(&self.tr("Avatar image path"));
        let avatar_hint = self.tr("Path to PNG or JPEG image");
        let _avatar = ui.search_field(&mut self.profile_avatar_path_input, &avatar_hint);
        ui.horizontal(|ui| {
            if ui.button(&self.tr("Load avatar")).clicked() {
                let path = self.profile_avatar_path_input.trim().to_string();
                match std::fs::read(&path) {
                    Ok(bytes) => {
                        self.profile.set_avatar_png(&bytes);
                        self.pending_toast = Some(self.tr("Avatar updated"));
                    }
                    Err(error) => {
                        self.pending_toast =
                            Some(format!("{}: {error}", self.tr("Could not read avatar")));
                    }
                }
            }
            if ui.button(&self.tr("Clear avatar")).clicked() {
                self.profile.clear_avatar();
                self.pending_toast = Some(self.tr("Avatar cleared"));
            }
        });
        ui.caption(
            &self.tr("Your Moodify profile — name, photo and bio are stored on this device"),
        );
    }

    fn render_artist(&mut self, ui: &mut Ui) {
        ui.heading(&self.artist_name);
        let tracks = self.artist_tracks();
        ui.caption(&format!("{} {}", tracks.len(), self.tr("songs")));
        ui.space(6.0);
        ui.horizontal(|ui| {
            if ui.button(&self.tr("Play")).clicked() && !tracks.is_empty() {
                self.play_context(tracks.clone(), 0);
            }
            if ui.button(&self.tr("Shuffle play")).clicked() && !tracks.is_empty() {
                self.set_shuffle(true);
                self.play_context(tracks.clone(), 0);
            }
        });
        ui.space(8.0);
        if tracks.is_empty() {
            ui.caption(&self.tr("No songs by this artist in your library yet."));
            return;
        }
        let height = (tracks.len() as f32 * 46.0).min(46.0 * 14.0);
        if let Some(action) = self.track_list(ui, "artist-tracks", &tracks, height, None) {
            self.handle_row_action(action, tracks, None);
        }
    }

    fn render_fullscreen(&mut self, ui: &mut Ui) {
        let nav = self.nav_selected;
        if ui.button(&self.tr("Back")).clicked() {
            let previous = self.page_before_fullscreen;
            self.set_page(previous, nav);
        }
        ui.space(10.0);
        match self.current_track() {
            Some(track) => {
                ui.heading(&track.title);
                ui.secondary(&track.artist);
                if !track.album.is_empty() {
                    ui.caption(&track.album);
                }
                ui.space(10.0);
                ui.strong(&self.tr("Lyrics"));
                if !self.lyrics_provider.is_empty() {
                    ui.caption(&self.lyrics_provider.clone());
                }
                ui.space(4.0);
                self.lyrics_view(ui);
            }
            None => {
                ui.caption(&self.tr("Nothing is playing."));
            }
        }
    }

    fn render_notifications(&mut self, ui: &mut Ui) {
        ui.heading(&self.tr("Notifications"));
        ui.space(6.0);
        let items = self.notifications.items().to_vec();
        if items.is_empty() {
            ui.caption(&self.tr("You're all caught up."));
            return;
        }
        if self.notifications.unread_count() > 0 && ui.button(&self.tr("Mark all read")).clicked() {
            self.notifications.mark_all_read();
            self.pending_notification_id = None;
        }
        ui.space(6.0);
        for item in items {
            ui.strong(&item.title);
            ui.caption(&format!("{} · {}", item.category.title(), item.subtitle));
            if item.category == moodify_clients::notifications::NotificationCategory::AppUpdate
                && ui.button(&self.tr("Open Settings to install")).clicked()
            {
                self.set_page(Page::Settings, 10);
            }
            if !item.read && ui.button(&self.tr("Mark read")).clicked() {
                self.notifications.mark_read(&item.id);
            }
            ui.space(8.0);
        }
    }

    pub(crate) fn track_list(
        &mut self,
        ui: &mut Ui,
        id: &'static str,
        tracks: &[Track],
        height: f32,
        playlist_id: Option<i32>,
    ) -> Option<RowAction> {
        let context: Vec<Track> = tracks.to_vec();
        let current_key = self.current_track().map(|t| track_key(&t));
        let liked_keys = self.liked_keys.clone();
        let mut pending: Option<RowAction> = None;
        ScrollArea::new().id(id).height(height.max(46.0)).show_rows(
            ui,
            46.0,
            context.len(),
            |ui, range| {
                let width = ui.available_width();
                for i in range {
                    let track = &context[i];
                    let resp = ui.allocate_response(vec2(width, 46.0), Sense::Click);
                    let is_current = current_key.as_deref() == Some(track_key(track).as_str());
                    if is_current {
                        ui.painter()
                            .fill(resp.rect, 8.0, Color::rgba(0.98, 0.18, 0.28, 0.16));
                    } else if resp.hovered() {
                        ui.painter().fill(resp.rect, 8.0, Color::white(0.05));
                    }
                    let title_style = TextStyle::new(13.5).weight(Weight::Semibold);
                    let title_layout = ui.layout_text(&track.title, &title_style);
                    ui.painter().text(
                        resp.rect.min + vec2(10.0, 5.0),
                        &title_layout,
                        Color::white(0.92),
                    );
                    let sub = format!("{} · {}", track.artist, format_duration(track.duration_sec));
                    let sub_style = TextStyle::new(11.5);
                    let sub_layout = ui.layout_text(&sub, &sub_style);
                    ui.painter().text(
                        resp.rect.min + vec2(10.0, 25.0),
                        &sub_layout,
                        Color::white(0.62),
                    );
                    if liked_keys.contains(&track_key(track).to_lowercase()) {
                        let style = TextStyle::new(11.0);
                        let layout = ui.layout_text("Liked", &style);
                        ui.painter().text(
                            vec2(resp.rect.max.x - 52.0, resp.rect.min.y + 16.0),
                            &layout,
                            Color::rgba(0.98, 0.18, 0.28, 0.9),
                        );
                    }
                    if resp.clicked() {
                        pending = Some(RowAction::Play(i));
                    }
                    let track_clone = track.clone();
                    let liked = liked_keys.contains(&track_key(track).to_lowercase());
                    context_menu(ui.ctx, &resp, 220.0, |menu| {
                        if menu.add(MenuItem::new("Play")).clicked() {
                            pending = Some(RowAction::Play(i));
                        }
                        if menu.add(MenuItem::new("Play next")).clicked() {
                            pending = Some(RowAction::PlayNext(track_clone.clone()));
                        }
                        if menu.add(MenuItem::new("Add to queue")).clicked() {
                            pending = Some(RowAction::AddToQueue(track_clone.clone()));
                        }
                        if !track_clone.artist.trim().is_empty()
                            && menu.add(MenuItem::new("Go to artist")).clicked()
                        {
                            pending = Some(RowAction::GoToArtist(track_clone.artist.clone()));
                        }
                        let like_label = if liked { "Unlike" } else { "Like" };
                        if menu.add(MenuItem::new(like_label)).clicked() {
                            pending = Some(RowAction::ToggleLike(track_clone.clone()));
                        }
                        if menu.add(MenuItem::new("Download")).clicked() {
                            pending = Some(RowAction::Download(track_clone.clone()));
                        }
                        if let Some(pid) = playlist_id {
                            if menu
                                .add(MenuItem::new("Remove from playlist").destructive())
                                .clicked()
                            {
                                pending = Some(RowAction::RemoveFromPlaylist {
                                    track: track_clone.clone(),
                                    playlist_id: pid,
                                });
                            }
                        }
                    });
                }
            },
        );
        pending
    }

    pub(crate) fn render_player_bar(&mut self, ctx: &mut Context, screen: Rect) {
        let bar = rect(18.0, screen.max.y - 108.0, screen.width() - 36.0, 92.0);
        let current = self.current_track();
        let cover = current
            .as_ref()
            .map(|track| self.texture_for_track(ctx, track));
        let material = Material {
            saturation: 1.5,
            ..Material::REGULAR
        };
        Panel::new("player-bar", bar)
            .corner(Corner::Capsule)
            .material(material)
            .padding(14.0)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if let Some(id) = cover {
                        ui.image(id, vec2(48.0, 48.0), Corner::Radius(10.0));
                    }
                    ui.vertical(150.0, |ui| match &current {
                        Some(track) => {
                            ui.strong(&ellipsize(&track.title, 26));
                            ui.secondary(&ellipsize(&track.artist, 26));
                        }
                        None => {
                            ui.strong("Nothing playing");
                            ui.secondary("Pick a song to start");
                        }
                    });
                    if current.is_some() {
                        let liked = current.as_ref().map(|t| self.is_liked(t)).unwrap_or(false);
                        let resp = ui.icon_button(Icon::Heart);
                        ui.ctx
                            .access_label(resp.id, if liked { "Unlike" } else { "Like" });
                        if resp.clicked() {
                            if let Some(track) = current.clone() {
                                self.toggle_like(track);
                            }
                        }
                        let resp = ui.icon_button(Icon::Backward);
                        ui.ctx.access_label(resp.id, "Previous track");
                        if resp.clicked() {
                            self.previous_track();
                        }
                        let play_icon = if self.want_playing {
                            Icon::Pause
                        } else {
                            Icon::Play
                        };
                        let resp = ui.icon_button(play_icon);
                        ui.ctx.access_label(
                            resp.id,
                            if self.want_playing { "Pause" } else { "Play" },
                        );
                        if resp.clicked() {
                            self.toggle_play_pause();
                        }
                        let resp = ui.icon_button(Icon::Forward);
                        ui.ctx.access_label(resp.id, "Next track");
                        if resp.clicked() {
                            self.next_track();
                        }
                    }

                    let duration_ms = self.current_duration_ms();
                    let duration_secs = (duration_ms as f32 / 1000.0).max(1.0);
                    if self.loaded_generation != 0 {
                        self.seek_secs = (self.current_position_ms as f32) / 1000.0;
                    }
                    let resp =
                        ui.add(Slider::new(&mut self.seek_secs, 0.0..=duration_secs).width(300.0));
                    ui.ctx.access_label(resp.id, "Seek");
                    if resp.changed() {
                        let ms = (self.seek_secs * 1000.0) as i64;
                        self.seek_to_ms(ms);
                    }
                    let pos_label = format_time_ms(self.current_position_ms);
                    let dur_label = format_time_ms(duration_ms);
                    ui.label(&format!("{pos_label} / {dur_label}"));

                    let resp =
                        ui.add(Slider::new(&mut self.volume_slider, 0.0..=100.0).width(110.0));
                    ui.ctx.access_label(resp.id, "Volume");
                    if resp.changed() {
                        self.set_volume(self.volume_slider);
                    }

                    if ui
                        .button(if self.shuffle {
                            "Shuffle on"
                        } else {
                            "Shuffle"
                        })
                        .clicked()
                    {
                        let next = !self.shuffle;
                        self.set_shuffle(next);
                    }
                    let repeat_label = match self.repeat {
                        RepeatMode::Off => "Repeat off",
                        RepeatMode::One => "Repeat one",
                        RepeatMode::All => "Repeat all",
                    };
                    if ui.button(repeat_label).clicked() {
                        self.cycle_repeat();
                    }
                    if ui.button("Queue").clicked() {
                        self.show_now_playing = !self.show_now_playing;
                    }
                    if ui.button("Lyrics").clicked() {
                        self.show_now_playing = !self.show_now_playing;
                    }
                    if self.loading {
                        ui.caption("Loading…");
                    }
                });
            });
    }

    pub(crate) fn render_now_playing(&mut self, ctx: &mut Context, screen: Rect) {
        if !self.show_now_playing {
            return;
        }
        let current = self.current_track();
        let cover = current
            .as_ref()
            .map(|track| self.texture_for_track(ctx, track));
        let panel_rect = rect(screen.max.x - 410.0, 14.0, 396.0, screen.height() - 136.0);
        let queue_labels: Vec<String> = self
            .queue
            .queue()
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let marker = if i as i32 == self.queue.current_index() {
                    "> "
                } else {
                    "  "
                };
                format!("{marker}{} — {}", t.artist, t.title)
            })
            .collect();
        let queue_len = queue_labels.len();
        let mut indices: Vec<usize> = (0..queue_len).collect();
        let old_indices = indices.clone();
        let mut clicked_queue: Option<usize> = None;
        let mut moved = false;

        Panel::new("now-playing", panel_rect)
            .corner(Corner::Radius(18.0))
            .material(Material::REGULAR)
            .padding(16.0)
            .show(ctx, |ui| {
                ScrollArea::new().id("np-scroll").show(ui, |ui| {
                    ui.heading(&self.tr("Now playing"));
                    ui.space(6.0);
                    match &current {
                        Some(track) => {
                            if let Some(id) = cover {
                                ui.image(id, vec2(180.0, 180.0), Corner::Radius(14.0));
                                ui.space(8.0);
                            }
                            ui.heading(&track.title);
                            ui.secondary(&track.artist);
                            if !track.album.is_empty() {
                                ui.caption(&track.album);
                            }
                        }
                        None => {
                            ui.caption("Nothing is playing.");
                        }
                    }
                    ui.space(8.0);
                    ui.horizontal(|ui| {
                        let resp = ui.icon_button(if self.want_playing {
                            Icon::Pause
                        } else {
                            Icon::Play
                        });
                        ui.ctx.access_label(
                            resp.id,
                            if self.want_playing { "Pause" } else { "Play" },
                        );
                        if resp.clicked() {
                            self.toggle_play_pause();
                        }
                        let resp = ui.icon_button(Icon::Forward);
                        ui.ctx.access_label(resp.id, "Next track");
                        if resp.clicked() {
                            self.next_track();
                        }
                        if current.is_some() {
                            let liked = current.as_ref().map(|t| self.is_liked(t)).unwrap_or(false);
                            if ui.button(if liked { "Liked" } else { "Like" }).clicked() {
                                if let Some(track) = current.clone() {
                                    self.toggle_like(track);
                                }
                            }
                            if ui.button(&self.tr("Fullscreen")).clicked() {
                                self.page_before_fullscreen = self.page;
                                let nav = self.nav_selected;
                                self.set_page(Page::Fullscreen, nav);
                            }
                        }
                    });
                    ui.space(10.0);
                    ui.separator();
                    ui.strong(&self.tr("Lyrics"));
                    if !self.lyrics_provider.is_empty() {
                        ui.caption(&self.lyrics_provider);
                    }
                    ui.space(4.0);
                    self.lyrics_view(ui);
                    ui.space(10.0);
                    ui.separator();
                    ui.strong(&self.tr("Queue"));
                    ui.caption(&format!("{} songs · drag to reorder", queue_len));
                    ui.space(4.0);
                    if queue_len == 0 {
                        ui.caption("The queue is empty.");
                    } else {
                        moved = ui.reorder("app-queue", &mut indices, |ui, &idx| {
                            ui.horizontal(|ui| {
                                let resp = ui.icon_button(Icon::Play);
                                ui.ctx.access_label(resp.id, "Play from queue");
                                if resp.clicked() {
                                    clicked_queue = Some(idx);
                                }
                                if let Some(label) = queue_labels.get(idx) {
                                    ui.label(label);
                                }
                            });
                        });
                    }
                });
            });

        if moved {
            if let Some((from, to)) = single_move(&old_indices, &indices) {
                self.queue.move_item(from as i32, to as i32);
                self.save_session_async();
            }
        }
        if let Some(index) = clicked_queue {
            self.play_queue_index(index);
        }
    }

    fn lyrics_view(&mut self, ui: &mut Ui) {
        let lines = self.lyrics_lines.clone();
        if lines.is_empty() {
            if self.lyrics_text.is_none() {
                ui.caption("Loading lyrics…");
            } else {
                ui.caption("No lyrics found for this track.");
            }
            return;
        }
        let position = self.current_position_ms;
        let mut active: Option<usize> = None;
        for (i, (time, _)) in lines.iter().enumerate() {
            if let Some(ms) = time {
                if *ms <= position {
                    active = Some(i);
                }
            }
        }
        for (i, (time, text)) in lines.iter().enumerate() {
            if let Some(a) = active {
                if i + 2 < a || i > a + 3 {
                    continue;
                }
            }
            let is_active = active == Some(i);
            let height = 34.0;
            let width = ui.available_width();
            let resp = ui.allocate_response(vec2(width, height), Sense::Hover);
            let style = if is_active {
                TextStyle::new(17.0).weight(Weight::Semibold)
            } else {
                TextStyle::new(14.5)
            };
            let layout = ui.layout_text(text, &style);
            let text_width = layout.size.x.min(width);
            let x = resp.rect.min.x + ((width - text_width) / 2.0).max(0.0);
            let origin = vec2(x, resp.rect.min.y + 7.0);
            if is_active {
                if let (Some(start_ms), Some(next_ms)) =
                    (time, lines.get(i + 1).and_then(|(t, _)| *t))
                {
                    ui.painter().text(origin, &layout, Color::white(0.38));
                    let span = (next_ms - start_ms).max(1) as f32;
                    let frac = ((position - start_ms) as f32 / span).clamp(0.0, 1.0);
                    if frac > 0.0 {
                        use rust_glass::paint::Feather;
                        let sweep = Rect::from_min_size(
                            origin - vec2(0.0, 4.0),
                            vec2(text_width * frac, height),
                        );
                        let mask = ui.painter().add_mask(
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
                        ui.painter().with_mask(mask, |painter| {
                            painter.text(origin, &layout, Color::WHITE);
                        });
                    }
                } else {
                    ui.painter().text(origin, &layout, Color::WHITE);
                }
            } else {
                ui.painter().text(origin, &layout, Color::white(0.55));
            }
        }
    }
}
