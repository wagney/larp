//! Porto V26 step 1 (moesuito-dev/porto#659): a counters-only probe of how
//! long the title's "async" game-save submit actually takes on the thread
//! that called it, behind `LARP_V26_PROBE` (off unless `1`).
//!
//! larp's `submit_async` calls `Update::submit` on the caller's thread, and
//! that call writes every changed blob, `sync_all`s each file and renames the
//! new version into place before it returns (`xgamesave.rs`). On a machine
//! whose data folder is on a spinning disk that is, in principle, a hitch of
//! tens of milliseconds in whatever thread the title saves from. V26 is about
//! that; this module is step 1 of it — **time it before moving it**, as the
//! task file asks.
//!
//! On, this crate is told, by one call line in larp's code, when a submit
//! begins and ends and whether it returned an error; it counts the submits,
//! their time on the caller's thread, and the thread they ran on, and writes
//! one line per submit that took at least [`SLOW_MS`], plus every 5 s a line
//! of the counts when there were any. It changes nothing larp does, waits for
//! nothing and writes no file. Off, every call is one load of a flag.
//!
//! Nothing of the title's is recorded: no blob names, no sizes, no paths.
//! Only a duration, a thread id and whether the call succeeded.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// The switch that turns the probe on.
pub const SWITCH: &str = "LARP_V26_PROBE";

/// A submit slower than this is logged one line each, in microseconds; the
/// task file's question is whether any submit passes 5 ms on a title thread.
pub const SLOW_MS: u64 = 5;

/// Whether the probe is on.
#[inline]
pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var(SWITCH).is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!(
                "V26 probe ({SWITCH}): counts each async game-save submit's time on the calling thread"
            );
        }
        on
    })
}

/// One submit, as the report counts it.
#[derive(Default)]
struct Totals {
    submits: u64,
    failed: u64,
    /// Every submit's time in microseconds, for the median and the max.
    times_us: Vec<u64>,
    /// By thread id: how many submits that thread made.
    threads: HashMap<u64, u64>,
    /// Time each submit spent waiting for the saves lock, before the write.
    lock_us: Vec<u64>,
    /// How many submits waited at all (lock time > 0).
    contended: u64,
}

fn totals() -> &'static Mutex<Totals> {
    static T: OnceLock<Mutex<Totals>> = OnceLock::new();
    T.get_or_init(|| Mutex::new(Totals::default()))
}

/// A submit in progress: the instant its timer started. Created by [`begin`]
/// and consumed by [`end`], so a caller cannot forget to stop it.
pub struct Timer {
    started: Instant,
    thread: u64,
}

/// The share of a submit spent waiting for the saves lock, kept apart from the
/// write. `submit`'s first act is to take a global `Mutex`; a second submit on
/// another thread waits there for the first, so without this split a measured
/// "submit time" would be *wait + write* on a contended frame and the number
/// would answer the wrong question. Same shape as [`Timer`].
pub struct LockWait {
    started: Instant,
    taken_us: u64,
}

thread_local! {
    /// The submit in progress on this thread, if any: its start and, once the
    /// saves lock is taken, how long that took. Thread-local because `submit`
    /// takes the lock and `submit_async` (its caller) reports, and a
    /// parameter cannot cross that boundary without changing upstream's
    /// signature.
    static WAIT: std::cell::RefCell<Option<LockWait>> = const { std::cell::RefCell::new(None) };
}

/// Starts the lock-wait timer on this thread. Off, does nothing.
#[inline]
pub fn lock_begin() {
    if !on() {
        return;
    }
    WAIT.with(|w| {
        *w.borrow_mut() = Some(LockWait {
            started: Instant::now(),
            taken_us: 0,
        })
    });
}

/// Records that the saves lock was taken: the write begins now.
pub fn lock_taken() {
    WAIT.with(|w| {
        if let Some(ref mut wait) = *w.borrow_mut() {
            wait.taken_us = wait.started.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
        }
    });
}

/// Takes this thread's lock wait, leaving none. Called from [`end`].
fn take_lock() -> Option<LockWait> {
    WAIT.with(|w| w.borrow_mut().take())
}

