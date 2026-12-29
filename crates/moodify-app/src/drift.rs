//! The clock behind the moving covers in the backgrounds of the main window
//! and the fullscreen player. It runs as fast as the song: at 120 beats per
//! minute it keeps real time, slower songs slow it down.
use std::f64::consts::TAU;

/// What a second is counted in, and what a song of unknown tempo gets.
const EVEN: f64 = 120.;
const UNKNOWN: f64 = 100.;
/// A paused song leaves this much of the speed, and nothing after a while, so
/// that a forgotten window doesn't keep the graphics card awake.
const PAUSED: f64 = 0.12;
const PAUSED_FOR: f64 = 60.;
/// How long the speed takes to get most of the way to another one.
const GLIDE: f64 = 0.7;
/// Turns per second of the four movements, at 120 beats per minute.
const TURNS: [f64; 4] = [0.018, 0.026, 0.037, 0.047];

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Flow {
    /// With the beats per minute, if they are known.
    Playing(Option<f32>),
    /// Between two songs: keeps its speed.
    Loading,
    Paused,
    Stopped,
}

#[derive(Default)]
pub struct Drift {
    time: f64,
    speed: f64,
    last: Option<f64>,
    paused: Option<f64>,
    shown: f64,
    shown_at: f64,
}

impl Drift {
    /// Moves on to `now`. The picture changes `rate` times a second at most.
    /// Returns when to draw the next one, or `None` once everything rests.
    pub fn step(&mut self, now: f64, flow: Flow, rate: f64) -> Option<f64> {
        // Nothing moved while the window was hidden.
        let dt = (now - self.last.replace(now).unwrap_or(now)).clamp(0., 0.25);
        if flow != Flow::Paused {
            self.paused = None
        }
        let goal = match flow {
            Flow::Playing(bpm) => bpm.map_or(UNKNOWN, f64::from).clamp(50., 220.) / EVEN,
            Flow::Loading => self.speed,
            Flow::Paused if now - *self.paused.get_or_insert(now) < PAUSED_FOR => PAUSED,
            _ => 0.,
        };
        let before = self.speed;
        self.speed = goal + (before - goal) * (-dt / GLIDE).exp();
        if goal == 0. && self.speed < 0.004 {
            self.speed = 0.;
            return None;
        }
        self.time += (before + self.speed) * 0.5 * dt;
        // Slow movement needs fewer pictures.
        let wait = if self.speed < 0.2 { 2. } else { 1. } / rate;
        if now - self.shown_at >= wait * 0.9 {
            self.shown = self.time;
            self.shown_at = now
        }
        Some((self.shown_at + wait - now).max(0.001))
    }

    /// Seconds for slow movements, as of the last picture.
    pub fn time(&self) -> f64 {
        self.shown
    }

    /// The angles of the four movements, for the renderer.
    pub fn turns(&self) -> [f32; 4] {
        TURNS.map(|t| ((self.shown * t).fract() * TAU) as f32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How far it gets in `seconds`, drawn 60 times a second.
    fn run(d: &mut Drift, now: &mut f64, flow: Flow, seconds: usize) -> f64 {
        let before = d.time;
        for _ in 0..seconds * 60 {
            *now += 1. / 60.;
            d.step(*now, flow, 30.);
        }
        d.time - before
    }

    #[test]
    fn follows_the_tempo_and_slows_down_on_pause() {
        let (mut d, mut now) = (Drift::default(), 5.);
        assert_eq!(d.step(now, Flow::Stopped, 30.), None);
        run(&mut d, &mut now, Flow::Playing(Some(120.)), 6);
        let even = run(&mut d, &mut now, Flow::Playing(Some(120.)), 10);
        assert!((even - 10.).abs() < 0.01, "{even}");
        run(&mut d, &mut now, Flow::Playing(Some(60.)), 6);
        let slow = run(&mut d, &mut now, Flow::Playing(Some(60.)), 10);
        assert!((slow - 5.).abs() < 0.01, "{slow}");
        // Loading the next song keeps the speed.
        let loading = run(&mut d, &mut now, Flow::Loading, 10);
        assert!((loading - 5.).abs() < 0.01, "{loading}");
        // Pausing doesn't stop at once, but gets much slower.
        let speed = d.speed;
        d.step(now + 0.016, Flow::Paused, 30.);
        assert!(d.speed > speed * 0.9);
        run(&mut d, &mut now, Flow::Paused, 6);
        let paused = run(&mut d, &mut now, Flow::Paused, 10);
        assert!((paused - 1.2).abs() < 0.01, "{paused}");
        // After a minute it rests, and playing starts it again.
        run(&mut d, &mut now, Flow::Paused, 60);
        assert_eq!(d.step(now, Flow::Paused, 30.), None);
        assert!(run(&mut d, &mut now, Flow::Playing(None), 5) > 3.);
    }

    #[test]
    fn draws_no_more_often_than_asked() {
        let (mut d, mut now) = (Drift::default(), 0.);
        run(&mut d, &mut now, Flow::Playing(Some(120.)), 3);
        let mut pictures = 0;
        for _ in 0..1200 {
            now += 1. / 120.;
            let before = d.shown;
            let wait = d.step(now, Flow::Playing(Some(120.)), 30.).unwrap();
            assert!(wait <= 1. / 30. + 1e-9);
            pictures += usize::from(d.shown != before);
        }
        assert!((290..=310).contains(&pictures), "{pictures}");
        // A long time without a picture doesn't make it jump.
        let before = d.time;
        d.step(now + 100., Flow::Playing(Some(120.)), 30.);
        assert!(d.time - before <= 0.25);
    }
}
