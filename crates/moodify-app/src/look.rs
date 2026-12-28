//! Renders the app's real screens with made-up songs. `look` saves pictures at
//! fixed moments and compares frames drawn in parts with frames drawn in full;
//! `cost` runs each screen the way the window would and adds up the work.
use super::*;
use rust_glass::{headless::Headless, input::Event as E};

const W: u32 = 1440;
const H: u32 = 900;
const SCENES: [&str; 15] = [
    "library", "list", "paused", "scroll", "hover", "lyrics", "queue", "details", "song", "canvas", "cinema",
    "cinema-idle", "settings", "menu", "search",
];

#[link(name = "kernel32")]
extern "system" {
    fn GetCurrentThread() -> isize;
    fn QueryThreadCycleTime(thread: isize, cycles: *mut u64) -> i32;
}
fn cycles() -> u64 {
    let mut c = 0;
    unsafe { QueryThreadCycleTime(GetCurrentThread(), &mut c) };
    c
}

struct Show {
    desk: Desk,
    glow: ImageId,
    clock: Option<(f64, u64)>,
    video: Option<Arc<Vec<u8>>>,
}
impl App for Show {
    fn update(&mut self, ctx: &mut Context, _: &FrameInfo) {
        self.desk.tick(ctx);
        if let Some((start, from)) = self.clock {
            let mut a = PlayerState::clone(&self.desk.audio);
            a.playing = true;
            a.paused = false;
            a.audio_loading = false;
            // The engine reports every 25 ms.
            a.position_ms = (from as f64 + (ctx.time - start) * 1000.) as u64 / 25 * 25;
            self.desk.audio = Arc::new(a);
            ctx.request_repaint_after(Duration::from_millis(125));
        }
        if let Some(clip) = &self.video {
            if !self.desk.movie.ready() {
                let film = film::Film::open(clip.clone()).unwrap();
                self.desk.movie.video_loaded(ctx.time, clip.clone(), film);
            }
        }
        self.desk.shell(ctx, self.glow);
    }
}

fn url(i: usize) -> String {
    format!("http://127.0.0.1:9/cover-{}", i % 24)
}
fn song(i: usize) -> Track {
    let titles = ["A Made-Up Song", "Second Thoughts", "Long Way Down the River Road", "Night Bus", "Paper Planets"];
    Track {
        uri: format!("spotify:local:missing:test:song-{i}:200"),
        title: format!("{} {i}", titles[i % 5]),
        artist_names: ["Test Artist", "The Examples", "Someone Else, Nobody"][i % 3].into(),
        duration_ms: 200_000,
        playable: true,
        art: ImageSet {
            sources: vec![ImageSource { url: url(i), ..Default::default() }],
            ..Default::default()
        },
        ..Default::default()
    }
}
fn cover(i: usize) -> (u32, u32, Vec<u8>, u32, Vec<u8>) {
    let mut px = Vec::new();
    for k in 0..300 * 300u32 {
        let (x, y) = (k % 300, k / 300);
        let ring = ((x as f32 - 150.).hypot(y as f32 - 150.) / 12.) as u32 % 2 * 40;
        px.extend_from_slice(&[
            (30 + (x / 2 + i as u32 * 37) % 190 + ring / 2) as u8,
            (20 + (y / 2 + i as u32 * 71) % 180 + ring) as u8,
            (190 - x / 4 + ring) as u8,
            255,
        ])
    }
    let img = image::RgbaImage::from_raw(300, 300, px.clone()).unwrap();
    let small = image::imageops::thumbnail(&img, 80, 80).into_raw();
    (300, 300, px, 0x874d99 ^ (i as u32 * 0x0a1307), small)
}
fn words() -> String {
    let lines = [
        "This is the first test line",
        "<W0>Every <W1>word <W2>has <W3>its <W4>own <W5>time",
        "A longer test line that needs more than one row to fit on the screen",
        "Short one",
        "Another line for the test",
    ];
    let mut out = String::new();
    for i in 0..60usize {
        let ms = 2000 + i * 2600;
        let stamp = |ms: usize| format!("{:02}:{:05.2}", ms / 60000, (ms % 60000) as f64 / 1000.);
        let mut line = lines[i % lines.len()].to_owned();
        for w in 0..6 {
            line = line.replace(&format!("W{w}>"), &format!("{}>", stamp(ms + w * 380)));
        }
        out += &format!("[{}]{line}\n", stamp(ms));
    }
    out
}