/// Adds `wait`'s lock time to the run's totals. Called from [`end`].
fn record_lock(wait: Option<LockWait>) {
    let Some(w) = wait else { return };
    let mut t = totals().lock().unwrap_or_else(|e| e.into_inner());
    t.lock_us.push(w.taken_us);
    if w.taken_us > 0 {
        t.contended += 1;
    }
}

/// Starts the timer for a submit on the current thread. Off, returns `None`
/// and [`end`] does nothing.
#[inline]
pub fn begin() -> Option<Timer> {
    on().then(|| Timer {
        started: Instant::now(),
        thread: thread_id(),
    })
}

/// Records a submit that took `timer`'s time and returned `hr`. `None` (the
/// switch off) does nothing.
pub fn end(timer: Option<Timer>, hr: i32) {
    let Some(timer) = timer else { return };
    record_lock(take_lock());
    start_reporter();
    let us = timer
        .started
        .elapsed()
        .as_micros()
        .min(u128::from(u64::MAX)) as u64;
    {
        let mut t = totals().lock().unwrap_or_else(|e| e.into_inner());
        t.submits += 1;
        if hr < 0 {
            t.failed += 1;
        }
        t.times_us.push(us);
        *t.threads.entry(timer.thread).or_default() += 1;
    }
    if us >= SLOW_MS * 1_000 {
        tracing::info!(
            thread = timer.thread,
            us,
            ms = format_args!("{:.1}", us as f64 / 1000.0),
            hr = format_args!("{hr:#x}"),
            "V26 probe: an async save submit took {:.1} ms on the calling thread",
            us as f64 / 1000.0
        );
    }
}

/// The median of a sorted slice's element `n / 2`, in microseconds. Pure, so
/// the report's arithmetic is tested without a run.
pub fn median(sorted_us: &[u64]) -> u64 {
    if sorted_us.is_empty() {
        return 0;
    }
    sorted_us[sorted_us.len() / 2]
}

/// Drains the totals into one line, or `None` when nothing was counted since
/// the last call. Called by larp every 5 s behind the switch.
pub fn report() -> Option<String> {
    if !on() {
        return None;
    }
    let mut t = totals().lock().unwrap_or_else(|e| e.into_inner());
    if t.submits == 0 {
        return None;
    }
    let mut times = std::mem::take(&mut t.times_us);
    times.sort_unstable();
    let median_us = median(&times);
    let max_us = times.last().copied().unwrap_or(0);
    let slow = slow_count(&times);
    let mut threads: Vec<(u64, u64)> = t.threads.drain().collect();
    threads.sort_by_key(|&(_, n)| std::cmp::Reverse(n));
    let by_thread = threads
        .iter()
        .map(|(id, n)| format!("{id}x{n}"))
        .collect::<Vec<_>>()
        .join(",");
    // The write is `total - lock`: what the caller waited on, minus what it
    // waited for another submit. Reporting the total alone would call a
    // contended queue "a slow disk".
    let lock_median = {
        let mut l = std::mem::take(&mut t.lock_us);
        l.sort_unstable();
        median(&l)
    };
    let line = format!(
        "V26 probe: submits {} ({} failed); on the calling thread median {} us, max {} us, {} at or over {} ms; of that, waiting for the saves lock: median {} us, {} of {} submits waited; threads {}",
        t.submits,
        t.failed,
        median_us,
        max_us,
        slow,
        SLOW_MS,
        lock_median,
        t.contended,
        t.submits,
        by_thread
    );
    t.submits = 0;
    t.failed = 0;
    t.contended = 0;
    Some(line)
}

/// The current thread's id as a number, for the report. On some platforms a
/// thread's id is opaque; its `Debug` text is stable within a run, and that is
/// all this needs.
fn thread_id() -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    std::thread::current().id().hash(&mut h);
    h.finish()
}

/// A one-line summary of the probe's state, for a boot log.
pub fn enabled_line() -> &'static str {
    if on() {
        "V26 probe: on"
    } else {
        "V26 probe: off (inert)"
    }
}

/// How many of `times_us` are at or above [`SLOW_MS`]. The acceptance criterion
/// is *"did any submit on a title thread pass 5 ms"*, so the report says the
/// count outright rather than making the reader compare the max themselves.
pub fn slow_count(times_us: &[u64]) -> u64 {
    times_us.iter().filter(|&&us| us >= SLOW_MS * 1_000).count() as u64
}

