//! E28 (T1 of ADR 0055; moesuito-dev/porto#713): measures how much of each top
//! render phase's CPU runs inside the 16 `list-wrapper` functions (entry to
//! return), and splits that time into what a takeover still pays vs what it
//! removes.
//!
//! Two off-by-default switches:
//! - [`PHASE_TAG_SWITCH`] (`LARP_E28_PHASE_TAG=1`): tag-only mode of larp's
//!   render-phase hook (`apps/larp/src/hooks.rs`). Puts the innermost active
//!   phase name on the recording thread with no CPU or card timing, so later
//!   takeovers can filter by phase without `LARP_M25_SPANS` (ADR 0055,
//!   decision 5).
//! - [`SWITCH`] (`LARP_E28_PROBE=1`): sampled (1 in [`SAMPLE_STRIDE`]) entry-to-
//!   return timers on the 16 `list-wrapper` entries via E25's existing entry
//!   hooks (`crates/larp-hle/src/e25_hook.rs`, Rule 10 — never a second patch)
//!   and `callhook::after_stub`, plus larp entry-point timers (`list.rs`)
//!   splitting in-wrapper time into:
//!   - **still paid**: larp's emulated barrier calls inside the wrapper + title
//!     code inside the wrapper (`total - barrier - state - list_call - other`);
//!   - **removable**: larp's emulated state/root/table-set calls inside the
//!     wrapper + larp's command-list draw/dispatch/mesh/`ExecuteIndirect` call
//!     (including its bind, layout/buffer lookups, and descriptor-table fill) +
//!     larp's other emulated calls (`copy_*`, `clear_*`, `resolve*`, `*_query`)
//!     inside the wrapper;
//!   and splitting outside-wrapper time into (a) larp's other emulated list
//!   calls (`copies`, `barriers`, `clears`, `resolves`, `queries`) and (b) the
//!   unattributed remainder (computed against `LARP_M25_SPANS` in the study).

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::e25::WRAPPERS;

/// Switch for E28's sampled wrapper and list-entry timers (off by default).
pub const SWITCH: &str = "LARP_E28_PROBE";

/// Switch for the tag-only render-phase mode (off by default; ADR 0055 #5,
/// prefixed per AGENTS.md rule 8).
pub const PHASE_TAG_SWITCH: &str = "LARP_E28_PHASE_TAG";

/// Sampling stride for `callhook::after_stub` entry-to-return timing (1 in N)
/// and per-thread counter batching flush cadence.
pub const SAMPLE_STRIDE: u64 = 64;

/// Reporting window length in seconds (closed on Present in `host.rs`).
pub const WINDOW_SECS: u64 = 30;

fn switch_is_on(value: Option<&OsStr>) -> bool {
    value.and_then(|v| v.to_str()).map(str::trim) == Some("1")
}

/// Whether `LARP_E28_PHASE_TAG=1` is set (tag-only phase mode).
#[inline]
pub fn phase_tag_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| switch_is_on(std::env::var_os(PHASE_TAG_SWITCH).as_deref()))
}

/// Announces once at startup whether `LARP_E28_PHASE_TAG` is on or off.
pub fn announce_phase_tag() -> bool {
    static SAID: AtomicBool = AtomicBool::new(false);
    let enabled = phase_tag_on();
    if !SAID.swap(true, Ordering::Relaxed) {
        if enabled {
            tracing::info!(
                "E28 phase tag: on ({PHASE_TAG_SWITCH}=1); tag-only render-phase tracking (no M25 CPU/card timing)"
            );
        } else {
            tracing::info!(
                "E28 phase tag: off ({PHASE_TAG_SWITCH} is not 1; nothing installed by it)"
            );
        }
    }
    enabled
}

/// Whether `LARP_E28_PROBE=1` is set.
#[inline]
pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| switch_is_on(std::env::var_os(SWITCH).as_deref()))
}

