//! Porto V22 (moesuito-dev/porto#629): frame generation pacing for larp's
//! own presenting side (`larp-gpu`'s `dlssfg`), behind `LARP_V22_FG_PACING`
//! (off unless `1`).
//!
//! larp generates the frames between the title's on a list of its own and
//! shows them on the title's swap chain itself (FidelityFX's frame
//! interpolation swap chain is never made: `fsrfg` configures the context
//! with `FFX_FRAMEGENERATION_FLAG_NO_SWAPCHAIN_CONTEXT_NOTIFY`). Off, it
//! shows the first generated frame at once, from the title's present, and
//! only the pictures after it at steps of an interval that is the mean of
//! the last step and the interval before. On, every picture of the frame is
//! shown by larp's pacing thread at a time from here:
//!
//! - the first generated frame at the frame's arrival, or one step after the
//!   last rendered frame was shown if it came early, but never more than a
//!   quarter of a step after its arrival ([`schedule`]);
//! - the others, and the title's own picture, a step apart after it;
//! - the step is the interval divided by the pictures per frame (half the
//!   interval at 2x), and the interval is the mean of the last nine
//!   intervals between arrivals, those over twice their median (hitches)
//!   left out ([`interval`]);
//! - the pacing thread sleeps to [`SPIN`] before a picture's time and spins
//!   the rest without larp's lock ([`sleep`], [`spin_to`]): a timed wait on
//!   Windows ends a millisecond late or more.
//!
//! Nothing waits for the pictures: the title's present never presents a
//! generated frame itself, and a frame that arrives while pictures of the
//! last still wait has larp show the title's own picture at once and let
//! the generated ones go, as it always did.
//!
//! Ported from victory-native (moesuito-dev/victory-native, GPL-3.0-or-later),
//! `crates/victory-gpu/src/host/fgpace.rs`: commit `73e818a4` (FSR frame
//! generation presented and paced by us), with its follow-ups `b2d8c5aa`
//! (the mean interval, hitches left out, in place of the median) and
//! `bb6460c3` (a generated frame held a quarter of a half at most).

use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

/// The switch.
pub const SWITCH: &str = "LARP_V22_FG_PACING";

/// The arrivals kept: nine intervals.
const ARRIVALS: usize = 10;

/// What is left to a picture's time when the pacing thread stops sleeping
/// and spins. A timed wait is rounded up to whole milliseconds and ends up
/// to about a millisecond after that (timer resolution 1 ms, which larp
/// asks for).
pub const SPIN: Duration = Duration::from_millis(2);

/// How often the pacing line is written.
const LINE_EVERY: Duration = Duration::from_secs(5);

/// Whether `value` turns the switch on.
fn switched_on(value: Option<&str>) -> bool {
    matches!(
        value.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("1" | "on" | "true")
    )
}

/// Whether V22's pacing runs (read once). The first call writes which path
/// runs.
pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = switched_on(std::env::var(SWITCH).ok().as_deref());
        if on {
            tracing::info!(
                "frame generation pacing: V22's ({SWITCH}=1): every picture shown by the pacing \
                 thread, the generated one a step after the last rendered one (held a quarter \
                 step at most), the interval the mean of the last nine arrivals without hitches"
            );
        } else {
            tracing::info!(
                "frame generation pacing: larp's ({SWITCH} off): the first generated picture \
                 shown at the title's present"
            );
        }
        on
    })
}

/// The interval of the title's frames from their `arrivals`: the mean of
/// the intervals between them, those over twice their median (hitches) left
/// out, between 5 and 125 ms; none under three intervals.
pub fn interval(arrivals: &VecDeque<Instant>) -> Option<Duration> {
    let mut gaps: Vec<Duration> = arrivals
        .iter()
        .zip(arrivals.iter().skip(1))
        .map(|(a, b)| b.saturating_duration_since(*a))
        .collect();
    if gaps.len() < 3 {
        return None;
    }
    gaps.sort();
    let median = gaps[gaps.len() / 2];
    let kept: Vec<Duration> = gaps.into_iter().filter(|g| *g <= median * 2).collect();
    let mean = kept.iter().sum::<Duration>() / kept.len() as u32;
    Some(mean.clamp(Duration::from_millis(5), Duration::from_millis(125)))
}

