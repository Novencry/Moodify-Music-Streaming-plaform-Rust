use super::*;
use rust_glass::{headless::Headless, input::Event as E};

struct Demo(Desk, ImageId);
impl App for Demo {
    fn update(&mut self, ctx: &mut Context, _: &FrameInfo) {
        self.0.tick(ctx);
        self.0.shell(ctx, self.1);
    }
}

#[test]
#[ignore = "renders sign-in with a simulated pairing code on a GPU"]
fn login_screens() {
    let mut host = Headless::new(760, 540, 1.).unwrap();
    host.ctx.theme.dark = true;
    let mut app = Moodify {
        window: None,
        auth: Auth::Start("Connect your Spotify account to get started."),
        rx: mpsc::channel().1,
        task: None,
        desk: None,
        glow: Some(glow(&mut host.ctx)),
        login_since: None,
    };
    let save = |h: &Headless, name: &str| {
        if let Some(dir) = std::env::var_os("MOODIFY_SETUP_SHOTS") {
            image::RgbaImage::from_raw(760, 540, h.pixels())
                .unwrap().save(PathBuf::from(dir).join(name)).unwrap();
        }
    };
    host.step(&mut app, 0.02, &[E::Focus(true)]);
    host.settle(&mut app, 0.6);
    save(&host, "login.png");
    app.auth = Auth::Waiting {
        code: "ABCD 1234".into(),
        url: "https://spotify.com/pair".into(),
        base: "spotify.com/pair".into(),
        end: Instant::now() + Duration::from_secs(180),
    };
    host.settle(&mut app, 0.3);
    save(&host, "pairing.png");
    host.step(&mut app, 0.04, &[E::Key(Key::Escape)]);
    assert!(matches!(app.auth, Auth::Start(_)));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "uses a signed-in session and a GPU to check the Home overlay"]
async fn live_home_news() {
    let mut host = Headless::new(1100, 760, 1.).unwrap();
    host.ctx.theme.dark = true;
    host.ctx.theme.glass_tint = 0.22;
    host.ctx.theme.thick.blur = 32.;
    let mut desk = Desk::new(AuthSession::from_default().await.ok().expect("session"));
    desk.v.restore = None;
    desk.news = Some(updater::News::default());
    let mut app = Demo(desk, glow(&mut host.ctx));
    let start = Instant::now();
    while !app.0.news.as_ref().unwrap().visible() {
        host.step(&mut app, 0.04, &[]);
        assert!(start.elapsed().as_secs() < 30, "Home did not load");
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert!(app.0.pages.contains_key(&Route::home()));
    host.settle(&mut app, 0.8);
    if let Some(dir) = std::env::var_os("MOODIFY_SETUP_SHOTS") {
        let frame = image::RgbaImage::from_raw(1100, 760, host.pixels()).unwrap();
        image::imageops::crop_imm(&frame, 260, 145, 580, 470)
            .to_image().save(PathBuf::from(dir).join("home-news.png")).unwrap();
    }
    host.step(&mut app, 0.04, &[E::Key(Key::F11)]);
    assert!(!app.0.v.fullscreen);
    host.step(&mut app, 0.04, &[E::PointerMoved(vec2(550., 535.))]);
    host.step(&mut app, 0.04, &[E::PointerDown]);
    host.step(&mut app, 0.04, &[E::PointerUp]);
    host.settle(&mut app, 0.5);
    assert!(app.0.news.is_none());
    assert_eq!(app.0.route, Route::home());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "uses a profile with a photo and a GPU; never calls login::logout"]
async fn live_profile_and_sign_out_dialog() {
    let mut host = Headless::new(1100, 760, 1.).unwrap();
    host.ctx.theme.dark = true;
    host.ctx.theme.focus_ring = false;
    host.ctx.theme.glass_tint = 0.22;
    host.ctx.theme.thick.blur = 32.;
    let mut desk = Desk::new(AuthSession::from_default().await.ok().expect("session"));
    desk.v.restore = None;
    desk.extra.reduce = false;
    desk.go(Route::Settings);
    // Block the ordinary art queue until the photo arrives.
    let limit = desk.jobs.limit.clone();
    let slots = limit.acquire_many(limit.available_permits() as u32).await.unwrap();
    let mut app = Demo(desk, glow(&mut host.ctx));
    let start = Instant::now();
    let mut profile_at = None;
    loop {
        host.step(&mut app, 0.04, &[]);
        if let Some(Page::Profile(p)) = app.0.pages.get(&Route::Profile).map(AsRef::as_ref) {
            let ready = profile_at.get_or_insert_with(Instant::now);
            assert!(p.avatar.pick(80).is_some(), "test account needs a photo");
            if app.0.art.color(&p.avatar).is_some() {
                eprintln!("profile photo ready {} ms after profile, cover slots occupied", ready.elapsed().as_millis());
                break;
            }
        }
        assert!(start.elapsed().as_secs() < 25, "missing profile photo");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    drop(slots);
    host.settle(&mut app, 0.6);
    let open = |host: &mut Headless, app: &mut Demo| {
        app.0.popup(&mut host.ctx, menus::Menu::Logout);
        host.settle(app, 0.35);
        assert!(matches!(app.0.v.menu, Some(menus::Menu::Logout)));
    };
    let click = |host: &mut Headless, app: &mut Demo, pos| {
        host.step(app, 0.03, &[E::PointerMoved(pos)]);
        host.step(app, 0.03, &[E::PointerDown]);
        host.step(app, 0.03, &[E::PointerUp]);
    };
    let finish_cancel = |host: &mut Headless, app: &mut Demo| {
        assert!(app.0.v.menu_exit.is_some());
        host.step(app, 0.06, &[E::Key(Key::F11)]);
        assert!(app.0.v.menu.is_some() && !app.0.v.fullscreen);
        host.settle(app, 0.2);
        assert!(app.0.v.menu.is_none() && !app.0.v.logout);
    };
    let dj = app.0.dj.anchor.center();
    open(&mut host, &mut app);
    if let Some(dir) = std::env::var_os("MOODIFY_SETUP_SHOTS") {
        let frame = image::RgbaImage::from_raw(1100, 760, host.pixels()).unwrap();
        image::imageops::crop_imm(&frame, 230, 180, 640, 400)
            .to_image().save(PathBuf::from(&dir).join("sign-out.png")).unwrap();
        image::imageops::crop_imm(&frame, dj.x as u32 - 60, dj.y as u32 - 48, 120, 96)
            .to_image().save(PathBuf::from(dir).join("sign-out-dj.png")).unwrap();
    }
    host.step(&mut app, 0.03, &[E::Key(Key::F11)]);
    assert!(!app.0.v.fullscreen);
    click(&mut host, &mut app, vec2(430., 425.));
    assert!(app.0.v.menu_exit.is_some());
    host.step(&mut app, 0.085, &[]);
    assert!(app.0.v.menu.is_some());
    if let Some(dir) = std::env::var_os("MOODIFY_SETUP_SHOTS") {
        let frame = image::RgbaImage::from_raw(1100, 760, host.pixels()).unwrap();
        image::imageops::crop_imm(&frame, 230, 180, 640, 400)
            .to_image().save(PathBuf::from(dir).join("sign-out-closing.png")).unwrap();
    }
    host.settle(&mut app, 0.2);
    assert!(app.0.v.menu.is_none() && !app.0.v.logout);
    open(&mut host, &mut app);
    click(&mut host, &mut app, dj);
    finish_cancel(&mut host, &mut app);
    assert!(!app.0.dj.open);
    open(&mut host, &mut app);
    host.step(&mut app, 0.03, &[E::Key(Key::Escape)]);
    finish_cancel(&mut host, &mut app);
    app.0.popup(&mut host.ctx, menus::Menu::Clear);
    host.settle(&mut app, 0.35);
    click(&mut host, &mut app, vec2(560., 441.));
    finish_cancel(&mut host, &mut app);
    open(&mut host, &mut app);
    click(&mut host, &mut app, vec2(660., 425.));
    assert!(!app.0.v.logout);
    host.settle(&mut app, 0.22);
    assert!(app.0.v.menu.is_none() && app.0.v.logout);
    app.0.v.logout = false;
    app.0.extra.reduce = true;
    open(&mut host, &mut app);
    click(&mut host, &mut app, vec2(430., 425.));
    assert!(app.0.v.menu.is_none() && !app.0.v.logout);
    app.0.v.expanded = true;
    host.settle(&mut app, 0.35);
    click(&mut host, &mut app, dj);
    assert!(app.0.dj.open);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "uses a signed-in session with liked songs, cached audio and a GPU"]
async fn live_memory_navigation() {
    async fn settle(host: &mut Headless, app: &mut Demo) {
        let start = Instant::now();
        loop {
            host.step(app, 0.05, &[]);
            tokio::time::sleep(Duration::from_millis(40)).await;
            if start.elapsed().as_millis() > 900
                && app.0.loading.is_empty()
                && app.0.art.idle()
                && !app.0.movie.busy()
                && !app.0.audio.audio_loading
            {
                break;
            }
            assert!(start.elapsed().as_secs() < 30, "page load timed out");
        }
    }
    let mut host = Headless::new(1100, 760, 1.).unwrap();
    host.ctx.theme.dark = true;
    let mut desk = Desk::new(AuthSession::from_default().await.ok().expect("session"));
    desk.v.restore = None;
    desk.extra.canvas = true;
    desk.player.set_auto_advance(false);
    desk.player.set_volume(0.);
    let mut app = Demo(desk, glow(&mut host.ctx));
    settle(&mut host, &mut app).await;
    eprintln!("home ready");
    let liked = Route::item(LIKED);
    let tracks = app.0.pages[&liked].playback().unwrap().2;
    let album = tracks
        .iter()
        .find_map(|t| t.album.as_ref())
        .unwrap()
        .uri
        .clone();
    let artist = tracks
        .iter()
        .find_map(|t| t.artists.first())
        .unwrap()
        .uri
        .clone();
    let cache = AudioCache::default_dir();
    let mut songs = tracks
        .iter()
        .filter(|t| cache.open(&t.uri).is_some())
        .take(3)
        .cloned()
        .collect::<Vec<_>>();
    if songs.is_empty() {
        for entry in std::fs::read_dir(cache.dir()).unwrap().flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "ogg") {
                let id = path.file_stem().unwrap().to_string_lossy();
                if id.len() == 22 {
                    songs.push(Track {
                        uri: format!("spotify:track:{id}"),
                        playable: true,
                        ..Default::default()
                    });
                }
                if songs.len() == 3 {
                    break;
                }
            }
        }
    }
    assert!(!songs.is_empty());
    for (i, song) in songs.into_iter().enumerate() {
        eprintln!("cached track {i}");
        app.0.player.play_track(song);
        settle(&mut host, &mut app).await;
        assert!(app.0.audio.is_playing() && app.0.audio.position_ms > 200);
        assert!(!app.0.movie.ready());
    }
    for (label, route) in [
        ("liked", liked),
        ("album", Route::item(&album)),
        ("artist", Route::item(&artist)),
        ("home", Route::home()),
    ] {
        eprintln!("page {label}");
        app.0.go(route);
        settle(&mut host, &mut app).await;
        assert!(app.0.pages.contains_key(&app.0.route));
        for _ in 0..8 {
            host.step(
                &mut app,
                0.04,
                &[
                    E::PointerMoved(vec2(575., 410.)),
                    E::Scroll(vec2(0., -210.)),
                ],
            );
        }
        settle(&mut host, &mut app).await;
    }
    app.0.v.pane = Pane::Details;
    settle(&mut host, &mut app).await;
    eprintln!("details video={}", app.0.movie.ready());
    if !app.0.movie.ready() {
        // Tracks without a Canvas still exercise texture upload and cleanup.
        let film = film::Film::of(vec![Arc::new(vec![128; 288 * 512 * 3 / 2])], 288, 512, 20.);
        let now = host.ctx.time;
        app.0.movie.video_loaded(now, Default::default(), film.unwrap());
        host.step(&mut app, 0.05, &[]);
    }
    let clip = Arc::downgrade(app.0.movie.clip.as_ref().unwrap());
    app.0.v.pane = Pane::None;
    settle(&mut host, &mut app).await;
    settle(&mut host, &mut app).await;
    assert!(!app.0.movie.ready() && !app.0.movie.busy());
    assert!(clip.strong_count() == 1);
    app.0.player.stop();
    settle(&mut host, &mut app).await;
    eprintln!("idle");
    tokio::time::sleep(Duration::from_secs(2)).await;
}

