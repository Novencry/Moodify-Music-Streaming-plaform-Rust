//! Network and blocking work live outside the render loop. Each signed-in
//! session owns a separate channel, so a late reply cannot reach a new account.
use super::*;
use native::decode_canvas;

pub enum Event {
    Outputs(Vec<(String, String)>),
    Account(String, String),
    Saved(String, u64, bool),
    Page(Route, u64, Result<Arc<Page>, &'static str>),
    Art(String, Option<(u32, u32, Vec<u8>, u32, Vec<u8>)>),
    Canvas(String, u64, Result<Option<canvas::CanvasInfo>, ()>),
    Movie(String, u64, Vec<Arc<Vec<u8>>>),
    History(Option<Vec<RecentItem>>),
    Changed(Result<Option<String>, &'static str>),
    Picked(Option<String>),
    Scanned(bool),
    Cache(Option<u64>),
    ArtistYear(String, Option<u32>),
    DjAccess(Option<bool>),
    Radio(String, String, Result<Vec<Track>, &'static str>),
    LibraryFolder(String, u64, Result<Vec<LibraryItem>, &'static str>),
    Credits(String, Result<TrackCredits, &'static str>),
    ConnectTracks(Vec<String>, Vec<Track>),
    /// Search-as-you-type suggestions for one exact query string:
    /// (query, song tracks, query completion strings).
    Suggestions(String, Vec<Track>, Vec<String>),
    /// Album/playlist download finished: (label, saved, total).
    Downloaded(String, usize, usize),
}
#[derive(Clone)]
pub struct Jobs {
    pub api: ApiClient,
    pub user: String,
    pub tx: mpsc::Sender<Event>,
    pub limit: Arc<tokio::sync::Semaphore>,
    pub tracks: Arc<std::sync::Mutex<HashMap<String, Track>>>,
    /// Unpaired guest mode: Spotify loads degrade gracefully instead
    /// of erroring the whole page (Moodify sources still merge in).
    pub guest: bool,
}
impl Jobs {
    pub fn send(&self, event: Event) {
        let _ = self.tx.send(event);
    }
    /// Search-bar suggestions for `query`: YouTube song results (yt-dlp)
    /// plus query completions, fetched off the render loop. Stale
    /// replies are dropped by the UI by comparing against the live query.
    pub fn suggestions(&self, query: String) {
        // C++ Moodify style: ONE InnerTube POST returns completions +
        // songs/artists/albums — no yt-dlp subprocess on this path.
        let j = self.clone();
        tokio::spawn(async move {
            let q = query.clone();
            let (queries, songs) = tokio::task::spawn_blocking(move || {
                moodify_bridge::innertube_suggestions(&q)
            })
            .await
            .unwrap_or_default();
            j.send(Event::Suggestions(query, songs, queries));
        });
    }
    /// Downloads an album/playlist to `downloads/<label>/` on this
    /// device (Spotify tracks via the decrypted-audio pipeline,
    /// Moodify tracks via the bridge resolver), then registers the
    /// files as local files so they appear under Offline/Local Files.
    pub fn download_tracks(&self, label: String, tracks: Vec<Track>) {
        let j = self.clone();
        tokio::spawn(async move {
            let total = tracks.len();
            let label2 = label.clone();
            let api = j.api.clone();
            let done = tokio::task::spawn_blocking(move || {
                download_album_blocking(&api, &label2, &tracks)
            })
            .await
            .unwrap_or(0);
            j.send(Event::Downloaded(label, done, total));
        });
    }
    pub fn dj_access(&self) {
        let j = self.clone();
        tokio::spawn(async move {
            let available = moodify_spotify::dj::available(&j.api).await;
            j.send(Event::DjAccess(available))
        });
    }
    pub fn artist_year(&self, uri: String, total: u64) {
        let j = self.clone();
        tokio::spawn(async move {
            let pf = Pathfinder::new(j.api.clone());
            let year = moodify_spotify::catalog::load_artist_first_year(&pf, &uri, total).await;
            j.send(Event::ArtistYear(uri, year));
        });
    }
    pub fn load(&self, r: Route, id: u64) {
        let j = self.clone();
        if r == Route::Profile {
            let profile = self.clone();
            tokio::spawn(async move {
                if let Ok((plan, market)) = actions::account_summary(&profile.api).await {
                    profile.send(Event::Account(plan, market))
                }
            });
        }
        tokio::spawn(async move {
            let data = tokio::time::timeout(Duration::from_secs(40), j.fetch(&r))
                .await
                .map_err(|_| "Request timed out. Try again.")
                .and_then(|x| x.map(Arc::new).map_err(|e| friendly(&e.to_string())));
            j.send(Event::Page(r, id, data));
        });
    }
    pub(crate) async fn fetch(&self, r: &Route) -> Result<Page, SpotifyError> {
        let api = &self.api;
        let pf = Pathfinder::new(api.clone());
        let sp = SpClient::new(api.clone());
        let user = (!self.user.is_empty()).then_some(self.user.as_str());
        Ok(match r {
            Route::Home(f) => {
                // Combined home: Moodify chart sections (iTunes Top
                // Songs + Albums, Deezer Chart — the C++ APIs) first,
                // then the Spotify home sections when paired.
                let country = std::env::var("MOODIFY_CHART_COUNTRY")
                    .unwrap_or_else(|_| "US".to_string());
                let (spotify, charts) = tokio::join!(
                    load_home(&pf, f),
                    async move {
                        tokio::task::spawn_blocking(move || {
                            moodify_bridge::home_chart_sections(&country)
                        })
                        .await
                        .unwrap_or_default()
                    },
                );
                let mut home = match spotify {
                    Ok(h) => h,
                    Err(e) if self.guest || !charts.is_empty() => HomeData {
                        greeting: "Made for you".into(),
                        ..Default::default()
                    },
                    Err(e) => return Err(e),
                };
                if !charts.is_empty() {
                    let mut sections = charts;
                    sections.extend(home.sections);
                    home.sections = sections;
                }
                Page::Home(home)
            }
            Route::Search(q) if q.is_empty() => Page::Browse(load_browse(&pf).await?),
            Route::Search(q) => {
                // Combined app: Spotify search in parallel with the
                // Moodify sources (YouTube/yt-dlp and Radio Browser),
                // whose `moodify:` URIs play through the bridge in the
                // player engine. Blocking subprocess/HTTP work runs on
                // blocking threads; both are empty when their tools are
                // unavailable, so Spotify search never waits on them
                // beyond the page-load timeout.
                let yt_query = q.clone();
                let radio_query = q.clone();
                let deezer_query = q.clone();
                let (spotify, yt, radio, deezer) = tokio::join!(
                    load_search_with_shows(&pf, q),
                    async move {
                        tokio::task::spawn_blocking(move || {
                            moodify_bridge::search(&yt_query, 5)
                        })
                        .await
                        .unwrap_or_default()
                    },
                    async move {
                        tokio::task::spawn_blocking(move || {
                            moodify_bridge::search_radio(&radio_query, 5)
                        })
                        .await
                        .unwrap_or_default()
                    },
                    async move {
                        tokio::task::spawn_blocking(move || {
                            moodify_bridge::search_deezer(&deezer_query, 5)
                        })
                        .await
                        .unwrap_or_default()
                    },
                );
                let (mut s, shows) = match spotify {
                    Ok(v) => v,
                    Err(_) if self.guest => (
                        SearchData {
                            query: q.clone(),
                            ..Default::default()
                        },
                        Vec::new(),
                    ),
                    Err(e) => return Err(e),
                };
                s.tracks.extend(yt);
                s.tracks.extend(radio);
                s.tracks.extend(deezer);
                Page::Search(s, shows)
            }
            Route::Library(f) if f.is_empty() => {
                // Combined app: Moodify's local library (SQLite playlists,
                // smart playlists, liked) appended after the Spotify
                // items. Empty when no Moodify DB exists. In guest mode
                // a failed Spotify load degrades to the Moodify items.
                let mut lib = match load_library_v3(&pf, user).await {
                    Ok(v) => v,
                    Err(_) if self.guest => LibraryV3::default(),
                    Err(e) => return Err(e),
                };
                let extra = tokio::task::spawn_blocking(moodify_bridge::library_items)
                    .await
                    .unwrap_or_default();
                lib.total_count += extra.len() as u64;
                lib.items.extend(extra);
                Page::Library(lib)
            }
            Route::Library(f) => {
                Page::Library(load_library_folder(&pf, user, Some(f)).await?)
            }
            Route::Item(u, _) if moodify_bridge::is_library_uri(u) => {
                // Moodify storage pages render through the standard list
                // page; tracks inside resolve via the bridge in the player.
                let uri = u.clone();
                let page = tokio::task::spawn_blocking(move || {
                    moodify_bridge::library_playlist_page(&uri)
                })
                .await
                .ok()
                .flatten();
                match page {
                    Some(p) => Page::List(p),
                    None => {
                        return Err(SpotifyError::Status {
                            status: 404,
                            body: "Moodify item not found".into(),
                        })
                    }
                }
            }
            Route::Item(u, offset) => match u.split(':').nth(1) {
                Some("album") => Page::Album(load_album(&pf, u).await?),
                Some("artist") => Page::Artist(load_artist(&pf, u).await?),
                Some("show") => {
                    let p = podcast::load_show(&pf, u, *offset, 40).await?;
                    let tracks = p.episodes.iter().map(|e| e.as_track()).collect();
                    Page::Show(p, tracks)
                }
                Some("episode") => Page::Episode(podcast::load_episode(&pf, u).await?),
                Some("track") => Page::Track(load_track(&pf, u).await?),
                Some("collection") if u == LIKED => {
                    match load_liked_songs_for(&sp, api, user).await {
                        Ok(p) => Page::List(p),
                        // Guest mode: Moodify's own liked tracks from
                        // the local library instead of Spotify's.
                        Err(e) if self.guest => Page::List(
                            moodify_bridge::library_playlist_page("moodify:liked")
                                .unwrap_or_else(|| PlaylistPage {
                                    uri: u.clone(),
                                    title: "Liked Songs".into(),
                                    ..Default::default()
                                }),
                        ),
                        Err(e) => return Err(e),
                    }
                }
                _ => Page::List(load_playlist_for(&sp, api, u, user).await?),
            },
            Route::User(u) => {
                let (profile, follow) = tokio::join!(
                    load_user_profile(&sp, u),
                    actions::is_following_users(api, std::slice::from_ref(u))
                );
                let mut profile = profile?;
                if let Ok(f) = follow {
                    if let Some((_, on)) = f.first() {
                        profile.is_following = *on;
                    }
                }
                Page::User(profile)
            }
            Route::Recents(n) => match load_recents(&pf, *n, 50).await {
                Ok(v) => Page::Recent(v),
                // Guest mode: Moodify's local play history instead of
                // Spotify's recently-played.
                Err(e) if self.guest => Page::Recent(RecentsPage {
                    items: moodify_bridge::recent_items(50),
                    ..Default::default()
                }),
                Err(e) => return Err(e),
            },
            Route::Profile | Route::Settings => Page::Profile(actions::load_profile(api).await?),
            Route::Files => Page::Files(
                tokio::task::spawn_blocking(local_files::all_tracks)
                    .await
                    .unwrap_or_default(),
            ),
            Route::Lyrics(u) => Page::Lyrics(lyrics::load_lyrics(api, u).await?),
        })
    }
    pub fn image(&self, url: String, avatar: bool) {
        let j = self.clone();
        tokio::spawn(async move {
            // The profile photo has its own slot, even while Home is fetching covers.
            let _slot = if avatar {
                None
            } else {
                let Ok(slot) = j.limit.acquire().await else {
                    return;
                };
                Some(slot)
            };
            let data = tokio::time::timeout(
                Duration::from_secs(14),
                j.api
                    .get_public_bytes(&url, &[("User-Agent", "Spotify/1.3.14.3042")]),
            )
            .await
            .ok()
            .and_then(Result::ok);
            let img = tokio::task::spawn_blocking(move || {
                let data = data?;
                let img = image::load_from_memory(&data).ok()?;
                drop(data);
                let avg = img.thumbnail_exact(1, 1).to_rgb8().get_pixel(0, 0).0;
                let mut backdrop = img.thumbnail_exact(80, 80).blur(3.2).to_rgba8().into_raw();
                // Lift dark covers and preserve the original hue under the contrast scrim.
                for px in backdrop.chunks_exact_mut(4) {
                    let l = (px[0] as f32 + px[1] as f32 + px[2] as f32) / 3.;
                    for c in &mut px[..3] {
                        *c = (l * 1.12 + (*c as f32 - l) * 1.62).clamp(0., 255.) as u8
                    }
                }
                let (w, h, rgba) = if img.width().max(img.height()) > 600 {
                    let thumb = img.thumbnail(600, 600);
                    drop(img);
                    (thumb.width(), thumb.height(), thumb.into_rgba8().into_raw())
                } else {
                    (img.width(), img.height(), img.into_rgba8().into_raw())
                };
                Some((
                    w,
                    h,
                    rgba,
                    u32::from_be_bytes([0, avg[0], avg[1], avg[2]]),
                    backdrop,
                ))
            })
            .await
            .ok()
            .flatten();
            j.send(Event::Art(url, img));
        });
    }
    pub fn outputs(&self) {
        let j = self.clone();
        tokio::task::spawn_blocking(move || j.send(Event::Outputs(Player::outputs())));
    }
    pub fn scan(&self, dirs: Vec<String>) {
        let j = self.clone();
        tokio::task::spawn_blocking(move || {
            let paths: Vec<_> = dirs.into_iter().map(PathBuf::from).collect();
            j.send(Event::Scanned(
                local_files::scan_and_register(&paths).is_ok(),
            ));
        });
    }
    pub fn pick_folder(&self) {
        let j = self.clone();
        tokio::task::spawn_blocking(move || j.send(Event::Picked(native::pick_folder())));
    }
    pub fn cache(&self, clear: bool) {
        let j = self.clone();
        tokio::task::spawn_blocking(move || {
            let cache = AudioCache::default_dir();
            let res = (|| -> std::io::Result<u64> {
                let mut bytes = 0;
                if cache.dir().is_dir() {
                    for entry in std::fs::read_dir(cache.dir())? {
                        let entry = entry?;
                        let p = entry.path();
                        if !entry.file_type()?.is_file()
                            || p.extension().and_then(|x| x.to_str()) != Some("ogg")
                            || !p.with_extension("fmt").is_file()
                        {
                            continue;
                        }
                        if clear {
                            std::fs::remove_file(&p)?;
                            std::fs::remove_file(p.with_extension("fmt"))?
                        } else {
                            bytes += entry.metadata()?.len()
                        }
                    }
                }
                Ok(bytes)
            })();
            j.send(Event::Cache(res.ok()))
        });
    }
    pub fn history(&self) {
        let j = self.clone();
        tokio::spawn(async move {
            let pf = Pathfinder::new(j.api.clone());
            let searches = load_recent_searches(&pf).await.ok();
            j.send(Event::History(searches));
        });
    }
    pub fn remove_recent_searches(&self, uris: Vec<String>) {
        let j = self.clone();
        tokio::spawn(async move {
            let pf = Pathfinder::new(j.api.clone());
            let _ = remove_recent_searches(&pf, &uris).await;
        });
    }
    pub fn save_recent_search(&self, uri: String) {
        let j = self.clone();
        tokio::spawn(async move {
            let pf = Pathfinder::new(j.api.clone());
            let _ = save_recent_searches(&pf, &[uri]).await;
        });
    }
    pub fn radio(&self, label: String, context: String, seed: String) {
        let j = self.clone();
        tokio::spawn(async move {
            let sp = SpClient::new(j.api.clone());
            let pf = Pathfinder::new(j.api.clone());
            let mut seed = seed;
            if seed.is_empty() && context.starts_with("spotify:artist:") {
                if let Ok(artist) = load_artist(&pf, &context).await {
                    seed = artist
                        .top_tracks
                        .first()
                        .map(|t| t.uri.clone())
                        .unwrap_or_default();
                }
            }
            if seed.is_empty() {
                seed = context.clone();
            }
            let result = load_autoplay(&sp, &j.api, &context, &seed)
                .await
                .map_err(|_| "Couldn't start radio. Try again.");
            j.send(Event::Radio(label, context, result));
        });
    }
    pub fn library_folder(&self, folder: String, request: u64) {
        let j = self.clone();
        tokio::spawn(async move {
            let pf = Pathfinder::new(j.api.clone());
            let user = (!j.user.is_empty()).then_some(j.user.as_str());
            let result = load_library_folder(&pf, user, Some(&folder))
                .await
                .map(|library| library.items)
                .map_err(|_| "Couldn't load this folder.");
            j.send(Event::LibraryFolder(folder, request, result));
        });
    }
    pub fn credits(&self, uri: String) {
        let j = self.clone();
        tokio::spawn(async move {
            let pf = Pathfinder::new(j.api.clone());
            let result = load_track_credits(&pf, &uri)
                .await
                .map_err(|_| "Couldn't load credits.");
            j.send(Event::Credits(uri, result));
        });
    }
    pub fn connect_tracks(&self, uris: Vec<String>) {
        let j = self.clone();
        tokio::spawn(async move {
            let mut out = Vec::new();
            let tracks: Vec<String> = uris
                .iter()
                .filter(|u| u.starts_with("spotify:track:"))
                .cloned()
                .collect();
            if !tracks.is_empty() {
                out.extend(
                    load_tracks(&j.api, &tracks)
                        .await
                        .into_iter()
                        .filter(|t| t.playable && t.title != "Unavailable track"),
                );
            }
            let pf = Pathfinder::new(j.api.clone());
            for uri in uris.iter().filter(|u| u.starts_with("spotify:episode:")) {
                if let Ok(ep) = podcast::load_episode(&pf, uri).await {
                    out.push(ep.as_track());
                }
            }
            if let Ok(mut cache) = j.tracks.lock() {
                for track in &out {
                    cache.insert(track.uri.clone(), track.clone());
                }
            }
            j.send(Event::ConnectTracks(uris, out));
        });
    }
    pub fn canvas_meta(&self, u: String, token: u64) -> tokio::task::JoinHandle<()> {
        let j = self.clone();
        tokio::spawn(async move {
            let pf = Pathfinder::new(j.api.clone());
            let result = canvas::load_canvas(&pf, &u).await.map_err(|_| ());
            j.send(Event::Canvas(u, token, result));
        })
    }
    pub fn movie(
        &self,
        u: String,
        info: canvas::CanvasInfo,
        token: u64,
    ) -> tokio::task::JoinHandle<()> {
        let j = self.clone();
        tokio::spawn(async move {
            let frames = async {
                let bytes = canvas::download_canvas(&j.api, &info).await.ok()?;
                if bytes.len() > 24 * 1024 * 1024 {
                    return None;
                }
                tokio::task::spawn_blocking(move || decode_canvas(bytes))
                    .await
                    .ok()?
            }
            .await
            .unwrap_or_default();
            j.send(Event::Movie(u, token, frames));
        })
    }
}

/// Downloads every track of an album/playlist into
/// `downloads/<label-slug>/` and registers the files as local files.
/// Spotify tracks go through the decrypted-audio pipeline (the same
/// bytes the cache stores); Moodify tracks copy the bridge-resolved
/// file. Returns how many tracks ended up saved (existing files count).
fn download_album_blocking(api: &ApiClient, label: &str, tracks: &[Track]) -> usize {
    let dir = moodify_bridge::downloads_dir().join(download_slug(label));
    if std::fs::create_dir_all(&dir).is_err() {
        return 0;
    }
    let sp = SpClient::new(api.clone());
    let cache = AudioCache::default_dir();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build();
    let Ok(rt) = rt else { return 0 };
    let mut done = 0usize;
    for track in tracks {
        let stem = download_file_stem(track);
        let saved: Option<PathBuf> = if moodify_bridge::is_moodify_uri(&track.uri)
            && moodify_bridge::stream_url_for(track).is_none()
        {
            match moodify_bridge::resolve_to_path(track) {
                Ok(src) => {
                    let ext = src
                        .extension()
                        .and_then(|e| e.to_str())
                        .unwrap_or("ogg")
                        .to_string();
                    let dest = dir.join(format!("{stem}.{ext}"));
                    if dest.is_file() || std::fs::copy(&src, &dest).is_ok() {
                        Some(dest)
                    } else {
                        None
                    }
                }
                Err(_) => None,
            }
        } else if track.uri.starts_with("spotify:track:")
            || track.uri.starts_with("spotify:episode:")
        {
            match rt.block_on(sp.fetch_decrypted_ogg_cached(&track.uri, Some(&cache))) {
                Ok((format, data)) => {
                    let ext = if format == 16 || format == 22 {
                        "flac"
                    } else {
                        "ogg"
                    };
                    let dest = dir.join(format!("{stem}.{ext}"));
                    if dest.is_file() || write_atomic(&dest, &data) {
                        Some(dest)
                    } else {
                        None
                    }
                }
                Err(_) => None,
            }
        } else {
            None
        };
        if saved.is_some() {
            done += 1;
        }
    }
    let _ = moodify_spotify::local_files::scan_and_register(std::slice::from_ref(&dir));
    done
}

fn download_slug(label: &str) -> String {
    let mut slug = String::new();
    for ch in label.chars() {
        if ch.is_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
        } else if !slug.ends_with('-') {
            slug.push('-');
        }
        if slug.len() >= 60 {
            break;
        }
    }
    let slug = slug.trim_matches('-').to_string();
    if slug.is_empty() {
        "download".into()
    } else {
        slug
    }
}

fn download_file_stem(track: &Track) -> String {
    let raw = if track.artist_names.is_empty() || track.artist_names == "Unknown artist" {
        track.title.clone()
    } else {
        format!("{} - {}", track.artist_names, track.title)
    };
    let cleaned: String = raw
        .chars()
        .map(|c| match c {
            '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '-',
            c => c,
        })
        .collect();
    let cleaned = cleaned.trim().trim_end_matches('.');
    let mut out: String = cleaned.chars().take(120).collect();
    while out.ends_with(' ') || out.ends_with('.') {
        out.pop();
    }
    if out.is_empty() {
        "track".into()
    } else {
        out
    }
}

fn write_atomic(dest: &std::path::Path, data: &[u8]) -> bool {
    let tmp = dest.with_extension("tmp");
    if std::fs::write(&tmp, data).is_err() {
        return false;
    }
    std::fs::rename(&tmp, dest).is_ok()
}

// Only short public Canvas clips. No audio, network protocols or persistent files.
// Native NV12 uploads reuse one GPU texture for the whole loop.
pub const VW: u32 = 288;
pub const VH: u32 = 512;
pub const FPS: f64 = 20.;
