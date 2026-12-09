//! V35 seam dispatcher state, thread-local owner token, and calibrated `rdtsc`
//! cost measurement (T2 of ADR 0055; moesuito-dev/porto#716).
//!
//! Behind `LARP_V35_DISPATCHER=1`, off by default. Off, nothing new is hooked
//! and E25/E28 keep their existing entry hooks unchanged. On, `larp_hle::seam`
//! installs one skip-capable trampoline dispatcher per consumed `list-wrapper`
//! entry, E25 and E28 register through it, and V21c/V21d hold [`OwnerGuard`]
//! around their calls to the original wrapper so seam consumers never see
//! site-owned calls.

use std::cell::{Cell, RefCell};
use std::ffi::OsStr;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::e25::WRAPPERS;

/// Switch enabling the V35 skip-capable seam dispatcher (off by default).
pub const SWITCH: &str = "LARP_V35_DISPATCHER";

/// Sampling stride for in-game `rdtsc` cost measurement and TLS counter batch
/// flush cadence (1 in N calls per thread).
pub const COST_SAMPLE_STRIDE: u64 = 64;

/// Reporting window length in seconds (closed on Present in `host.rs`).
pub const WINDOW_SECS: u64 = 30;

/// Fixed lock-free sample ring size per wrapper (power of two).
const RING_LEN: usize = 4096;
const RING_MASK: usize = RING_LEN - 1;

fn switch_is_on(value: Option<&OsStr>) -> bool {
    value.and_then(|v| v.to_str()).map(str::trim) == Some("1")
}

/// Whether `LARP_V35_DISPATCHER=1` is set.
#[inline]
pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| switch_is_on(std::env::var_os(SWITCH).as_deref()))
}

/// Announces once at startup whether `LARP_V35_DISPATCHER` is on or off.
pub fn announce() -> bool {
    static SAID: AtomicBool = AtomicBool::new(false);
    let enabled = on();
    if !SAID.swap(true, Ordering::Relaxed) {
        if enabled {
            let cal = calibration();
            tracing::info!(
                tsc_ghz = format_args!("{:.3}", cal.tsc_per_ns),
                empty_median_ns = format_args!("{:.2}", cal.empty_median_ns),
                empty_p5_ns = format_args!("{:.2}", cal.empty_p5_ns),
                empty_p95_ns = format_args!("{:.2}", cal.empty_p95_ns),
                empty_spread_ns = format_args!("{:.2}", cal.empty_spread_ns),
                resolved = cal.resolved(),
                "V35 seam dispatcher: on ({SWITCH}=1); skip-capable per-wrapper dispatcher active"
            );
        } else {
            tracing::info!("V35 seam dispatcher: off ({SWITCH} is not 1; nothing hooked)");
        }
    }
    enabled
}

#[derive(Default)]
struct TlsCounts {
    calls: [u64; 16],
    nested: [u64; 16],
    skipped: [u64; 16],
    owner_bypass: [u64; 16],
    pending: u64,
}

thread_local! {
    /// Depth of the thread-local owner token held by V21c/V21d call-site hooks.
    /// While > 0, the seam dispatcher passes calls straight to the trampoline
    /// without invoking any registered consumer.
    static OWNER_DEPTH: Cell<u32> = const { Cell::new(0) };
    /// Depth of currently executing seam wrappers on this thread (incremented
    /// on entry, decremented on real wrapper return via `after_stub`, or
    /// immediately when a consumer skips the wrapper).
    static WRAPPER_DEPTH: Cell<u32> = const { Cell::new(0) };
    /// Saved return addresses for active wrappers on this thread (LIFO stack).
    static RET_STACK: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
    /// Thread-local sample sequence for 1-in-N `rdtsc` timing.
    static COST_SEQ: Cell<u64> = const { Cell::new(0) };
    /// Thread-local batched counters (flushed every `COST_SAMPLE_STRIDE` calls
    /// to avoid cross-core cache-line bouncing on shared atomics).
    static TLS_COUNTS: RefCell<TlsCounts> = RefCell::new(TlsCounts::default());
}