/// Announces once at startup whether `LARP_E28_PROBE` is on or off.
pub fn announce() -> bool {
    static SAID: AtomicBool = AtomicBool::new(false);
    let enabled = on();
    if !SAID.swap(true, Ordering::Relaxed) {
        if enabled {
            tracing::info!(
                stride = SAMPLE_STRIDE,
                window_secs = WINDOW_SECS,
                "E28 probe: on ({SWITCH}=1); timing 1 in {SAMPLE_STRIDE} wrapper calls entry-to-return + larp list buckets"
            );
        } else {
            tracing::info!("E28 probe: off ({SWITCH} is not 1; nothing installed or allocated)");
        }
    }
    enabled
}

/// Whether the render-phase hook should tag the calling thread
/// (`LARP_E28_PHASE_TAG=1` or `LARP_E28_PROBE=1`).
#[inline]
pub fn phase_tracking_active() -> bool {
    phase_tag_on() || on()
}

/// Active timed wrapper frame pushed on entry and popped by `callhook::after_stub`.
struct TimedFrame {
    orig_ret: u64,
    wrapper: usize,
    phase: Option<&'static str>,
    started: Instant,
    barrier_ns: u64,
    state_ns: u64,
    list_call_ns: u64,
    other_ns: u64,
}

/// Per-thread accumulator for hot-path wrapper entry counts and outside-wrapper
/// list calls, flushed into [`STATE`] only once every [`SAMPLE_STRIDE`] calls
/// so wrapper entry never contends on a global mutex outside the timer.
#[derive(Default)]
struct ThreadLocalBuf {
    wrapper_calls: BTreeMap<Option<&'static str>, [u64; 16]>,
    outside_other_list: BTreeMap<Option<&'static str>, (u64, u64)>,
    outside_pending: u64,
}

impl ThreadLocalBuf {
    fn flush_into(&mut self, state: &mut WindowState) {
        if !self.wrapper_calls.is_empty() {
            for (phase, counts) in std::mem::take(&mut self.wrapper_calls) {
                let p = state.phases.entry(phase).or_default();
                for (dst, src) in p.wrapper_calls.iter_mut().zip(counts) {
                    *dst += src;
                }
            }
        }
        if !self.outside_other_list.is_empty() {
            for (phase, (ns, calls)) in std::mem::take(&mut self.outside_other_list) {
                let p = state.phases.entry(phase).or_default();
                p.outside_other_list_ns = p.outside_other_list_ns.saturating_add(ns);
                p.outside_other_list_calls += calls;
            }
        }
        self.outside_pending = 0;
    }
}

thread_local! {
    /// Innermost render phase name on this thread (set by `hooks.rs::phase_invoke`).
    static CURRENT_PHASE: Cell<Option<&'static str>> = const { Cell::new(None) };
    /// Thread-local sample counter so 1-in-N sampling requires zero shared atomics.
    static SAMPLE_SEQ: Cell<u64> = const { Cell::new(0) };
    /// Stack of open timed wrapper frames on this thread.
    static TIMED_STACK: RefCell<Vec<TimedFrame>> = const { RefCell::new(Vec::new()) };
    /// Prevents double-counting when one guarded `list.rs` function calls another.
    static IN_BUCKET: Cell<bool> = const { Cell::new(false) };
    /// Per-thread batched counters flushed on the sampled path (1 in 64).
    static TLS_BUF: RefCell<ThreadLocalBuf> = const { RefCell::new(ThreadLocalBuf {
        wrapper_calls: BTreeMap::new(),
        outside_other_list: BTreeMap::new(),
        outside_pending: 0,
    }) };
}

/// Returns the innermost render phase name currently active on this thread.
#[inline]
pub fn current_phase() -> Option<&'static str> {
    CURRENT_PHASE.with(Cell::get)
}

