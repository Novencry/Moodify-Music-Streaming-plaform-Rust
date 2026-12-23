//! Port of tests/tst_dspengine.cpp (biquad/mix math directly; the
//! thread-survival scenario against the real cpal engine when ffmpeg and
//! an output device are available, skipped like QSKIP otherwise).

use moodify_audio::dsp::{make_dsp_mix, DspMix, DspProcessor, PeakingBiquad, SAMPLE_RATE};
use moodify_audio::engine::{AudioEngine, EngineEvent, EngineSource, EngineStart};
use std::path::PathBuf;
use std::time::Instant;

#[test]
fn peaking_biquad_bypass_and_boost() {
    let mut flat = PeakingBiquad::new();
    flat.configure_peaking(1000.0, 48_000.0, 1.41, 0.0);
    assert_eq!(
        (flat.b0, flat.b1, flat.b2, flat.a1, flat.a2),
        (1.0, 0.0, 0.0, 0.0, 0.0)
    );
    assert_eq!(flat.process_left(0.25), 0.25);

    // +12 dB at 1 kHz must raise a 1 kHz sine's RMS; -12 dB must lower it.
    let sine = |freq: f64, n: usize| -> Vec<f32> {
        (0..n)
            .map(|i| (2.0 * std::f64::consts::PI * freq * i as f64 / 48_000.0).sin() as f32)
            .collect()
    };
    let rms =
        |v: &[f32]| (v.iter().map(|s| (*s as f64).powi(2)).sum::<f64>() / v.len() as f64).sqrt();
    for (gain_db, boosts) in [(12.0, true), (-12.0, false)] {
        let mut band = PeakingBiquad::new();
        band.configure_peaking(1000.0, 48_000.0, 1.41, gain_db);
        let input = sine(1000.0, 48_000);
        let mut out: Vec<f32> = input
            .iter()
            .map(|s| band.process_left(*s as f64) as f32)
            .collect();
        // settle: measure the second half
        let out_rms = rms(&out[out.len() / 2..]);
        let in_rms = rms(&input[input.len() / 2..]);
        if boosts {
            assert!(out_rms > in_rms * 2.0, "boost {out_rms} vs {in_rms}");
        } else {
            assert!(out_rms < in_rms * 0.6, "cut {out_rms} vs {in_rms}");
        }
        out.clear();
    }
}

#[test]
fn make_dsp_mix_gates_eq_and_preamp() {
    let gains = [6.0; 10];
    // EQ off: signal untouched even though bands are configured.
    let off = make_dsp_mix(false, false, false, 6.0, &gains, 80.0, false, 3000);
    assert!(!off.apply_eq);
    assert_eq!(off.preamp_gain, 1.0);
    assert_eq!(off.gain, 0.8);
    // System EQ: bypass too.
    let sys = make_dsp_mix(true, true, false, 6.0, &gains, 50.0, false, 3000);
    assert!(!sys.apply_eq);
    assert_eq!(sys.preamp_gain, 1.0);
    // Bit-perfect: unity gain.
    let bp = make_dsp_mix(true, false, true, 0.0, &gains, 30.0, false, 3000);
    assert_eq!(bp.gain, 1.0);
    // Normal: preamp applied.
    let on = make_dsp_mix(true, false, false, 6.0, &gains, 100.0, true, 2500);
    assert!(on.apply_eq);
    assert!((on.preamp_gain - 10f64.powf(6.0 / 20.0)).abs() < 1e-9);
    assert!(on.crossfade && on.crossfade_ms == 2500);
}

#[test]
fn processor_fade_in_and_gain_smoothing() {
    let mut proc = DspProcessor::new(true, 0, 60_000);
    let mix = DspMix {
        gain: 1.0,
        preamp_gain: 1.0,
        apply_eq: false,
        crossfade: true,
        crossfade_ms: 1000,
        ..Default::default()
    };
    // First chunk: smoothed gain starts at 0.4 -> 0.7, fade ~0.
    let mut chunk = vec![0.5f32; 480];
    proc.process(&mut chunk, &mix);
    assert!(
        chunk.iter().all(|s| *s >= 0.0 && *s < 0.05),
        "fade-in starts near silence"
    );
    // After >1 s of frames the fade is done and gain settled near 1.
    // (Refill each chunk: process() works in place, like the C++ pump.)
    let mut chunk = vec![0.5f32; 480];
    // 250 chunks x 240 frames = 60,000 frames = 1.25 s > the 1000 ms fade.
    for _ in 0..250 {
        chunk.fill(0.5);
        proc.process(&mut chunk, &mix);
    }
    assert!(
        chunk.iter().all(|s| (*s - 0.5).abs() < 0.02),
        "steady state passes through: {chunk:?}"
    );
}

fn ffmpeg_available() -> Option<PathBuf> {
    moodify_audio::ytdlp::find_ffmpeg()
}

#[test]
fn engine_keeps_feeding_while_caller_thread_is_blocked() {
    let Some(ffmpeg) = ffmpeg_available() else {
        eprintln!("skip: ffmpeg not installed");
        return;
    };
    let dir = std::env::temp_dir().join(format!("moodify-dsp-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let tone = dir.join("tone.wav");
    let status = std::process::Command::new(&ffmpeg)
        .args([
            "-nostdin",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=3",
            "-y",
        ])
        .arg(&tone)
        .status();
    match status {
        Ok(s) if s.success() => {}
        _ => {
            eprintln!("skip: ffmpeg tone generation failed");
            return;
        }
    }

    let mut engine = match AudioEngine::new() {
        Ok(e) => e,
        Err(err) => {
            eprintln!("skip: engine unavailable: {err}");
            return;
        }
    };
    let mix = DspMix {
        gain: 0.0,
        ..Default::default()
    };
    let mut start = EngineStart::new(EngineSource::File(tone.clone()), mix);
    start.generation = 7;
    if let Err(err) = engine.start(start) {
        eprintln!("skip: no audio output device ({err})");
        return;
    }
    // Wait until >0.5 s of frames rendered.
    let deadline = Instant::now() + std::time::Duration::from_secs(10);
    while engine.frames_played(7) <= (SAMPLE_RATE / 2) as i64 {
        assert!(Instant::now() < deadline, "engine never fed half a second");
        let _ = engine.poll_events();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(engine.frames_played(8), -1);

    // The tst_dspengine scenario: block the "UI thread" for 1500 ms.
    let before = engine.frames_played(7);
    std::thread::sleep(std::time::Duration::from_millis(1500));
    let fed_ms = (engine.frames_played(7) - before) * 1000 / SAMPLE_RATE as i64;
    assert!(
        fed_ms >= 900,
        "fed only {fed_ms} ms during a 1500 ms caller-thread stall"
    );

    // Drain to finish.
    let deadline = Instant::now() + std::time::Duration::from_secs(15);
    let mut finished: Option<EngineEvent> = None;
    while Instant::now() < deadline {
        for ev in engine.poll_events() {
            if matches!(ev, EngineEvent::Finished { .. }) {
                finished = Some(ev);
            }
        }
        if finished.is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let ev = finished.expect("engine must report Finished");
    match ev {
        EngineEvent::Finished { generation, error } => {
            assert_eq!(generation, 7);
            assert_eq!(error, None);
        }
        _ => unreachable!(),
    }
    assert!(engine.frames_played(7) >= SAMPLE_RATE as i64 * 29 / 10);
    engine.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}