/// RAII owner token guard (ADR 0055 decision 3): `!Send` so it can never be
/// dropped on a different thread, and released on every exit path including
/// unwind.
pub struct OwnerGuard {
    _not_send: PhantomData<*const ()>,
}

impl Drop for OwnerGuard {
    #[inline]
    fn drop(&mut self) {
        OWNER_DEPTH.with(|c| c.set(c.get().saturating_sub(1)));
    }
}

/// Acquires the thread-local owner token (supports nesting; unwind-safe).
#[inline]
pub fn acquire_owner() -> OwnerGuard {
    OWNER_DEPTH.with(|c| c.set(c.get().saturating_add(1)));
    OwnerGuard {
        _not_send: PhantomData,
    }
}

/// Returns true if a call-site hook (V21c/V21d) currently holds the owner token
/// on this thread.
#[inline]
pub fn owner_held() -> bool {
    OWNER_DEPTH.with(Cell::get) > 0
}

/// Enters a seam wrapper on this thread; returns `true` if another seam
/// wrapper is already open (executing its body) on the same thread.
#[inline]
pub fn enter_wrapper() -> bool {
    WRAPPER_DEPTH.with(|c| {
        let prev = c.get();
        c.set(prev.saturating_add(1));
        prev > 0
    })
}

/// Leaves a seam wrapper immediately (used when a consumer returns `Skip` or
/// when no return stub is active).
#[inline]
pub fn leave_wrapper() {
    WRAPPER_DEPTH.with(|c| c.set(c.get().saturating_sub(1)));
}

/// Pushes the caller's return address so `on_wrapper_return` can decrement
/// `WRAPPER_DEPTH` when the wrapper body actually returns.
#[inline]
pub fn push_return(orig_ret: u64) {
    RET_STACK.with(|s| s.borrow_mut().push(orig_ret));
}

/// Called from `callhook::after_stub` when a seam wrapper body returns.
/// Decrements `WRAPPER_DEPTH` and returns the saved return address.
#[inline]
pub fn on_wrapper_return() -> u64 {
    leave_wrapper();
    RET_STACK.with(|s| s.borrow_mut().pop().unwrap_or(0))
}

/// Returns true on 1 in [`COST_SAMPLE_STRIDE`] calls on this thread.
#[inline]
pub fn should_sample_cost() -> bool {
    COST_SEQ.with(|c| {
        let next = c.get().wrapping_add(1);
        c.set(next);
        next % COST_SAMPLE_STRIDE == 0
    })
}

/// Reads the CPU time-stamp counter (`rdtsc`) on x86-64.
#[inline(always)]
pub fn rdtsc() -> u64 {
    #[cfg(target_arch = "x86_64")]
    {
        // SAFETY: `rdtsc` is always available on x86-64.
        unsafe { std::arch::x86_64::_rdtsc() }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        0
    }
}

/// Calibrated TSC frequency and empty-pair distribution measured once at load.
#[derive(Clone, Copy, Debug)]
pub struct TscCalibration {
    pub tsc_per_ns: f64,
    pub empty_median_ticks: u64,
    pub empty_median_ns: f64,
    pub empty_p5_ns: f64,
    pub empty_p95_ns: f64,
    pub empty_spread_ns: f64,
}

impl TscCalibration {
    /// Per V35's method: the in-game figure is resolved when empty-pair spread
    /// (`p95 - p5`) is at most 10 ns.
    pub fn resolved(&self) -> bool {
        self.empty_spread_ns <= 10.0
    }

    #[inline]
    pub fn ticks_to_ns(&self, ticks: u64) -> f64 {
        if self.tsc_per_ns > 0.0 {
            ticks as f64 / self.tsc_per_ns
        } else {
            0.0
        }
    }
}

