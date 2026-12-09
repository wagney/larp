//! V21c call-site hook (porto#616): patches the title's call to `gfx_dispatch`
//! (`larp_hle::v21c::CALL_SITE_RVA`, a call to `larp_hle::v21c::DISPATCH_RVA`)
//! when `LARP_V21C_PROBE=1` (counters-only probe), `LARP_V21C_PASS=direct|time`
//! (direct compute-pass recorder / baseline timer) or `LARP_V21B_COMPARE=1`
//! (V21b's image comparator, porto#620), one shared patch (AGENTS.md rule 10).
//!
//! With every switch off, [`install`] returns before it reads a byte. The call
//! is patched only when the bytes around it match the build the hook was
//! written for.
//!
//! With `LARP_V21C_PASS=direct` and `LARP_V21B_COMPARE=1` together, the V5 call
//! runs twice as V21b's comparator expects: first by larp's own path (the
//! reference), then by the direct recorder, and the two outputs are compared
//! byte for byte. A call the recorder refuses closes the `Second` capture
//! window before running larp's fallback path, so it is counted as a fallback
//! in the V21c direct line and is never compared as a recorder `same`.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use larp_hle::v21b::{self, PassRun, Site};
use larp_hle::v21c;
use larp_hle::v21c::reader::{Direct, DirectRefusal};

/// Seconds per counting window. The clock starts at the first Present after the
/// first call through the site, so boot and menu are excluded by construction
/// for the call count; the judged window is the first whole window that starts
/// after the street screenshot (done by procedure).
const WINDOW_SECS: u64 = 120;

/// The title's `gfx_dispatch` entry, `base + DISPATCH_RVA`, stored by
/// [`install`] before the call is patched.
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);

/// The title image's base, stored by [`install`] before the call is patched. The
/// context reader needs it for the image globals.
static IMAGE_BASE: AtomicUsize = AtomicUsize::new(0);

/// Verified `gfx_flush_pending_barriers` entry, or 0 if unavailable. Stored by
/// [`install`] only after the call-site patch succeeded, so a non-zero value
/// always means the hook is in place.
static BARRIER_FLUSH: AtomicUsize = AtomicUsize::new(0);

/// Set by [`install`] when `direct` was asked for (it is the default) but the
/// barrier-flush entry did not match this build: the recorder is then not
/// armed, and the hook (installed for the probe or the comparator) runs the
/// title's own path.
static DIRECT_UNARMED: AtomicBool = AtomicBool::new(false);

/// Whether the hook records the V5 call itself (`direct` asked for and armed).
fn recording() -> bool {
    v21c::direct::is_direct() && !DIRECT_UNARMED.load(Ordering::Acquire)
}

/// The title's `gfx_dispatch(ctx, x, y, z) -> u64`.
type Dispatch = extern "system" fn(u64, u64, u64, u64) -> u64;

fn original() -> Dispatch {
    // SAFETY: `ORIGINAL` holds the entry's address, stored before the call was
    // patched to reach this hook.
    unsafe { std::mem::transmute::<usize, Dispatch>(ORIGINAL.load(Ordering::Acquire)) }
}

/// Reads the dispatch's payload from `ctx`. It must run before the title's own
/// `gfx_dispatch`, which consumes what it reads.
fn read_direct(ctx: u64, groups: [u32; 3]) -> Result<Direct, DirectRefusal> {
    v21c::reader::read_direct(ctx, IMAGE_BASE.load(Ordering::Acquire), groups)
}

/// Flushes the barriers the title queued for this dispatch, then records
/// `direct` on larp's host list.
///
/// If the recorder refuses after the flush, the caller runs the title's own
/// `gfx_dispatch`. The flush is the title's own function for these barriers,
/// and it empties the count read here, so the original then finds none queued
/// and records none a second time: the barriers are recorded once, before the
/// dispatch, either way.
fn flush_and_record(ctx: u64, direct: &Direct) -> Result<(), DirectRefusal> {
    let barriers = v21c::reader::queued_barriers(ctx).ok_or(DirectRefusal::BarrierCountRead)?;
    if barriers != 0 {
        let flush_addr = BARRIER_FLUSH.load(Ordering::Acquire);
        if flush_addr == 0 {
            return Err(DirectRefusal::NoBarrierFlush);
        }
        // SAFETY: `flush_addr` was verified by `BarrierFlush::find` against the
        // title image `install` was given, and it stays valid for the process:
        // `install` runs once, before any title thread, and the title image is
        // never unmapped or remapped while the process runs, so the address and
        // `IMAGE_BASE` always belong to the same image. `ctx` is owned by the
        // calling title thread.
        unsafe { v21c::reader::BarrierFlush::from_raw(flush_addr).flush(ctx) };
    }
    // An `Ok` whose `Dispatch` never reached a host list is `Lost`: the caller
    // counts it and runs the original, like a refusal.
    v21c::direct::checked(v21c::direct::dispatch(direct))
}

