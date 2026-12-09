//! Porto V22 (moesuito-dev/porto#629): frame generation pacing for larp's
//! own presenting side (`larp-gpu`'s `dlssfg`), behind `LARP_V22_FG_PACING`
//! (on by default since the class C A/B of 2026-12-08; `0`, `off` or `false`
//! turns it off). V22 and V27 act only while frame generation is on.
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
//! V27 (porto#671), for the title's frames faster than the frame-rate cap
//! allows with frame generation, behind `LARP_V27_FG_OUTPUT_CAP` (on by
//! default, `0` turns it off; the hold's budget with V22's pacing on only):
//!
//! - the base cap: with N pictures to each frame and a cap of L frames a
//!   second (the settings' `frame_rate`), larp's frame clock runs at L/N at
//!   most ([`base_cap`], [`base_interval`]), so every generated picture has
//!   its whole slot (at a 60 cap with 2x the title runs at 30, not 35, and
//!   the pacer presents 60 a second, not 70 that a 60 cap lets through as
//!   the title's own); only while pictures are made (the last within
//!   [`GENERATING_FOR`]): menus and loading screens, which make none, run
//!   at the full frame rate;
//! - with V22's pacing, V22's hold of the first generated picture (a
//!   quarter step at most) is taken from the time larp's pacer may move the
//!   pictures by while the card makes it ([`shift_budget`]): larp keeps
//!   that move short of the next frame, V22's hold on top did not, so the
//!   next frame could come while a generated picture still waited and let
//!   it go. Now every picture of a frame is due before the next one comes
//!   at the capped rate, and the title's own is never held past its slot.
//!   (larp's pictures are one set, written again by the next frame: they
//!   cannot be kept past it.)
//! - behind `LARP_V27_DISPLAY_PACED` (off unless `1`; active
//!   only with V22's pacing and V27's cap both on): GPU-completion
//!   display spacing ([`display_paced`]), where the first generated picture is
//!   presented immediately behind its generation list and `Shown::Kept` is
//!   paced via a closed-loop offset from graphics-queue fence completions
//!   ([`done`], [`display_times`]).
//! - behind `LARP_V27_PROBE` (off unless `1`, either way of the others):
//!   every five seconds a line of the counts larp's report keeps at debug
//!   level, at info: generated pictures made, presented and let go (split into
//!   `catch_up` and `take_due`), the title's own shown late, the title's frames
//!   and the presents a second.
//!
//! Ported from victory-native (moesuito-dev/victory-native, GPL-3.0-or-later),
//! `crates/victory-gpu/src/host/fgpace.rs`: commit `73e818a4` (FSR frame
//! generation presented and paced by us), with its follow-ups `b2d8c5aa`
//! (the mean interval, hitches left out, in place of the median) and
//! `bb6460c3` (a generated frame held a quarter of a half at most).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

/// The switch.
pub const SWITCH: &str = "LARP_V22_FG_PACING";

/// V27's switch: the base cap, and the hold's budget with V22 (when
/// [`DISPLAY_PACED_SWITCH`] is off).
pub const CAP_SWITCH: &str = "LARP_V27_FG_OUTPUT_CAP";

/// V27's GPU-completion display-spacing switch (requires V22 and
/// [`CAP_SWITCH`]).
pub const DISPLAY_PACED_SWITCH: &str = "LARP_V27_DISPLAY_PACED";

/// V27's probe: the counts at info level.
pub const PROBE_SWITCH: &str = "LARP_V27_PROBE";

/// The arrivals kept: nine intervals.
const ARRIVALS: usize = 10;

/// What is left to a picture's time when the pacing thread stops sleeping
/// and spins. A timed wait is rounded up to whole milliseconds and ends up
/// to about a millisecond after that (timer resolution 1 ms, which larp
/// asks for).
pub const SPIN: Duration = Duration::from_millis(2);

/// How often the pacing line is written.
const LINE_EVERY: Duration = Duration::from_secs(5);

/// Whether a default-on switch (V22, V27's cap) is on
/// for `value`: only `0`, `off` or `false` turn it off (`porto_v16`'s helper,
/// #63).
fn default_on(value: Option<&str>) -> bool {
    porto_v16::parse_default_on_flag(value)
}

/// Whether V22 was asked for by name (`value` set and on), not by default.
fn explicitly_on(value: Option<&str>) -> bool {
    value.is_some_and(|v| !v.trim().is_empty()) && default_on(value)
}

/// Whether `value` turns an off-by-default switch (V27's probe and display
/// pacing) on.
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
        let on = default_on(std::env::var(SWITCH).ok().as_deref());
        if on {
            tracing::info!(
                "frame generation pacing: V22's ({SWITCH}, on by default): every picture shown by the pacing \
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

/// V27: whether the base cap and the hold's budget run (read once; the first
/// call writes it).
pub fn cap_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = default_on(std::env::var(CAP_SWITCH).ok().as_deref());
        if on {
            tracing::info!(
                "frame generation output cap (V27, {CAP_SWITCH}, on by default): the title's frames at most the \
                 frame-rate cap over the pictures per frame; with {SWITCH}=1, the pictures of a frame \
                 all due before the next frame"
            );
        }
        on
    })
}

/// V27: whether GPU-completion display spacing is requested (read once).
pub fn display_paced_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = switched_on(std::env::var(DISPLAY_PACED_SWITCH).ok().as_deref());
        if on {
            tracing::info!(
                "frame generation display-paced (V27, {DISPLAY_PACED_SWITCH}, off by default, asked for): active when \
                 {SWITCH} and {CAP_SWITCH} are on"
            );
        }
        on
    })
}

/// V27: whether the probe's line is written (read once).
pub fn probe_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| switched_on(std::env::var(PROBE_SWITCH).ok().as_deref()))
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

/// V27: the interval of larp's frame clock with the title's frames capped
/// for frame generation: with `each` generated pictures to each frame and a
/// cap of `rate` frames a second, `(each + 1) / rate` at least; `selected`
/// (the clock's interval otherwise) where no cap or no generation.
pub fn base_cap(selected: Duration, rate: u32, each: u32) -> Duration {
    if rate == 0 || each == 0 {
        return selected;
    }
    selected.max(Duration::from_secs(1) * (each + 1) / rate)
}

