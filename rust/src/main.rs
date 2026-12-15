//! Moodify composition root.
//!
//! Phase 0: launches the spike surface (`moodify_ui::spike`) and the
//! headless verification modes. Phases 1+ replace this wiring with the real
//! AppContext-equivalent owned `App` state.

use moodify_ui::app::{AppOptions, MoodifyApp};
use moodify_ui::spike::Spike;
use rust_glass::headless::Headless;
use rust_glass::prelude::*;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn arg_value(args: &[String], flag: &str) -> Option<String> {
    args.windows(2).find(|w| w[0] == flag).map(|w| w[1].clone())
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let audio_path = arg_value(&args, "--audio").map(PathBuf::from);

    if let Some(db) = arg_value(&args, "--db-check") {
        match moodify_storage::smoke_open_copy(&PathBuf::from(&db)) {
            Ok(report) => {
                print!("{report}");
                return;
            }
            Err(err) => {
                eprintln!("db-check failed: {err}");
                std::process::exit(2);
            }
        }
    }

    if let Some(file) = arg_value(&args, "--audio-test") {
        std::process::exit(audio_test(&PathBuf::from(&file)));
    }

    if args.iter().any(|a| a == "--accesskit-check") {
        std::process::exit(accesskit_check(audio_path));
    }

    let db_path = arg_value(&args, "--db").map(PathBuf::from);

    if let Some(out) = arg_value(&args, "--app-snapshot") {
        std::process::exit(app_snapshot(&out, db_path));
    }

    if args.iter().any(|a| a == "--app-accesskit-check") {
        std::process::exit(app_accesskit_check(db_path));
    }

    if let Some(out) = arg_value(&args, "--snapshot") {
        let mut app = Spike::new(audio_path);
        let mut headless = match Headless::new(1440, 900, 1.0) {
            Ok(h) => h,
            Err(err) => {
                eprintln!("headless unavailable: {err}");
                std::process::exit(2);
            }
        };
        app.setup(&mut headless.ctx);
        headless.settle(&mut app, 1.5);
        let pixels = headless.pixels();
        match image::RgbaImage::from_raw(1440, 900, pixels) {
            Some(img) => match img.save(&out) {
                Ok(()) => {
                    println!(
                        "snapshot written: {out} (gpu quality {:?})",
                        headless.info.gpu.quality
                    );
                    return;
                }
                Err(err) => {
                    eprintln!("snapshot save failed: {err}");
                    std::process::exit(2);
                }
            },
            None => {
                eprintln!("snapshot pixel buffer shape mismatch");
                std::process::exit(2);
            }
        }
    }

    // Single-instance probe before constructing the app (mirrors the
    // C++ early probe): forward this launch's arguments to the running
    // instance and exit, so a second window never splits state.
    let launch_args: Vec<String> = args.iter().skip(1).cloned().collect();
    if !moodify_ui::platform::allow_multiple_instances()
        && moodify_ui::platform::probe_and_forward(&launch_args)
    {
        println!("Forwarded launch to the running Moodify instance");
        return;
    }

    let options = Options {
        title: "Moodify".into(),
        size: (1280.0, 860.0),
        min_size: (900.0, 600.0),
        ..Default::default()
    };
    let mut app_options = match &db_path {
        Some(db) => check_options(Some(db.clone())),
        None => profile_options(),
    };
    app_options.launch_args = launch_args;
    let _ = &audio_path;
    match run(options, MoodifyApp::with_options(app_options)) {
        Ok(()) => {}
        Err(err) => {
            eprintln!("Moodify failed to start: {err}");
            std::process::exit(1);
        }
    }
}

/// Plays a file on a dedicated thread while the main thread blocks for
/// 800 ms (the tst_dspengine "busy UI" scenario). PASS when the cpal
/// callback keeps firing: finished=true and max inter-callback gap stays
/// far below the 800 ms block.
fn audio_test(path: &std::path::Path) -> i32 {
    let stats = Arc::new(moodify_audio::AudioStats::default());
    let stop = Arc::new(AtomicBool::new(false));
    let (s2, t2) = (stats.clone(), stop.clone());
    let p2: PathBuf = path.to_path_buf();
    let player = std::thread::spawn(move || moodify_audio::play_file(&p2, s2, t2));

    std::thread::sleep(Duration::from_millis(1000));
    println!("main thread: blocking 800 ms (simulated busy UI / resize)…");
    let started = Instant::now();
    while started.elapsed() < Duration::from_millis(800) {
        std::hint::spin_loop();
    }
    println!("main thread: unblocked. waiting for playback to finish…");

    let deadline = Instant::now() + Duration::from_secs(40);
    while !stats.is_finished() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    stop.store(true, Ordering::Relaxed);
    let _ = player.join();
    let (callbacks, max_gap_ms, frames) = stats.snapshot();
    let failed = stats.failed.load(Ordering::Relaxed);
    println!(
        "audio-test: callbacks={callbacks} played_frames={frames} max_callback_gap={max_gap_ms:.1} ms failed={failed} finished={}",
        stats.is_finished()
    );
    if stats.is_finished() && !failed && callbacks > 10 && max_gap_ms < 250.0 {
        println!("audio-test: PASS (callback kept flowing through the 800 ms main-thread block)");
        0
    } else {
        println!("audio-test: FAIL");
        2
    }
}