fn try_direct(ctx: u64, groups: [u32; 3]) -> Result<(), DirectRefusal> {
    let direct = read_direct(ctx, groups)?;
    flush_and_record(ctx, &direct)
}

/// A panic in the recorder is a refusal: the original then runs, and the frame
/// keeps its dispatch.
fn guarded<T>(f: impl FnOnce() -> Result<T, DirectRefusal>) -> Result<T, DirectRefusal> {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(Err(DirectRefusal::RecordFailed("panicked")))
}

/// Core orchestration for [`compare_direct`], parameterized so unit tests can
/// pin the V21b `First`/`Second` window lifecycle on refused reads, refused
/// records, and panics without a live title image.
fn compare_direct_with<D, R, F, O, E, L>(
    seq: u64,
    read_fn: R,
    mut record_fn: F,
    mut original_fn: O,
    mut enter: E,
    mut leave: L,
) -> (u64, Result<u64, DirectRefusal>)
where
    R: FnOnce() -> Result<D, DirectRefusal>,
    F: FnMut(&D) -> Result<(), DirectRefusal>,
    O: FnMut() -> u64,
    E: FnMut(Site, PassRun, u64),
    L: FnMut(),
{
    let started = Instant::now();
    let read = guarded(read_fn);
    let read_ns = started.elapsed().as_nanos() as u64;

    enter(Site::V5, PassRun::First, seq);
    let first = original_fn();
    leave();

    let recorded = match read {
        Ok(direct) => {
            enter(Site::V5, PassRun::Second, seq);
            let started = Instant::now();
            let _ = v21c::direct::take_compare_ns();
            let outcome = guarded(|| record_fn(&direct)).map(|()| {
                let spent = started.elapsed().as_nanos() as u64;
                // The comparator's own work (poison and capture) is not the recorder's cost.
                read_ns + spent.saturating_sub(v21c::direct::take_compare_ns())
            });
            // Close the `Second` capture window before any fallback runs so a
            // refused or panicked call never captures larp's fallback path as
            // `Second` and cannot count a larp-vs-larp pair as `same`.
            leave();
            outcome
        }
        Err(why) => Err(why),
    };
    match recorded {
        Ok(ns) => (first, Ok(ns)),
        Err(why) => {
            let second = original_fn();
            (second, Err(why))
        }
    }
}

/// `direct` and V21b's comparator together: larp's path first (the reference),
/// the recorder second, both captured for the byte comparison.
fn compare_direct(ctx: u64, x: u64, y: u64, z: u64) -> u64 {
    let groups = [x as u32, y as u32, z as u32];
    v21b::note_hook_call(Site::V5);
    let seq = v21b::next_call_seq(Site::V5);
    // The payload is read before the first run, which consumes the context.
    let (result, outcome) = compare_direct_with(
        seq,
        || read_direct(ctx, groups),
        |direct| flush_and_record(ctx, direct),
        || {
            v21c::site_enter();
            let _v35_owner = larp_hle::v35::on().then(larp_hle::v35::acquire_owner); // porto: V35
            let r = original()(ctx, x, y, z);
            v21c::site_leave();
            r
        },
        v21b::enter_run,
        v21b::leave_run,
    );
    match outcome {
        Ok(ns) => v21c::direct::note_recorded(ns),
        Err(why) => v21c::direct::note_refused(why),
    }
    result
}

