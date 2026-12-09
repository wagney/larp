//! V21d probe's hook (porto#621, `LARP_V21D_PROBE`, off by default) and shared
//! V21b Site V6 comparator hook (porto#620, `LARP_V21B_COMPARE`, off by default;
//! single patch per `AGENTS.md` rule 10).
//!
//! When only `LARP_V21D_PROBE=1` is set, the one `call` at V6's draw call site
//! is redirected through [`callhook`] to `before_draw` and the title's call
//! runs as before. When `LARP_V21B_COMPARE=1` is set, the same call site is
//! patched once via `larp_loader::call_site` so `hook_v6` runs the draw twice
//! bracketed by `v21b::enter_run(Site::V6, PassRun::{First, Second})` (and still
//! forwards to `v21d::on_call` if `LARP_V21D_PROBE=1` is also set).

use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use larp_gpu::v21b::{self, PassRun, Site};
use larp_gpu::v21c_reader::{BarrierFlush, Process};
use larp_gpu::v21d;
use larp_gpu::v21d_direct::{self as direct, Mode};
use larp_gpu::v21d_reader::{self as reader, Counts, Direct, Refusal, Site as DrawSite};
use larp_loader::callhook::{self, Regs};

static ORIGINAL_V6: AtomicUsize = AtomicUsize::new(0);
/// The title image's base, for the reader (V21d direct).
static IMAGE_BASE: AtomicUsize = AtomicUsize::new(0);
/// The verified barrier flush, 0 if none (V21d direct).
static BARRIER_FLUSH: AtomicUsize = AtomicUsize::new(0);
/// Seconds per V21d direct report line.
const REPORT_SECS: u64 = 30;

/// Three-argument draw thunk matching V6's call site (`rcx` context, `edx`
/// vertices, `r8d` first vertex; same arity as `before_draw` and `larp_gpu::v21d`).
type DrawThunk = extern "system" fn(u64, u32, u32) -> u64;

const fn expected_v6_call_bytes() -> [u8; 5] {
    let rel = (v21d::THUNK_RVA as i32)
        .wrapping_sub(v21d::CALL_SITE_RVA.wrapping_add(5) as i32)
        .to_le_bytes();
    [0xE8, rel[0], rel[1], rel[2], rel[3]]
}

extern "system" fn hook_v6(ctx: u64, vertices: u32, start_vertex: u32) -> u64 {
    if v21d::on() {
        v21d::on_call(ctx as usize, vertices, start_vertex);
    }
    // SAFETY: `ORIGINAL_V6` holds `base + THUNK_RVA`, stored before patching.
    let original: DrawThunk =
        unsafe { std::mem::transmute::<usize, DrawThunk>(ORIGINAL_V6.load(Ordering::Acquire)) };
    let _v35_owner = larp_gpu::v35::on().then(larp_gpu::v35::acquire_owner); // porto: V35 owner token (ADR 0055 #3), moesuito-dev/porto#716.
    match direct::mode() {
        Some(Mode::Direct) => return direct_call(ctx, vertices, start_vertex, original),
        Some(Mode::Time) => {
            let started = Instant::now();
            let result = original(ctx, vertices, start_vertex);
            direct::note_original(started.elapsed().as_nanos() as u64);
            return result;
        }
        None => {}
    }
    if v21b::is_armed(Site::V6) {
        v21b::note_hook_call(Site::V6);
        let seq = v21b::next_call_seq(Site::V6);
        v21b::enter_run(Site::V6, PassRun::First, seq);
        let _first = original(ctx, vertices, start_vertex);
        v21b::leave_run();
        v21b::enter_run(Site::V6, PassRun::Second, seq);
        let second = original(ctx, vertices, start_vertex);
        v21b::leave_run();
        second
    } else {
        original(ctx, vertices, start_vertex)
    }
}