/// Sets the active render phase tag on this thread, returning the previous tag
/// so nested phase calls restore cleanly (innermost phase wins).
#[inline]
pub fn phase_tag_enter(name: Option<&'static str>) -> Option<&'static str> {
    if !phase_tracking_active() {
        return None;
    }
    CURRENT_PHASE.with(|c| c.replace(name))
}

/// Restores the previous render phase tag on this thread.
#[inline]
pub fn phase_tag_leave(prev: Option<&'static str>) {
    if !phase_tracking_active() {
        return;
    }
    CURRENT_PHASE.with(|c| c.set(prev));
}

/// Named timer buckets for larp's command-list entry points (`list.rs`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bucket {
    /// Emulated barrier calls (`barrier`, `barrier_groups`, `sync_wait`).
    /// Inside a wrapper: **still paid**; outside: **outside other list (4a)**.
    Barrier,
    /// Emulated state/root/table/pipeline/upload set calls.
    /// Inside a wrapper: **removable**; outside: not timed.
    StateSet,
    /// Emulated draw/dispatch/mesh/`ExecuteIndirect` recording calls (bind,
    /// signature/buffer lookups, and descriptor-table fill included).
    /// Inside a wrapper: **removable**.
    ListCall,
    /// Other emulated list calls (`copy_*`, `clear_*`, `resolve*`, `*_query`).
    /// Inside a wrapper: **removable** (`other=`); outside: **outside other list (4a)**.
    OtherList,
}

/// RAII guard for one `list.rs` entry point. Inert (`None`) when `LARP_E28_PROBE`
/// is off, nested inside another bucket, or when timing is not needed.
pub(crate) struct ListGuard(Option<(Bucket, Instant, bool)>);

impl Drop for ListGuard {
    fn drop(&mut self) {
        let Some((bucket, started, in_timed_wrapper)) = self.0.take() else {
            return;
        };
        let ns = started.elapsed().as_nanos() as u64;
        IN_BUCKET.with(|c| c.set(false));

        if in_timed_wrapper {
            TIMED_STACK.with(|stack| {
                if let Some(frame) = stack.borrow_mut().last_mut() {
                    match bucket {
                        Bucket::Barrier => {
                            frame.barrier_ns = frame.barrier_ns.saturating_add(ns);
                        }
                        Bucket::StateSet => {
                            frame.state_ns = frame.state_ns.saturating_add(ns);
                        }
                        Bucket::ListCall => {
                            frame.list_call_ns = frame.list_call_ns.saturating_add(ns);
                        }
                        Bucket::OtherList => {
                            frame.other_ns = frame.other_ns.saturating_add(ns);
                        }
                    }
                }
            });
        } else if matches!(bucket, Bucket::Barrier | Bucket::OtherList) {
            let phase = current_phase();
            let should_flush = TLS_BUF.with(|buf| {
                let mut b = buf.borrow_mut();
                let entry = b.outside_other_list.entry(phase).or_insert((0, 0));
                entry.0 = entry.0.saturating_add(ns);
                entry.1 += 1;
                b.outside_pending += 1;
                b.outside_pending >= SAMPLE_STRIDE
            });
            if should_flush {
                with_state(|s| TLS_BUF.with(|buf| buf.borrow_mut().flush_into(s)));
            }
        }
    }
}

/// Starts a bucket timer for a `list.rs` entry point when `LARP_E28_PROBE=1`.
#[inline]
pub(crate) fn list_call_guard(bucket: Bucket) -> ListGuard {
    if !on() {
        return ListGuard(None);
    }
    if IN_BUCKET.with(Cell::get) {
        return ListGuard(None);
    }
    let in_timed = TIMED_STACK.with(|s| !s.borrow().is_empty());
    let should_time = match bucket {
        Bucket::StateSet | Bucket::ListCall => in_timed,
        Bucket::Barrier | Bucket::OtherList => in_timed || current_phase().is_some(),
    };
    if !should_time {
        return ListGuard(None);
    }
    IN_BUCKET.with(|c| c.set(true));
    ListGuard(Some((bucket, Instant::now(), in_timed)))
}