/// When the first generated picture of a frame that arrived at `arrival` is
/// shown: a `step` after the last rendered picture, but never before the
/// arrival and never more than a quarter of a step after it.
pub fn schedule(arrival: Instant, last_rendered: Option<Instant>, step: Duration) -> Instant {
    last_rendered.map_or(arrival, |r| (r + step).min(arrival + step / 4).max(arrival))
}

/// The times of a frame's pictures from its first generated one at `first`:
/// `each` generated ones, then the title's own, a `step` apart.
pub fn times(first: Instant, step: Duration, each: u32) -> impl Iterator<Item = Instant> {
    (0..=each).map(move |k| first + step * k)
}

/// How long the pacing thread sleeps with `left` to a picture's time: to
/// [`SPIN`] before it.
pub fn sleep_for(left: Duration) -> Duration {
    if left > SPIN { left - SPIN } else { left }
}

/// Whether the pacing thread spins the `left` to a picture's time instead of
/// sleeping.
pub fn spins(left: Duration) -> bool {
    !left.is_zero() && left <= SPIN
}

/// Mean, standard deviation, least and most of `gaps` in ms.
fn spread(gaps: &[f64]) -> (f64, f64, f64, f64) {
    if gaps.is_empty() {
        return (0.0, 0.0, 0.0, 0.0);
    }
    let n = gaps.len() as f64;
    let mean = gaps.iter().sum::<f64>() / n;
    let sd = (gaps.iter().map(|g| (g - mean) * (g - mean)).sum::<f64>() / n).sqrt();
    let min = gaps.iter().copied().fold(f64::INFINITY, f64::min);
    let max = gaps.iter().copied().fold(0.0, f64::max);
    (mean, sd, min, max)
}

#[derive(Default)]
struct State {
    arrivals: VecDeque<Instant>,
    /// When the last rendered picture was presented.
    last_rendered: Option<Instant>,
    /// The presents since the last line: when, and whether of a rendered
    /// picture; and the last before them.
    presents: Vec<(Instant, bool)>,
    before: Option<(Instant, bool)>,
    /// Generated pictures held past their frame's arrival since the last line.
    held: u32,
    since: Option<Instant>,
}

static STATE: Mutex<State> = Mutex::new(State {
    arrivals: VecDeque::new(),
    last_rendered: None,
    presents: Vec::new(),
    before: None,
    held: 0,
    since: None,
});

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// The title presented a frame `now` (frame generation on). On: the
/// interval its frames come at, once there are enough of them.
pub fn arrived(now: Instant) -> Option<Duration> {
    if !on() {
        return None;
    }
    let mut s = state();
    s.arrivals.push_back(now);
    while s.arrivals.len() > ARRIVALS {
        s.arrivals.pop_front();
    }
    interval(&s.arrivals)
}

/// On: when the first generated picture of the frame that arrived at
/// `arrival` is shown, the pictures `step` apart ([`schedule`]). Off: none,
/// larp shows it at once.
pub fn first_at(arrival: Instant, step: Duration) -> Option<Instant> {
    if !on() {
        return None;
    }
    let mut s = state();
    let at = schedule(arrival, s.last_rendered, step);
    if at > arrival {
        s.held += 1;
    }
    Some(at)
}