#[test]
#[ignore = "requires an audio output, GPU and synthetic cache fixtures"]
fn memory_playback() {
    let cache = AudioCache::new(std::env::var("MOODIFY_RAM_DIR").unwrap(), 512 << 20);
    let rt = tokio::runtime::Runtime::new().unwrap();
    let session = rt.block_on(AuthSession::from_default()).ok().unwrap();
    let player = Player::spawn_with(session, cache.clone());
    player.set_auto_advance(false);
    player.set_volume(0.);
    let wait = |ms| std::thread::sleep(Duration::from_millis(ms));
    wait(400);
    for (name, duration_ms) in [
        ("normal", 240000),
        ("vorbis", 240000),
        ("large", 420000),
        ("normal", 240000),
    ] {
        assert!(cache.dir().join(format!("{name}.ogg")).is_file());
        eprintln!("start {name}");
        player.play_track(Track {
            uri: format!("spotify:track:{name}"),
            duration_ms,
            playable: true,
            ..Default::default()
        });
        let until = Instant::now() + Duration::from_secs(30);
        while player.snapshot().position_ms < 220 {
            assert!(player.snapshot().error.is_none() && Instant::now() < until);
            wait(25);
        }
        eprintln!("playing {name}");
        wait(700);
        player.seek_ms(115000);
        wait(750);
        assert!((115150..117000).contains(&player.snapshot().position_ms));
        player.toggle_pause();
        wait(400);
        assert!(player.snapshot().paused);
        player.toggle_pause();
        wait(200);
        player.stop();
        wait(500);
        eprintln!("stopped {name}");
    }
    struct Gallery(Art, usize);
    impl App for Gallery {
        fn update(&mut self, ctx: &mut Context, _: &FrameInfo) {
            for _ in 0..4 {
                self.0.insert(
                    ctx,
                    self.1.to_string(),
                    Some((
                        600,
                        600,
                        vec![160; 600 * 600 * 4],
                        0,
                        vec![160; 80 * 80 * 4],
                    )),
                );
                self.1 += 1;
            }
        }
    }
    let mut host = rust_glass::headless::Headless::new(1100, 760, 1.).unwrap();
    let mut app = Gallery(Art::default(), 0);
    eprintln!("gallery");
    for _ in 0..50 {
        host.step(&mut app, 0.04, &[]);
    }
    wait(600);
    eprintln!("end");
    drop(host);
    player.set_repeat(RepeatMode::Track);
    player.set_auto_advance(true);
    for (name, duration_ms) in [("vorbis", 240000), ("normal", 240000), ("large", 420000)] {
        eprintln!("repeat {name}");
        let serial = player.snapshot().finished_serial;
        player.play_track(Track {
            uri: format!("spotify:track:{name}"),
            duration_ms,
            playable: true,
            ..Default::default()
        });
        player.seek_ms(duration_ms - 350);
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            let state = player.snapshot();
            if state.finished_serial > serial && (150..2000).contains(&state.position_ms) {
                assert_eq!(state.finished_serial, serial + 1);
                break;
            }
            assert!(
                state.error.is_none() && Instant::now() < until,
                "repeat failed: {name}, pos={}, loops={}",
                state.position_ms,
                state.finished_serial - serial
            );
            wait(25);
        }
        player.stop();
        wait(350);
    }
    player.set_auto_advance(false);
    let mp3 = std::fs::read(cache.dir().join("local.mp3")).unwrap();
    player.play_track(Track {
        narration: Some(moodify_spotify::dj::Clip::from_mp3(mp3, "Test".into())),
        duration_ms: 5000,
        playable: true,
        ..Default::default()
    });
    wait(700);
    let state = player.snapshot();
    assert!(state.is_playing() && state.position_ms > 200 && state.dj_level > 0.);
    player.stop();
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "uses a signed-in Premium account, audio output and a GPU; sends a DJ request"]
async fn live_ui_dj() {
    let mut host = Headless::new(1100, 760, 1.).unwrap();
    host.ctx.theme.dark = true;
    let mut desk = Desk::new(AuthSession::from_default().await.ok().expect("session"));
    desk.v.restore = None;
    desk.player.set_volume(0.);
    desk.extra.skip_dj_speech = false;
    desk.player.send(PlayerCommand::SkipDjSpeech(false));
    let mut app = Demo(desk, glow(&mut host.ctx));
    fn preview(h: &Headless, name: &str) {
        let Ok(dir) = std::env::var("MOODIFY_DJ_PREVIEW_DIR") else {
            return;
        };
        let _ = std::fs::create_dir_all(&dir);
        if let Some(frame) = image::RgbaImage::from_raw(1100, 760, h.pixels()) {
            let _ = frame.save(std::path::Path::new(&dir).join(name));
        }
    }
    fn click(h: &mut Headless, app: &mut Demo, x: f32, y: f32) {
        h.step(app, 0.04, &[E::PointerMoved(vec2(x, y))]);
        h.step(app, 0.04, &[E::PointerDown]);
        h.step(app, 0.04, &[E::PointerUp]);
    }
    fn advance(h: &mut Headless, app: &mut Demo, secs: f64) {
        for _ in 0..(secs * 60.).round() as usize {
            h.step(app, 1.0 / 60., &[]);
        }
    }
    async fn playing(h: &mut Headless, app: &mut Demo, voice: bool) {
        let start = Instant::now();
        loop {
            h.step(app, 0.06, &[]);
            let a = &app.0.audio;
            assert!(a.error.is_none(), "audio output failed: {:?}", a.error);
            if a.is_playing()
                && a.position_ms > 200
                && a.context_uri == moodify_spotify::dj::URI
                && a.now_playing
                    .as_ref()
                    .is_some_and(|t| t.narration.is_some() == voice)
            {
                return;
            }
            assert!(
                start.elapsed().as_secs() < 45,
                "DJ playback timed out (voice={voice})"
            );
            tokio::time::sleep(Duration::from_millis(70)).await;
        }
    }
    host.step(&mut app, 0.03, &[E::Focus(true)]);
    // Rapid toggles while the liquid is still moving must not drop a click.
    for i in 0..4 {
        click(&mut host, &mut app, 773., 699.);
        host.step(&mut app, 0.05, &[]);
        assert_eq!(app.0.dj.open, i % 2 == 0, "rapid DJ click {i}");
    }
    host.settle(&mut app, 0.5);
    assert!(!app.0.dj.open);
    click(&mut host, &mut app, 773., 699.);
    advance(&mut host, &mut app, 0.12);
    preview(&host, "opening.png");
    advance(&mut host, &mut app, 0.14);
    preview(&host, "opening2.png");
    advance(&mut host, &mut app, 0.16);
    preview(&host, "opening3.png");
    host.settle(&mut app, 0.55);
    assert!(app.0.dj.open && !app.0.audio.playing);
    preview(&host, "idle.png");
    click(&mut host, &mut app, 1092., 740.);
    assert!(!app.0.dj.open, "outside click should close DJ");
    click(&mut host, &mut app, 773., 699.);
    host.settle(&mut app, 0.55);
    assert!(app.0.dj.open);
    click(&mut host, &mut app, 616., 521.);
    advance(&mut host, &mut app, 0.27);
    assert!(app.0.dj.waiting());
    preview(&host, "thinking.png");
    advance(&mut host, &mut app, 0.35);
    preview(&host, "thinking2.png");
    playing(&mut host, &mut app, true).await;
    host.settle(&mut app, 0.4);
    preview(&host, "speech.png");
    click(&mut host, &mut app, 616., 521.);
    playing(&mut host, &mut app, false).await;
    click(&mut host, &mut app, 953., 264.);
    assert!(!app.0.dj.open);
    advance(&mut host, &mut app, 0.12);
    preview(&host, "closing.png");
    host.settle(&mut app, 0.55);
    click(&mut host, &mut app, 773., 699.);
    host.settle(&mut app, 0.55);
    click(&mut host, &mut app, 689., 598.);
    assert!(app.0.dj.editing);
    host.step(&mut app, 0.04, &[E::Text("Late night synthwave".into())]);
    host.settle(&mut app, 0.2);
    click(&mut host, &mut app, 960., 598.);
    assert!(app.0.dj.waiting());
    advance(&mut host, &mut app, 0.27);
    preview(&host, "sending.png");
    playing(&mut host, &mut app, true).await;
    host.settle(&mut app, 0.4);
    preview(&host, "reply.png");
    click(&mut host, &mut app, 905., 265.);
    assert!(app.0.extra.skip_dj_speech);
    playing(&mut host, &mut app, false).await;
    assert!(app
        .0
        .audio
        .upcoming
        .iter()
        .all(|u| u.track.narration.is_none()));
    host.step(&mut app, 0.04, &[E::Key(Key::Escape)]);
    assert!(!app.0.dj.open && app.0.audio.is_playing());
    host.settle(&mut app, 0.5);
    click(&mut host, &mut app, 60., 699.);
    host.settle(&mut app, 0.6);
    click(&mut host, &mut app, 773., 699.);
    host.settle(&mut app, 0.55);
    assert!(app.0.dj.open);
    click(&mut host, &mut app, 689., 598.);
    assert!(app.0.dj.editing);
    preview(&host, "over-player.png");
    click(&mut host, &mut app, 960., 598.);
    assert!(!app.0.dj.waiting(), "an empty request must not be sent");
    click(&mut host, &mut app, 689., 598.);
    host.step(&mut app, 0.04, &[E::Text("Chill jazz for cooking".into())]);
    host.step(&mut app, 0.04, &[E::Key(Key::Enter)]);
    assert!(app.0.dj.waiting(), "Enter should submit the request");
    host.step(&mut app, 0.04, &[E::Key(Key::Escape)]);
    assert!(!app.0.dj.open);
    app.0.player.stop()
}

