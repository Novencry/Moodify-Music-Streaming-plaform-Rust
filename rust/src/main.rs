//! Moodify composition root.
//!
//! Phase 0: launches the spike surface (`moodify_ui::spike`) and the
//! headless verification modes. Phases 1+ replace this wiring with the real
//! AppContext-equivalent owned `App` state.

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

    let options = Options {
        title: "Moodify — Phase 0 spike".into(),
        size: (1180.0, 820.0),
        min_size: (640.0, 480.0),
        ..Default::default()
    };
    match run(options, Spike::new(audio_path)) {
        Ok(()) => {}
        Err(err) => {
            eprintln!("spike failed to start: {err}");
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
