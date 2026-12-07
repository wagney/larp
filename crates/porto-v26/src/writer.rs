//! V26 step 2 (moesuito-dev/porto#659): the game-save write off the caller's
//! thread, behind `LARP_V26_SAVE_WRITER` (off unless `1`).
//!
//! Step 1 measured it: a title thread blocks for 14–37 ms on every autosave,
//! uncontended, once a minute (machine L, SSD). This moves that work to one
//! writer thread and one queue, in submission order.
//!
//! What does **not** move: the write itself. The writer runs
//! `Update::submit` unchanged — the saves lock, the quota, the disk check,
//! `commit`'s write → `sync_all` → rename, and the old version's removal. Only
//! the thread it runs on changes, so the crash-safety order is the one the
//! module already documents, not a second one to keep in step.
//!
//! Three rules from the task file that shape the code here:
//!
//! - **The update handle can go away at once.** `close_update` frees the
//!   `Update` as soon as the submit returns, so a job owns a copy of the
//!   changes; it never points at the title's handle.
//! - **A read after a write sees it.** `saves_lock` alone does **not** give
//!   this: a caller can queue a save and read before the writer has entered
//!   `Update::submit`, and the reader wins the lock. Every read-like call on a
//!   provider therefore calls [`drain`] first, which waits until the jobs
//!   queued before it have been written — **with no timeout**, for the reason
//!   [`drain`] gives.
//! - **On close the title gets 1 s.** [`drain_all`] runs from the lifecycle's
//!   suspend path, bounded by the same second; past it the process ends with
//!   the previous version (as today).
//!
//! **One thread, never one per save.** The title's call is begun by
//! `submit_async` with `xasync::pending_external` and stays pending; the job
//! carries the block and identity, and the writer completes that same call
//! with `XAsyncComplete` after `Update::submit` returns. Nothing here spawns a
//! thread to wait on a result.
//!
//! Off, nothing here is called: `submit_async` runs the submit inline, byte
//! for byte the path step 1 measured.

use std::collections::VecDeque;
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// The switch that turns the writer on.
pub const SWITCH: &str = "LARP_V26_SAVE_WRITER";

/// The switch's state, said once at startup: a run whose saves never happen
/// must not read like a run with the writer off.
pub fn enabled_line() -> &'static str {
    if on() {
        "V26 writer: on"
    } else {
        "V26 writer: off (inert)"
    }
}

/// Whether the writer is on. Off, `submit_async` keeps today's inline path.
#[inline]
pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var(SWITCH).is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!(
                "V26 writer ({SWITCH}): the game-save write runs on one writer thread, in submission order"
            );
        }
        on
    })
}

/// One submit, owned by the queue.
pub struct Job {
    pub name: String,
    pub dir: std::path::PathBuf,
    pub display: Option<String>,
    pub changes: Vec<(String, Option<Vec<u8>>)>,
    /// The async call the caller begun and left pending: its block and the
    /// identity the title passes to `XAsyncGetResult`. The writer completes it.
    pub block: usize,
    pub identity: usize,
}

/// No write function was wired: a bug, and a failed save rather than a
/// silently missing one.
pub const E_UNWRITTEN: i32 = 0x8000_4005u32 as i32;

/// How long [`drain_all`] waits on close. Inside the title's one-second
/// suspend deadline.
pub const DRAIN_LIMIT: Duration = Duration::from_millis(900);

struct State {
    queue: VecDeque<Job>,
    /// Jobs ever queued, and jobs written. `queue.len() + finished` is **not**
    /// monotonic: the writer pops a job before it counts it written, so a
    /// drain taken in that window would wait for nothing. `submitted` only
    /// grows and is what a drain compares against.
    submitted: u64,
    finished: u64,
    /// Set when the writer thread refused to start: every submit then runs
    /// inline rather than being silently lost.
    broken: bool,
}

fn state() -> &'static Mutex<State> {
    static S: OnceLock<Mutex<State>> = OnceLock::new();
    S.get_or_init(|| {
        Mutex::new(State {
            queue: VecDeque::new(),
            submitted: 0,
            finished: 0,
            broken: false,
        })
    })
}