// Run explicitly on a signed-in development machine. Never print server payloads.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "uses the current Spotify session"]
async fn live_catalog() {
    let s = AuthSession::from_default().await.ok().expect("session");
    let api = ApiClient::from_session(&s);
    let pf = Pathfinder::new(api.clone());
    let (songs, spoken) = load_search_with_shows(&pf, "Lex Fridman")
        .await
        .ok()
        .expect("search");
    assert!(!spoken.is_empty() || songs.top.is_some());
    let (plan, country) = actions::account_summary(&api).await.ok().expect("summary");
    assert!(!plan.is_empty() && !country.is_empty());
    let show = podcast::load_show(&pf, "spotify:show:6SL7O7EJ83lk4ONyCCyWY7", 0, 10)
        .await
        .ok()
        .expect("book");
    assert!(show.show.is_audiobook && !show.episodes.is_empty());
    let ep = podcast::load_episode(&pf, "spotify:episode:7Cc2IgwpnRm2OS32OWIPqX")
        .await
        .ok()
        .expect("episode");
    assert!(!ep.show_uri.is_empty());
    let info = canvas::load_canvas(&pf, "spotify:track:3zOYmiNOuyDL0ClxJcEJ0T")
        .await
        .ok()
        .flatten()
        .expect("canvas");
    let bytes = canvas::download_canvas(&api, &info)
        .await
        .ok()
        .expect("clip");
    let film = film::Film::open(Arc::new(bytes)).expect("decoder");
    println!("{:?}", film.first.unwrap().layout);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "renders the Downloads page with simulated items on a GPU"]