fn percentile_u64(sorted: &[u64], pct: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = ((sorted.len() - 1) as f64 * pct).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

/// Calibrates TSC against `Instant` (QPC on Windows) over ~10 ms and measures
/// 1,000 back-to-back empty `rdtsc` pairs.
pub fn calibrate_tsc() -> TscCalibration {
    let t0 = Instant::now();
    let c0 = rdtsc();
    let target = Duration::from_millis(10);
    while t0.elapsed() < target {
        std::hint::spin_loop();
    }
    let c1 = rdtsc();
    let elapsed_ns = t0.elapsed().as_nanos().max(1) as f64;
    let tsc_per_ns = c1.saturating_sub(c0) as f64 / elapsed_ns;

    let mut pairs = Vec::with_capacity(1000);
    for _ in 0..1000 {
        let a = rdtsc();
        let b = rdtsc();
        pairs.push(b.saturating_sub(a));
    }
    pairs.sort_unstable();
    let med_ticks = percentile_u64(&pairs, 0.50);
    let p5_ticks = percentile_u64(&pairs, 0.05);
    let p95_ticks = percentile_u64(&pairs, 0.95);

    let to_ns = |t: u64| if tsc_per_ns > 0.0 { t as f64 / tsc_per_ns } else { 0.0 };
    let empty_median_ns = to_ns(med_ticks);
    let empty_p5_ns = to_ns(p5_ticks);
    let empty_p95_ns = to_ns(p95_ticks);
    TscCalibration {
        tsc_per_ns,
        empty_median_ticks: med_ticks,
        empty_median_ns,
        empty_p5_ns,
        empty_p95_ns,
        empty_spread_ns: (empty_p95_ns - empty_p5_ns).max(0.0),
    }
}

/// Cached process-wide TSC calibration.
pub fn calibration() -> TscCalibration {
    static CAL: OnceLock<TscCalibration> = OnceLock::new();
    *CAL.get_or_init(calibrate_tsc)
}

static CALLS: [AtomicU64; 16] = [const { AtomicU64::new(0) }; 16];
static NESTED: [AtomicU64; 16] = [const { AtomicU64::new(0) }; 16];
static OWNER_BYPASS: [AtomicU64; 16] = [const { AtomicU64::new(0) }; 16];
static SKIPPED: [AtomicU64; 16] = [const { AtomicU64::new(0) }; 16];
static ARMED_WRAPPERS: AtomicUsize = AtomicUsize::new(0);
static WINDOW_INDEX: AtomicU64 = AtomicU64::new(0);

/// Lock-free per-wrapper sample rings (no mutex, no allocation on recording
/// threads; ring overwrite keeps samples distributed across the full window).
static DISPATCH_SAMPLES: [[AtomicU64; RING_LEN]; 16] =
    [const { [const { AtomicU64::new(0) }; RING_LEN] }; 16];
static CONSUMER_SAMPLES: [[AtomicU64; RING_LEN]; 16] =
    [const { [const { AtomicU64::new(0) }; RING_LEN] }; 16];
static SAMPLE_WRITE_IDX: [AtomicUsize; 16] = [const { AtomicUsize::new(0) }; 16];

struct WindowTimer {
    started: Option<Instant>,
    frames: u64,
}

static WINDOW_TIMER: Mutex<WindowTimer> = Mutex::new(WindowTimer {
    started: None,
    frames: 0,
});

/// Records how many wrappers were armed by `seam::install`.
pub fn set_armed_count(count: usize) {
    ARMED_WRAPPERS.store(count, Ordering::Relaxed);
}

/// Flushes this thread's batched counters to the global atomics.
pub fn flush_thread_counts() {
    TLS_COUNTS.with(|cell| {
        let mut c = cell.borrow_mut();
        if c.pending == 0 {
            return;
        }
        for i in 0..16 {
            if c.calls[i] != 0 {
                CALLS[i].fetch_add(c.calls[i], Ordering::Relaxed);
                c.calls[i] = 0;
            }
            if c.nested[i] != 0 {
                NESTED[i].fetch_add(c.nested[i], Ordering::Relaxed);
                c.nested[i] = 0;
            }
            if c.skipped[i] != 0 {
                SKIPPED[i].fetch_add(c.skipped[i], Ordering::Relaxed);
                c.skipped[i] = 0;
            }
            if c.owner_bypass[i] != 0 {
                OWNER_BYPASS[i].fetch_add(c.owner_bypass[i], Ordering::Relaxed);
                c.owner_bypass[i] = 0;
            }
        }
        c.pending = 0;
    });
}

/// Records one call through wrapper `i` into thread-local batch counters.
#[inline]
pub fn note_call(wrapper: usize, nested: bool, skipped: bool) {
    if wrapper >= 16 {
        return;
    }
    let flush = TLS_COUNTS.with(|cell| {
        let mut c = cell.borrow_mut();
        c.calls[wrapper] += 1;
        if nested {
            c.nested[wrapper] += 1;
        }
        if skipped {
            c.skipped[wrapper] += 1;
        }
        c.pending += 1;
        c.pending >= COST_SAMPLE_STRIDE
    });
    if flush {
        flush_thread_counts();
    }
}

/// Records one call bypassed because a call-site hook held the owner token.
#[inline]
pub fn note_owner_bypass(wrapper: usize) {
    if wrapper >= 16 {
        return;
    }
    let flush = TLS_COUNTS.with(|cell| {
        let mut c = cell.borrow_mut();
        c.owner_bypass[wrapper] += 1;
        c.pending += 1;
        c.pending >= COST_SAMPLE_STRIDE
    });
    if flush {
        flush_thread_counts();
    }
}

/// Reads and resets the global nested count for wrapper `i` (used by unit tests).
pub fn take_nested_count(wrapper: usize) -> u64 {
    flush_thread_counts();
    if wrapper < 16 {
        NESTED[wrapper].swap(0, Ordering::Relaxed)
    } else {
        0
    }
}

/// Records one sampled `rdtsc` measurement into the lock-free per-wrapper ring:
/// - `dispatch_ticks`: bookkeeping inside `dispatch` excluding consumer callbacks
/// - `consumer_ticks`: time spent inside registered consumer callbacks
#[inline]
pub fn note_cost_sample(wrapper: usize, dispatch_ticks: u64, consumer_ticks: u64) {
    if wrapper >= 16 {
        return;
    }
    let idx = SAMPLE_WRITE_IDX[wrapper].fetch_add(1, Ordering::Relaxed) & RING_MASK;
    DISPATCH_SAMPLES[wrapper][idx].store(dispatch_ticks, Ordering::Relaxed);
    CONSUMER_SAMPLES[wrapper][idx].store(consumer_ticks, Ordering::Relaxed);
}

/// Called once per presented frame (`host.rs::presented`); closes and logs the
/// per-wrapper V35 cost table every [`WINDOW_SECS`] seconds.
pub(crate) fn end_frame() {
    if !on() {
        return;
    }
    let now = Instant::now();
    let dur = Duration::from_secs(WINDOW_SECS);
    let closed = {
        let mut guard = WINDOW_TIMER.lock().unwrap_or_else(|e| e.into_inner());
        let started = *guard.started.get_or_insert(now);
        guard.frames += 1;
        if now.duration_since(started) < dur {
            None
        } else {
            let elapsed = now.duration_since(started);
            let frames = guard.frames;
            guard.frames = 0;
            guard.started = Some(now);
            Some((elapsed, frames))
        }
    };
    let Some((elapsed, frames)) = closed else {
        return;
    };

    let win = WINDOW_INDEX.fetch_add(1, Ordering::Relaxed) + 1;
    let frames_f = frames.max(1) as f64;
    let cal = calibration();
    let armed = ARMED_WRAPPERS.load(Ordering::Relaxed);

    let mut total_calls = 0u64;
    let mut total_nested = 0u64;
    let mut total_bypass = 0u64;
    let mut d_buf = Vec::with_capacity(RING_LEN);
    let mut c_buf = Vec::with_capacity(RING_LEN);

    for (i, (name, _)) in WRAPPERS.iter().enumerate() {
        let calls = CALLS[i].swap(0, Ordering::Relaxed);
        let nested = NESTED[i].swap(0, Ordering::Relaxed);
        let bypass = OWNER_BYPASS[i].swap(0, Ordering::Relaxed);
        let skipped = SKIPPED[i].swap(0, Ordering::Relaxed);
        let written = SAMPLE_WRITE_IDX[i].swap(0, Ordering::Relaxed);
        total_calls += calls;
        total_nested += nested;
        total_bypass += bypass;

        if calls == 0 && bypass == 0 {
            continue;
        }

        let n = written.min(RING_LEN);
        d_buf.clear();
        c_buf.clear();
        for slot in 0..n {
            d_buf.push(DISPATCH_SAMPLES[i][slot].load(Ordering::Relaxed));
            c_buf.push(CONSUMER_SAMPLES[i][slot].load(Ordering::Relaxed));
        }
        d_buf.sort_unstable();
        c_buf.sort_unstable();

        let d_med = cal.ticks_to_ns(percentile_u64(&d_buf, 0.50).saturating_sub(cal.empty_median_ticks));
        let d_p95 = cal.ticks_to_ns(percentile_u64(&d_buf, 0.95).saturating_sub(cal.empty_median_ticks));
        let c_med = cal.ticks_to_ns(percentile_u64(&c_buf, 0.50).saturating_sub(cal.empty_median_ticks));
        let c_p95 = cal.ticks_to_ns(percentile_u64(&c_buf, 0.95).saturating_sub(cal.empty_median_ticks));

        tracing::info!(
            "V35 cost: window {win} frames={frames} secs={:.1} wrapper={name} \
             calls={calls} calls_per_frame={:.1} nested={nested} owner_bypass={bypass} \
             skipped={skipped} samples={n} dispatch_med_ns={d_med:.1} dispatch_p95_ns={d_p95:.1} \
             consumer_med_ns={c_med:.1} consumer_p95_ns={c_p95:.1} \
             empty_ns={:.2} empty_spread_ns={:.2} resolved={}",
            elapsed.as_secs_f64(),
            calls as f64 / frames_f,
            cal.empty_median_ns,
            cal.empty_spread_ns,
            cal.resolved(),
        );
    }

    tracing::info!(
        "V35 summary: window {win} armed={armed}/16 frames={frames} secs={:.1} \
         total_calls={total_calls} calls_per_frame={:.1} total_nested={total_nested} \
         total_owner_bypass={total_bypass} empty_ns={:.2} empty_spread_ns={:.2} resolved={}",
        elapsed.as_secs_f64(),
        total_calls as f64 / frames_f,
        cal.empty_median_ns,
        cal.empty_spread_ns,
        cal.resolved(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switch_requires_exact_one() {
        assert!(!switch_is_on(None));
        assert!(!switch_is_on(Some(OsStr::new(""))));
        assert!(!switch_is_on(Some(OsStr::new("0"))));
        assert!(!switch_is_on(Some(OsStr::new("true"))));
        assert!(switch_is_on(Some(OsStr::new("1"))));
        assert!(switch_is_on(Some(OsStr::new(" 1 "))));
    }

    #[test]
    fn owner_token_supports_nesting_and_releases_on_unwind() {
        assert!(!owner_held());
        {
            let _g1 = acquire_owner();
            assert!(owner_held());
            {
                let _g2 = acquire_owner();
                assert!(owner_held());
            }
            assert!(owner_held());
        }
        assert!(!owner_held());

        let panicked = std::panic::catch_unwind(|| {
            let _g = acquire_owner();
            assert!(owner_held());
            panic!("simulated unwind");
        });
        assert!(panicked.is_err());
        assert!(!owner_held(), "owner token must be released on unwind");
    }

    #[test]
    fn tsc_calibration_produces_positive_frequency() {
        let cal = calibration();
        assert!(cal.tsc_per_ns > 0.1 && cal.tsc_per_ns < 20.0, "{cal:?}");
        assert!(cal.empty_p95_ns >= cal.empty_p5_ns, "{cal:?}");
    }
}