fn wake() -> &'static Condvar {
    static W: OnceLock<Condvar> = OnceLock::new();
    W.get_or_init(Condvar::new)
}

fn lock() -> std::sync::MutexGuard<'static, State> {
    state().lock().unwrap_or_else(|e| e.into_inner())
}

/// How a job's write is run, and how its call is completed. Wired by
/// `xgamesave`, because `Update::submit` lives in larp's private module.
///
/// Behind a mutex rather than a `OnceLock` so a test can wire its own function
/// and the next test can wire another: the real wire happens once, before any
/// job exists, so the lock is uncontended in a run.
static HOOKS: Mutex<Hooks> = Mutex::new(Hooks {
    run: None,
    complete: None,
});

struct Hooks {
    run: Option<fn(&Job) -> i32>,
    complete: Option<fn(usize, usize, i32)>,
}

/// Tells this crate how to run a queued save and how to complete its call.
pub fn wire(run: fn(&Job) -> i32, complete: fn(usize, usize, i32)) {
    let mut h = HOOKS.lock().unwrap_or_else(|e| e.into_inner());
    h.run = Some(run);
    h.complete = Some(complete);
}

fn run_job(job: &Job) -> i32 {
    HOOKS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .run
        .map_or(E_UNWRITTEN, |run| run(job))
}

fn complete_job(job: &Job, hr: i32) {
    let complete = HOOKS.lock().unwrap_or_else(|e| e.into_inner()).complete;
    match complete {
        Some(complete) => complete(job.block, job.identity, hr),
        // Nothing to complete it with: the save was written and the title will
        // wait for a call that never resolves. Logged, never silent.
        None => {
            tracing::warn!("V26 writer: no completion wired; a save's async call cannot finish")
        }
    }
}

/// Queues `job` and returns whether it was taken. `false`: the writer is off
/// or its thread refused to start, and the caller runs the submit inline.
pub fn queue(job: Job) -> bool {
    if !on() {
        return false;
    }
    enqueue(job)
}

/// [`queue`] without the switch, for a test of the queue's own ordering.
fn enqueue(job: Job) -> bool {
    start();
    let mut s = lock();
    if s.broken {
        return false;
    }
    s.queue.push_back(job);
    s.submitted += 1;
    drop(s);
    wake().notify_one();
    true
}

/// Runs the writer thread, once. A thread that will not start marks the state
/// broken so every submit after it runs inline rather than being lost.
fn start() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        let spawned = std::thread::Builder::new()
            .name("porto-v26-save".into())
            .spawn(|| {
                let mut s = lock();
                loop {
                    while let Some(job) = s.queue.pop_front() {
                        drop(s);
                        // `run` is the title's own `Update::submit`, so it can
                        // panic. Without this catch the thread dies with
                        // `finished` not advanced, and `drain` -- which has no
                        // timeout, by design -- waits for ever on every read
                        // that follows. A panicked write leaves the previous
                        // version, the same as one cut by the close deadline,
                        // and the queue is marked broken so later submits run
                        // inline rather than queue behind a dead thread.
                        let hr = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_job(&job)))
                            .unwrap_or_else(|_| {
                                tracing::warn!(
                                    "V26 writer: the title's write panicked; the previous version stands and later saves run inline"
                                );
                                mark_broken();
                                E_UNWRITTEN
                            });
                        // Counted as written before the call is completed:
                        // `finished` means "`Update::submit` returned", and
                        // `complete_job` runs the title's `XAsyncComplete`,
                        // which can run its completion routine on this thread
                        // (an immediate completion port, or the queue lookup's
                        // fallback). A routine that reads a save reaches
                        // `drain`, which waits for this very count: raised
                        // after the completion, the writer waited on itself and
                        // every later save and read hung.
                        s = lock();
                        s.finished += 1;
                        drop(s);
                        wake().notify_all();
                        // The writer completes the call the caller begun. The
                        // flag marks this thread as the writer for the whole of
                        // it: a completion routine that reads a save lands in
                        // `wait_for_queued` here, and must not wait for jobs
                        // queued behind this one.
                        WRITING.with(|w| w.set(true));
                        complete_job(&job, hr);
                        WRITING.with(|w| w.set(false));
                        s = lock();
                    }
                    s = wake().wait(s).unwrap_or_else(|e| e.into_inner());
                }
            });
        if spawned.is_err() {
            mark_broken();
            tracing::warn!(
                "V26 writer: the thread did not start; every save runs on the caller's thread as before"
            );
        }
    });
}