async fn downloads_screen() {
    use downloads::Status;
    for (w, h, name) in [(1100, 760, "downloads.png"), (760, 540, "downloads-small.png")] {
        let mut host = Headless::new(w, h, 1.).unwrap();
        host.ctx.theme.dark = true;
        let mut desk = Desk::new(AuthSession::guest());
        desk.v.restore = None;
        let songs = ["Waiting song", "Active song", "Saved song", "Blocked song"]
            .iter()
            .enumerate()
            .map(|(i, title)| Track {
                uri: format!("moodify:yt:{i}"),
                title: (*title).into(),
                artist_names: "Test Artist".into(),
                ..Default::default()
            })
            .collect();
        let queued = desk.downloads.add("Mix", songs);
        desk.downloads.update(queued[1].id, Status::Active(62.));
        desk.downloads.update(queued[2].id, Status::Saved);
        desk.downloads
            .update(queued[3].id, Status::Failed(downloads::explain("not a bot")));
        desk.go(Route::Downloads);
        let mut app = Demo(desk, glow(&mut host.ctx));
        for _ in 0..100 {
            host.step(&mut app, 0.04, &[]);
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
        assert_eq!(app.0.route, Route::Downloads);
        if let Some(dir) = std::env::var_os("MOODIFY_SETUP_SHOTS") {
            image::RgbaImage::from_raw(w, h, host.pixels())
                .unwrap().save(PathBuf::from(&dir).join(name)).unwrap();
            // Songs already saved, with their covers.
            app.0.downloads.items.clear();
            for _ in 0..100 {
                host.step(&mut app, 0.04, &[]);
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
            image::RgbaImage::from_raw(w, h, host.pixels())
                .unwrap().save(PathBuf::from(dir).join(format!("saved-{name}"))).unwrap();
        }
    }
}

/// A right click opens the menu of what is under the pointer, also while
/// another menu is open. A second one at the same place closes it.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "renders a playlist and its menus on a GPU"]
async fn right_click_menus() {
    let mut host = Headless::new(1100, 760, 1.).unwrap();
    host.ctx.theme.dark = true;
    let mut desk = Desk::new(AuthSession::guest());
    desk.v.restore = None;
    desk.news = None;
    desk.updater = Default::default();
    let songs: Vec<_> = (0..30)
        .map(|i| Track {
            uri: format!("spotify:local:missing:test:song-{i}:200"),
            title: format!("Song {i}"),
            artist_names: "Test Artist".into(),
            duration_ms: 200_000,
            playable: true,
            ..Default::default()
        })
        .collect();
    desk.player.send(PlayerCommand::Restore {
        label: "Test".into(),
        uri: String::new(),
        tracks: songs[29..].to_vec(),
        index: 0,
        position_ms: 0,
        volume: 0.,
    });
    let list = Route::item("spotify:playlist:test");
    let page = PlaylistPage {
        uri: list.uri().into(),
        title: "Made-Up Songs".into(),
        owner: "Tester".into(),
        total_tracks: 30,
        tracks: songs.clone(),
        ..Default::default()
    };
    desk.pages.insert(list.clone(), Arc::new(Page::List(page)));
    desk.go(list);
    let mut app = Demo(desk, glow(&mut host.ctx));
    for _ in 0..30 {
        host.step(&mut app, 0.04, &[]);
        tokio::time::sleep(Duration::from_millis(12)).await;
    }
    // Clicks and returns the song whose menu is open then, and all the places
    // with a menu.
    let mut click = |at: Vec2| {
        host.step(&mut app, 0.02, &[E::PointerMoved(at)]);
        host.step(&mut app, 0.02, &[E::SecondaryDown]);
        let places = std::mem::take(&mut app.0.v.right_targets);
        host.settle(&mut app, 0.6);
        assert!(app.0.v.right_targets.is_empty(), "nobody asked for them");
        let open = app.0.v.menu.as_ref().map(|m| match m {
            menus::Menu::Song(t, _) => t.uri.clone(),
            _ => "something else".into(),
        });
        (open, places)
    };
    let (open, places) = click(vec2(760., 540.));
    let songs_at: Vec<_> = places
        .iter()
        .filter_map(|(area, menu)| match menu {
            menus::Menu::Song(t, _) => Some((*area, t.uri.clone())),
            _ => None,
        })
        .collect();
    let (row, first) = songs_at.iter().find(|(area, _)| area.contains(vec2(760., 540.))).unwrap();
    assert_eq!(open.as_ref(), Some(first));
    // Left of the menu that is open now, on the row above.
    let other = vec2(row.left() + 90., row.center().y - 60.);
    let (_, second) = songs_at.iter().find(|(area, _)| area.contains(other)).unwrap();
    assert_ne!(first, second);
    assert_eq!(click(other).0.as_ref(), Some(second));
    assert_eq!(click(other).0, None);
    // The song in the bar at the bottom.
    let (bar, playing) = songs_at.iter().find(|(area, _)| area.center().y > 690.).unwrap();
    assert_eq!(*playing, songs[29].uri);
    assert_eq!(click(bar.center()).0.as_ref(), Some(playing));
}

/// The sound settings under the equalizer do what they show.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "renders the equalizer on a GPU"]
async fn equalizer_screen() {
    for (w, h, scrolls, name) in [(1100, 760, 2, "equalizer"), (760, 540, 3, "equalizer-small")] {
        let mut host = Headless::new(w, h, 1.).unwrap();
        host.ctx.theme.dark = true;
        let mut desk = Desk::new(AuthSession::guest());
        desk.v.restore = None;
        desk.news = None;
        desk.updater = Default::default();
        desk.extra.dsp_pitch_semitones = 0.;
        desk.extra.dsp_loudnorm_target = None;
        desk.go(Route::Settings);
        let mut app = Demo(desk, glow(&mut host.ctx));
        for _ in 0..30 {
            host.step(&mut app, 0.04, &[]);
            tokio::time::sleep(Duration::from_millis(12)).await;
        }
        host.step(&mut app, 0.04, &[E::PointerMoved(vec2(w as f32 * 0.6, h as f32 * 0.5))]);
        for _ in 0..scrolls {
            host.step(&mut app, 0.04, &[E::Scroll(vec2(0., -200.))]);
            host.settle(&mut app, 0.8);
        }
        let save = |host: &Headless, what: &str| {
            if let Some(dir) = std::env::var_os("MOODIFY_SETUP_SHOTS") {
                image::RgbaImage::from_raw(w, h, host.pixels())
                    .unwrap().save(PathBuf::from(dir).join(format!("{name}-{what}.png"))).unwrap();
            }
        };
        save(&host, "neutral");
        // Ends of the sliders and height of the pitch row.
        let (left, right, y) = if w > 1000 { (440., 942., 532.) } else { (292., 602., 332.) };
        let at = |semitones: f32| vec2(left + (right - left) * (semitones + 6.) / 12., y);
        let pitch = |app: &Demo| {
            let used = app.0.player.dsp_settings().pitch_semitones;
            assert_eq!(used, app.0.extra.dsp_pitch_semitones, "the player follows the slider");
            used
        };
        fn press(host: &mut Headless, app: &mut Demo, at: Vec2) {
            host.step(app, 0.02, &[E::PointerMoved(at)]);
            host.step(app, 0.02, &[E::PointerDown]);
        }
        // Drag from the middle: the player follows while the mouse is held.
        press(&mut host, &mut app, at(0.));
        let mut seen = Vec::new();
        for i in 1..=30 {
            host.step(&mut app, 0.02, &[E::PointerMoved(at(i as f32 / 10.))]);
            seen.push(pitch(&app));
        }
        seen.dedup();
        assert_eq!(seen, [0., 0.5, 1., 1.5, 2., 2.5, 3.]);
        host.step(&mut app, 0.02, &[E::PointerUp]);
        host.settle(&mut app, 0.6);
        assert_eq!(pitch(&app), 3.);
        save(&host, "up");
        // A double click resets it, also after the button is released.
        for _ in 0..2 {
            press(&mut host, &mut app, at(-4.));
            host.step(&mut app, 0.02, &[E::PointerUp]);
        }
        assert_eq!(pitch(&app), 0.);
        host.settle(&mut app, 0.8);
        assert_eq!(pitch(&app), 0.);
        // One click goes there; a right click resets.
        press(&mut host, &mut app, at(-4.));
        host.step(&mut app, 0.02, &[E::PointerUp]);
        host.settle(&mut app, 0.8);
        assert_eq!(pitch(&app), -4.);
        save(&host, "down");
        host.step(&mut app, 0.02, &[E::SecondaryDown]);
        host.settle(&mut app, 0.8);
        assert_eq!(pitch(&app), 0.);
        // Choosing a loudness switches the correction on.
        press(&mut host, &mut app, vec2(right, y - 34.));
        host.step(&mut app, 0.02, &[E::PointerUp]);
        host.settle(&mut app, 0.8);
        assert_eq!(app.0.player.dsp_settings().loudnorm_target, Some(-8.));
        // While another device plays, the page says why nothing changes here.
        struct Elsewhere<'a>(&'a mut Demo);
        impl App for Elsewhere<'_> {
            fn update(&mut self, ctx: &mut Context, _: &FrameInfo) {
                self.0.0.tick(ctx);
                self.0.0.v.connect_remote = "kitchen".into();
                self.0.0.shell(ctx, self.0.1);
            }
        }
        host.step(&mut app, 0.04, &[E::PointerMoved(vec2(w as f32 * 0.6, h as f32 * 0.5))]);
        if w < 1000 {
            host.step(&mut app, 0.04, &[E::Scroll(vec2(0., -60.))]);
        }
        host.settle(&mut app, 0.8);
        host.step(&mut Elsewhere(&mut app), 0.02, &[]);
        save(&host, "remote");
    }
}

