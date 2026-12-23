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
        assert!(app.0.movie.frames.is_empty());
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
    eprintln!("details frames={}", app.0.movie.frames.len());
    if app.0.movie.frames.is_empty() {
        // Tracks without a Canvas still exercise texture upload and cleanup.
        app.0.movie.available = Some(true);
        let size = (worker::VW * worker::VH * 3 / 2) as usize;
        app.0.movie.frames.push(Arc::new(vec![128; size]));
        host.step(&mut app, 0.05, &[]);
    }
    let frame = Arc::downgrade(&app.0.movie.frames[0]);
    app.0.v.pane = Pane::None;
    settle(&mut host, &mut app).await;
    settle(&mut host, &mut app).await;
    assert!(frame.upgrade().is_none());
    assert!(app.0.movie.frames.is_empty() && !app.0.movie.busy());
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
    let frames = native::decode_canvas(bytes).expect("decoder");
    println!("{} frames", frames.len());
    assert!(frames.len() > 5 && frames[0] != frames[5]);
}