extern "system" fn hook(ctx: u64, x: u64, y: u64, z: u64) -> u64 {
    v21c::note_site([x, y, z]);
    if v21c::on() {
        // Before the original, which consumes what it reads. A failed read only
        // counts under its check's name; the call goes on the same way.
        let base = IMAGE_BASE.load(Ordering::Acquire);
        match v21c::reader::read(ctx, base) {
            Ok(_) => v21c::note_context_read(Ok(())),
            Err(f) => v21c::note_context_read(Err(f.name())),
        }
    }
    let v5_pass = [x, y, z] == v21c::SITE_GROUPS;
    if v5_pass && recording() {
        if v21b::is_armed(Site::V5) {
            return compare_direct(ctx, x, y, z);
        }
        let started = Instant::now();
        match guarded(|| try_direct(ctx, [x as u32, y as u32, z as u32])) {
            Ok(()) => {
                v21c::direct::note_recorded(started.elapsed().as_nanos() as u64);
                // Safe at this call site: the title's next instruction overwrites the return register.
                return 0;
            }
            Err(why) => v21c::direct::note_refused(why),
        }
    } else if v5_pass && v21c::direct::is_time() {
        let started = Instant::now();
        v21c::site_enter();
        let _v35_owner = larp_hle::v35::on().then(larp_hle::v35::acquire_owner); // porto: V35
        let result = original()(ctx, x, y, z);
        v21c::site_leave();
        v21c::direct::note_original(started.elapsed().as_nanos() as u64);
        return result;
    }
    let original = original();
    v21c::site_enter();
    let _v35_owner = larp_hle::v35::on().then(larp_hle::v35::acquire_owner); // porto: V35
    // With the recorder on, only the V5 pass is compared (above), so that every
    // V5 comparison is one the recorder took part in.
    let result = if v21b::is_armed(Site::V5) && !recording() {
        v21b::note_hook_call(Site::V5);
        let seq = v21b::next_call_seq(Site::V5);
        v21b::enter_run(Site::V5, PassRun::First, seq);
        let _first = original(ctx, x, y, z);
        v21b::leave_run();
        v21b::enter_run(Site::V5, PassRun::Second, seq);
        let second = original(ctx, x, y, z);
        v21b::leave_run();
        second
    } else {
        original(ctx, x, y, z)
    };
    v21c::site_leave();
    result
}