/// The cap and count [`base_interval`] last capped the clock for: starts
/// [`UNCAPPED`], as larp's clock does.
static BASE_FOR: AtomicU64 = AtomicU64::new(UNCAPPED);

/// The key of a clock with no generated pictures counted, whatever the cap:
/// [`base_cap`] then leaves the clock as larp has it. One key for all of
/// them, so with frame generation off (on by default since 2026-12-08)
/// [`base_moved`] never sets larp's clock again when the cap changes:
/// larp's own `setting_rate` does that, as without V27.
const UNCAPPED: u64 = 0;

fn base_key(rate: u32, each: u32) -> u64 {
    if each == 0 {
        UNCAPPED
    } else {
        (u64::from(rate) << 32) | u64::from(each)
    }
}

/// V27: how long after the last generated picture was made the cap still
/// holds. Frames presented as they are (menus, loading screens: no camera)
/// make none: past this the clock goes back to the full frame rate. A few
/// such frames in play (a camera cut) keep it.
pub const GENERATING_FOR: Duration = Duration::from_millis(500);

/// When the last generated picture was made, in nanoseconds after
/// [`origin`] plus one (0: never).
static LAST_MADE: AtomicU64 = AtomicU64::new(0);

fn origin() -> Instant {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    *ORIGIN.get_or_init(Instant::now)
}

/// Whether frame generation makes pictures at `now`, the last made at
/// `last_made`: within [`GENERATING_FOR`].
pub fn generating(last_made: Option<Instant>, now: Instant) -> bool {
    last_made.is_some_and(|t| now.saturating_duration_since(t) < GENERATING_FOR)
}

/// The generated pictures to each frame the cap counts: `each` (frame
/// generation on in the settings) while pictures are made, else none.
pub fn capped_each(each: u32, generating: bool) -> u32 {
    if generating { each } else { 0 }
}

/// `each` as the cap counts it now ([`capped_each`]).
fn each_now(each: u32) -> u32 {
    let made = LAST_MADE.load(Relaxed);
    if each == 0 || made == 0 {
        return 0; // frame generation off, or never made a picture: no clock read
    }
    let last = (made != 0).then(|| origin() + Duration::from_nanos(made - 1));
    capped_each(each, generating(last, Instant::now()))
}

/// V27, larp's frame clock about to run at `selected` with a cap of `rate`
/// frames a second and `each` generated pictures to each frame (counted
/// only while pictures are made, [`capped_each`]): on ([`cap_on`]), the
/// interval it runs at ([`base_cap`]), written when it changes. Off,
/// `selected`.
pub fn base_interval(selected: Duration, rate: u32, each: u32) -> Duration {
    if !cap_on() {
        return selected;
    }
    let each = each_now(each);
    let capped = base_cap(selected, rate, each);
    if BASE_FOR.swap(base_key(rate, each), Relaxed) != base_key(rate, each) {
        if capped > selected {
            tracing::info!(
                "frame generation base cap (V27): a cap of {rate} frames a second at {}x: the title's \
                 frames {:.1} ms apart at least ({:.1} a second), larp's clock {:.1} ms",
                each + 1,
                capped.as_secs_f64() * 1000.0,
                1.0 / capped.as_secs_f64(),
                selected.as_secs_f64() * 1000.0,
            );
        } else {
            tracing::info!(
                "frame generation base cap (V27): none (cap {rate} frames a second, {each} generated to \
                 each frame); larp's clock {:.1} ms",
                selected.as_secs_f64() * 1000.0,
            );
        }
    }
    capped
}