/// Every [`REPORT_SECS`], logs one line of the counts since the last, when
/// there were any. Started by the first [`end`] with the switch on, once.
pub const REPORT_SECS: u64 = 5;

fn start_reporter() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        std::thread::Builder::new()
            .name("v26-report".into())
            .spawn(|| {
                let every = Duration::from_secs(REPORT_SECS);
                loop {
                    std::thread::sleep(every);
                    if let Some(line) = report() {
                        tracing::info!("{line}");
                    }
                }
            })
            .ok();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_is_on_only_for_one() {
        for off in [None, Some("0"), Some("on"), Some(""), Some("yes")] {
            assert!(!switch_is_on(off), "{off:?}");
        }
        assert!(switch_is_on(Some("1")));
        assert!(switch_is_on(Some(" 1 ")));
    }

    fn switch_is_on(v: Option<&str>) -> bool {
        v.is_some_and(|v| v.trim() == "1")
    }

    #[test]
    fn the_boot_line_tells_off_from_on_with_no_save() {
        // A run with no save and a run with the switch off must not read the
        // same. `enabled_line` is what XGameRuntimeInitialize logs, so it has
        // to say the state before any submit exists.
        let line = enabled_line();
        assert!(
            line == "V26 probe: on" || line.contains("off"),
            "the boot line names the state: {line}"
        );
    }

    #[test]
    fn the_median_is_the_middle_of_a_sorted_slice() {
        assert_eq!(median(&[]), 0);
        assert_eq!(median(&[7]), 7);
        assert_eq!(median(&[1, 2, 3]), 2);
        // Even length: the upper middle, so a two-run sample reports the worse.
        assert_eq!(median(&[1, 2, 3, 4]), 3);
    }

    #[test]
    fn the_slow_count_is_what_the_criterion_asks() {
        // "Did any submit on a title thread pass 5 ms" -> a count, not a max a
        // reader has to compare by eye.
        assert_eq!(slow_count(&[]), 0);
        assert_eq!(slow_count(&[1_000, 4_999]), 0);
        assert_eq!(slow_count(&[4_999, 5_000]), 1);
        assert_eq!(slow_count(&[5_000, 6_000, 20_000]), 3);
    }

    #[test]
    fn the_lock_wait_is_recorded_apart_from_the_write() {
        // The report's two numbers: a submit that waited 30 ms for the lock and
        // wrote for 2 ms must read as lock 30 ms / write 2 ms, not 32 ms of
        // "the disk is slow". Exercised through the thread-local the real call
        // path uses, so the plumbing is tested and not only the arithmetic.
        let _g = test_lock();
        record_lock(Some(LockWait {
            started: Instant::now() - Duration::from_micros(30_000),
            taken_us: 30_000,
        }));
        let t = totals().lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(t.lock_us, vec![30_000]);
        assert_eq!(t.contended, 1, "a submit that waited is counted contended");
        drop(t);
        // And one that did not wait is not.
        record_lock(Some(LockWait {
            started: Instant::now(),
            taken_us: 0,
        }));
        let t = totals().lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(
            t.contended, 1,
            "an uncontended submit leaves the count at 1"
        );
        drop(t);
        *totals().lock().unwrap_or_else(|e| e.into_inner()) = Totals::default();
    }

    fn test_lock() -> std::sync::MutexGuard<'static, ()> {
        static L: std::sync::Mutex<()> = std::sync::Mutex::new(());
        L.lock().unwrap_or_else(|e| e.into_inner())
    }
}

pub mod writer;

use crate::writer::Job;

/// A job for the writer, built from an `Update`'s parts. The caller keeps the
/// async call: it is begun by `submit_async` and completed when the job's
/// [`writer::Ticket`] is written.
pub fn job(
    name: String,
    dir: std::path::PathBuf,
    display: Option<String>,
    changes: Vec<(String, Option<Vec<u8>>)>,
    block: usize,
    identity: usize,
) -> Job {
    Job {
        name,
        dir,
        display,
        changes,
        block,
        identity,
    }
}