fn accesskit_check(audio_path: Option<PathBuf>) -> i32 {
    let mut app = Spike::new(audio_path);
    let mut headless = match Headless::new(1180, 820, 1.0) {
        Ok(h) => h,
        Err(err) => {
            eprintln!("headless unavailable: {err}");
            return 2;
        }
    };
    headless.ctx.set_accessibility(true);
    app.setup(&mut headless.ctx);
    headless.settle(&mut app, 1.5);
    let nodes = headless.ctx.access_nodes();
    let mut labelled = Vec::new();
    for node in nodes {
        if !node.label.is_empty() {
            labelled.push(format!("{:?}:{}", node.role, node.label));
        }
    }
    println!(
        "accesskit: {} nodes, {} labelled",
        nodes.len(),
        labelled.len()
    );
    for line in labelled.iter().take(24) {
        println!("  {line}");
    }
    let has_volume = labelled.iter().any(|l| l.contains("Volume"));
    let has_search = labelled.iter().any(|l| l.to_lowercase().contains("search"));
    if has_volume && has_search && labelled.len() >= 3 {
        println!("accesskit-check: PASS (labelled Volume + Search controls present)");
        0
    } else {
        println!("accesskit-check: FAIL (volume={has_volume} search={has_search})");
        2
    }
}

/// Default options honoring `MOODIFY_PROFILE` / agent sessions
/// (mirrors `dataProfile()` in the C++ main): a named profile gets its
/// own data folder and settings root so it can never touch the real
/// library.
fn profile_options() -> AppOptions {
    let profile = moodify_ui::platform::data_profile();
    if profile.is_empty() {
        return AppOptions::default();
    }
    let base = moodify_core::history::app_data_dir();
    let dir_name = format!(
        "{}-{profile}",
        base.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "MusicPlayer".to_string())
    );
    let dir = base
        .parent()
        .map(|parent| parent.join(&dir_name))
        .unwrap_or_else(|| PathBuf::from(&dir_name));
    AppOptions {
        db_path: Some(dir.join("moodify.db")),
        stats_path: Some(dir.join("listening-stats.db")),
        data_dir: Some(dir),
        settings_root: Some(format!(r"Software\MusicPlayer\MusicPlayer-{profile}")),
        launch_args: Vec::new(),
    }
}

/// Options for headless app checks: an explicit `--db` copy wins;
/// otherwise a throwaway temp database so checks never touch the
/// user's real library.
fn check_options(db_path: Option<PathBuf>) -> AppOptions {
    let settings_root = format!(
        r"Software\MoodifyRustPortTest\AppCheck{}",
        std::process::id()
    );
    match db_path {
        Some(db) => {
            let parent = db.parent().map(|p| p.to_path_buf());
            let stats_path = parent
                .as_ref()
                .map(|parent| parent.join("listening-stats.db"));
            AppOptions {
                db_path: Some(db),
                stats_path,
                data_dir: parent,
                settings_root: Some(settings_root),
                launch_args: Vec::new(),
            }
        }
        None => {
            let dir =
                std::env::temp_dir().join(format!("moodify-rust-app-check-{}", std::process::id()));
            AppOptions {
                db_path: Some(dir.join("moodify.db")),
                stats_path: Some(dir.join("listening-stats.db")),
                data_dir: Some(dir),
                settings_root: Some(settings_root),
                launch_args: Vec::new(),
            }
        }
    }
}

fn app_snapshot(out: &str, db_path: Option<PathBuf>) -> i32 {
    let mut app = MoodifyApp::with_options(check_options(db_path));
    let mut headless = match Headless::new(1440, 900, 1.0) {
        Ok(h) => h,
        Err(err) => {
            eprintln!("headless unavailable: {err}");
            return 2;
        }
    };
    app.setup(&mut headless.ctx);
    headless.settle(&mut app, 2.5);
    let pixels = headless.pixels();
    match image::RgbaImage::from_raw(1440, 900, pixels) {
        Some(img) => match img.save(out) {
            Ok(()) => {
                println!(
                    "app snapshot written: {out} (gpu quality {:?})",
                    headless.info.gpu.quality
                );
                0
            }
            Err(err) => {
                eprintln!("app snapshot save failed: {err}");
                2
            }
        },
        None => {
            eprintln!("app snapshot pixel buffer shape mismatch");
            2
        }
    }
}

fn app_accesskit_check(db_path: Option<PathBuf>) -> i32 {
    let mut app = MoodifyApp::with_options(check_options(db_path));
    let mut headless = match Headless::new(1280, 860, 1.0) {
        Ok(h) => h,
        Err(err) => {
            eprintln!("headless unavailable: {err}");
            return 2;
        }
    };
    headless.ctx.set_accessibility(true);
    app.setup(&mut headless.ctx);
    headless.settle(&mut app, 2.5);
    let nodes = headless.ctx.access_nodes();
    let mut labelled = Vec::new();
    for node in nodes {
        if !node.label.is_empty() {
            labelled.push(format!("{:?}:{}", node.role, node.label));
        }
    }
    println!(
        "app-accesskit: {} nodes, {} labelled",
        nodes.len(),
        labelled.len()
    );
    for line in labelled.iter().take(32) {
        println!("  {line}");
    }
    let has_volume = labelled.iter().any(|l| l.contains("Volume"));
    let has_search = labelled.iter().any(|l| l.to_lowercase().contains("search"));
    let has_nav = labelled.iter().any(|l| l.contains("Home"));
    if has_volume && has_search && has_nav && labelled.len() >= 5 {
        println!("app-accesskit-check: PASS (labelled Volume + Search + nav present)");
        0
    } else {
        println!(
            "app-accesskit-check: FAIL (volume={has_volume} search={has_search} home={has_nav})"
        );
        2
    }
}