/// The fullscreen player with made-up lyrics: layout, breaks, hiding controls,
/// keys and seeking by a click.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "renders the fullscreen player on a GPU"]
async fn fullscreen_player() {
    use rust_glass::{context::Cursor, input::Event as Input};
    let song = Track {
        // Not there, so nothing loads and nothing is asked of YouTube.
        uri: "spotify:local:missing:test:song:60".into(),
        title: "A Made-Up Song".into(),
        artist_names: "Test Artist".into(),
        duration_ms: 60_000,
        playable: true,
        art: ImageSet {
            sources: vec![ImageSource {
                url: "http://127.0.0.1:9/test-cover".into(),
                ..Default::default()
            }],
            ..Default::default()
        },
        ..Default::default()
    };
    let text = "[00:04.00]This is the first test line\n\
        [00:08.00]<00:08.00>Every <00:08.60>word <00:09.20>has <00:09.80>its <00:10.40>own <00:11.00>time\n\
        [00:12.00]A longer test line that needs more than one row to fit on the screen\n\
        [00:16.00]Short one\n[00:20.00]Another line for the test\n[00:23.00]\n\
        [00:40.00]After the break\n[00:44.00]Almost done\n[00:48.00]The very last line";
    let cover = || {
        let mut px = Vec::new();
        for i in 0..300 * 300u32 {
            let (x, y) = (i % 300, i / 300);
            px.extend_from_slice(&[(60 + x / 2) as u8, (40 + y / 4) as u8, (190 - x / 4) as u8, 255])
        }
        let img = image::RgbaImage::from_raw(300, 300, px.clone()).unwrap();
        let small = image::imageops::thumbnail(&img, 80, 80).into_raw();
        (300, 300, px, 0x874d99, small)
    };
    for (w, h, size) in [(1600, 900, ""), (760, 540, "-small")] {
        let mut host = Headless::new(w, h, 1.).unwrap();
        host.ctx.theme.dark = true;
        let mut desk = Desk::new(AuthSession::guest());
        desk.v.restore = None;
        desk.news = None;
        desk.updater = Default::default();
        desk.extra.reduce = false;
        desk.extra.offset = 0;
        desk.pages.insert(
            Route::lyrics(&song),
            Arc::new(Page::Lyrics(lyrics::Lyrics::parse_lrc(text, "Test").unwrap())),
        );
        let open = |desk: &Desk, position_ms| {
            desk.player.send(PlayerCommand::Restore {
                label: "Test".into(),
                uri: String::new(),
                tracks: vec![song.clone()],
                index: 0,
                position_ms,
                volume: 0.,
            })
        };
        open(&desk, 10_000);
        let mut app = Demo(desk, glow(&mut host.ctx));
        let save = |host: &Headless, name: &str| {
            if let Some(dir) = std::env::var_os("MOODIFY_SETUP_SHOTS") {
                image::RgbaImage::from_raw(w, h, host.pixels())
                    .unwrap().save(PathBuf::from(dir).join(format!("{name}{size}.png"))).unwrap();
            }
        };
        async fn wait(host: &mut Headless, app: &mut Demo, steps: usize) {
            for _ in 0..steps {
                host.step(app, 0.04, &[]);
                tokio::time::sleep(Duration::from_millis(12)).await;
            }
        }
        /// A seek starts loading the song, so look for the position at once.
        async fn reach(host: &mut Headless, app: &mut Demo, ms: u64) {
            for _ in 0..40 {
                wait(host, app, 1).await;
                if app.0.audio.position_ms == ms {
                    return;
                }
            }
            panic!("at {} instead of {ms}", app.0.audio.position_ms)
        }
        wait(&mut host, &mut app, 30).await;
        assert_eq!(app.0.audio.position_ms, 10_000);
        let url = song.art.sources[0].url.clone();
        app.0.jobs.send(Event::Art(url, Some(cover())));
        assert!(!app.0.v.expanded);
        host.step(&mut app, 0.04, &[Input::PointerMoved(vec2(w as f32 * 0.75, 90.)), Input::Key(Key::F11)]);
        wait(&mut host, &mut app, 45).await;
        assert!(app.0.in_cinema() && host.ctx.cursor != Cursor::Hidden);
        save(&host, "fullscreen");
        // Nobody touches the mouse: controls and pointer go away.
        wait(&mut host, &mut app, 60).await;
        assert_eq!(host.ctx.cursor, Cursor::Hidden);
        save(&host, "fullscreen-idle");
        host.step(&mut app, 0.04, &[Input::PointerMoved(vec2(w as f32 * 0.75, 100.))]);
        assert_ne!(host.ctx.cursor, Cursor::Hidden);
        for (ms, name) in [(1000, "intro"), (13_500, "wrapped"), (30_000, "break"), (59_000, "end")] {
            open(&app.0, ms);
            wait(&mut host, &mut app, 40).await;
            assert_eq!(app.0.audio.position_ms, ms);
            save(&host, &format!("fullscreen-{name}"));
        }
        // Keys move five seconds; a click on the line in the middle seeks to it.
        open(&app.0, 17_000);
        wait(&mut host, &mut app, 40).await;
        host.step(&mut app, 0.04, &[Input::Key(Key::Left)]);
        reach(&mut host, &mut app, 12_000).await;
        wait(&mut host, &mut app, 20).await;
        // Two quick presses add up.
        host.step(&mut app, 0.04, &[Input::Key(Key::Right)]);
        host.step(&mut app, 0.04, &[Input::Key(Key::Right)]);
        reach(&mut host, &mut app, 22_000).await;
        app.0.player.stop();
        wait(&mut host, &mut app, 10).await;
        open(&app.0, 17_000);
        wait(&mut host, &mut app, 40).await;
        let middle = vec2(w as f32 * 0.74, 46. + (h as f32 - 72.) * 0.5);
        host.step(&mut app, 0.04, &[Input::PointerMoved(middle)]);
        host.step(&mut app, 0.04, &[Input::PointerDown]);
        host.step(&mut app, 0.04, &[Input::PointerUp]);
        reach(&mut host, &mut app, 16_000).await;
        // Escape goes back to where the player was opened from.
        host.step(&mut app, 0.04, &[Input::Key(Key::Escape)]);
        wait(&mut host, &mut app, 40).await;
        assert!(!app.0.v.fullscreen && !app.0.v.expanded);
        save(&host, "fullscreen-left");
        app.0.player.stop();
    }
}