/// Patches the title's call to `gfx_dispatch` so it reaches the hook when
/// `LARP_V21C_PROBE=1`, `LARP_V21C_PASS=direct|time` or `LARP_V21B_COMPARE=1`
/// is on (one shared patch per AGENTS.md rule 10), and only when the bytes
/// around the site match the reference build. Otherwise it logs why and
/// changes nothing.
///
/// # Safety
/// `base` is the mapped title image, `image_len` bytes long, and no title
/// thread runs yet (the write over the call is not atomic).
pub unsafe fn install(base: usize, image_len: usize) {
    let v21c_on = v21c::on();
    let mut direct_on = v21c::direct::on();
    let v21b_on = v21b::on();
    if !v21b_on {
        tracing::info!(
            "v21b compare: off (LARP_V21B_COMPARE is not 1; nothing installed or allocated)"
        );
    }
    if !direct_on {
        tracing::info!("V21c direct: off (LARP_V21C_PASS=0, or not direct or time)");
    }
    if !v21c_on && !direct_on && !v21b_on {
        tracing::info!("V21c probe: off (LARP_V21C_PROBE is not 1)");
        return;
    }
    // Check site bytes directly via `v21c::site_ok` so `LARP_V21B_COMPARE=1` or
    // `LARP_V21C_PASS` alone arms without requiring `LARP_V21C_PROBE=1` (while
    // still keeping V21c's own `on()` check untouched for standalone V21c callers).
    // SAFETY: the mapped image, as this function's contract.
    if !unsafe { v21c::site_ok(base, image_len) } {
        if v21c_on {
            tracing::info!("V21c probe: armed=no");
        }
        if direct_on {
            tracing::info!("V21c direct: armed=no");
        }
        if v21b_on {
            tracing::info!("v21b compare: site=v5 armed=no (site bytes did not match)");
        }
        return;
    }
    let flush = if direct_on {
        // SAFETY: `base` and `image_len` cover the mapped title image.
        unsafe { v21c::reader::BarrierFlush::find(base, image_len) }
    } else {
        None
    };
    // `direct` is on by default: on a build whose barrier-flush entry is not
    // the one the recorder was written for, it stays unarmed and says so, and
    // if nothing else asked for the site, the call is not patched at all.
    if direct_on && v21c::direct::is_direct() && flush.is_none() {
        tracing::warn!(
            "V21c direct: the barrier-flush entry does not match this build; not armed"
        );
        tracing::info!("V21c direct: armed=no");
        DIRECT_UNARMED.store(true, Ordering::Release);
        direct_on = false;
        if !v21c_on && !v21b_on {
            return;
        }
    }
    IMAGE_BASE.store(base, Ordering::Release);
    ORIGINAL.store(base + v21c::DISPATCH_RVA as usize, Ordering::Release);
    let site = base + v21c::CALL_SITE_RVA as usize;
    let old = v21c::expected_call_bytes();
    // SAFETY: `site` is the mapped call that `site_ok` just matched to `old`; the
    // hook has the entry's signature and lives for the process; no title
    // thread runs yet.
    if let Err(e) = unsafe { larp_loader::call_site(site, &old, hook as *const () as usize) } {
        if v21c_on {
            tracing::warn!("V21c probe: call-site patch failed ({e}); not armed");
            tracing::info!("V21c probe: armed=no");
        }
        if direct_on {
            tracing::warn!("V21c direct: call-site patch failed ({e}); not armed");
            tracing::info!("V21c direct: armed=no");
        }
        if v21b_on {
            tracing::warn!("v21b compare: call-site patch failed ({e}); site=v5 not armed");
        }
        return;
    }
    // Only now that the hook is in place, so the flush address and the patch
    // cannot disagree.
    BARRIER_FLUSH.store(flush.map_or(0, |f| f.as_raw()), Ordering::Release);
    if v21c_on {
        tracing::info!("{}", v21c::armed_line(site));
        if let Err(e) = std::thread::Builder::new()
            .name("v21c-report".into())
            .spawn(report)
        {
            tracing::warn!("V21c probe: reporter thread not started ({e})");
        }
    }
    if v21b_on && v21b::arm(Site::V5) {
        v21b::set_armed(Site::V5, true);
        tracing::info!(
            site = "v5",
            rva = format_args!("+{:#x}", v21c::CALL_SITE_RVA),
            "v21b compare: armed at shared V21c call site"
        );
        if let Err(e) = std::thread::Builder::new()
            .name("v21b-report".into())
            .spawn(report_v21b)
        {
            tracing::warn!("v21b compare: reporter thread not started ({e})");
        }
    }
    if direct_on {
        let mode_str = match v21c::direct::mode() {
            Some(v21c::direct::Mode::Direct) => "direct",
            Some(v21c::direct::Mode::Time) => "time",
            None => "off",
        };
        let controls = v21c::direct::controls();
        let has_flush = BARRIER_FLUSH.load(Ordering::Acquire) != 0;
        tracing::info!(
            "V21c direct: armed=yes mode={mode_str} site={site:#x} (title+{:#x}) target=title+{:#x} barrier_flush={has_flush} wrong_output={} new_tables={} compare={}",
            v21c::CALL_SITE_RVA,
            v21c::DISPATCH_RVA,
            controls.wrong_output,
            controls.new_tables,
            v21b::is_armed(Site::V5),
        );
        if let Err(e) = std::thread::Builder::new()
            .name("v21c-direct-report".into())
            .spawn(report_direct)
        {
            tracing::warn!("V21c direct: reporter thread not started ({e})");
        }
    }
}

fn report_v21b() {
    loop {
        std::thread::sleep(Duration::from_secs(WINDOW_SECS));
        if v21b::is_armed(Site::V5) {
            v21b::report(Site::V5);
        }
        if v21b::is_armed(Site::V6) {
            v21b::report(Site::V6);
        }
    }
}

/// Logs one line per [`WINDOW_SECS`], each window with its own counts.
///
/// Waits until the clock is open (the first Present after the first call
/// through the site). Then, once per [`WINDOW_SECS`], it asks the next Present
/// to close the window, and logs only the window that Present closed, so the
/// calls and the frames belong to the same Presents. The clock starts at the
/// first Present after the first call through the site, so boot and menu are
/// excluded by construction for the call count; the judged window is the first
/// whole window that starts after the street screenshot (done by procedure). A
/// final partial window is not printed by this probe (no shutdown hook).
fn report() {
    while !v21c::clock_open() {
        std::thread::sleep(Duration::from_millis(250));
    }
    let mut window = 0u64;
    loop {
        std::thread::sleep(Duration::from_secs(WINDOW_SECS));
        v21c::request_close();
        let closed = loop {
            if let Some(closed) = v21c::take_closed() {
                break closed;
            }
            std::thread::sleep(Duration::from_millis(250));
        };
        window += 1;
        tracing::info!("{}", v21c::report_line(window, &closed));
    }
}