/// V27, at the title's frame wait: whether the clock is to be set again
/// ([`base_interval`]) because the cap `rate` or the generated pictures to
/// each frame `each` changed. Off: never.
pub fn base_moved(rate: u32, each: u32) -> bool {
    cap_on() && BASE_FOR.load(Relaxed) != base_key(rate, each_now(each))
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
    probe(now, |c| c.frames += 1);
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
/// `arrival` is shown, the pictures `step` apart ([`schedule`]); its hold
/// kept for [`shift_budget`]. Off: none, larp shows it at once.
pub fn first_at(arrival: Instant, step: Duration) -> Option<Instant> {
    if !on() {
        return None;
    }
    let mut s = state();
    let at = schedule(arrival, s.last_rendered, step);
    if at > arrival {
        s.held += 1;
    }
    HOLD_US.store(
        u64::try_from(at.duration_since(arrival).as_micros()).unwrap_or(u64::MAX),
        Relaxed,
    );
    Some(at)
}

/// V22's hold of the last frame's first generated picture past its arrival
/// ([`first_at`]), in microseconds.
static HOLD_US: AtomicU64 = AtomicU64::new(0);

/// V27: what larp's pacer may move a frame's pictures by while the card
/// makes the first generated one, `most` larp's own (a step less a margin,
/// which keeps the title's own picture short of the next frame), with V22
/// holding that picture `hold` past the frame's arrival: `most` less `hold`.
pub fn budget(most: Duration, hold: Duration) -> Duration {
    most.saturating_sub(hold)
}

/// V27 with V22 on: [`budget`] with the last frame's hold. Otherwise
/// `most`, as larp has it.
pub fn shift_budget(most: Duration) -> Duration {
    if on() && cap_on() {
        budget(most, Duration::from_micros(HOLD_US.load(Relaxed)))
    } else {
        most
    }
}

/// V27's probe: what it counts in five seconds.
#[derive(Default)]
struct Counts {
    since: Option<Instant>,
    /// The title's frames (with frame generation on).
    frames: u64,
    /// Generated pictures made, presented, let go (a later picture was due
    /// first, or the title's next frame came); the title's own pictures
    /// presented, and of them shown late (at its next frame).
    made: u64,
    generated: u64,
    dropped_catch_up: u64,
    dropped_take_due: u64,
    rendered: u64,
    late: u64,
}

static COUNTS: Mutex<Counts> = Mutex::new(Counts {
    since: None,
    frames: 0,
    made: 0,
    generated: 0,
    dropped_catch_up: 0,
    dropped_take_due: 0,
    rendered: 0,
    late: 0,
});

/// The probe ([`probe_on`]): `count` into its counts, and every five
/// seconds its line.
fn probe(now: Instant, count: impl FnOnce(&mut Counts)) {
    if !probe_on() {
        return;
    }
    let mut guard = COUNTS.lock().unwrap_or_else(|e| e.into_inner());
    count(&mut guard);
    let since = *guard.since.get_or_insert(now);
    let seconds = now.saturating_duration_since(since).as_secs_f64();
    if seconds < LINE_EVERY.as_secs_f64() {
        return;
    }
    let snapshot = std::mem::replace(
        &mut *guard,
        Counts {
            since: Some(now),
            ..Counts::default()
        },
    );
    drop(guard);
    tracing::info!("{}", probe_line(&snapshot, seconds));
}

/// The probe's line for `c`, counted in `seconds`.
fn probe_line(c: &Counts, seconds: f64) -> String {
    let per = |n: u64| n as f64 / seconds.max(1e-3);
    let dropped = c.dropped_catch_up + c.dropped_take_due;
    format!(
        "frame generation probe (V27): the title's frames {:.1}/s, output {:.1}/s; generated pictures \
         {} made, {} presented, {} let go ({} catch_up, {} take_due); the title's own {} presented, \
         {} of them late; base cap {}",
        per(c.frames),
        per(c.generated + c.rendered),
        c.made,
        c.generated,
        dropped,
        c.dropped_catch_up,
        c.dropped_take_due,
        c.rendered,
        c.late,
        if cap_on() { "on" } else { "off" },
    )
}

/// `each` generated pictures made for a frame of the title: for the cap
/// ([`capped_each`]) and V27's probe.
pub fn made(each: u32) {
    let now = Instant::now();
    if each != 0 && cap_on() {
        let since = u64::try_from(now.saturating_duration_since(origin()).as_nanos())
            .unwrap_or(u64::MAX - 1);
        LAST_MADE.store(since + 1, Relaxed);
    }
    probe(now, |c| c.made += u64::from(each));
}

/// V27's probe: `n` generated pictures let go in `catch_up` (next title frame arrived).
pub fn dropped_catch_up(n: u64) {
    if n != 0 {
        probe(Instant::now(), |c| c.dropped_catch_up += n);
    }
}

/// V27's probe: `n` generated pictures let go in `take_due` (a later picture was already due).
pub fn dropped_take_due(n: u64) {
    if n != 0 {
        probe(Instant::now(), |c| c.dropped_take_due += n);
    }
}

/// V27's probe: the title's own picture shown late (its next frame came).
pub fn late() {
    probe(Instant::now(), |c| c.late += 1);
}

/// A picture of larp's frame generation was presented now (`rendered`: the
/// title's own). On: counted, and every five seconds the pacing line.
pub fn presented(rendered: bool) {
    let now = Instant::now();
    probe(now, |c| {
        if rendered {
            c.rendered += 1
        } else {
            c.generated += 1
        }
    });
    if !on() {
        return;
    }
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

/// V27: whether GPU-completion display spacing runs (V22, V27 cap, and
/// [`DISPLAY_PACED_SWITCH`] all on).
///
/// When active, the first generated picture is presented immediately behind its
/// generation list (no V22 hold, no anchor wait), and the title's own picture
/// (`Shown::Kept`) is timed by a closed-loop feedback offset driven by the
/// graphics-queue fence completions of generated and kept pictures ([`done`]).
pub fn display_paced() -> bool {
    on() && cap_on() && display_paced_on()
}

/// Feedback gain for [`feedback_step`].
pub const DISPLAY_PACED_GAIN: f64 = 0.3;

/// Margin kept ahead of the next title frame so `catch_up` does not have to
/// present `Shown::Kept` early.
pub const DISPLAY_PACED_HEADROOM: Duration = Duration::from_micros(1_500);

/// Display vblank grid sampled from `IDXGISwapChain::GetFrameStatistics` on a
/// monotonic QPC millisecond clock: an exact hardware vblank timestamp
/// (`anchor_ms`) and the display refresh period (`refresh_ms`, e.g. `8.333` at
/// 120 Hz).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VblankGrid {
    pub anchor_ms: f64,
    pub refresh_ms: f64,
}

/// First display vblank at or after `at_ms` on `grid` (strictly after if
/// `at_ms` is past the previous vblank). Returns `at_ms` unchanged if `grid`
/// is invalid.
pub fn next_vblank_ms(at_ms: f64, grid: VblankGrid) -> f64 {
    if !at_ms.is_finite()
        || !grid.anchor_ms.is_finite()
        || !grid.refresh_ms.is_finite()
        || grid.refresh_ms <= 0.0
    {
        return at_ms;
    }
    let k = ((at_ms - grid.anchor_ms) / grid.refresh_ms).ceil();
    grid.anchor_ms + k * grid.refresh_ms
}

/// Target display-vblank alignment for `Shown::Kept` given the generated
/// picture's GPU completion `gen_done_ms`, desired spacing `step_ms`, and
/// `grid`.
///
/// Returns `(v_gen_ms, target_refreshes, target_kept_done_ms)`:
/// - `v_gen_ms` is the first vblank that can display the generated picture;
/// - `target_refreshes = round(step_ms / refresh_ms).max(1)` (e.g. `2` at 120 Hz for 60 fps);
/// - `target_kept_done_ms = v_gen_ms + (target_refreshes - 0.5) * refresh_ms`,
///   centering `Kept`'s GPU completion in the middle of the target refresh window
///   so ±half a refresh of jitter stays on the target vblank.
pub fn vblank_target_ms(gen_done_ms: f64, step_ms: f64, grid: VblankGrid) -> (f64, f64, f64) {
    let v_gen = next_vblank_ms(gen_done_ms, grid);
    let target_refreshes = (step_ms / grid.refresh_ms).round().max(1.0);
    let target_kept_done = v_gen + (target_refreshes - 0.5) * grid.refresh_ms;
    (v_gen, target_refreshes, target_kept_done)
}

/// One closed-loop step of the GPU-completion spacing offset (`adj_ms`) from a
/// signed timing error `err_ms`: `adj' = adj - 0.3 * err_ms`, clamped to
/// `[-0.75 * step_ms, step_ms]`.
pub fn feedback_step_error(adj_ms: f64, err_ms: f64, step_ms: f64) -> f64 {
    if step_ms <= 0.0 || !err_ms.is_finite() || !adj_ms.is_finite() {
        return adj_ms;
    }
    (adj_ms - DISPLAY_PACED_GAIN * err_ms).clamp(-step_ms * 0.75, step_ms)
}

/// One closed-loop step of the GPU-completion spacing offset (`adj_ms`):
/// `e = gap_ms - step_ms`, `adj' = adj - 0.3 * e`, clamped to
/// `[-0.75 * step_ms, step_ms]`.
pub fn feedback_step(adj_ms: f64, gap_ms: f64, step_ms: f64) -> f64 {
    if !gap_ms.is_finite() || gap_ms < 0.0 {
        return adj_ms;
    }
    feedback_step_error(adj_ms, gap_ms - step_ms, step_ms)
}

/// Presentation time for `Shown::Kept` under [`display_paced`]:
/// `prev + step + adj_ms`, clamped to `[prev + step / 4, arrival + interval - 1.5 ms]`.
pub fn kept_time(
    prev: Instant,
    arrival: Instant,
    interval: Duration,
    step: Duration,
    adj_ms: f64,
) -> Instant {
    let base = prev + step;
    let raw = if !adj_ms.is_finite() {
        base
    } else if adj_ms >= 0.0 {
        base + Duration::from_secs_f64(adj_ms / 1000.0)
    } else {
        base.checked_sub(Duration::from_secs_f64(-adj_ms / 1000.0))
            .unwrap_or(prev)
    };
    let lo = prev + step / 4;
    let hi = arrival + interval.saturating_sub(DISPLAY_PACED_HEADROOM);
    if lo > hi { hi } else { raw.clamp(lo, hi) }
}

struct DisplayPacer {
    last_gen_done: Option<(Instant, Option<f64>)>,
    step_ms: f64,
    adj_ms: f64,
    gaps: Vec<f64>,
    display_gaps: Vec<f64>,
    target_hits: u64,
    refresh_ms: Option<f64>,
    since: Option<Instant>,
}

static DISPLAY_PACER: Mutex<DisplayPacer> = Mutex::new(DisplayPacer {
    last_gen_done: None,
    step_ms: 16.667,
    adj_ms: 0.0,
    gaps: Vec::new(),
    display_gaps: Vec::new(),
    target_hits: 0,
    refresh_ms: None,
    since: None,
});

/// Times for the pictures queued after the first generated picture is shown
/// immediately at `arrival` under [`display_paced`]: any remaining generated
/// pictures (`1..each`), then `Shown::Kept` paced by GPU completion feedback.
///
/// Always returns `each` entries matching `(1..each).chain([Kept])`. The caller
/// (`dlssfg.rs`) relies on `catch_up` at the start of the next frame's `present`
/// to drain any late `Shown::Kept` entry if the title stalls.
pub fn display_times(arrival: Instant, interval: Duration, each: u32) -> Vec<Instant> {
    let each = each.max(1);
    let step = interval / (each + 1);
    let adj_ms = {
        let mut d = DISPLAY_PACER.lock().unwrap_or_else(|e| e.into_inner());
        d.step_ms = step.as_secs_f64() * 1000.0;
        d.adj_ms
    };
    let mut out = Vec::with_capacity(each as usize);
    for k in 1..each {
        out.push(arrival + step * k);
    }
    let prev = arrival + step * (each - 1);
    out.push(kept_time(prev, arrival, interval, step, adj_ms));
    out
}

/// Pure pairing and filter step for [`done`]: records a generated picture's
/// completion, or pairs a `Kept` completion with the prior generated one and
/// updates `adj_ms` when `gap_ms <= 4 * step_ms`. Returns `Some(gap_ms)` when
/// an accepted sample was paired.
pub fn done_step(
    last_gen_done: &mut Option<Instant>,
    adj_ms: &mut f64,
    step_ms: f64,
    kept: bool,
    at: Instant,
) -> Option<f64> {
    if !kept {
        *last_gen_done = Some(at);
        return None;
    }
    let gen_at = last_gen_done.take()?;
    let gap_ms = at.saturating_duration_since(gen_at).as_secs_f64() * 1000.0;
    if step_ms > 0.0 && gap_ms <= step_ms * 4.0 {
        *adj_ms = feedback_step(*adj_ms, gap_ms, step_ms);
        Some(gap_ms)
    } else {
        None
    }
}

/// Pure pairing and vblank-aligned feedback step for [`done_vblank`].
///
/// When both completions carry QPC timestamps and a valid [`VblankGrid`] is
/// present, drives `adj_ms` toward the center of the target display refresh
/// window after the generated picture's display vblank ([`vblank_target_ms`])
/// and returns `(gpu_gap_ms, Some(display_gap_ms), hit_target_refresh)`.
/// Otherwise falls back cleanly to raw GPU-completion gap feedback
/// (`gap_ms - step_ms`).
pub fn done_vblank_step(
    last_gen_done: &mut Option<(Instant, Option<f64>)>,
    adj_ms: &mut f64,
    step_ms: f64,
    kept: bool,
    at: Instant,
    at_qpc_ms: Option<f64>,
    grid: Option<VblankGrid>,
) -> Option<(f64, Option<f64>, bool)> {
    if !kept {
        *last_gen_done = Some((at, at_qpc_ms));
        return None;
    }
    let (gen_at, gen_qpc_ms) = last_gen_done.take()?;
    let gpu_gap_ms = at.saturating_duration_since(gen_at).as_secs_f64() * 1000.0;
    if step_ms <= 0.0 || gpu_gap_ms > step_ms * 4.0 {
        return None;
    }
    if let (Some(g_ms), Some(k_ms), Some(gr)) = (gen_qpc_ms, at_qpc_ms, grid)
        && gr.refresh_ms.is_finite()
        && gr.refresh_ms > 0.0
    {
        let (v_gen, target_refreshes, target_kept_done) = vblank_target_ms(g_ms, step_ms, gr);
        let err_ms = k_ms - target_kept_done;
        *adj_ms = feedback_step_error(*adj_ms, err_ms, step_ms);
        // One flip displays at most one picture per vblank, so Kept lands no
        // earlier than one refresh after the generated picture's vblank.
        let v_kept = next_vblank_ms(k_ms, gr).max(v_gen + gr.refresh_ms);
        let display_gap_ms = v_kept - v_gen;
        let hit_target = (display_gap_ms / gr.refresh_ms).round() as i64 == target_refreshes as i64;
        return Some((gpu_gap_ms, Some(display_gap_ms), hit_target));
    }
    *adj_ms = feedback_step(*adj_ms, gpu_gap_ms, step_ms);
    Some((gpu_gap_ms, None, false))
}

/// Records the graphics-queue completion time `at` of a shown picture, plus
/// optional QPC millisecond timestamp and hardware [`VblankGrid`], and updates
/// the closed-loop display-spacing offset when [`display_paced`] is on.
pub fn done_vblank(kept: bool, at: Instant, at_qpc_ms: Option<f64>, grid: Option<VblankGrid>) {
    if !display_paced() {
        return;
    }
    let mut d = DISPLAY_PACER.lock().unwrap_or_else(|e| e.into_inner());
    let step_ms = d.step_ms;
    let mut last = d.last_gen_done;
    let mut adj = d.adj_ms;
    let paired = done_vblank_step(&mut last, &mut adj, step_ms, kept, at, at_qpc_ms, grid);
    d.last_gen_done = last;
    d.adj_ms = adj;
    if let Some(gr) = grid {
        d.refresh_ms = Some(gr.refresh_ms);
    }
    if !kept {
        return;
    }
    if let Some((gpu_gap_ms, disp_gap_ms, hit_target)) = paired {
        d.gaps.push(gpu_gap_ms);
        if let Some(dg) = disp_gap_ms {
            d.display_gaps.push(dg);
            if hit_target {
                d.target_hits += 1;
            }
        }
    }
    let since = *d.since.get_or_insert(at);
    if at.saturating_duration_since(since) < LINE_EVERY {
        return;
    }
    d.since = Some(at);
    let gaps = std::mem::take(&mut d.gaps);
    let display_gaps = std::mem::take(&mut d.display_gaps);
    let target_hits = std::mem::take(&mut d.target_hits);
    let (step_ms, adj_ms, refresh_ms) = (d.step_ms, d.adj_ms, d.refresh_ms);
    drop(d);
    if !gaps.is_empty() {
        let (mean, sd, min, max) = spread(&gaps);
        if !display_gaps.is_empty()
            && let Some(r_ms) = refresh_ms
        {
            let (dmean, dsd, _, _) = spread(&display_gaps);
            let hit_pct = 100.0 * (target_hits as f64) / (display_gaps.len() as f64);
            tracing::info!(
                "frame generation display-paced (V27): gen->kept GPU gap {mean:.1} ms \
                 (sd {sd:.1}, {min:.1}..{max:.1}, n={}); vblank display gap {dmean:.1} ms \
                 (sd {dsd:.1}, refresh {r_ms:.2} ms, target-refresh {hit_pct:.0}%); \
                 target {step_ms:.1} ms; adj {adj_ms:+.1} ms",
                gaps.len(),
            );
        } else {
            tracing::info!(
                "frame generation display-paced (V27): gen->kept GPU gap {mean:.1} ms \
                 (sd {sd:.1}, {min:.1}..{max:.1}, n={}); target {step_ms:.1} ms; adj {adj_ms:+.1} ms",
                gaps.len(),
            );
        }
    }
}

/// Records the graphics-queue completion time `at` of a shown picture
/// (`kept`: `true` for the title's own picture, `false` for a generated one)
/// without vblank phase information (fallback path).
pub fn done(kept: bool, at: Instant) {
    done_vblank(kept, at, None, None);
}

/// Whether V22 keeps frame generation on larp's own presenting side where
/// the Streamline backend was picked (`streamline`: `LARP_FG_BACKEND=streamline`,
/// the F10 menu's frame generation pacing, or `larp run`'s pick for MFG
/// Unlocker; `larp-gpu`'s `slfg::backend_streamline`). Only with V22 asked
/// for **explicitly** (`LARP_V22_FG_PACING=1`, or the Porto page's row set to
/// on): V22's pacer is the one that runs, Streamline is not started, and this
/// says so. With V22 on only by default, or off, larp's choice stands: the
/// default must not take Streamline (and MFG Unlocker) from whoever asked
/// for it.
pub fn keeps_own_pacer(streamline: bool) -> bool {
    let keeps = streamline && explicitly_on(std::env::var(SWITCH).ok().as_deref()) && on();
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

    /// V22 and V27's cap: on by default (class C, 2026-12-08), off only when
    /// asked. V27's display pacing went back to off on 2026-12-08.
    #[test]
    fn the_fg_switches_are_on_unless_turned_off() {
        for on in [None, Some(""), Some("1"), Some(" ON "), Some("true")] {
            assert!(default_on(on), "{on:?}");
        }
        for off in [
            Some("0"),
            Some(" 0 "),
            Some("off"),
            Some("OFF"),
            Some("false"),
        ] {
            assert!(!default_on(off), "{off:?}");
        }
        // The probe is not one of them: still off unless asked.
        assert!(!switched_on(None));
    }

    /// Only a named V22 takes the Streamline backend away; the default does not.
    #[test]
    fn only_an_explicit_v22_is_explicit() {
        assert!(!explicitly_on(None));
        assert!(!explicitly_on(Some("")));
        assert!(!explicitly_on(Some("  ")));
        assert!(!explicitly_on(Some("0")));
        assert!(!explicitly_on(Some("off")));
        assert!(explicitly_on(Some("1")));
        assert!(explicitly_on(Some("on")));
    }

    /// With no generated pictures counted (frame generation off), every cap
    /// is the same key, so `base_moved` never sets larp's clock again when
    /// the cap changes, and the key starts there.
    #[test]
    fn with_no_generated_pictures_the_cap_has_one_key() {
        assert_eq!(base_key(30, 0), UNCAPPED);
        assert_eq!(base_key(60, 0), UNCAPPED);
        assert_eq!(base_key(0, 0), UNCAPPED);
        assert_ne!(base_key(60, 1), UNCAPPED);
        assert_ne!(base_key(60, 1), base_key(120, 1));
        assert_ne!(base_key(0, 1), UNCAPPED);
        assert_eq!(each_now(0), 0);
        let d = Duration::from_millis(16);
        assert_eq!(base_cap(d, 60, 0), d);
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

    #[test]
    fn v27_the_probe_line_counts() {
        let c = Counts {
            since: None,
            frames: 175,
            made: 175,
            generated: 125,
            dropped_catch_up: 30,
            dropped_take_due: 20,
            rendered: 175,
            late: 3,
        };
        let line = probe_line(&c, 5.0);
        assert!(
            line.contains("the title's frames 35.0/s, output 60.0/s"),
            "{line}"
        );
        assert!(
            line.contains("175 made, 125 presented, 50 let go (30 catch_up, 20 take_due);"),
            "{line}"
        );
        assert!(line.contains("175 presented, 3 of them late"), "{line}");
    }

    #[test]
    fn v27_the_cap_holds_only_while_pictures_are_made() {
        let t0 = Instant::now();
        let sixtieth = Duration::from_secs(1) / 60;
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        // Never made (frame generation on in the settings, a menu from the
        // start): no cap, the full 60.
        assert!(!generating(None, t0));
        assert_eq!(
            base_cap(sixtieth, 60, capped_each(1, generating(None, t0))),
            sixtieth
        );
        // In play, a picture made 33 ms ago: capped at 30.
        let made = Some(at(0));
        assert_eq!(
            base_cap(sixtieth, 60, capped_each(1, generating(made, at(33)))),
            Duration::from_secs(2) / 60
        );
        // A camera cut: a few frames without one keep the cap (no flapping).
        assert!(generating(made, at(200)));
        assert!(generating(made, at(499)));
        // A menu or loading screen: half a second without one, back to 60.
        assert!(!generating(made, at(500)));
        assert_eq!(
            base_cap(sixtieth, 60, capped_each(1, generating(made, at(500)))),
            sixtieth
        );
        // Frame generation off in the settings: never capped.
        assert_eq!(capped_each(0, true), 0);
        // Back in play: the first picture made caps it again at once.
        assert!(generating(Some(at(900)), at(900)));
    }

    #[test]
    fn v27_the_base_is_capped_at_the_cap_over_the_pictures_per_frame() {
        let sixtieth = Duration::from_micros(16_667);
        // A 60 cap at 2x: the title at 30 (its 35 a second, 28.6 ms, made 33.3).
        let capped = base_cap(sixtieth, 60, 1);
        assert_eq!(capped, Duration::from_secs(2) / 60);
        assert!((1.0 / capped.as_secs_f64() - 30.0).abs() < 1e-6);
        assert!(capped > Duration::from_micros(28_571));
        // 120 at 2x: 60; 240 at 2x (clock at 240): 120; 60 at 4x: 15.
        assert_eq!(
            base_cap(Duration::from_secs(1) / 120, 120, 1),
            Duration::from_secs(2) / 120
        );
        assert_eq!(
            base_cap(Duration::from_secs(1) / 240, 240, 1),
            Duration::from_secs(2) / 240
        );
        assert_eq!(base_cap(sixtieth, 60, 3), Duration::from_secs(4) / 60);
        // No cap set, or no generation: the clock as it was.
        assert_eq!(base_cap(sixtieth, 0, 1), sixtieth);
        assert_eq!(base_cap(sixtieth, 60, 0), sixtieth);
        // A clock already slower (a 30 Hz sequence the title asks for) stays.
        let thirtieth = Duration::from_micros(33_334);
        assert_eq!(
            base_cap(Duration::from_millis(50), 60, 1),
            Duration::from_millis(50)
        );
        assert_eq!(base_cap(thirtieth, 60, 1), thirtieth);
        // At the cap, a generated picture's slot is the 60 cap's whole 16.7 ms.
        assert_eq!(base_cap(sixtieth, 60, 1) / 2, Duration::from_secs(1) / 60);
    }

    /// Made, presented and let-go generated pictures of `frames` frames of
    /// the title `base` apart at 2x, shown by a pacer whose presents a
    /// limiter (RTSS) keeps `gap` apart at least; as larp's pacer
    /// (`take_due`, `catch_up`) and V22's [`schedule`].
    fn simulate(base: Duration, gap: Duration, frames: u32) -> (u32, u32, u32) {
        let t0 = Instant::now();
        let step = base / 2;
        let (mut made, mut presented, mut dropped) = (0, 0, 0);
        let mut waiting: VecDeque<(Instant, bool)> = VecDeque::new();
        let mut gate = t0;
        let mut last_rendered: Option<Instant> = None;
        let show = |generated: bool,
                    at: Instant,
                    gate: &mut Instant,
                    presented: &mut u32,
                    last: &mut Option<Instant>| {
            let t = at.max(*gate);
            *gate = t + gap;
            if generated {
                *presented += 1;
            } else {
                *last = Some(t);
            }
        };
        for k in 0..frames {
            let arrival = t0 + base * k;
            // The pacer up to the arrival: a generated picture whose next is
            // due when it could be shown is let go (`take_due`).
            while let Some(&(at, generated)) = waiting.front() {
                let t = at.max(gate);
                if t >= arrival {
                    break;
                }
                waiting.pop_front();
                if generated && waiting.front().is_some_and(|&(next, _)| next <= t) {
                    dropped += 1;
                    continue;
                }
                show(generated, t, &mut gate, &mut presented, &mut last_rendered);
            }
            // The title's next frame: what waits is let go, the title's own
            // shown at once (larp's `catch_up`).
            for (_, generated) in std::mem::take(&mut waiting) {
                if generated {
                    dropped += 1;
                } else {
                    show(
                        false,
                        arrival,
                        &mut gate,
                        &mut presented,
                        &mut last_rendered,
                    );
                }
            }
            let first = schedule(arrival, last_rendered, step);
            waiting.push_back((first, true));
            waiting.push_back((first + step, false));
            made += 1;
        }
        (made, presented, dropped)
    }

    #[test]
    fn v27_every_picture_is_due_before_the_next_frame() {
        // larp's budget at 2x and 4x (`anchor_wait_cap`: a step less 1 ms),
        // V22's hold up to a quarter step: the title's own picture before
        // the next frame, whatever the hold and the move.
        for each in [1u32, 3] {
            let interval = base_cap(Duration::from_secs(1) / 60, 60, each);
            let step = interval / (each + 1);
            let most = step - Duration::from_millis(1).min(step / 4);
            for hold_us in [0u64, 1_000, 2_000, 4_166] {
                let hold = Duration::from_micros(hold_us).min(step / 4);
                let own = hold + budget(most, hold) + step * each;
                assert!(
                    own < interval,
                    "{each}x hold {hold:?}: {own:?} of {interval:?}"
                );
                // V22 without V27: the hold on top could reach past it.
                if hold_us == 4_166 {
                    assert!(hold + most + step * each > interval);
                }
            }
        }
        assert_eq!(
            budget(Duration::from_millis(3), Duration::from_millis(4)),
            Duration::ZERO
        );
    }

    #[test]
    fn v27_bookkeeping_made_presented_dropped() {
        let sixty = Duration::from_secs(1) / 60;
        // The bug: the title at 35 into a 60 output: generated pictures let go.
        let (made, presented, dropped) = simulate(Duration::from_secs(1) / 35, sixty, 350);
        assert_eq!(made, 350);
        assert!(dropped > made / 10, "{dropped} of {made} let go");
        assert!(presented + dropped <= made);
        // Capped at 60 / 2 = 30: every one presented (the last may still wait).
        let base = base_cap(sixty, 60, 1);
        let (made, presented, dropped) = simulate(base, sixty, 300);
        assert_eq!((made, dropped), (300, 0));
        assert!(presented >= made - 1, "{presented} of {made} presented");
    }

    #[test]
    fn v27_display_paced_feedback_widens_paired_presents_and_converges() {
        let step_ms = 16.667;
        // Paired presents on 120 Hz: gen->kept gap is 8.3 ms (too short -> e = -8.367 ms).
        // Feedback must push Kept later (positive adj).
        let adj1 = feedback_step(0.0, 8.3, step_ms);
        assert!(adj1 > 2.4 && adj1 < 2.6, "expected ~+2.51 ms, got {adj1}");

        // Too-wide gap (25 ms -> e = +8.333 ms): feedback pulls Kept earlier (negative adj).
        let adj_neg = feedback_step(0.0, 25.0, step_ms);
        assert!(
            adj_neg < -2.4 && adj_neg > -2.6,
            "expected ~-2.50 ms, got {adj_neg}"
        );

        // Closed-loop convergence against a fixed 8.3 ms GPU queue skew.
        let mut adj = 0.0;
        let skew = -8.367; // GPU finishes Kept 8.367 ms too early when adj = 0.
        for _ in 0..30 {
            let gap = (step_ms + skew + adj).max(0.0);
            adj = feedback_step(adj, gap, step_ms);
        }
        assert!(
            (adj - 8.367).abs() < 0.05,
            "expected convergence to +8.367 ms, got {adj}"
        );
    }

    #[test]
    fn v27_display_paced_kept_time_respects_lower_and_upper_clamps() {
        let t0 = Instant::now();
        let interval = Duration::from_micros(33_334);
        let step = interval / 2; // 16.667 ms
        let lo = t0 + step / 4;
        let hi = t0 + interval - DISPLAY_PACED_HEADROOM;

        // Huge negative offset clamps at first + step/4.
        assert_eq!(kept_time(t0, t0, interval, step, -50.0), lo);
        // Huge positive offset clamps at arrival + interval - 1.5 ms (never past next frame).
        assert_eq!(kept_time(t0, t0, interval, step, 50.0), hi);
        // Moderate positive offset (+4 ms) lands cleanly inside bounds.
        let mid = kept_time(t0, t0, interval, step, 4.0);
        assert!(mid > t0 + step && mid < hi);
    }

    #[test]
    fn v27_display_times_count_and_non_decreasing() {
        let t0 = Instant::now();
        for interval in [Duration::from_micros(33_334), Duration::from_millis(5)] {
            for each in [1u32, 2, 3] {
                let times = display_times(t0, interval, each);
                assert_eq!(
                    times.len(),
                    each as usize,
                    "expected {each} times for interval {interval:?}"
                );
                for pair in times.windows(2) {
                    assert!(
                        pair[0] <= pair[1],
                        "times must be non-decreasing for each={each}, interval={interval:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn v27_done_step_pairing_and_outlier_filter() {
        let t0 = Instant::now();
        let step_ms = 16.667;
        let mut last = None;
        let mut adj = 0.0;

        // Kept with no prior generated sample is ignored; adj stays unchanged.
        assert_eq!(done_step(&mut last, &mut adj, step_ms, true, t0), None);
        assert_eq!(adj, 0.0);

        // Generated then Kept within 4 * step_ms updates adj and consumes last_gen_done.
        assert_eq!(done_step(&mut last, &mut adj, step_ms, false, t0), None);
        let gap = done_step(
            &mut last,
            &mut adj,
            step_ms,
            true,
            t0 + Duration::from_micros(8_300),
        );
        assert!(gap.is_some());
        assert!(adj > 2.4 && adj < 2.6, "expected ~+2.51 ms, got {adj}");
        assert!(last.is_none());

        // Gap over 4 * step_ms (> 66.7 ms) is rejected; adj stays unchanged.
        let before = adj;
        assert_eq!(done_step(&mut last, &mut adj, step_ms, false, t0), None);
        assert_eq!(
            done_step(
                &mut last,
                &mut adj,
                step_ms,
                true,
                t0 + Duration::from_millis(100),
            ),
            None
        );
        assert_eq!(adj, before);
        assert!(last.is_none());
    }

    #[test]
    fn v27_vblank_quantization_and_target_center_at_120hz() {
        let grid = VblankGrid {
            anchor_ms: 0.0,
            refresh_ms: 8.333_333,
        };
        // Completed 0.5 ms after vblank 0 -> displays at vblank 1 (8.333 ms).
        assert!((next_vblank_ms(0.5, grid) - 8.333_333).abs() < 1e-3);
        // Completed 0.2 ms before vblank 3 (25.0 ms) -> displays at vblank 3 (25.0 ms).
        assert!((next_vblank_ms(24.8, grid) - 25.0).abs() < 1e-3);
        // Completed 0.2 ms after vblank 3 (25.2 ms) -> displays at vblank 4 (33.333 ms).
        assert!((next_vblank_ms(25.2, grid) - 33.333_333).abs() < 1e-3);

        // At 120 Hz with 60 fps target (step 16.667 ms -> 2 refreshes):
        // gen_done at 25.2 ms displays at v_gen = 33.333 ms;
        // target Kept completion is centered at v_gen + 1.5 * 8.333 = 45.833 ms.
        let (v_gen, refreshes, target_done) = vblank_target_ms(25.2, 16.667, grid);
        assert!((v_gen - 33.333_333).abs() < 1e-3);
        assert_eq!(refreshes, 2.0);
        assert!((target_done - 45.833_333).abs() < 1e-2);
    }

    #[test]
    fn v27_done_vblank_step_pushes_boundary_pair_to_two_refreshes_and_falls_back() {
        let grid = VblankGrid {
            anchor_ms: 0.0,
            refresh_ms: 8.333_333,
        };
        let step_ms = 16.667;
        let t0 = Instant::now();
        let mut last = None;
        let mut adj = 0.0;

        // Reproduce Part 1's boundary bug: gen_done at 25.5 ms (v_gen = 33.33 ms),
        // kept_done at 40.5 ms (v_kept = 41.67 ms -> 1-refresh 8.33 ms display gap,
        // even though raw GPU gap is 15.0 ms!).
        // Vblank feedback must push adj positive toward target_done = 45.83 ms.
        assert!(
            done_vblank_step(
                &mut last,
                &mut adj,
                step_ms,
                false,
                t0,
                Some(25.5),
                Some(grid)
            )
            .is_none()
        );
        let (gpu_gap, disp_gap, hit) = done_vblank_step(
            &mut last,
            &mut adj,
            step_ms,
            true,
            t0 + Duration::from_millis(15),
            Some(40.5),
            Some(grid),
        )
        .expect("paired");
        assert!((gpu_gap - 15.0).abs() < 0.1);
        assert!((disp_gap.unwrap() - 8.333_333).abs() < 1e-2);
        assert!(!hit, "1 refresh is not the 2-refresh target");
        // err = 40.5 - 45.833 = -5.333 -> adj moves +1.60 ms (much stronger than raw +0.5 ms!).
        assert!(adj > 1.5 && adj < 1.7, "expected ~+1.60 ms, got {adj}");

        // Closed-loop convergence: starting from the same 1-refresh boundary skew,
        // adj settles so Kept lands centered at 45.83 ms -> 2 refreshes (16.67 ms) on screen.
        let mut hit_final = false;
        let mut final_disp = 0.0;
        for _ in 0..25 {
            let gen_ms = 25.5;
            let kept_ms = 40.5 + adj;
            let dt = Duration::from_secs_f64((kept_ms - gen_ms).max(0.0) / 1000.0);
            done_vblank_step(
                &mut last,
                &mut adj,
                step_ms,
                false,
                t0,
                Some(gen_ms),
                Some(grid),
            );
            if let Some((_, Some(dg), h)) = done_vblank_step(
                &mut last,
                &mut adj,
                step_ms,
                true,
                t0 + dt,
                Some(kept_ms),
                Some(grid),
            ) {
                final_disp = dg;
                hit_final = h;
            }
        }
        assert!(hit_final, "must converge onto 2-refresh target");
        assert!((final_disp - 16.667).abs() < 0.05, "got {final_disp}");

        // Graceful fallback when GetFrameStatistics grid is None.
        let mut adj_fb = 0.0;
        done_vblank_step(&mut last, &mut adj_fb, step_ms, false, t0, Some(25.5), None);
        let (_, disp_none, hit_none) = done_vblank_step(
            &mut last,
            &mut adj_fb,
            step_ms,
            true,
            t0 + Duration::from_micros(8_300),
            Some(33.8),
            None,
        )
        .expect("fallback paired");
        assert!(disp_none.is_none());
        assert!(!hit_none);
        assert!(
            adj_fb > 2.4 && adj_fb < 2.6,
            "fallback matches feedback_step: {adj_fb}"
        );

        // Same-vblank completion: if Kept finishes before v_gen, one flip shows
        // at most one picture per vblank, so display_gap_ms floors at 1 refresh.
        let mut adj_same = 0.0;
        done_vblank_step(
            &mut last,
            &mut adj_same,
            step_ms,
            false,
            t0,
            Some(25.5),
            Some(grid),
        );
        let (_, disp_same, hit_same) = done_vblank_step(
            &mut last,
            &mut adj_same,
            step_ms,
            true,
            t0 + Duration::from_millis(2),
            Some(27.5),
            Some(grid),
        )
        .expect("same-vblank paired");
        assert!(!hit_same);
        assert!(
            (disp_same.unwrap() - grid.refresh_ms).abs() < 1e-2,
            "expected 1-refresh floor, got {disp_same:?}"
        );
    }
}