/// Plays a made-up song and looks at the covers behind the main window and
/// the fullscreen player: they move with its tempo, and slow down on pause.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "plays a song at volume 0 and renders it on a GPU"]
async fn moving_backgrounds() {
    use moodify_spotify::local_files::{registry_path, save_registry, LocalFile};
    // The song is added to the list of local files: never to the real one.
    assert!(registry_path().starts_with(std::env::temp_dir()), "set LOCALAPPDATA to a temporary folder");
    const BPM: f32 = 128.;
    let folder = registry_path().parent().unwrap().to_path_buf();
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join("beat.wav");
    let rate = 22050u32;
    let samples = (0..rate * 60).flat_map(|i| {
        let t = i as f32 / rate as f32;
        let since = (t * BPM / 60.).fract() * 60. / BPM;
        let kick = (since * 345.).sin() * (-since * 14.).exp() * 0.6;
        (((kick + (t * 1382.).sin() * 0.05) * 32000.) as i16).to_le_bytes()
    });
    let samples: Vec<u8> = samples.collect();
    let mut wav = Vec::new();
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + samples.len() as u32).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    for v in [1u16, 1] {
        wav.extend_from_slice(&v.to_le_bytes())
    }
    wav.extend_from_slice(&rate.to_le_bytes());
    wav.extend_from_slice(&(rate * 2).to_le_bytes());
    for v in [2u16, 16] {
        wav.extend_from_slice(&v.to_le_bytes())
    }
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&(samples.len() as u32).to_le_bytes());
    wav.extend_from_slice(&samples);
    std::fs::write(&path, wav).unwrap();
    let file = LocalFile {
        uri: "spotify:local:Test+Artist:Test:Beat:60".into(),
        path,
        title: "A Made-Up Beat".into(),
        artist: "Test Artist".into(),
        album: "Test".into(),
        duration_ms: 60_000,
    };
    save_registry(std::slice::from_ref(&file)).unwrap();
    let mut song = file.as_track();
    song.art.sources[0].url = "http://127.0.0.1:9/test-cover".into();
    let text = "[00:00.50]Colors turning slowly\n[00:09.00]Moving with the beat\n[00:20.00]Until it rests";

    let (w, h) = (1600, 900);
    let mut host = Headless::new(w, h, 1.).unwrap();
    host.ctx.theme.dark = true;
    let mut desk = Desk::new(AuthSession::guest());
    desk.v.restore = None;
    desk.news = None;
    desk.updater = Default::default();
    desk.extra = Default::default();
    desk.pages.insert(
        Route::lyrics(&song),
        Arc::new(Page::Lyrics(lyrics::Lyrics::parse_lrc(text, "Test").unwrap())),
    );
    desk.player.send(PlayerCommand::Restore {
        label: "Test".into(),
        uri: String::new(),
        tracks: vec![song.clone()],
        index: 0,
        position_ms: 0,
        volume: 0.,
    });
    // Four colors, so that every movement shows.
    let img = image::RgbaImage::from_fn(300, 300, |x, y| {
        image::Rgba(match (x < 150, y < 150) {
            (true, true) => [230, 70, 60, 255],
            (false, true) => [40, 90, 220, 255],
            (true, false) => [245, 190, 60, 255],
            (false, false) => [120, 40, 160, 255],
        })
    });
    let small = image::DynamicImage::ImageRgba8(img.clone()).thumbnail_exact(80, 80).blur(3.2);
    let cover = (300, 300, img.into_raw(), 0x9f6478, small.to_rgba8().into_raw());
    desk.jobs.send(Event::Art(song.art.sources[0].url.clone(), Some(cover)));
    let mut app = Demo(desk, glow(&mut host.ctx));
    let save = |host: &Headless, name: &str| {
        if let Some(dir) = std::env::var_os("MOODIFY_SETUP_SHOTS") {
            image::RgbaImage::from_raw(w, h, host.pixels())
                .unwrap().save(PathBuf::from(dir).join(format!("moving-{name}.png"))).unwrap();
        }
    };
    /// Draws `seconds` in real time and returns how far the covers moved.
    async fn run(host: &mut Headless, app: &mut Demo, seconds: f64) -> f64 {
        let before = app.0.v.drift.time();
        for _ in 0..(seconds * 30.) as usize {
            let began = Instant::now();
            host.step(app, 1. / 30., &[]);
            tokio::time::sleep(Duration::from_millis(33).saturating_sub(began.elapsed())).await;
        }
        app.0.v.drift.time() - before
    }
    /// How much two pictures differ, from 0 to 255.
    fn change(a: &[u8], b: &[u8]) -> f64 {
        a.iter().zip(b).map(|(a, b)| a.abs_diff(*b) as f64).sum::<f64>() / a.len() as f64
    }
    run(&mut host, &mut app, 0.7).await;
    assert_eq!(app.0.audio.volume, 0.);
    app.0.player.toggle_pause();
    let until = Instant::now() + Duration::from_secs(10);
    while app.0.player.tempo(&song.uri).is_none() {
        assert!(Instant::now() < until, "no tempo: {:?}", app.0.player.snapshot().error);
        run(&mut host, &mut app, 0.1).await;
    }
    let bpm = app.0.player.tempo(&song.uri).unwrap();
    assert!((bpm - BPM).abs() <= 1.5, "{bpm}");
    for name in ["main", "fullscreen"] {
        if name == "fullscreen" {
            host.step(&mut app, 0.03, &[E::Key(Key::F11)]);
        }
        run(&mut host, &mut app, 4.).await;
        assert_eq!(app.0.in_cinema(), name == "fullscreen");
        assert!(app.0.audio.is_playing());
        save(&host, &format!("{name}-1"));
        let first = host.pixels();
        let playing = run(&mut host, &mut app, 3.).await;
        save(&host, &format!("{name}-2"));
        let second = host.pixels();
        assert!((playing - 3. * BPM as f64 / 120.).abs() < 0.2, "{playing}");
        let moved = change(&first, &second);
        app.0.player.toggle_pause();
        run(&mut host, &mut app, 4.).await;
        assert!(!app.0.audio.is_playing());
        let first = host.pixels();
        let paused = run(&mut host, &mut app, 3.).await;
        save(&host, &format!("{name}-paused"));
        let crept = change(&first, &host.pixels());
        println!("{name}: moved {playing:.2} ({moved:.2}), paused {paused:.2} ({crept:.2})");
        assert!(paused > 0.2 && paused < playing * 0.2, "{paused}");
        assert!(moved > 1. && crept < moved * 0.5, "{moved} {crept}");
        // What a picture costs when the covers move.
        let began = Instant::now();
        for _ in 0..60 {
            host.step(&mut app, 0.07, &[]);
        }
        host.pixels();
        println!("{name}: {:.2} ms a picture", began.elapsed().as_secs_f64() * 1000. / 60.);
        app.0.player.toggle_pause();
    }
    // Without motion nothing moves.
    app.0.extra.reduce = true;
    run(&mut host, &mut app, 1.).await;
    assert_eq!(run(&mut host, &mut app, 1.).await, 0.);
    save(&host, "reduced");
    app.0.player.stop();
}