/// Called from `e25_hook`'s wrapper entry thunk when `LARP_E28_PROBE=1`.
///
/// Counts every wrapper entry per `(phase, wrapper)` in a thread-local buffer
/// (zero global lock on entry) and, on 1 in [`SAMPLE_STRIDE`] calls (when no
/// timed wrapper is already open on this thread), redirects `orig_ret` through
/// `after_stub` so [`on_wrapper_return`] measures the full entry-to-return
/// wall-clock duration and flushes the thread-local counts into [`STATE`].
///
/// Returns `Some(after_stub)` when the caller should replace `regs.ret`, or
/// `None` to leave `regs.ret` untouched.
#[inline]
pub fn on_wrapper_enter(wrapper: usize, orig_ret: u64, after_stub: usize) -> Option<u64> {
    if !on() || wrapper >= WRAPPERS.len() {
        return None;
    }
    let phase = current_phase();
    TLS_BUF.with(|buf| {
        let mut b = buf.borrow_mut();
        let counts = b.wrapper_calls.entry(phase).or_insert([0; 16]);
        counts[wrapper] += 1;
    });

    if after_stub == 0 {
        return None;
    }
    let seq = SAMPLE_SEQ.with(|c| {
        let next = c.get().wrapping_add(1);
        c.set(next);
        next
    });
    if seq % SAMPLE_STRIDE != 0 {
        return None;
    }
    let already_open = TIMED_STACK.with(|s| !s.borrow().is_empty());
    if already_open {
        return None;
    }
    TIMED_STACK.with(|s| {
        s.borrow_mut().push(TimedFrame {
            orig_ret,
            wrapper,
            phase,
            started: Instant::now(),
            barrier_ns: 0,
            state_ns: 0,
            list_call_ns: 0,
            other_ns: 0,
        });
    });
    Some(after_stub as u64)
}

/// Called from `callhook::after_stub` when a sampled wrapper returns.
///
/// Pops the [`TimedFrame`], records its total and split durations (and flushes
/// this thread's batched counts) into the current window, and returns the
/// original return address to resume to.
#[inline]
pub fn on_wrapper_return() -> u64 {
    // Invariant: `on_wrapper_enter` pushes onto this thread's `TIMED_STACK`
    // immediately before redirecting `regs.ret` to `after_stub` on the same thread.
    let frame = TIMED_STACK
        .with(|s| s.borrow_mut().pop())
        .expect("E28 timed frame missing");
    let total_ns = frame.started.elapsed().as_nanos() as u64;
    let larp_ns = frame
        .barrier_ns
        .saturating_add(frame.state_ns)
        .saturating_add(frame.list_call_ns)
        .saturating_add(frame.other_ns);
    let title_ns = total_ns.saturating_sub(larp_ns);

    with_state(|s| {
        TLS_BUF.with(|buf| buf.borrow_mut().flush_into(s));
        let p = s.phases.entry(frame.phase).or_default();
        p.sampled += 1;
        p.sampled_total_ns = p.sampled_total_ns.saturating_add(total_ns);
        p.sampled_barrier_ns = p.sampled_barrier_ns.saturating_add(frame.barrier_ns);
        p.sampled_title_ns = p.sampled_title_ns.saturating_add(title_ns);
        p.sampled_state_ns = p.sampled_state_ns.saturating_add(frame.state_ns);
        p.sampled_list_call_ns = p.sampled_list_call_ns.saturating_add(frame.list_call_ns);
        p.sampled_other_ns = p.sampled_other_ns.saturating_add(frame.other_ns);
        p.wrapper_sampled[frame.wrapper] += 1;
        p.wrapper_sampled_ns[frame.wrapper] =
            p.wrapper_sampled_ns[frame.wrapper].saturating_add(total_ns);
    });
    frame.orig_ret
}

static WINDOW_INDEX: AtomicU64 = AtomicU64::new(0);

#[derive(Default)]
struct PhaseStats {
    wrapper_calls: [u64; 16],
    wrapper_sampled: [u64; 16],
    wrapper_sampled_ns: [u64; 16],
    sampled: u64,
    sampled_total_ns: u64,
    sampled_barrier_ns: u64,
    sampled_title_ns: u64,
    sampled_state_ns: u64,
    sampled_list_call_ns: u64,
    sampled_other_ns: u64,
    outside_other_list_ns: u64,
    outside_other_list_calls: u64,
}

impl PhaseStats {
    fn total_calls(&self) -> u64 {
        self.wrapper_calls.iter().sum()
    }

    /// Scales a sampled nanosecond total to the full call count in this phase.
    fn scaled_ns(&self, sampled_ns: u64) -> f64 {
        if self.sampled == 0 {
            return 0.0;
        }
        (sampled_ns as f64) * (self.total_calls() as f64 / self.sampled as f64)
    }
}