/// Places the hook when `LARP_V21D_PROBE=1`, `LARP_V21D_PASS` and/or `LARP_V21B_COMPARE=1` is on
/// and the bytes around the site are the reference build's (`v21d::arm`).
/// Otherwise changes nothing.
///
/// # Safety
/// `base` is the mapped title image of `image_len` bytes and no title
/// thread runs yet.
pub unsafe fn install(base: usize, image_len: usize) {
    let v21d_on = v21d::on();
    let v21b_on = v21b::on();
    let direct_on = direct::on();
    if !direct_on {
        tracing::info!("V21d direct: off ({} is not set)", direct::SWITCH);
    }
    if !v21d_on && !v21b_on && !direct_on {
        return;
    }
    let window = v21d::window_at(base);
    // When V21d is on, delegate to `v21d::arm` so its own probe status logging
    // is unchanged; when only V21b is on, verify the exact same site window via
    // `v21d::check_window` without requiring `LARP_V21D_PROBE=1`.
    let site_ok = if v21d_on {
        v21d::arm(window.as_ref().map(|w| &w[..]))
    } else {
        window.as_ref().is_some_and(|w| {
            v21d::check_window(w, v21d::CALL_SITE_RVA, v21d::WINDOW_HASH, v21d::THUNK_RVA)
                == v21d::Site::Unchanged
        })
    };
    if !site_ok {
        if direct_on {
            tracing::info!("V21d direct: armed=no (site bytes did not match)");
        }
        if v21b_on {
            tracing::info!("v21b compare: site=v6 armed=no (site bytes did not match)");
        }
        return;
    }
    let site = base + v21d::CALL_SITE_RVA as usize;
    let target = base + v21d::THUNK_RVA as usize;
    let compare = v21b_on && v21b::arm(Site::V6);
    if compare || direct_on {
        ORIGINAL_V6.store(target, Ordering::Release);
        IMAGE_BASE.store(base, Ordering::Release);
        let old = expected_v6_call_bytes();
        // SAFETY: `site` matched the reference build's call bytes; single patch
        // installed before any title thread runs.
        match unsafe { larp_loader::call_site(site, &old, hook_v6 as *const () as usize) } {
            Ok(()) if !compare => armed_direct(base, image_len, site, false),
            Ok(()) => {
                v21b::set_armed(Site::V6, true);
                tracing::info!(
                    site = "v6",
                    rva = format_args!("+{:#x}", v21d::CALL_SITE_RVA),
                    "v21b compare: armed at shared V21d call site"
                );
                if direct_on {
                    armed_direct(base, image_len, site, true);
                }
                if v21d_on {
                    tracing::info!(
                        "V21d probe: sharing V21b hook at +{:#x}",
                        v21d::CALL_SITE_RVA
                    );
                }
            }
            Err(e) => tracing::warn!(error = %e, "V21d/v21b: site=v6 hook not placed"),
        }
        return;
    }
    // SAFETY: the caller's promise; `redirect_call` checks the call's target.
    match unsafe { callhook::redirect_call(site, target, before_draw) } {
        Ok(()) => tracing::info!("V21d probe: hook placed at +{:#x}", v21d::CALL_SITE_RVA),
        Err(e) => tracing::warn!(error = %e, "V21d probe: hook not placed"),
    }
}

/// Before the title's call: `rcx` the context, `edx` the vertices, `r8d` the
/// first vertex (the three-argument draw thunk's arguments, as V6 reads them).
unsafe extern "C" fn before_draw(regs: *mut Regs) {
    // SAFETY: the thunk passes its saved registers.
    let regs = unsafe { &*regs };
    v21d::on_call(regs.rcx as usize, regs.rdx as u32, regs.r8 as u32);
}

/// The recorder is armed: the barrier flush found, one line, the reporter.
fn armed_direct(base: usize, image_len: usize, site: usize, compare: bool) {
    // SAFETY: `base`, `image_len` cover the mapped title image (`install`).
    let flush = unsafe { BarrierFlush::find(base, image_len) };
    BARRIER_FLUSH.store(flush.map_or(0, BarrierFlush::as_raw), Ordering::Release);
    tracing::info!(
        "V21d direct: armed=yes mode={:?} site={site:#x} (title+{:#x}) target=title+{:#x} barrier_flush={} wrong_output={} compare={compare}",
        direct::mode(),
        v21d::CALL_SITE_RVA,
        v21d::THUNK_RVA,
        flush.is_some(),
        direct::controls().wrong_output,
    );
    if let Err(e) = std::thread::Builder::new()
        .name("v21d-report".into())
        .spawn(|| {
            loop {
                std::thread::sleep(Duration::from_secs(REPORT_SECS));
                if let Some(line) = direct::take_report_line() {
                    tracing::info!("{line}");
                }
            }
        })
    {
        tracing::warn!("V21d direct: reporter thread not started ({e})");
    }
}