/// Every save after this runs inline rather than queue behind a thread that is
/// not there (it did not start, or its last job panicked).
/// Set while the writer thread is running a job, so a completion routine that
/// reaches [`drain`] on this thread does not wait for a job only it can write.
thread_local! {
    static WRITING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn mark_broken() {
    lock().broken = true;
}

/// Waits until every job queued **before this call** has been written. Every
/// read-like call on a provider calls this first.
///
/// **No timeout.** A read must not see the version a queued write is about to
/// replace, and `finished` rises only after `Update::submit` returned, so
/// waiting on it covers the job the writer already popped as well as the ones
/// still queued. A barrier that expired would sometimes hand out the old
/// bytes, which is worse than a read that waits for a save.
pub fn drain() {
    if on() {
        wait_for_queued();
    }
}

/// [`drain`] without the switch: the barrier itself, which the ordering test
/// drives directly because the switch is read once per process.
fn wait_for_queued() {
    // The writer cannot wait for itself. `complete_job` runs the title's
    // `XAsyncComplete`, whose completion routine may read a save; that read
    // calls `drain`, whose target is `s.submitted` — which includes jobs still
    // queued that only this thread can write. The writer would block on
    // itself and every later save and read would hang. The jobs before the one
    // just written are already `finished`, so on this thread there is nothing
    // to wait for.
    if WRITING.with(std::cell::Cell::get) {
        return;
    }
    let mut s = lock();
    let target = s.submitted;
    while s.finished < target {
        s = wake().wait(s).unwrap_or_else(|e| e.into_inner());
    }
}

/// Runs the queued jobs and returns once they are written, or once the close
/// deadline passes. Called from the title's suspend path.
///
/// **Bounded, unlike [`drain`]:** the title gets one second on close, and a
/// write cut by it leaves the previous version, which is what the task file
/// asks for. A read may wait; a process may not.
pub fn drain_all() {
    if !on() {
        return;
    }
    if !wait_for_queued_until(Instant::now() + DRAIN_LIMIT) {
        tracing::warn!(
            "V26 writer: close waited {DRAIN_LIMIT:?}; a queued save is left unwritten and the previous version stays"
        );
    }
}

/// [`drain_all`] without the switch: waits until every job queued before this
/// call has been written, or until `deadline`. `true` when they were written,
/// `false` when the deadline came first. The close-drain test drives this,
/// because the switch is read once per process.
fn wait_for_queued_until(deadline: Instant) -> bool {
    let mut s = lock();
    let target = s.submitted;
    while s.finished < target {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return false;
        }
        let (guard, _) = wake()
            .wait_timeout(s, left)
            .unwrap_or_else(|e| e.into_inner());
        s = guard;
    }
    true
}

/// The queue's length, for a test.
pub fn queued() -> usize {
    lock().queue.len()
}