fn report_direct() {
    while !v21c::direct::has_activity() {
        std::thread::sleep(Duration::from_millis(250));
    }
    loop {
        std::thread::sleep(Duration::from_secs(WINDOW_SECS));
        if let Some(line) = v21c::direct::take_report_line() {
            tracing::info!("{line}");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use larp_hle::v21b::{compare, Compared, PairQueue, PassRun, Site};
    use larp_hle::v21c::reader::DirectRefusal;

    use super::compare_direct_with;

    #[test]
    fn refused_read_in_compare_mode_adds_no_same() {
        let active: RefCell<Option<(Site, PassRun, u64)>> = RefCell::new(None);
        let queue: RefCell<PairQueue<Vec<u8>>> = RefCell::new(PairQueue::new());
        let seen_runs: RefCell<Vec<Option<(Site, PassRun, u64)>>> = RefCell::new(Vec::new());

        let (ret, outcome) = compare_direct_with(
            1,
            || Err::<(), _>(DirectRefusal::Shape),
            |()| unreachable!("record_fn must not run when read refuses"),
            || {
                let tag = *active.borrow();
                seen_runs.borrow_mut().push(tag);
                if let Some((site, run, s)) = tag {
                    assert!(queue
                        .borrow_mut()
                        .push(1, site, run, s, Some(vec![1, 2, 3, 4])));
                }
                42
            },
            |site, run, s| *active.borrow_mut() = Some((site, run, s)),
            || *active.borrow_mut() = None,
        );

        assert_eq!(ret, 42);
        assert_eq!(outcome, Err(DirectRefusal::Shape));
        assert_eq!(
            seen_runs.into_inner(),
            vec![Some((Site::V5, PassRun::First, 1)), None]
        );
        assert_eq!(*active.borrow(), None);

        let (_, ok_outcome) = compare_direct_with(
            2,
            || Ok(()),
            |()| {
                if let Some((site, run, s)) = *active.borrow() {
                    assert!(queue
                        .borrow_mut()
                        .push(1, site, run, s, Some(vec![1, 2, 3, 4])));
                }
                Ok(())
            },
            || {
                if let Some((site, run, s)) = *active.borrow() {
                    assert!(queue
                        .borrow_mut()
                        .push(1, site, run, s, Some(vec![1, 2, 3, 4])));
                }
                7
            },
            |site, run, s| *active.borrow_mut() = Some((site, run, s)),
            || *active.borrow_mut() = None,
        );
        assert!(ok_outcome.is_ok());

        let mut q = queue.into_inner();
        q.mark_submitted(1, 1);
        let ready = q.drain_ready(1);
        assert_eq!(ready.len(), 2);
        assert_eq!(ready[0], (Site::V5, None, None));
        let (_, left, right) = &ready[1];
        assert_eq!(
            compare(left.as_ref().unwrap(), right.as_ref().unwrap()),
            Compared::Same
        );
    }

    #[test]
    fn refused_record_and_panic_leave_run_before_fallback() {
        let active: RefCell<Option<(Site, PassRun, u64)>> = RefCell::new(None);
        let queue: RefCell<PairQueue<Vec<u8>>> = RefCell::new(PairQueue::new());

        let seen_1: RefCell<Vec<Option<(Site, PassRun, u64)>>> = RefCell::new(Vec::new());
        let record_tag_1: RefCell<Option<(Site, PassRun, u64)>> = RefCell::new(None);
        let (_, out_1) = compare_direct_with(
            1,
            || Ok(()),
            |()| {
                *record_tag_1.borrow_mut() = *active.borrow();
                Err(DirectRefusal::ListClosed)
            },
            || {
                let tag = *active.borrow();
                seen_1.borrow_mut().push(tag);
                if let Some((site, run, s)) = tag {
                    assert!(queue.borrow_mut().push(1, site, run, s, Some(vec![5, 6])));
                }
                11
            },
            |site, run, s| *active.borrow_mut() = Some((site, run, s)),
            || *active.borrow_mut() = None,
        );
        assert_eq!(out_1, Err(DirectRefusal::ListClosed));
        assert_eq!(*record_tag_1.borrow(), Some((Site::V5, PassRun::Second, 1)));
        assert_eq!(
            seen_1.into_inner(),
            vec![Some((Site::V5, PassRun::First, 1)), None]
        );
        assert_eq!(*active.borrow(), None);

        let seen_2: RefCell<Vec<Option<(Site, PassRun, u64)>>> = RefCell::new(Vec::new());
        let record_tag_2: RefCell<Option<(Site, PassRun, u64)>> = RefCell::new(None);
        let (_, out_2) = compare_direct_with(
            2,
            || Ok(()),
            |()| {
                *record_tag_2.borrow_mut() = *active.borrow();
                panic!("boom");
            },
            || {
                let tag = *active.borrow();
                seen_2.borrow_mut().push(tag);
                if let Some((site, run, s)) = tag {
                    assert!(queue.borrow_mut().push(1, site, run, s, Some(vec![5, 6])));
                }
                22
            },
            |site, run, s| *active.borrow_mut() = Some((site, run, s)),
            || *active.borrow_mut() = None,
        );
        assert_eq!(out_2, Err(DirectRefusal::RecordFailed("panicked")));
        assert_eq!(*record_tag_2.borrow(), Some((Site::V5, PassRun::Second, 2)));
        assert_eq!(
            seen_2.into_inner(),
            vec![Some((Site::V5, PassRun::First, 2)), None]
        );
        assert_eq!(*active.borrow(), None);

        let (_, out_3) = compare_direct_with(
            3,
            || Ok(()),
            |()| {
                if let Some((site, run, s)) = *active.borrow() {
                    assert!(queue.borrow_mut().push(1, site, run, s, Some(vec![5, 6])));
                }
                Ok(())
            },
            || {
                if let Some((site, run, s)) = *active.borrow() {
                    assert!(queue.borrow_mut().push(1, site, run, s, Some(vec![5, 6])));
                }
                33
            },
            |site, run, s| *active.borrow_mut() = Some((site, run, s)),
            || *active.borrow_mut() = None,
        );
        assert!(out_3.is_ok());

        let mut q = queue.into_inner();
        q.mark_submitted(1, 1);
        let ready = q.drain_ready(1);
        assert_eq!(ready.len(), 3);
        assert_eq!(ready[0], (Site::V5, None, None));
        assert_eq!(ready[1], (Site::V5, None, None));
        let (_, left, right) = &ready[2];
        assert_eq!(
            compare(left.as_ref().unwrap(), right.as_ref().unwrap()),
            Compared::Same
        );
    }

    #[test]
    fn recorded_call_in_compare_mode_pairs_first_and_second() {
        let active: RefCell<Option<(Site, PassRun, u64)>> = RefCell::new(None);
        let queue: RefCell<PairQueue<Vec<u8>>> = RefCell::new(PairQueue::new());
        let mut original_calls = 0u32;

        let (ret, outcome) = compare_direct_with(
            7,
            || Ok(()),
            |()| {
                assert_eq!(*active.borrow(), Some((Site::V5, PassRun::Second, 7)));
                assert!(queue.borrow_mut().push(
                    1,
                    Site::V5,
                    PassRun::Second,
                    7,
                    Some(vec![9, 8, 7])
                ));
                Ok(())
            },
            || {
                original_calls += 1;
                let (site, run, s) = active.borrow().expect("original runs inside First");
                assert!(queue
                    .borrow_mut()
                    .push(1, site, run, s, Some(vec![9, 8, 7])));
                99
            },
            |site, run, s| *active.borrow_mut() = Some((site, run, s)),
            || *active.borrow_mut() = None,
        );

        assert_eq!(ret, 99);
        assert_eq!(original_calls, 1);
        assert!(outcome.is_ok());
        assert_eq!(*active.borrow(), None);

        let mut q = queue.into_inner();
        q.mark_submitted(1, 1);
        let ready = q.drain_ready(1);
        assert_eq!(ready.len(), 1);
        let (site, left, right) = &ready[0];
        assert_eq!(*site, Site::V5);
        assert_eq!(
            compare(left.as_ref().unwrap(), right.as_ref().unwrap()),
            Compared::Same
        );
    }
}