/// The song's video takes the place of the cover in the fullscreen player,
/// stands still on pause, and can be switched off there.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "renders the fullscreen player with a made-up Canvas on a GPU"]
async fn fullscreen_canvas() {
    assert!(
        moodify_spotify::user_data::data_dir().starts_with(std::env::temp_dir()),
        "set LOCALAPPDATA to a temporary folder"
    );
    /// As if the song were playing; nothing is.
    struct Playing(Demo, bool);
    impl App for Playing {
        fn update(&mut self, ctx: &mut Context, _: &FrameInfo) {
            let Demo(desk, glow) = &mut self.0;
            desk.tick(ctx);
            let mut audio = (*desk.audio).clone();
            (audio.playing, audio.paused) = (self.1, !self.1);
            desk.audio = Arc::new(audio);
            desk.shell(ctx, *glow);
        }
    }
    let song = Track {
        uri: "spotify:track:0000000000000000000000".into(),
        title: "A Made-Up Song".into(),
        artist_names: "Test Artist".into(),
        duration_ms: 60_000,
        playable: true,
        ..Default::default()
    };
    let text = "[00:04.00]This is the first test line\n[00:08.00]The video moves beside it\n[00:12.00]One more line";
    // A bright bar moving down over a dark picture.
    let (vw, vh) = (288usize, 512usize);
    let frames: Vec<_> = (0..32)
        .map(|n| {
            let mut px = vec![40u8; vw * vh];
            px[n * 16 * vw..(n + 1) * 16 * vw].fill(220);
            px.extend((0..vw * vh / 2).map(|i| if i % 2 == 0 { 170 } else { 90 }));
            Arc::new(px)
        })
        .collect();
    for (w, h, size) in [(1920, 1080, ""), (1366, 768, "-laptop"), (760, 540, "-small")] {
        let mut host = Headless::new(w, h, 1.).unwrap();
        host.ctx.theme.dark = true;
        let mut desk = Desk::new(AuthSession::guest());
        desk.v.restore = None;
        desk.news = None;
        desk.updater = Default::default();
        desk.extra = Default::default();
        desk.extra.canvas = true;
        desk.jobs.guest = false;
        desk.pages.insert(
            Route::lyrics(&song),
            Arc::new(Page::Lyrics(lyrics::Lyrics::parse_lrc(text, "Test").unwrap())),
        );
        desk.player.send(PlayerCommand::Restore {
            label: "Test".into(),
            uri: String::new(),
            tracks: vec![song.clone()],
            index: 0,
            position_ms: 9_000,
            volume: 0.,
        });
        let mut app = Playing(Demo(desk, glow(&mut host.ctx)), true);
        let save = |host: &Headless, name: &str| {
            if let Some(dir) = std::env::var_os("MOODIFY_SETUP_SHOTS") {
                image::RgbaImage::from_raw(w, h, host.pixels())
                    .unwrap().save(PathBuf::from(dir).join(format!("canvas-{name}{size}.png"))).unwrap();
            }
        };
        async fn wait(host: &mut Headless, app: &mut Playing, steps: usize) {
            for _ in 0..steps {
                host.step(app, 0.04, &[]);
                tokio::time::sleep(Duration::from_millis(8)).await;
            }
        }
        wait(&mut host, &mut app, 20).await;
        host.step(&mut app, 0.04, &[E::Key(Key::F11)]);
        // No video yet: the cover is there.
        wait(&mut host, &mut app, 30).await;
        assert!(app.0 .0.in_cinema() && !app.0 .0.movie.ready());
        save(&host, "before");
        let load = |host: &Headless, app: &mut Playing| {
            let film = film::Film::of(frames.clone(), vw as u32, vh as u32, 24.).unwrap();
            let movie = &mut app.0 .0.movie;
            assert_eq!(movie.uri, song.uri);
            // Any answer to the real question comes too late.
            movie.next_token();
            movie.meta_loaded(canvas::CanvasInfo::default());
            movie.video_loaded(host.ctx.time, Default::default(), film);
        };
        load(&host, &mut app);
        wait(&mut host, &mut app, 40).await;
        save(&host, "playing");
        // Where the video belongs: the left half, above the title.
        let bright = |host: &Headless| {
            let (px, mid) = (host.pixels(), w as usize / 4);
            (60..h as usize * 6 / 10)
                .filter(|y| px[(y * w as usize + mid) * 4 + 1] > 150)
                .collect::<Vec<_>>()
        };
        let shows = h > 700;
        assert_eq!(app.0 .0.v.cinema.canvas_fits, shows);
        let one = bright(&host);
        wait(&mut host, &mut app, 6).await;
        let two = bright(&host);
        if shows {
            assert!(!one.is_empty() && !two.is_empty() && one != two, "{one:?} {two:?}");
        }
        // Paused: the picture stands still.
        app.1 = false;
        wait(&mut host, &mut app, 4).await;
        let one = bright(&host);
        wait(&mut host, &mut app, 12).await;
        if shows {
            assert_eq!(one, bright(&host));
        }
        assert!(app.0 .0.movie.ready());
        save(&host, "paused");
        if shows {
            // The video is blue, the rest is not. With the title it is as far
            // from the top as from the bottom, in the middle of the left half.
            let px = host.pixels();
            let blue = |x: usize, y: usize| {
                let p = &px[(y * w as usize + x) * 4..][..3];
                p[2] > 90 && p[0] < 60 && p[2] as i32 - p[0] as i32 > 60
            };
            let (cw, ch) = (w as usize, h as usize);
            let row: Vec<_> = (0..cw).filter(|&x| blue(x, ch / 2 - 60)).collect();
            let (l, r) = (row[0], row[row.len() - 1]);
            let half = 36 + (cw - 72 - 24) / 4;
            assert!(((l + r) / 2).abs_diff(half) <= 2, "from {l} to {r}");
            let top = (0..ch).find(|&y| blue(half, y)).unwrap();
            let end = (0..ch).rev().find(|&y| {
                (cw * 15 / 100..cw * 35 / 100).any(|x| px[(y * cw + x) * 4] > 170)
            });
            let below = ch - end.unwrap();
            assert!(top.abs_diff(below) <= 24, "{top} above, {below} below");
        }
        app.1 = true;
        let began = Instant::now();
        for _ in 0..60 {
            host.step(&mut app, 0.05, &[]);
        }
        host.pixels();
        println!("{w}x{h}: {:.2} ms a picture", began.elapsed().as_secs_f64() * 1000. / 60.);
        // The button at the top right goes back to the cover, and again.
        let button = vec2(w as f32 - 36. - 16., 14. + 16.);
        for on in [false, true] {
            // The controls come back when the mouse moves.
            host.step(&mut app, 0.04, &[E::PointerMoved(button - vec2(1., 0.))]);
            host.step(&mut app, 0.04, &[E::PointerMoved(button)]);
            wait(&mut host, &mut app, 15).await;
            if !on {
                save(&host, "controls");
            }
            host.step(&mut app, 0.04, &[E::PointerDown]);
            host.step(&mut app, 0.04, &[E::PointerUp]);
            wait(&mut host, &mut app, 40).await;
            if !shows {
                // No room for the video, so no button for it either.
                assert!(app.0 .0.extra.canvas);
                continue;
            }
            assert_eq!(app.0 .0.extra.canvas, on);
            assert!(!app.0 .0.movie.ready(), "the video is given back");
            if !on {
                save(&host, "off");
            }
        }
        load(&host, &mut app);
        wait(&mut host, &mut app, 30).await;
        // Leaving the view stops the video as well.
        host.step(&mut app, 0.04, &[E::Key(Key::Escape)]);
        wait(&mut host, &mut app, 50).await;
        assert!(!app.0 .0.v.fullscreen && !app.0 .0.movie.ready());
        app.0 .0.player.stop();
    }
}