/// Runs `f` with the queue marked broken, which is what a writer thread that
/// will not start does, and restores the previous state afterwards: the flag
/// is process-wide, so a test that left it set would break every test after
/// it that queues a job.
#[doc(hidden)]
pub fn with_broken_queue<T>(f: impl FnOnce() -> T) -> T {
    let was = std::mem::replace(&mut lock().broken, true);
    let out = f();
    lock().broken = was;
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn serial() -> std::sync::MutexGuard<'static, ()> {
        // The writer's state is process-wide: one test at a time that touches it.
        static L: std::sync::Mutex<()> = std::sync::Mutex::new(());
        L.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[test]
    fn the_switch_is_on_only_for_one() {
        let parse = |v: Option<&str>| v.is_some_and(|v| v.trim() == "1");
        for off in [None, Some("0"), Some("on"), Some(""), Some("yes")] {
            assert!(!parse(off), "{off:?}");
        }
        assert!(parse(Some("1")));
        assert!(parse(Some(" 1 ")));
    }

    #[test]
    fn the_boot_line_tells_off_from_on_with_no_save() {
        let line = enabled_line();
        assert!(
            line == "V26 writer: on" || line.contains("off"),
            "the boot line names the state: {line}"
        );
    }

    #[test]
    fn a_drain_with_nothing_queued_returns_at_once() {
        // The barrier must not cost a frame when no save is pending.
        let before = Instant::now();
        drain();
        assert!(before.elapsed() < DRAIN_LIMIT / 4, "an empty drain waited");
    }

    #[test]
    fn the_close_limit_is_inside_the_titles_second() {
        assert!(DRAIN_LIMIT < Duration::from_secs(1));
    }
}

#[cfg(test)]
mod ordering_tests {
    //! The test the task file names: a read that follows a queued submit sees
    //! the write. It checks the BARRIER, not a ticket -- a test that waited on
    //! something the caller holds would pass with no drain at all.
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    static SLOW: AtomicBool = AtomicBool::new(false);
    static DONE: AtomicUsize = AtomicUsize::new(0);

    fn slow_write(_: &Job) -> i32 {
        while SLOW.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(2));
        }
        DONE.fetch_add(1, Ordering::SeqCst);
        0
    }

    fn counter(_: usize, _: usize, _: i32) {}

    fn job() -> Job {
        Job {
            name: "probe".into(),
            dir: std::path::PathBuf::from("unused"),
            display: None,
            changes: Vec::new(),
            block: 0,
            identity: 0,
        }
    }

    #[test]
    fn a_read_after_a_submit_waits_for_the_write() {
        let _g = super::tests::serial();
        wire(slow_write, counter);
        DONE.store(0, Ordering::SeqCst);
        SLOW.store(true, Ordering::SeqCst);
        assert!(enqueue(job()), "the writer starts");
        // Let the writer pick the job up and enter the write, so the read is
        // issued while it is in flight -- the window `saves_lock` cannot cover.
        std::thread::sleep(Duration::from_millis(30));
        SLOW.store(false, Ordering::SeqCst);
        wait_for_queued();
        assert_eq!(
            DONE.load(Ordering::SeqCst),
            1,
            "the barrier returned before the queued write ran"
        );
    }
}

#[cfg(test)]
mod fallback_tests {
    //! The case the reviewer found: the caller's call is already begun and
    //! pending when `queue` refuses, so the caller must COMPLETE that call and
    //! not begin a second one. `XAsyncBegin` refuses a block that is in
    //! flight, so a re-begin leaves the title waiting for ever.
    use super::*;

    #[test]
    fn a_refused_queue_leaves_the_call_to_be_completed_by_the_caller() {
        let _g = super::tests::serial();
        let job = Job {
            name: "probe".into(),
            dir: std::path::PathBuf::from("unused"),
            display: None,
            changes: Vec::new(),
            block: 0,
            identity: 0,
        };
        // What a failed writer-thread start does to the queue, scoped so the
        // next test does not inherit it.
        let refused = with_broken_queue(|| enqueue(job));
        assert!(
            !refused,
            "a broken queue refuses the job, so the caller can write it inline"
        );
    }

    #[test]
    fn the_caller_is_told_to_complete_and_not_to_re_begin() {
        // The caller's rule, pinned where it can be: a refused queue means the
        // caller writes inline and calls `XAsyncComplete` on the call it
        // already begun. `xasync::finished` would `XAsyncBegin` a block that is
        // in flight, which `XAsyncBegin` refuses, leaving the title waiting.
        // The caller's code is checked by reading it, which is what this does.
        let src = include_str!("../../larp-hle/src/modules/xgamesave.rs");
        let fallback = src
            .find("The writer refused (its thread did not start)")
            .expect("the fallback comment is where the fix lives");
        let after = &src[fallback..];
        let end = after.find("};").expect("the fallback match arm ends");
        let arm = &after[..end];
        assert!(
            arm.contains("xasync::XAsyncComplete"),
            "the fallback completes the begun call: {arm}"
        );
        assert!(
            !arm.contains("xasync::finished"),
            "the fallback must not begin a second call: {arm}"
        );
    }
}