/// A picture of larp's frame generation was presented now (`rendered`: the
/// title's own). On: counted, and every five seconds the pacing line.
pub fn presented(rendered: bool) {
    if !on() {
        return;
    }
    let now = Instant::now();
    let mut s = state();
    if rendered {
        s.last_rendered = Some(now);
    }
    s.presents.push((now, rendered));
    let since = *s.since.get_or_insert(now);
    if now.duration_since(since) < LINE_EVERY {
        return;
    }
    s.since = Some(now);
    let presents = std::mem::take(&mut s.presents);
    let held = std::mem::take(&mut s.held);
    let mut before = s.before;
    let (mut to_generated, mut to_rendered) = (Vec::new(), Vec::new());
    for &(at, rendered) in &presents {
        if let Some((last, _)) = before {
            let ms = at.duration_since(last).as_secs_f64() * 1000.0;
            if rendered {
                to_rendered.push(ms)
            } else {
                to_generated.push(ms)
            }
        }
        before = Some((at, rendered));
    }
    s.before = before;
    let estimate = interval(&s.arrivals).map_or(0.0, |d| d.as_secs_f64() * 1000.0);
    drop(s);
    let seconds = now.duration_since(since).as_secs_f64().max(1e-3);
    let (g, r) = (spread(&to_generated), spread(&to_rendered));
    tracing::info!(
        "frame generation pacing (V22): {:.1} presents/s; to a generated picture {} in {:.1} ms \
         mean (sd {:.1}, {:.1}..{:.1}); to a rendered one {} in {:.1} ms (sd {:.1}, {:.1}..{:.1}); \
         frame interval {estimate:.1} ms; {held} generated pictures held for evenness",
        presents.len() as f64 / seconds,
        to_generated.len(),
        g.0,
        g.1,
        g.2,
        g.3,
        to_rendered.len(),
        r.0,
        r.1,
        r.2,
        r.3,
    );
}

/// On, with [`SPIN`] or less left to `at`: lets `guard` (larp's lock) go,
/// spins to `at` and takes the lock again with `relock`. Otherwise gives
/// `guard` back as it is.
pub fn spin_to<G>(guard: G, at: Instant, relock: impl FnOnce() -> G) -> G {
    if !on() || !spins(at.saturating_duration_since(Instant::now())) {
        return guard;
    }
    drop(guard);
    while Instant::now() < at {
        std::hint::spin_loop();
    }
    relock()
}

/// On: how long larp's pacing thread sleeps with `left` to a picture's time
/// ([`sleep_for`]). Off: `left`, as larp always did.
pub fn sleep(left: Duration) -> Duration {
    if on() { sleep_for(left) } else { left }
}