fn open(scene: &str, full: bool) -> (Headless, Show) {
    let mut host = Headless::new(W, H, 1.).unwrap();
    let theme = &mut host.ctx.theme;
    theme.dark = true;
    theme.accent = ACCENT;
    theme.focus_ring = false;
    theme.body_size = 15.;
    theme.glass_tint = 0.22;
    theme.thick.blur = 32.;
    theme.regular.blur = 24.;
    host.ctx.quality = Quality::Reduced;
    host.set_full_redraw(full);
    let mut desk = Desk::new(AuthSession::guest());
    desk.v.restore = None;
    desk.news = None;
    desk.updater = Default::default();
    desk.extra.reduce = false;
    desk.extra.canvas = true;
    desk.extra.discord = false;
    desk.extra.offset = 0;
    for i in 0..24 {
        desk.art.insert(&mut host.ctx, url(i), Some(cover(i)));
    }
    let film = matches!(scene, "details" | "canvas");
    let mut songs: Vec<Track> = (0..200).map(song).collect();
    if film {
        // Only these have a video. Known here, so nothing is looked up.
        songs[0].uri = "spotify:track:0000000000000000000000".into();
        desk.movie.uri = songs[0].uri.clone();
        desk.movie.available = Some(true);
    }
    desk.pages.insert(
        Route::lyrics(&songs[0]),
        Arc::new(Page::Lyrics(lyrics::Lyrics::parse_lrc(&words(), "Test").unwrap())),
    );
    let list = Route::item("spotify:playlist:test");
    desk.pages.insert(
        list.clone(),
        Arc::new(Page::List(PlaylistPage {
            uri: "spotify:playlist:test".into(),
            title: "Made-Up Songs".into(),
            owner: "Tester".into(),
            art: songs[3].art.clone(),
            total_tracks: 200,
            total_ms: 200 * 200_000,
            tracks: songs.clone(),
            ..Default::default()
        })),
    );
    match scene {
        "library" => (),
        "settings" => desk.go(Route::Settings),
        _ => desk.go(list),
    }
    desk.player.send(PlayerCommand::Restore {
        label: "Test".into(),
        uri: String::new(),
        tracks: songs[..60].to_vec(),
        index: 0,
        position_ms: 10_000,
        volume: 0.,
    });
    let end = Instant::now() + Duration::from_secs(5);
    while desk.player.snapshot().now_playing.is_none() || desk.player.snapshot().upcoming.is_empty() {
        assert!(Instant::now() < end, "the player did not answer");
        std::thread::sleep(Duration::from_millis(2));
    }
    match scene {
        "lyrics" => desk.v.pane = Pane::Lyrics,
        "queue" => desk.v.pane = Pane::Queue,
        "details" => desk.v.pane = Pane::Details,
        "song" | "canvas" => {
            desk.v.expanded = true;
            desk.show_mode(usize::from(scene == "song"), 0.);
        }
        _ => (),
    }
    let video = film.then(|| Arc::new(std::fs::read(std::env::var("MOODIFY_CLIP").unwrap()).unwrap()));
    let glow = glow(&mut host.ctx);
    let clock = (scene != "paused").then_some((0., 10_000));
    (host, Show { desk, glow, clock, video })
}

/// What the mouse and keyboard do before a frame.
fn input(scene: &str, i: usize) -> Vec<E> {
    match scene {
        "scroll" if i == 0 => vec![E::PointerMoved(vec2(800., 560.))],
        "scroll" => vec![E::Scroll(vec2(0., if i / 60 % 2 == 0 { -14. } else { 14. }))],
        "hover" => vec![E::PointerMoved(vec2(500. + (i % 400) as f32, 480. + (i * 2 % 260) as f32))],
        "cinema" | "cinema-idle" if i == 0 => vec![E::PointerMoved(vec2(1080., 100.)), E::Key(Key::F11)],
        // Keeps the controls up.
        "cinema" if i % 60 == 0 => vec![E::PointerMoved(vec2(1080. + (i / 60 % 2) as f32 * 3., 100.))],
        "settings" if i == 0 => vec![E::PointerMoved(vec2(860., 450.))],
        "settings" if (5..9).contains(&i) => vec![E::Scroll(vec2(0., -120.))],
        "menu" if i == 20 => vec![E::PointerMoved(vec2(620., 592.))],
        "menu" if i == 40 => vec![E::SecondaryDown],
        "menu" if i == 110 => vec![E::PointerMoved(vec2(1390., 394.))],
        "menu" if i == 114 => vec![E::PointerDown],
        "menu" if i == 116 => vec![E::PointerUp],
        "menu" if (50..70).contains(&i) => vec![E::PointerMoved(vec2(660., 610. + (i - 50) as f32 * 4.))],
        "menu" if i == 100 => vec![E::Key(Key::Escape)],
        "search" if i == 20 => vec![E::PointerMoved(vec2(860., 67.))],
        "search" if i == 30 => vec![E::PointerDown],
        "search" if i == 32 => vec![E::PointerUp],
        _ => Vec::new(),
    }
}