#[cfg(test)]
mod order_tests {
    //! The task file's "submits to one container applied in order", and the
    //! close drain. Both drive the queue without the switch, which is read
    //! once per process.
    use super::*;
    use std::sync::Mutex as StdMutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn order() -> &'static StdMutex<Vec<String>> {
        static O: OnceLock<StdMutex<Vec<String>>> = OnceLock::new();
        O.get_or_init(|| StdMutex::new(Vec::new()))
    }

    fn record(job: &Job) -> i32 {
        order()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(job.name.clone());
        0
    }

    fn job_named(name: &str) -> Job {
        Job {
            name: name.into(),
            dir: std::path::PathBuf::from("unused"),
            display: None,
            changes: Vec::new(),
            block: 0,
            identity: 0,
        }
    }

    fn ignore(_: usize, _: usize, _: i32) {}

    #[test]
    fn submits_to_one_container_are_applied_in_order() {
        let _g = super::tests::serial();
        wire(record, ignore);
        order().lock().unwrap_or_else(|e| e.into_inner()).clear();
        for i in 0..8 {
            assert!(enqueue(job_named(&format!("blob-{i}"))), "job {i} taken");
        }
        wait_for_queued();
        let got = order().lock().unwrap_or_else(|e| e.into_inner()).clone();
        let want: Vec<String> = (0..8).map(|i| format!("blob-{i}")).collect();
        assert_eq!(got, want, "one writer, submission order");
    }

    #[test]
    fn the_close_drain_returns_once_the_queue_is_written() {
        static SLOW: AtomicUsize = AtomicUsize::new(0);
        fn slow(_: &Job) -> i32 {
            while SLOW.load(Ordering::SeqCst) > 0 {
                std::thread::sleep(Duration::from_millis(2));
            }
            0
        }
        let _g = super::tests::serial();
        wire(slow, ignore);
        SLOW.store(1, Ordering::SeqCst);
        for i in 0..3 {
            assert!(enqueue(job_named(&format!("close-{i}"))));
        }
        // A write slower than the limit: the close drain stops at its limit
        // and says the queue was not written, rather than holding the close.
        let started = Instant::now();
        assert!(
            !wait_for_queued_until(Instant::now() + Duration::from_millis(50)),
            "the close drain returned true with a job still being written"
        );
        assert!(
            started.elapsed() < DRAIN_LIMIT,
            "the close drain waited past its own limit"
        );
        SLOW.store(0, Ordering::SeqCst);
        // `drain_all`'s wait, which the suspend path calls: it must not return
        // with a job still queued.
        assert!(
            wait_for_queued_until(Instant::now() + Duration::from_secs(5)),
            "the close drain gave up on a queue that was being written"
        );
        assert!(queued() == 0, "the close drain left a job queued");
    }

    /// A panic in the title's own `Update::submit` must not leave `drain`
    /// waiting for ever. `run` is foreign code; without the catch the writer
    /// thread dies with `finished` not advanced, and every read after it hangs
    /// (the drain has no timeout, by design). Here a write panics, the queue is
    /// marked broken, and the drain still returns.
    #[test]
    fn a_panicking_write_does_not_hang_the_next_drain() {
        fn boom(_: &Job) -> i32 {
            panic!("the title's submit panicked");
        }
        let _g = super::tests::serial();
        wire(boom, ignore);
        let target = {
            let s = lock();
            assert!(!s.broken, "the queue starts unbroken");
            s.submitted
        };
        assert!(enqueue(job_named("boom")));
        // The wait runs on a worker with a timeout so a regression fails the
        // test rather than hanging it.
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            wait_for_queued();
            let _ = tx.send(());
        });
        let drained = rx.recv_timeout(Duration::from_secs(5)).is_ok();
        assert!(drained, "drain returned after the panicking write");
        assert!(lock().finished > target, "finished advanced past the panic");
        assert!(lock().broken, "the queue is marked broken");
        // And a later submit is refused, so the caller writes it inline.
        assert!(!enqueue(job_named("after")));
        // The flag is process-wide: leaving it set would break every test after
        // this one that queues a job.
        lock().broken = false;
        wire(|_| 0, ignore);
    }
}