/// A panic in the reader or the recorder before the draw landed is a
/// refusal: the original then runs.
fn guarded<T>(f: impl FnOnce() -> Result<T, Refusal>) -> Result<T, Refusal> {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(Err(Refusal::Why("panicked")))
}

/// The engine's callback, then the draw read whole (`after` set once the
/// callback ran: a refusal from then on comes after it).
fn read_here(
    ctx: u64,
    vertices: u32,
    start_vertex: u32,
    after: &Cell<bool>,
) -> Result<Direct, Refusal> {
    let base = IMAGE_BASE.load(Ordering::Acquire) as u64;
    // V36 on: nothing is read before the callback but what `Site::callback` loads. // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    if !larp_gpu::v36::on() { reader::before_callback(&Process, base, ctx)?; } // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    // SAFETY: in place of the engine's draw, on the title's thread, with its context.
    let site = unsafe { DrawSite::new(base, ctx) };
    let dirty = site.callback()?;
    after.set(true);
    let counts = Counts {
        vertices,
        instances: 1,
        first_vertex: start_vertex,
    };
    if larp_gpu::v36::on() { // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        // SAFETY: as for `DrawSite::new` above: in place of the engine's draw at // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        // V21d's call site, on the title's thread, with the context it passed. // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        return unsafe { reader::read_at_call(base, ctx, counts, dirty, &direct::constant_of) }; // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    } // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    reader::read_direct(&Process, base, ctx, counts, dirty, &direct::constant_of)
}

/// The barriers the title queued for this draw, then the draw recorded.
fn flush_and_record(ctx: u64, d: &Direct) -> Result<(), Refusal> {
    let flush = BARRIER_FLUSH.load(Ordering::Acquire);
    // SAFETY: on the title's thread that owns `ctx`, with its list live; the
    // address was verified against this image by `BarrierFlush::find`.
    unsafe { reader::flush_barriers(ctx, (flush != 0).then(|| BarrierFlush::from_raw(flush)))? };
    direct::checked(direct::draw(d))
}

/// Which path a compare call (V21b armed) ends on, after larp's path ran first. // porto: larp#98 the compare arm chosen by a pure function (orchestrator)
#[derive(Clone, Copy, Debug, PartialEq, Eq)] // porto: larp#98 the compare arm chosen by a pure function (orchestrator)
enum CompareArm { // porto: larp#98 the compare arm chosen by a pure function (orchestrator)
    /// The recorder drew: `first` is returned, nothing runs again. // porto: larp#98 the compare arm chosen by a pure function (orchestrator)
    Recorded, // porto: larp#98 the compare arm chosen by a pure function (orchestrator)
    /// The recorder panicked after its draw landed: the target holds that // porto: larp#98 the compare arm chosen by a pure function (orchestrator)
    /// draw, so larp's path must not draw a third time. // porto: larp#98 the compare arm chosen by a pure function (orchestrator)
    Landed, // porto: larp#98 the compare arm chosen by a pure function (orchestrator)
    /// The target was cleared to the poison colour and nothing drew on it: // porto: larp#98 the compare arm chosen by a pure function (orchestrator)
    /// larp's path draws once more to restore it. // porto: larp#98 the compare arm chosen by a pure function (orchestrator)
    Poisoned, // porto: larp#98 the compare arm chosen by a pure function (orchestrator)
    /// Refused before the target was touched: it still holds `first`'s output. // porto: larp#98 the compare arm chosen by a pure function (orchestrator)
    Untouched, // porto: larp#98 the compare arm chosen by a pure function (orchestrator)
} // porto: larp#98 the compare arm chosen by a pure function (orchestrator)

/// The compare arm from the recorder's outcome and this call's marks (cleared // porto: larp#98 the compare arm chosen by a pure function (orchestrator)
/// at the call's start, so they are never an earlier call's). // porto: larp#98 the compare arm chosen by a pure function (orchestrator)
fn compare_arm(recorded: bool, landed: bool, poisoned: bool) -> CompareArm { // porto: larp#98 the compare arm chosen by a pure function (orchestrator)
    match (recorded, landed, poisoned) { // porto: larp#98 the compare arm chosen by a pure function (orchestrator)
        (true, _, _) => CompareArm::Recorded, // porto: larp#98 the compare arm chosen by a pure function (orchestrator)
        (false, true, _) => CompareArm::Landed, // porto: larp#98 the compare arm chosen by a pure function (orchestrator)
        (false, false, true) => CompareArm::Poisoned, // porto: larp#98 the compare arm chosen by a pure function (orchestrator)
        (false, false, false) => CompareArm::Untouched, // porto: larp#98 the compare arm chosen by a pure function (orchestrator)
    } // porto: larp#98 the compare arm chosen by a pure function (orchestrator)
} // porto: larp#98 the compare arm chosen by a pure function (orchestrator)

/// `LARP_V21D_PASS=direct`: the draw recorded in place of the original's; any
/// refusal runs the original. With V21b's comparator armed, larp's path runs
/// first and the recorder second, both captured.
fn direct_call(ctx: u64, vertices: u32, start_vertex: u32, original: DrawThunk) -> u64 {
    let started = Instant::now();
    direct::clear_marks();
    let after = Cell::new(false);
    let read = guarded(|| read_here(ctx, vertices, start_vertex, &after));
    let read_ns = started.elapsed().as_nanos() as u64;
    let after = after.get();
    if v21b::is_armed(Site::V6) {
        v21b::note_hook_call(Site::V6);
        let seq = v21b::next_call_seq(Site::V6);
        v21b::enter_run(Site::V6, PassRun::First, seq);
        let first = original(ctx, vertices, start_vertex);
        v21b::leave_run();
        let recorded = read.and_then(|d| {
            v21b::enter_run(Site::V6, PassRun::Second, seq);
            let started = Instant::now();
            let outcome = guarded(|| flush_and_record(ctx, &d));
            let ns = started.elapsed().as_nanos() as u64;
            // Closed before any fallback runs, so larp's path is never captured as `Second`.
            v21b::leave_run();
            outcome.map(|()| ns)
        });
        let arm = compare_arm(recorded.is_ok(), direct::landed(), direct::poisoned()); // porto: larp#98 the compare arm chosen by a pure function (orchestrator)
        return match recorded {
            Ok(ns) => {
                direct::note_recorded(read_ns + ns);
                first
            }
            // The draw landed (a panic after it): the target holds the recorded
            // draw, so larp's path must not draw a third time.
            Err(_) if arm == CompareArm::Landed => { // porto: larp#98 the compare arm chosen by a pure function (orchestrator)
                direct::note_refused(Refusal::Why("panicked after the draw"), true);
                first
            }
            // The target was cleared to the poison colour and nothing drew on it:
            // larp's path draws once more to restore it (compare refuses a
            // pipeline that blends or reads its target, so this draw is whole).
            Err(why) if arm == CompareArm::Poisoned => { // porto: larp#98 the compare arm chosen by a pure function (orchestrator)
                direct::note_refused(why, true);
                original(ctx, vertices, start_vertex)
            }
            // Refused before the target was touched: it still holds `first`'s
            // output, so the draw is not run twice.
            Err(why) => {
                direct::note_refused(why, after);
                first
            }
        };
    }
    let read = match read {
        Ok(d) => d,
        Err(why) => {
            direct::note_refused(why, after);
            return original(ctx, vertices, start_vertex);
        }
    };
    let outcome = catch_unwind(AssertUnwindSafe(|| flush_and_record(ctx, &read)));
    let base = IMAGE_BASE.load(Ordering::Acquire) as u64;
    // SAFETY: as in `read_here`.
    let site = unsafe { DrawSite::new(base, ctx) };
    match outcome {
        Ok(Ok(())) => {
            site.flushed();
            direct::note_recorded(started.elapsed().as_nanos() as u64);
            // In place of the thunk's result, as V6's `direct` returns (V21c's call site too).
            0
        }
        // The draw is on the list: the original must not draw it again.
        Err(_) if direct::landed() => {
            site.flushed();
            direct::note_refused(Refusal::Why("panicked after the draw"), true);
            0
        }
        Ok(Err(why)) => {
            direct::note_refused(why, true);
            original(ctx, vertices, start_vertex)
        }
        Err(_) => {
            direct::note_refused(Refusal::Why("panicked"), true);
            original(ctx, vertices, start_vertex)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::Mutex;
    use std::sync::atomic::AtomicU32;

    /// The tests below arm V21b's V6 flag, a global: one at a time.
    static SERIAL: Mutex<()> = Mutex::new(());
    static ORIGINAL_CALLS: AtomicU32 = AtomicU32::new(0);
    const ORIGINAL_RESULT: u64 = 0x5eed;

    extern "system" fn counted_original(_ctx: u64, _vertices: u32, _start: u32) -> u64 {
        ORIGINAL_CALLS.fetch_add(1, Ordering::SeqCst);
        ORIGINAL_RESULT
    }

    /// A call whose context cannot be read: refused before the callback.
    fn refused_call(compare: bool) -> (u64, u32) {
        let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        ORIGINAL_CALLS.store(0, Ordering::SeqCst);
        v21b::set_armed(Site::V6, compare);
        let result = direct_call(0, 3, 0, counted_original);
        v21b::set_armed(Site::V6, false);
        (result, ORIGINAL_CALLS.load(Ordering::SeqCst))
    }

    #[test]
    fn under_compare_a_refusal_before_the_clear_keeps_the_first_run() {
        // The first run drew; the target was never touched, so no second draw.
        assert_eq!(refused_call(true), (ORIGINAL_RESULT, 1));
    }

    #[test]
    fn without_compare_a_refusal_runs_larps_path_once() {
        assert_eq!(refused_call(false), (ORIGINAL_RESULT, 1));
    }

    #[test] // porto: larp#98 the compare arm chosen by a pure function (orchestrator)
    fn the_compare_arm_follows_the_outcome_then_landed_then_poisoned() { // porto: larp#98 the compare arm chosen by a pure function (orchestrator)
        use CompareArm::*; // porto: larp#98 the compare arm chosen by a pure function (orchestrator)
        // Every input: recorded wins, then a landed draw, then a poisoned target. // porto: larp#98 the compare arm chosen by a pure function (orchestrator)
        for landed in [false, true] { // porto: larp#98 the compare arm chosen by a pure function (orchestrator)
            for poisoned in [false, true] { // porto: larp#98 the compare arm chosen by a pure function (orchestrator)
                assert_eq!(compare_arm(true, landed, poisoned), Recorded); // porto: larp#98 the compare arm chosen by a pure function (orchestrator)
            } // porto: larp#98 the compare arm chosen by a pure function (orchestrator)
        } // porto: larp#98 the compare arm chosen by a pure function (orchestrator)
        for poisoned in [false, true] { // porto: larp#98 the compare arm chosen by a pure function (orchestrator)
            assert_eq!(compare_arm(false, true, poisoned), Landed); // porto: larp#98 the compare arm chosen by a pure function (orchestrator)
        } // porto: larp#98 the compare arm chosen by a pure function (orchestrator)
        // The refusal after the clear on a poisoned target (#75's case). The arm // porto: larp#98 the compare arm chosen by a pure function (orchestrator)
        // is tested here; its extra draw (the original once more) is not: the // porto: larp#98 the compare arm chosen by a pure function (orchestrator)
        // accepted untested gap (review round 2, orchestrator). // porto: larp#98 the compare arm chosen by a pure function (orchestrator)
        assert_eq!(compare_arm(false, false, true), Poisoned); // porto: larp#98 the compare arm chosen by a pure function (orchestrator)
        // A refusal before the target was touched keeps the first run. // porto: larp#98 the compare arm chosen by a pure function (orchestrator)
        assert_eq!(compare_arm(false, false, false), Untouched); // porto: larp#98 the compare arm chosen by a pure function (orchestrator)
    } // porto: larp#98 the compare arm chosen by a pure function (orchestrator)

    #[test]
    fn a_call_starts_with_no_mark_from_the_last_one() {
        // A previous call left its target poisoned. `direct_call` clears the
        // marks before anything can fail, so this call's refusal (before the
        // draw) keeps the first run: without the clear, the poisoned arm runs
        // larp's path a second time (count 2).
        direct::set_marks(false, true);
        assert_eq!(refused_call(true), (ORIGINAL_RESULT, 1));
        assert!(!direct::poisoned());
    }

    #[test]
    fn v6_expected_call_bytes_reach_thunk() {
        let b = expected_v6_call_bytes();
        assert_eq!(b[0], 0xE8);
        let rel = i32::from_le_bytes([b[1], b[2], b[3], b[4]]);
        assert_eq!(
            i64::from(v21d::CALL_SITE_RVA) + 5 + i64::from(rel),
            i64::from(v21d::THUNK_RVA)
        );
    }
}