/// Whether V22 keeps frame generation on larp's own presenting side where
/// the Streamline backend was picked (`streamline`: `LARP_FG_BACKEND=streamline`,
/// the F10 menu's frame generation pacing, or `larp run`'s pick for MFG
/// Unlocker; `larp-gpu`'s `slfg::backend_streamline`). On, V22's pacer is
/// the one that runs: Streamline is not started, and this says so. Off,
/// larp's choice stands.
pub fn keeps_own_pacer(streamline: bool) -> bool {
    let keeps = streamline && on();
    if keeps {
        tracing::warn!(
            "frame generation: {SWITCH}=1, so larp's own presenting side runs, paced by V22;              the Streamline backend (LARP_FG_BACKEND, the F10 menu, MFG Unlocker's pick) is              not started"
        );
    }
    keeps
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn the_switch_is_off_unless_asked() {
        assert!(!switched_on(None));
        assert!(!switched_on(Some("")));
        assert!(!switched_on(Some("0")));
        assert!(!switched_on(Some("off")));
        assert!(switched_on(Some("1")));
        assert!(switched_on(Some(" ON ")));
        assert!(switched_on(Some("true")));
    }

    #[test]
    fn the_interval_is_the_mean_of_the_arrivals_without_hitches() {
        let t0 = Instant::now();
        let at = |n: u64| t0 + ms(n);
        let mut a: VecDeque<Instant> = [0, 30, 64, 97, 130].into_iter().map(at).collect();
        assert_eq!(interval(&a), Some(Duration::from_micros(32_500)));
        // A hitch (over twice the median of the intervals) is left out.
        a.push_back(at(330));
        a.push_back(at(363));
        assert_eq!(interval(&a), Some(Duration::from_micros(32_600)));
        // Long frames that are no hitches count: the mean, not the median.
        let leaning: VecDeque<Instant> = [0, 30, 60, 90, 150].into_iter().map(at).collect();
        assert_eq!(interval(&leaning), Some(Duration::from_micros(37_500)));
        // Too few frames: none.
        let few: VecDeque<Instant> = [0, 33, 66].into_iter().map(at).collect();
        assert_eq!(interval(&few), None);
        // Clamped to 5..125 ms.
        let slow: VecDeque<Instant> = [0, 500, 1000, 1500].into_iter().map(at).collect();
        assert_eq!(interval(&slow), Some(ms(125)));
        let fast: VecDeque<Instant> = [0, 1, 2, 3].into_iter().map(at).collect();
        assert_eq!(interval(&fast), Some(ms(5)));
    }

    #[test]
    fn the_median_decides_what_a_hitch_is() {
        let t0 = Instant::now();
        let at = |n: u64| t0 + ms(n);
        // Nine intervals of 33 ms and one of 67: 67 is over twice the median
        // and left out; 66 is not.
        let hitch: VecDeque<Instant> = [0, 33, 66, 99, 132, 165, 198, 231, 264, 331]
            .into_iter()
            .map(at)
            .collect();
        assert_eq!(interval(&hitch), Some(ms(33)));
        let no_hitch: VecDeque<Instant> = [0, 33, 66, 99, 132, 165, 198, 231, 264, 330]
            .into_iter()
            .map(at)
            .collect();
        assert_eq!(interval(&no_hitch), Some(ms(330) / 9));
    }

    #[test]
    fn a_generated_picture_is_shown_a_step_after_the_last_rendered_one() {
        let t0 = Instant::now();
        let half = Duration::from_micros(16_667);
        // The last rendered picture long before: shown at its arrival.
        assert_eq!(schedule(t0 + ms(100), Some(t0), half), t0 + ms(100));
        // It came early: held to a step after the last rendered one.
        assert_eq!(
            schedule(t0 + ms(30), Some(t0 + ms(15)), half),
            t0 + ms(15) + half
        );
        // No rendered picture yet: at its arrival.
        assert_eq!(schedule(t0, None, half), t0);
    }

    #[test]
    fn a_generated_picture_never_waits_more_than_a_quarter_step() {
        let t0 = Instant::now();
        let half = ms(16);
        // The last rendered picture was shown (hurried) at this arrival: a
        // quarter of a step, not a whole one.
        assert_eq!(schedule(t0 + ms(33), Some(t0 + ms(33)), half), t0 + ms(37));
        // Never before its arrival, never later than a quarter step after
        // it, whatever the last rendered picture.
        for last in [
            None,
            Some(t0),
            Some(t0 + ms(20)),
            Some(t0 + ms(33)),
            Some(t0 + ms(60)),
        ] {
            let at = schedule(t0 + ms(33), last, half);
            assert!(at >= t0 + ms(33));
            assert!(at <= t0 + ms(33) + half / 4);
        }
    }

    #[test]
    fn the_pictures_are_half_an_interval_apart_at_2x() {
        let t0 = Instant::now();
        let interval = Duration::from_micros(33_334);
        let step = interval / 2;
        let shown: Vec<Instant> = times(t0, step, 1).collect();
        assert_eq!(shown, vec![t0, t0 + Duration::from_micros(16_667)]);
        // At 4x (DLSS): three generated pictures and the title's, a quarter
        // apart.
        let shown: Vec<Instant> = times(t0, interval / 4, 3).collect();
        assert_eq!(shown.len(), 4);
        assert_eq!(shown[3] - shown[0], (interval / 4) * 3);
    }

    #[test]
    fn the_pacing_thread_sleeps_to_the_spin_then_spins() {
        assert_eq!(sleep_for(ms(10)), ms(8));
        assert_eq!(sleep_for(ms(2)), ms(2));
        assert_eq!(sleep_for(ms(1)), ms(1));
        assert!(spins(ms(2)));
        assert!(spins(Duration::from_micros(10)));
        assert!(!spins(Duration::ZERO));
        assert!(!spins(ms(3)));
        // A sleep never runs past the picture's time.
        for left in [ms(1), ms(2), ms(3), ms(17), ms(33)] {
            assert!(sleep_for(left) <= left);
        }
    }

    #[test]
    fn the_spread_of_intervals() {
        let (mean, sd, min, max) = spread(&[30.0, 34.0, 32.0, 32.0]);
        assert!((mean - 32.0).abs() < 1e-9);
        assert!((sd - 2f64.sqrt()).abs() < 1e-9);
        assert_eq!((min, max), (30.0, 34.0));
        assert_eq!(spread(&[]), (0.0, 0.0, 0.0, 0.0));
    }
}