#[cfg(test)]
mod completion_tests {
    //! The reviewer's deadlock: `complete_job` runs the title's
    //! `XAsyncComplete`, which may run the title's completion routine on the
    //! writer's own thread. A routine that reads a save reaches `drain`, so the
    //! job must already count as written when the call is completed.
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    static COMPLETED: AtomicBool = AtomicBool::new(false);

    fn write(_: &Job) -> i32 {
        0
    }

    /// A completion routine that refreshes the save list, as a title does
    /// after saving: it reads, so it drains.
    fn complete_and_read(_: usize, _: usize, _: i32) {
        wait_for_queued();
        COMPLETED.store(true, Ordering::SeqCst);
    }

    #[test]
    fn a_completion_routine_that_reads_a_save_does_not_hang_the_writer() {
        let _g = super::tests::serial();
        wire(write, complete_and_read);
        COMPLETED.store(false, Ordering::SeqCst);
        assert!(
            enqueue(Job {
                name: "completion".into(),
                dir: std::path::PathBuf::from("unused"),
                display: None,
                changes: Vec::new(),
                block: 0,
                identity: 0,
            }),
            "the writer takes the job"
        );
        // The test thread's own read, on a worker with a timeout so a
        // regression fails the test rather than hanging the suite.
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            wait_for_queued();
            let _ = tx.send(());
        });
        let drained = rx.recv_timeout(Duration::from_secs(5)).is_ok();
        assert!(
            drained,
            "a read after the save hung: the writer waits on itself in the completion routine"
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while !COMPLETED.load(Ordering::SeqCst) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(
            COMPLETED.load(Ordering::SeqCst),
            "the completion routine's own read never returned"
        );
        wire(write, |_, _, _| {});
    }

    /// The round-3 blocker: a **second** job queued before the first is written.
    /// `wait_for_queued`'s target is `s.submitted`, which includes that second
    /// job — and only the writer thread can write it. A completion routine that
    /// reads while B is queued waited for ever.
    #[test]
    fn a_completion_routine_that_reads_while_another_save_is_queued_does_not_hang() {
        use std::sync::atomic::AtomicUsize;
        static SLOW: AtomicUsize = AtomicUsize::new(0);

        // The first write blocks until the test releases it, so job B is
        // certainly queued when A's completion runs.
        fn slow_first(job: &Job) -> i32 {
            if job.name == "A" {
                while SLOW.load(Ordering::SeqCst) > 0 {
                    std::thread::sleep(Duration::from_millis(2));
                }
            }
            0
        }

        let _g = super::tests::serial();
        wire(slow_first, complete_and_read);
        COMPLETED.store(false, Ordering::SeqCst);
        SLOW.store(1, Ordering::SeqCst);
        assert!(
            enqueue(Job {
                name: "A".into(),
                dir: std::path::PathBuf::from("unused"),
                display: None,
                changes: Vec::new(),
                block: 0,
                identity: 0
            }),
            "the writer takes A"
        );
        // B queued behind A: `submitted` is now 2 while `finished` is 0.
        assert!(
            enqueue(Job {
                name: "B".into(),
                dir: std::path::PathBuf::from("unused"),
                display: None,
                changes: Vec::new(),
                block: 0,
                identity: 0
            }),
            "B is queued behind A"
        );
        // Let A finish, so its completion runs with B still unwritten.
        SLOW.store(0, Ordering::SeqCst);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !COMPLETED.load(Ordering::SeqCst) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(
            COMPLETED.load(Ordering::SeqCst),
            "the completion routine waited for the job queued behind it and hung"
        );
        // And both jobs are written by the end.
        let done = Instant::now() + Duration::from_secs(5);
        while queued() > 0 && Instant::now() < done {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(queued(), 0, "both jobs written");
        wire(write, |_, _, _| {});
    }
}
