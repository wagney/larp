//! Counters for the DirectStorage poll loop and ordered status writes.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

pub const SWITCH: &str = "LARP_E23_PROBE";

pub fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os(SWITCH).is_some_and(|v| v == "1"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadKind {
    Store,
    Decoded,
    Plain,
    Failed,
}

#[derive(Clone, Copy, Debug)]
pub struct Read {
    pub finished: Instant,
    pub kind: ReadKind,
    pub bytes: u32,
    pub file_source: bool,
    pub queue_us: u64,
    pub read_us: u64,
}

#[derive(Clone, Copy, Default)]
struct LastReads {
    last: Option<Read>,
    previous: Option<Read>,
}

impl LastReads {
    fn push(&mut self, read: Read) {
        self.previous = self.last.replace(read);
    }
}

#[derive(Default)]
pub struct Lane {
    /// A sealed batch contains the reads between adjacent status writes.
    batches: BTreeMap<u64, (Instant, LastReads)>,
    tail: LastReads,
    earlier: Option<Read>,
}

#[derive(Clone, Copy)]
struct Hold {
    at: Instant,
    gap_us: u64,
    cross_batch: bool,
    by: Read,
}

impl Lane {
    pub fn submitted(&mut self, status: u64, at: Instant) {
        self.batches
            .insert(status, (at, std::mem::take(&mut self.tail)));
    }

    pub fn completed(&mut self, seq: u64, read: Read) {
        use std::ops::Bound::{Excluded, Unbounded};
        let reads = self.batches.range_mut((Excluded(seq), Unbounded)).next();
        match reads {
            Some((_, (_, batch))) => batch.push(read),
            None => self.tail.push(read),
        }
    }

    fn hold(&mut self, status: u64, at: Instant) -> Option<Hold> {
        let (submitted_at, batch) = self.batches.remove(&status)?;
        let own_done = batch.last.map_or(submitted_at, |read| read.finished);
        let earlier = self.earlier.filter(|read| read.finished > own_done);
        let hold = if let Some(by) = earlier {
            Some(Hold {
                at,
                gap_us: micros(by.finished.duration_since(own_done)),
                cross_batch: true,
                by,
            })
        } else {
            batch.last.map(|by| Hold {
                at,
                gap_us: batch
                    .previous
                    .map_or(0, |prev| micros(by.finished.duration_since(prev.finished))),
                cross_batch: false,
                by,
            })
        };
        if let Some(last) = batch.last.filter(|read| {
            self.earlier
                .is_none_or(|earlier| read.finished > earlier.finished)
        }) {
            self.earlier = Some(last);
        }
        hold
    }

    pub fn written(&mut self, status: u64) {
        let mut probe = state();
        let hold = self.hold(status, Instant::now());
        probe.frame.status_writes += 1;
        if let Some(hold) = hold {
            if probe.frame.holds.len() < 256 {
                probe.frame.holds.push(hold);
            } else {
                probe.frame.dropped_holds += 1;
            }
        }
    }
}

fn micros(duration: Duration) -> u64 {
    duration.as_micros() as u64
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Caller {
    pub tid: u32,
    pub main: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Entry(usize, u32);

struct Wait {
    first: Instant,
    calls: u64,
}

struct CompletedPoll {
    caller: Caller,
    first: Instant,
    done: Instant,
    calls: u64,
}

#[derive(Default)]
struct Frame {
    calls_by_thread: HashMap<Caller, u64>,
    polls: Vec<CompletedPoll>,
    completed_polls: u64,
    dropped_polls: u64,
    status_writes: u64,
    holds: Vec<Hold>,
    dropped_holds: u64,
    staging_refusals: u64,
    blocked_enqueues: u64,
    blocked_us: u64,
}

#[derive(Default)]
struct Probe {
    active: HashMap<(Entry, Caller), Wait>,
    frame: Frame,
    origin: Option<Instant>,
    previous_present: Option<Instant>,
    number: u64,
}

impl Probe {
    fn poll(&mut self, entry: Entry, caller: Caller, at: Instant, pending: bool) {
        self.origin.get_or_insert(at);
        let key = (entry, caller);
        if pending {
            let wait = self.active.entry(key).or_insert(Wait {
                first: at,
                calls: 0,
            });
            wait.calls += 1;
        } else if let Some(wait) = self.active.remove(&key) {
            self.frame.completed_polls += 1;
            if self.frame.polls.len() < 256 {
                self.frame.polls.push(CompletedPoll {
                    caller,
                    first: wait.first,
                    done: at,
                    calls: wait.calls + 1,
                });
            } else {
                self.frame.dropped_polls += 1;
            }
        } else {
            return;
        }
        *self.frame.calls_by_thread.entry(caller).or_default() += 1;
    }

    fn finish_frame(&mut self, at: Instant) -> (u64, Instant, Option<Instant>, Frame) {
        self.number += 1;
        (
            self.number,
            *self.origin.get_or_insert(at),
            self.previous_present.replace(at),
            std::mem::take(&mut self.frame),
        )
    }
}

fn state() -> std::sync::MutexGuard<'static, Probe> {
    static PROBE: OnceLock<Mutex<Probe>> = OnceLock::new();
    PROBE
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// Serialize sampling and clearing the previous use of an entry.
pub fn poll(array: usize, index: u32, caller: Caller, check: impl FnOnce() -> bool) -> bool {
    let mut probe = state();
    let done = check();
    probe.poll(Entry(array, index), caller, Instant::now(), !done);
    done
}

pub fn reset(array: usize, index: Option<u32>) {
    state()
        .active
        .retain(|(entry, _), _| entry.0 != array || index.is_some_and(|i| i != entry.1));
}

pub fn staging_refused() {
    state().frame.staging_refusals += 1;
}

pub fn enqueue_unblocked(start: Instant) {
    let mut probe = state();
    probe.frame.blocked_enqueues += 1;
    probe.frame.blocked_us += micros(start.elapsed());
}

fn thread_role(caller: Caller, render_tid: u32) -> usize {
    if caller.main {
        0
    } else if caller.tid == render_tid {
        1
    } else {
        2
    }
}

/// Called once per present. Logs outside the mutex and the storage queue.
pub fn present(render_tid: u32) {
    let (at, seq, origin, previous, data) = {
        let mut probe = state();
        let at = Instant::now();
        let (seq, origin, previous, data) = probe.finish_frame(at);
        (at, seq, origin, previous, data)
    };
    let frame_us = previous.map_or(0, |start| micros(at.duration_since(start)));
    let mut calls_by_role = [0; 3];
    for (caller, calls) in data.calls_by_thread {
        calls_by_role[thread_role(caller, render_tid)] += calls;
    }
    let [main_calls, render_calls, other_calls] = calls_by_role;
    tracing::info!(
        frame = seq,
        end_us = micros(at.duration_since(origin)),
        frame_us,
        calls = main_calls + render_calls + other_calls,
        main_calls,
        render_calls,
        other_calls,
        completed_polls = data.completed_polls,
        dropped_polls = data.dropped_polls,
        status_writes = data.status_writes,
        dropped_holds = data.dropped_holds,
        staging_refusals = data.staging_refusals,
        blocked_enqueues = data.blocked_enqueues,
        blocked_us = data.blocked_us,
        "e23: frame"
    );
    for poll in data.polls {
        let role = ["main", "render", "other"][thread_role(poll.caller, render_tid)];
        tracing::info!(
            frame = seq,
            first_us = micros(poll.first.duration_since(origin)),
            done_us = micros(poll.done.duration_since(origin)),
            calls = poll.calls,
            role,
            "e23: poll"
        );
    }
    for hold in data.holds {
        let disk = if hold.by.kind == ReadKind::Store {
            "store"
        } else if hold.by.file_source {
            "game"
        } else {
            "memory"
        };
        tracing::info!(
            frame = seq, before_present_us = micros(at.duration_since(hold.at)), gap_us = hold.gap_us,
            cross_batch = hold.cross_batch, kind = ?hold.by.kind, disk, bytes = hold.by.bytes,
            queue_us = hold.by.queue_us, read_us = hold.by.read_us, "e23: hold"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(at: Instant, kind: ReadKind) -> Read {
        Read {
            finished: at,
            kind,
            bytes: 64,
            file_source: true,
            queue_us: 20,
            read_us: 10,
        }
    }

    #[test]
    fn a_read_from_an_earlier_batch_holds_a_later_status() {
        let start = Instant::now();
        let mut lane = Lane::default();
        lane.submitted(2, start);
        lane.submitted(4, start);
        lane.completed(3, read(start + Duration::from_millis(5), ReadKind::Plain));
        let at = start + Duration::from_millis(65);
        lane.completed(1, read(at, ReadKind::Store));
        let first = lane.hold(2, at).unwrap();
        assert!(!first.cross_batch);
        let second = lane.hold(4, at).unwrap();
        assert!(second.cross_batch);
        assert_eq!(second.gap_us, 60_000);
        assert_eq!(second.by.kind, ReadKind::Store);
    }

    #[test]
    fn reads_finished_before_status_submission_are_part_of_its_batch() {
        let start = Instant::now();
        let mut lane = Lane::default();
        lane.completed(1, read(start, ReadKind::Decoded));
        let at = start + Duration::from_millis(8);
        lane.completed(2, read(at, ReadKind::Store));
        lane.submitted(3, at);
        let hold = lane.hold(3, at).unwrap();
        assert_eq!(hold.gap_us, 8_000);
        assert!(!hold.cross_batch);
    }

    #[test]
    fn a_poll_spanning_two_frames_keeps_its_original_bounds() {
        let mut probe = Probe::default();
        let caller = Caller { tid: 1, main: true };
        let entry = Entry(1, 0);
        let start = Instant::now();
        probe.poll(entry, caller, start, true);
        probe.poll(entry, caller, start + Duration::from_millis(1), true);
        let (_, origin, _, first) = probe.finish_frame(start + Duration::from_millis(2));
        assert_eq!(origin, start);
        assert_eq!(first.calls_by_thread[&caller], 2);
        assert!(first.polls.is_empty());
        probe.poll(entry, caller, start + Duration::from_millis(5), false);
        let (_, _, _, second) = probe.finish_frame(start + Duration::from_millis(6));
        assert_eq!(second.calls_by_thread[&caller], 1);
        assert_eq!(second.completed_polls, 1);
        assert_eq!(second.polls[0].first, start);
        assert_eq!(second.polls[0].done, start + Duration::from_millis(5));
        assert_eq!(second.polls[0].calls, 3);
    }

    #[test]
    fn a_pending_sample_does_not_create_a_completed_wait() {
        let mut probe = Probe::default();
        let caller = Caller {
            tid: 3,
            main: false,
        };
        let entry = Entry(1, 0);
        let start = Instant::now();
        probe.poll(entry, caller, start, true);
        let (_, _, _, first) = probe.finish_frame(start + Duration::from_millis(5));
        assert_eq!(first.calls_by_thread[&caller], 1);
        for elapsed in [20, 35] {
            let (_, _, _, frame) = probe.finish_frame(start + Duration::from_millis(elapsed));
            assert_eq!(frame.completed_polls, 0);
            assert!(frame.calls_by_thread.is_empty());
            assert!(frame.polls.is_empty());
        }
    }
}