#[derive(Default)]
struct WindowState {
    started: Option<Instant>,
    frames: u64,
    phases: BTreeMap<Option<&'static str>, PhaseStats>,
}

static STATE: Mutex<Option<WindowState>> = Mutex::new(None);

fn with_state<R>(f: impl FnOnce(&mut WindowState) -> R) -> R {
    let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let state = guard.get_or_insert_with(WindowState::default);
    f(state)
}

/// Called once per presented frame (`host.rs::presented`); closes and logs one
/// consistent window snapshot every [`WINDOW_SECS`] seconds.
pub(crate) fn end_frame() {
    crate::e29::end_frame(); // porto: E29 (LARP_E29_CENSUS, off), moesuito-dev/porto#717.
    if !on() {
        return;
    }
    let now = Instant::now();
    let dur = Duration::from_secs(WINDOW_SECS);
    let closed = with_state(|s| {
        let started = *s.started.get_or_insert(now);
        s.frames += 1;
        if now.duration_since(started) < dur {
            return None;
        }
        let elapsed = now.duration_since(started);
        let mut taken = std::mem::take(s);
        s.started = Some(now);
        taken.started = Some(started);
        Some((elapsed, taken))
    });
    let Some((elapsed, w)) = closed else {
        return;
    };
    let win = WINDOW_INDEX.fetch_add(1, Ordering::Relaxed) + 1;
    let frames_f = w.frames.max(1) as f64;

    let mut rows: Vec<(Option<&'static str>, PhaseStats)> = w.phases.into_iter().collect();
    rows.sort_by(|a, b| {
        let a_ms = a.1.scaled_ns(a.1.sampled_total_ns);
        let b_ms = b.1.scaled_ns(b.1.sampled_total_ns);
        b_ms.total_cmp(&a_ms)
    });

    let mut sum_calls: u64 = 0;
    let mut sum_sampled: u64 = 0;
    let mut sum_in_wrapper_ms: f64 = 0.0;
    let mut sum_still_paid_ms: f64 = 0.0;
    let mut sum_removable_ms: f64 = 0.0;
    let mut sum_outside_ms: f64 = 0.0;

    for (phase, p) in &rows {
        let calls = p.total_calls();
        let in_wrapper_ms = p.scaled_ns(p.sampled_total_ns) / 1_000_000.0 / frames_f;
        let barrier_ms = p.scaled_ns(p.sampled_barrier_ns) / 1_000_000.0 / frames_f;
        let title_ms = p.scaled_ns(p.sampled_title_ns) / 1_000_000.0 / frames_f;
        let still_paid_ms = barrier_ms + title_ms;
        let state_ms = p.scaled_ns(p.sampled_state_ns) / 1_000_000.0 / frames_f;
        let list_call_ms = p.scaled_ns(p.sampled_list_call_ns) / 1_000_000.0 / frames_f;
        let other_ms = p.scaled_ns(p.sampled_other_ns) / 1_000_000.0 / frames_f;
        let removable_ms = state_ms + list_call_ms + other_ms;
        let outside_ms = (p.outside_other_list_ns as f64 / 1_000_000.0) / frames_f;
        let us_per_call = if p.sampled > 0 {
            (p.sampled_total_ns as f64 / 1_000.0) / p.sampled as f64
        } else {
            0.0
        };

        sum_calls += calls;
        sum_sampled += p.sampled;
        sum_in_wrapper_ms += in_wrapper_ms;
        sum_still_paid_ms += still_paid_ms;
        sum_removable_ms += removable_ms;
        sum_outside_ms += outside_ms;

        let phase_name = phase.unwrap_or("(unphased)");
        let mut kinds: Vec<String> = Vec::new();
        for (i, (wname, _)) in WRAPPERS.iter().enumerate() {
            if p.wrapper_calls[i] > 0 {
                kinds.push(format!(
                    "{wname}={:.1}/f",
                    p.wrapper_calls[i] as f64 / frames_f
                ));
            }
        }
        tracing::info!(
            "E28 phase: window {win} frames={} secs={:.1} phase=\"{phase_name}\" \
             calls={calls} calls_per_frame={:.1} sampled={} \
             in_wrapper_ms={in_wrapper_ms:.3} still_paid_ms={still_paid_ms:.3} \
             (barrier={barrier_ms:.3} title={title_ms:.3}) \
             removable_ms={removable_ms:.3} (state={state_ms:.3} list_call={list_call_ms:.3} other={other_ms:.3}) \
             us_per_call={us_per_call:.2} outside_other_list_ms={outside_ms:.3} \
             outside_other_list_calls={} wrappers=[{}]",
            w.frames,
            elapsed.as_secs_f64(),
            calls as f64 / frames_f,
            p.sampled,
            p.outside_other_list_calls,
            kinds.join(", "),
        );
    }

    tracing::info!(
        "E28 summary: window {win} frames={} secs={:.1} phases={} calls={sum_calls} \
         calls_per_frame={:.1} sampled={sum_sampled} stride={SAMPLE_STRIDE} \
         in_wrapper_ms={sum_in_wrapper_ms:.3} still_paid_ms={sum_still_paid_ms:.3} \
         removable_ms={sum_removable_ms:.3} outside_other_list_ms={sum_outside_ms:.3}",
        w.frames,
        elapsed.as_secs_f64(),
        rows.len(),
        sum_calls as f64 / frames_f,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switches_require_exact_one() {
        assert!(!switch_is_on(None));
        assert!(!switch_is_on(Some(OsStr::new(""))));
        assert!(!switch_is_on(Some(OsStr::new("0"))));
        assert!(!switch_is_on(Some(OsStr::new("true"))));
        assert!(switch_is_on(Some(OsStr::new("1"))));
        assert!(switch_is_on(Some(OsStr::new(" 1 "))));
    }

    #[test]
    fn phase_tag_switch_is_task_prefixed() {
        assert_eq!(PHASE_TAG_SWITCH, "LARP_E28_PHASE_TAG");
    }

    #[test]
    fn phase_tag_nesting_restores_outer_phase() {
        CURRENT_PHASE.with(|c| c.set(None));
        let outer = CURRENT_PHASE.with(|c| c.replace(Some("phase 1: lighting")));
        assert_eq!(outer, None);
        assert_eq!(current_phase(), Some("phase 1: lighting"));
        let inner = CURRENT_PHASE.with(|c| c.replace(Some("phase 25: cascade shadows 2")));
        assert_eq!(inner, Some("phase 1: lighting"));
        assert_eq!(current_phase(), Some("phase 25: cascade shadows 2"));
        CURRENT_PHASE.with(|c| c.set(inner));
        assert_eq!(current_phase(), Some("phase 1: lighting"));
        CURRENT_PHASE.with(|c| c.set(outer));
        assert_eq!(current_phase(), None);
    }

    #[test]
    fn phase_stats_scales_sampled_ns_proportionally() {
        let mut stats = PhaseStats::default();
        stats.wrapper_calls[3] = 640;
        stats.sampled = 10;
        stats.sampled_total_ns = 100_000;
        assert!((stats.scaled_ns(stats.sampled_total_ns) - 6_400_000.0).abs() < 1e-3);
    }

    #[test]
    fn tls_buffer_flushes_wrapper_and_outside_counts() {
        let mut tls = ThreadLocalBuf::default();
        tls.wrapper_calls.entry(Some("phase 1: lighting")).or_insert([0; 16])[3] = 12;
        tls.outside_other_list
            .insert(Some("phase 1: lighting"), (5_000, 4));
        tls.outside_pending = 4;

        let mut win = WindowState::default();
        tls.flush_into(&mut win);

        assert!(tls.wrapper_calls.is_empty());
        assert!(tls.outside_other_list.is_empty());
        assert_eq!(tls.outside_pending, 0);
        let p = &win.phases[&Some("phase 1: lighting")];
        assert_eq!(p.wrapper_calls[3], 12);
        assert_eq!(p.outside_other_list_ns, 5_000);
        assert_eq!(p.outside_other_list_calls, 4);
    }
}