fn wanted() -> Vec<&'static str> {
    match std::env::var("MOODIFY_SCENES") {
        Ok(list) => SCENES.into_iter().filter(|s| list.split(',').any(|x| x == *s)).collect(),
        _ => SCENES.to_vec(),
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "compares versions"]
async fn look() {
    let dir = std::env::var_os("MOODIFY_LOOK_DIR").map(PathBuf::from);
    let mut bad = 0;
    for scene in wanted() {
        let shots = |full: bool| {
            let (mut host, mut app) = open(scene, full);
            let mut out = Vec::new();
            let steps = if scene == "cinema-idle" { 260 } else { 150 };
            let mut parts = 0;
            for i in 0..=steps {
                host.step(&mut app, if i == 0 { 0. } else { 1. / 60. }, &input(scene, i));
                parts += usize::from(host.last_frame_partial());
                let more = std::env::var("MOODIFY_SHOTS").unwrap_or_default();
                if i == 4 || i == 12 || i == steps / 2 || i == steps || more.split(',').any(|x| x == i.to_string()) {
                    out.push((i, host.pixels()));
                }
            }
            (out, parts)
        };
        let (parts, partial) = shots(false);
        let (whole, _) = shots(true);
        for ((i, a), (_, b)) in parts.iter().zip(&whole) {
            let (mut most, mut count) = (0, 0);
            for (x, y) in a.chunks_exact(4).zip(b.chunks_exact(4)) {
                let d = x.iter().zip(y).map(|(x, y)| x.abs_diff(*y)).max().unwrap();
                most = most.max(d);
                count += usize::from(d > 1);
            }
            bad += usize::from(most > 2);
            println!("{scene:<12} frame {i:>3}: in parts and in full differ by {most} at most, {count} pixels by more than 1 ({partial} partial frames)");
            if let Some(dir) = &dir {
                image::RgbaImage::from_raw(W, H, a.clone()).unwrap().save(dir.join(format!("{scene}-{i:03}.png"))).unwrap();
            }
        }
    }
    println!("{bad} pictures differ");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "compares versions"]
async fn cost() {
    println!("per second    frames  same   cpu ms    ui ms   enc ms   gpu ms   drawn Mpx  glass Mpx  passes");
    for scene in wanted() {
        let (mut host, mut app) = open(scene, false);
        let limit = 1. / 120.;
        let (mut dt, mut i) = (0., 0);
        let mut sum = [0f64; 9];
        let secs: f64 = std::env::var("MOODIFY_SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(4.);
        let from = if scene == "cinema-idle" { 4. } else { 1.5 };
        let until = from + secs;
        while host.ctx.time < until {
            let before = cycles();
            host.step(&mut app, dt, &input(scene, i));
            let used = (cycles() - before) as f64 / 2.904e6;
            let now = host.ctx.time;
            if now >= from {
                let g = &host.info.gpu;
                let same = g.redrawn_px == 0;
                for (s, v) in sum.iter_mut().zip([
                    1.,
                    f64::from(same),
                    used,
                    host.info.ui_ms as f64,
                    host.info.encode_ms as f64,
                    g.gpu_ms_last.unwrap_or(0.) as f64,
                    g.redrawn_px as f64 / 1e6,
                    g.captured_px as f64 / 1e6,
                    g.passes as f64,
                ]) {
                    *s += v / (until - from);
                }
            }
            i += 1;
            dt = if host.ctx.wants_repaint() || matches!(scene, "scroll" | "hover") {
                limit
            } else {
                host.ctx.repaint_deadline().map_or(0.42, |at| (at - now).max(limit))
            };
        }
        let [n, same, cpu, ui, enc, gpu, px, glass, passes] = sum;
        println!("{scene:<12} {n:7.1} {same:5.1} {cpu:8.2} {ui:8.2} {enc:8.2} {gpu:8.2} {px:11.1} {glass:10.1} {passes:7.0}");
    }
}

#[link(name = "kernel32")]
extern "system" {
    fn GetCurrentProcess() -> isize;
    fn K32GetProcessMemoryInfo(p: isize, m: *mut [usize; 10], n: u32) -> i32;
    fn GetProcessTimes(p: isize, a: *mut u64, b: *mut u64, k: *mut u64, u: *mut u64) -> i32;
}
fn cpu() -> f64 {
    let (mut a, mut b, mut k, mut u) = (0, 0, 0, 0);
    unsafe { GetProcessTimes(GetCurrentProcess(), &mut a, &mut b, &mut k, &mut u) };
    (k + u) as f64 / 1e7
}
fn mem() -> f64 {
    let mut m = [0usize; 10];
    m[0] = 80;
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut m, 80) };
    m[9] as f64 / 1048576.
}
#[test]
#[ignore = "measures decoding"]
fn film_cost() {
    let clip = Arc::new(std::fs::read(std::env::var("MOODIFY_CLIP").unwrap()).unwrap());
    let before = mem();
    let t = Instant::now();
    let mut film = film::Film::open(clip).unwrap();
    println!("open in {:?}", t.elapsed());
    let first = film.first.take().unwrap();
    println!("{:?} {}", first.layout, first.time);
    std::thread::sleep(Duration::from_millis(500));
    let (c, t) = (cpu(), Instant::now());
    let mut late = 0;
    for i in 1..=300 {
        std::thread::sleep((Duration::from_secs_f64(i as f64 / 30.)).saturating_sub(t.elapsed()));
        late += usize::from(film.next().unwrap().is_none());
    }
    println!("memory: {:.0} MB more", mem() - before);
    println!("playing: {:.2}% of a core, {late} late", (cpu() - c) / t.elapsed().as_secs_f64() * 100.);
    let (c, t) = (cpu(), Instant::now());
    std::thread::sleep(Duration::from_secs(3));
    println!("not taken: {:.2}% of a core", (cpu() - c) / t.elapsed().as_secs_f64() * 100.);
}
