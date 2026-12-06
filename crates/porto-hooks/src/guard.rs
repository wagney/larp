//! What a hook does when it fails (piece P24, part of N2; porto#506; spec
//! `final-hooks-and-engine-model` section 4.3).
//!
//! One [`RowGuard`] per row of the table. Every detour entry goes through
//! [`RowGuard::run`]: it catches a Rust panic in the entry and takes the row's
//! failure action, and it makes sure the title's original function runs at
//! most once per call, never twice: exactly once when the row is off or the
//! entry fails (before or after calling it), and not at all when the entry
//! returns without calling it, which is how an entry replaces the original.
//!
//! The guard holds no game data and installs nothing. It does not catch
//! Windows access violations: those are the C side's job (ADR 0033).

use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

/// What a row does when its entry fails.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FailureAction {
    /// Count the failure and forward the current call to the original. The default.
    #[default]
    PassThrough,
    /// As `PassThrough`, and also turn the row off: later calls go straight to
    /// the original without running the entry.
    Disable,
}

/// The original function of one call, handed to the entry. It runs at most once.
pub struct Original<F, R> {
    state: State<F, R>,
}

enum State<F, R> {
    /// Not called yet.
    Ready(F),
    /// Running now (a panic here came from the original, which must not run again).
    Running,
    /// Done, with the value it returned.
    Done(R),
}

impl<F: FnOnce() -> R, R: Copy> Original<F, R> {
    fn new(f: F) -> Self {
        Original {
            state: State::Ready(f),
        }
    }

    /// Runs the original the first time and returns its value. Any later
    /// call returns the same value without running it again.
    pub fn call(&mut self) -> R {
        match std::mem::replace(&mut self.state, State::Running) {
            State::Ready(f) => {
                let value = f();
                self.state = State::Done(value);
                value
            }
            State::Done(value) => {
                self.state = State::Done(value);
                value
            }
            // Only reachable from inside the original itself: the entry did
            // not call it, so there is no value to hand back.
            State::Running => panic!("the original function was re-entered through its own guard"),
        }
    }

    /// Whether the original has run to the end.
    pub fn done(&self) -> bool {
        matches!(self.state, State::Done(_))
    }
}

/// The counters of one row, for the telemetry (read, never written, by the caller).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// Calls that went through the entry and finished.
    pub handled: u64,
    /// Entries that failed (a panic).
    pub failed: u64,
    /// Failed entries whose call went on to the original, once.
    pub passed_through: u64,
    /// Calls forwarded straight to the original because the row is off.
    pub forwarded: u64,
}

/// The runtime state of one row: its failure action, its off flag and its counters.
#[derive(Debug)]
pub struct RowGuard {
    action: FailureAction,
    off: AtomicBool,
    handled: AtomicU64,
    failed: AtomicU64,
    passed_through: AtomicU64,
    forwarded: AtomicU64,
}

impl RowGuard {
    pub fn new(action: FailureAction) -> Self {
        RowGuard {
            action,
            off: AtomicBool::new(false),
            handled: AtomicU64::new(0),
            failed: AtomicU64::new(0),
            passed_through: AtomicU64::new(0),
            forwarded: AtomicU64::new(0),
        }
    }

    pub fn action(&self) -> FailureAction {
        self.action
    }

    /// Whether the row is off: its calls go straight to the original.
    pub fn is_off(&self) -> bool {
        self.off.load(Relaxed)
    }

    /// Turns the row off. The patch and the trampoline stay where they are;
    /// only the entry stops running. Calls already inside it are not touched.
    pub fn turn_off(&self) {
        self.off.store(true, Relaxed);
    }

    pub fn counts(&self) -> Counts {
        Counts {
            handled: self.handled.load(Relaxed),
            failed: self.failed.load(Relaxed),
            passed_through: self.passed_through.load(Relaxed),
            forwarded: self.forwarded.load(Relaxed),
        }
    }