/// After a fresh install the Canvas switch does what it shows, and a request
/// that stalls does not have to be helped by switching it off and on.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "renders the fullscreen player on a GPU"]
async fn canvas_switch() {
    let root = user_data::data_dir();
    assert!(root.starts_with(std::env::temp_dir()), "set LOCALAPPDATA to a temporary folder");
    let _ = std::fs::remove_file(session::extras_path());
    // Takes the request and never answers, like a connection that died.
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/canvas.mp4", server.local_addr().unwrap());
    let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = asked.clone();
    tokio::spawn(async move {
        let mut open = Vec::new();
        while let Ok((c, _)) = server.accept().await {
            count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            open.push(c);
        }
    });
    let asked = || asked.load(std::sync::atomic::Ordering::Relaxed);
    let song = Track {
        uri: "spotify:track:0000000000000000000000".into(),
        title: "A Made-Up Song".into(),
        duration_ms: 60_000,
        playable: true,
        ..Default::default()
    };
    async fn wait(host: &mut Headless, app: &mut Demo, seconds: f64) {
        let start = Instant::now();
        while start.elapsed().as_secs_f64() < seconds {
            host.step(app, 0.03, &[]);
            tokio::time::sleep(Duration::from_millis(28)).await;
        }
    }
    for guest in [true, false] {
        let mut host = Headless::new(1366, 768, 1.).unwrap();
        host.ctx.theme.dark = true;
        let mut desk = Desk::new(AuthSession::guest());
        assert!(desk.extra.canvas, "on after a fresh install");
        desk.v.restore = None;
        desk.news = None;
        desk.updater = Default::default();
        desk.jobs.guest = guest;
        desk.player.send(PlayerCommand::Restore {
            label: "Test".into(),
            uri: String::new(),
            tracks: vec![song.clone()],
            index: 0,
            position_ms: 9_000,
            volume: 0.,
        });
        let mut app = Demo(desk, glow(&mut host.ctx));
        wait(&mut host, &mut app, 0.8).await;
        host.step(&mut app, 0.04, &[E::Key(Key::F11)]);
        wait(&mut host, &mut app, 0.6).await;
        assert!(app.0.in_cinema());
        assert_eq!(app.0.movie.uri, song.uri);
        if guest {
            // Nothing is asked for, and the settings say why.
            assert!(app.0.no_canvas(&host.ctx).is_some());
            assert_eq!(app.0.movie.available, Some(false));
            continue;
        }
        assert!(app.0.no_canvas(&host.ctx).is_none());
        assert!(app.0.movie.meta_failures > 0, "it asked without being switched");
        let info = canvas::CanvasInfo { url: Some(url.clone()), ..Default::default() };
        app.0.movie.next_token();
        app.0.movie.meta_task = None;
        app.0.movie.meta_loaded(info);
        // The first request stalls; the next ones follow by themselves.
        let start = Instant::now();
        while app.0.movie.available == Some(true) && start.elapsed().as_secs() < 25 {
            wait(&mut host, &mut app, 0.1).await;
        }
        assert_eq!((asked(), app.0.movie.available), (3, Some(false)));
        // Given up for this song: off and on begins again.
        app.0.extra.canvas = false;
        wait(&mut host, &mut app, 0.2).await;
        assert_eq!((app.0.movie.available, app.0.movie.meta_failures), (None, 0));
        assert!(app.0.movie.meta_task.is_none());
        app.0.extra.canvas = true;
        wait(&mut host, &mut app, 0.4).await;
        assert!(app.0.movie.meta_failures > 0 || app.0.movie.meta_task.is_some());
        app.0.player.stop();
    }
}