    /// One call of the hooked function.
    ///
    /// `original` is the title's function with this call's arguments bound;
    /// `entry` is our code, which may call it (through the [`Original`] it is
    /// given) or not. The value returned is the one the title gets. The
    /// original runs at most once per call, and exactly once when the row is
    /// off or the entry fails:
    ///
    /// - the row is off: it runs, the entry does not;
    /// - the entry returns: whatever it returned is the value, and the
    ///   original has run once if the entry called it and not at all if it
    ///   did not (the entry replaced it);
    /// - the entry panics before calling the original: the failure is counted
    ///   and the original runs (and the row turns off if its action is `Disable`);
    /// - the entry panics after calling it: the failure is counted, the
    ///   original's value is returned, and the original does not run again;
    /// - the original itself panics: that panic is not ours to contain, and it
    ///   goes on up unchanged (the original is never run a second time).
    pub fn run<F, R, E>(&self, original: F, entry: E) -> R
    where
        F: FnOnce() -> R,
        R: Copy,
        E: FnOnce(&mut Original<F, R>) -> R,
    {
        let mut original = Original::new(original);
        if self.is_off() {
            self.forwarded.fetch_add(1, Relaxed);
            return original.call();
        }
        match catch_unwind(AssertUnwindSafe(|| entry(&mut original))) {
            Ok(value) => {
                self.handled.fetch_add(1, Relaxed);
                value
            }
            Err(payload) => {
                if matches!(original.state, State::Running) {
                    // The panic came out of the original, not out of our entry.
                    resume_unwind(payload);
                }
                self.failed.fetch_add(1, Relaxed);
                if self.action == FailureAction::Disable {
                    self.turn_off();
                }
                let value = original.call();
                self.passed_through.fetch_add(1, Relaxed);
                value
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::panic::resume_unwind;
    use std::sync::atomic::AtomicUsize;
    use std::sync::{Arc, Barrier};

    #[test]
    fn an_entry_that_returns_is_counted_and_the_original_runs_once() {
        let g = RowGuard::new(FailureAction::PassThrough);
        let runs = AtomicUsize::new(0);
        let v = g.run(
            || {
                runs.fetch_add(1, Relaxed);
                7u64
            },
            |orig| orig.call() + 1,
        );
        assert_eq!((v, runs.load(Relaxed)), (8, 1));
        assert_eq!(
            g.counts(),
            Counts {
                handled: 1,
                ..Counts::default()
            }
        );
    }

    #[test]
    fn calling_the_original_twice_runs_it_once() {
        let g = RowGuard::new(FailureAction::PassThrough);
        let runs = AtomicUsize::new(0);
        let v = g.run(
            || {
                runs.fetch_add(1, Relaxed);
                3u32
            },
            |orig| orig.call() + orig.call(),
        );
        assert_eq!((v, runs.load(Relaxed)), (6, 1));
    }

    #[test]
    fn a_panic_before_the_original_passes_the_call_through_once() {
        let g = RowGuard::new(FailureAction::PassThrough);
        let runs = AtomicUsize::new(0);
        let v = {
            g.run(
                || {
                    runs.fetch_add(1, Relaxed);
                    5u64
                },
                |_| resume_unwind(Box::new("entry failed")),
            )
        };
        assert_eq!((v, runs.load(Relaxed)), (5, 1));
        assert!(!g.is_off(), "pass-through leaves the row on");
        assert_eq!(
            g.counts(),
            Counts {
                failed: 1,
                passed_through: 1,
                ..Counts::default()
            }
        );
    }

    #[test]
    fn a_panic_after_the_original_does_not_run_it_again() {
        let g = RowGuard::new(FailureAction::PassThrough);
        let runs = AtomicUsize::new(0);
        let v = {
            g.run(
                || {
                    runs.fetch_add(1, Relaxed);
                    9u64
                },
                |orig| {
                    let _ = orig.call();
                    resume_unwind(Box::new("entry failed after the original"));
                },
            )
        };
        assert_eq!((v, runs.load(Relaxed)), (9, 1));
        assert_eq!(g.counts().failed, 1);
    }

    #[test]
    fn disable_turns_the_row_off_and_later_calls_skip_the_entry() {
        let g = RowGuard::new(FailureAction::Disable);
        let entries = AtomicUsize::new(0);
        let originals = AtomicUsize::new(0);
        {
            g.run(
                || {
                    originals.fetch_add(1, Relaxed);
                    1u8
                },
                |_| resume_unwind(Box::new("entry failed")),
            )
        };
        assert!(g.is_off());
        for _ in 0..3 {
            let v = g.run(
                || {
                    originals.fetch_add(1, Relaxed);
                    1u8
                },
                |orig| {
                    entries.fetch_add(1, Relaxed);
                    orig.call()
                },
            );
            assert_eq!(v, 1);
        }
        assert_eq!(entries.load(Relaxed), 0, "an off row never runs its entry");
        assert_eq!(originals.load(Relaxed), 4);
        let c = g.counts();
        assert_eq!((c.failed, c.passed_through, c.forwarded), (1, 1, 3));
    }

    #[test]
    fn a_panic_of_the_original_goes_up_and_is_not_rerun() {
        let g = RowGuard::new(FailureAction::PassThrough);
        let runs = AtomicUsize::new(0);
        let result = {
            catch_unwind(AssertUnwindSafe(|| {
                g.run(
                    || -> u8 {
                        runs.fetch_add(1, Relaxed);
                        resume_unwind(Box::new("from the original"))
                    },
                    |orig| orig.call(),
                )
            }))
        };
        assert!(result.is_err());
        assert_eq!(runs.load(Relaxed), 1);
        assert_eq!(
            g.counts().failed,
            0,
            "the original's panic is not a failure of the entry"
        );
    }

    #[test]
    fn eight_threads_through_a_row_that_turns_off_in_the_middle_lose_no_call() {
        const THREADS: usize = 8;
        const CALLS: usize = 2000;
        let g = Arc::new(RowGuard::new(FailureAction::Disable));
        let originals = Arc::new(AtomicUsize::new(0));
        let entries = Arc::new(AtomicUsize::new(0));
        let sum = Arc::new(AtomicU64::new(0));
        let barrier = Arc::new(Barrier::new(THREADS));
        let handles: Vec<_> = (0..THREADS)
            .map(|t| {
                let (g, originals, entries, sum, barrier) = (
                    g.clone(),
                    originals.clone(),
                    entries.clone(),
                    sum.clone(),
                    barrier.clone(),
                );
                std::thread::spawn(move || {
                    for i in 0..CALLS {
                        // Every thread meets here halfway, so the others are still calling
                        // while thread 3's entry fails and the row goes off.
                        if i == CALLS / 2 {
                            barrier.wait();
                        }
                        let fail = t == 3 && i == CALLS / 2;
                        let v = g.run(
                            || {
                                originals.fetch_add(1, Relaxed);
                                1u64
                            },
                            |orig| {
                                entries.fetch_add(1, Relaxed);
                                if fail {
                                    resume_unwind(Box::new("entry failed"));
                                }
                                orig.call()
                            },
                        );
                        sum.fetch_add(v, Relaxed);
                    }
                })
            })
            .collect();
        {
            for h in handles {
                h.join().unwrap();
            }
        };
        let total = THREADS * CALLS;
        assert_eq!(
            originals.load(Relaxed),
            total,
            "each call ran the original exactly once"
        );
        assert_eq!(
            sum.load(Relaxed),
            total as u64,
            "each call got a value back"
        );
        assert!(g.is_off());
        let c = g.counts();
        assert_eq!(c.failed, 1);
        assert_eq!(c.handled + c.passed_through + c.forwarded, total as u64);
        assert!(
            c.handled > 0 && c.forwarded > 0,
            "calls came both before and after the row went off"
        );
        assert!(entries.load(Relaxed) <= total);
    }
}
