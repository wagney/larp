//! The queue timelines and their completion order (piece P14, part of N7; porto#482).
//!
//! The title submits on five timelines (porto `docs/specs/real-barriers-and-queues.md` §4.4):
//! 0 on its direct queue, 1 to 4 on its compute queues. The PC may carry one timeline on more
//! than one queue of the card, a native queue and a staging queue (§4.4.1), and each queue of
//! the card has its own fence. [`Timelines`] keeps the title's order over them, on values only:
//! - **submissions:** a segment of a timeline goes to a queue and takes that queue's next fence
//!   value. When the timeline changes queue, the segment first waits on the card for the
//!   timeline's last segment, so each timeline stays first in, first out;
//! - **title signals:** a title fence value is reached only once every earlier segment of its
//!   timeline, and every segment those waited for, has completed (§4.4, §4.6). A title fence
//!   value never goes down;
//! - **waits between timelines:** a wait on a title fence value becomes a wait on the card once
//!   the signal that reaches it is submitted, and holds its timeline until then (§4.5's two
//!   tiers). A hold is never forced. A wait or a signal that would close a cycle of holds is
//!   refused before submission, and leaves no trace;
//! - **completion:** each queue's completed value only goes up, and `u64::MAX` is a lost
//!   device, which completes nothing from then on (§4.6).
//!
//! **Not here:** real queues and fences, the present path, the title's submission thread, the
//! landing thread's events and timeouts, the host list types of §4.4.1, and §4.5's waits on
//! memory (their comparisons, widths and per-address write queue): those hand this module a
//! wait on a title fence value that only goes up. How long a wait has been unmet is the
//! caller's to time; [`Timelines::report`] gives what a stall report names.
//!
//! **Cost:** every call scans what is taken and in flight. Each wait is checked against
//! every signal in flight on every timeline, and the waits of every segment a call leaves
//! held are checked again. That is fine for tests and five timelines; the title's
//! submission thread needs an index per title fence first.
//!
//! [`TimelineId`] and [`TitleFenceId`] are this module's own: no other crate needs them yet.

use std::collections::{BTreeMap, VecDeque};

use porto_types::{FenceValue, QueueId};

/// How many queue timelines the title has (§4.4).
pub const TIMELINES: usize = 5;

/// One of the title's queue timelines: 0 is the direct one, 1 to 4 the compute ones.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TimelineId(u8);

impl TimelineId {
    /// `None` past the last timeline.
    pub fn new(index: u8) -> Option<Self> {
        (usize::from(index) < TIMELINES).then_some(Self(index))
    }

    pub fn index(self) -> usize {
        usize::from(self.0)
    }
}

/// A title fence: a value in the title's memory that the title's threads read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TitleFenceId(pub u64);

/// Wait until a title fence has reached `value`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TitleWait {
    pub fence: TitleFenceId,
    pub value: u64,
}

/// A segment handed to a queue of the card. Before it, the caller makes `queue` wait for each
/// of `gpu_waits`, a value of another queue's fence; after it, `queue` signals `value`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Submitted {
    pub timeline: TimelineId,
    pub queue: QueueId,
    pub value: FenceValue,
    pub gpu_waits: Vec<(QueueId, FenceValue)>,
}

/// A title signal whose work has completed: the caller writes `value` to the title fence
/// (never lowering it) and wakes its waiters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Landed {
    pub timeline: TimelineId,
    pub fence: TitleFenceId,
    pub value: u64,
}

/// What a call let through, in order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Progress {
    pub submitted: Vec<Submitted>,
    pub landed: Vec<Landed>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    UnknownQueue(QueueId),
    QueueAlreadyKnown(QueueId),
    /// Refused before submission: these timelines would hold each other for ever.
    Cycle(Vec<TimelineId>),
    /// A completed value above the last value given to that queue.
    CompletedAhead {
        queue: QueueId,
        completed: FenceValue,
        signalled: FenceValue,
    },
    /// A queue reported `u64::MAX`. Nothing completes, lands or is submitted from then on.
    DeviceLost,
}

/// The counts N7's spec names (§4.4 to §4.6), and three of this module's own.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    /// Segments that changed queue within their timeline, each with a wait on the card.
    pub route_changes: u64,
    /// Waits met before their segment was submitted, needing no wait on the card.
    pub wait_already_met: u64,
    /// Waits submitted at once as a wait on the card.
    pub wait_promoted_to_gpu_fence: u64,
    /// Waits held, then submitted as a wait on the card once their signal was submitted.
    pub wait_held_cpu_upgraded: u64,
    /// Waits held, then met by a title fence value reached before submission.
    pub wait_held_cpu_resolved: u64,
    /// Waits and signals refused because they would close a cycle of holds.
    pub cycles_refused: u64,
    /// Title fence values that would not have raised the fence, so left it as it was.
    pub title_value_not_raised: u64,
    /// Title fence moves refused because a queue had not completed the work in front (§4.6).
    /// Expected 0.
    pub title_fence_early_moves: u64,
}

/// A held wait, at the front of its timeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeldWait {
    pub timeline: TimelineId,
    pub wait: TitleWait,
    /// The value the title fence has reached.
    pub reached: u64,
}

/// A title signal submitted and not landed, with the queues it still waits for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InFlight {
    pub timeline: TimelineId,
    pub fence: TitleFenceId,
    pub value: u64,
    /// `(queue, value it must complete)` for each queue short of it.
    pub missing: Vec<(QueueId, FenceValue)>,
}

/// One queue's fence pair.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QueueState {
    pub queue: QueueId,
    pub signalled: FenceValue,
    pub completed: FenceValue,
}

/// What a stall report names (§4.5): held waits, signals in flight and every queue's pair.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    pub held: Vec<HeldWait>,
    pub in_flight: Vec<InFlight>,
    pub queues: Vec<QueueState>,
    pub device_lost: bool,
}

/// The value each queue must have completed: one per queue, since a queue completes in order.
type Join = BTreeMap<QueueId, FenceValue>;

fn raise(join: &mut Join, queue: QueueId, value: FenceValue) {
    let at = join.entry(queue).or_insert(value);
    *at = (*at).max(value);
}

fn raise_title(reached: &mut BTreeMap<TitleFenceId, u64>, fence: TitleFenceId, value: u64) {
    let at = reached.entry(fence).or_insert(0);
    *at = (*at).max(value);
}

#[derive(Clone, Copy)]
struct Fence {
    signalled: FenceValue,
    completed: FenceValue,
}

enum Op {
    Execute {
        queue: QueueId,
        waits: Vec<TitleWait>,
        /// One per wait: whether it was unmet when a call left the segment taken and not
        /// submitted. A wait met all along is not held, even behind a held segment.
        held: Vec<bool>,
    },
    Signal {
        fence: TitleFenceId,
        value: u64,
    },
}

impl Op {
    /// Whether this is a signal that meets `wait`.
    fn meets(&self, wait: TitleWait) -> bool {
        match *self {
            Op::Signal { fence, value } => fence == wait.fence && value >= wait.value,
            Op::Execute { .. } => false,
        }
    }
}

/// A title signal submitted, with every queue value in front of it.
struct Signalled {
    fence: TitleFenceId,
    value: u64,
    join: Join,
}

#[derive(Default)]
struct Line {
    /// Taken and not yet submitted, in the title's order: held, all of them, behind the front.
    ops: VecDeque<Op>,
    /// The last segment submitted.
    last: Option<(QueueId, FenceValue)>,
    /// Every segment submitted, and every segment those waited for.
    join: Join,
    /// Signals submitted and not landed, in order.
    in_flight: VecDeque<Signalled>,
}

enum Resolved {
    Met,
    OnCard(Join),
    Unmet,
}

/// The title's timelines over the card's queues. Calls must be serialised by the caller.
pub struct Timelines {
    queues: BTreeMap<QueueId, Fence>,
    lines: [Line; TIMELINES],
    reached: BTreeMap<TitleFenceId, u64>,
    counters: Counters,
    device_lost: bool,
}

impl Default for Timelines {
    fn default() -> Self {
        Self {
            queues: BTreeMap::new(),
            lines: std::array::from_fn(|_| Line::default()),
            reached: BTreeMap::new(),
            counters: Counters::default(),
            device_lost: false,
        }
    }
}

impl Timelines {
    /// A queue of the card, with its own fence starting at 0.
    pub fn add_queue(&mut self, queue: QueueId) -> Result<(), Error> {
        if self.queues.contains_key(&queue) {
            return Err(Error::QueueAlreadyKnown(queue));
        }
        let zero = FenceValue(0);
        let fence = Fence {
            signalled: zero,
            completed: zero,
        };
        self.queues.insert(queue, fence);
        Ok(())
    }

    /// A segment of `timeline` for `queue`, after `waits`. It is submitted now, or held with
    /// the rest of its timeline until its waits can be met; [`Progress`] says which.
    pub fn execute(
        &mut self,
        timeline: TimelineId,
        queue: QueueId,
        waits: &[TitleWait],
    ) -> Result<Progress, Error> {
        self.alive()?;
        if !self.queues.contains_key(&queue) {
            return Err(Error::UnknownQueue(queue));
        }
        let waits = waits.to_vec();
        let held = vec![false; waits.len()];
        self.take(timeline, Op::Execute { queue, waits, held })
    }

    /// The title's signal of `fence` to `value` on `timeline`, after the work in front of it.
    pub fn signal(
        &mut self,
        timeline: TimelineId,
        fence: TitleFenceId,
        value: u64,
    ) -> Result<Progress, Error> {
        self.alive()?;
        self.take(timeline, Op::Signal { fence, value })
    }

    /// A value the title's CPU wrote to a title fence itself. A title fence starts at 0: one
    /// the title creates at another value is given that value here.
    pub fn cpu_signal(&mut self, fence: TitleFenceId, value: u64) -> Result<Progress, Error> {
        self.alive()?;
        self.reach(fence, value);
        Ok(self.advance())
    }

    /// The device is lost by another sign than a fence's `u64::MAX`, such as a failed
    /// submission: as for that value, nothing completes, lands or is submitted from then on.
    pub fn lose_device(&mut self) {
        self.device_lost = true;
    }

    /// A queue's completed value, as read from its fence.
    pub fn complete(&mut self, queue: QueueId, value: FenceValue) -> Result<Progress, Error> {
        self.alive()?;
        let Some(fence) = self.queues.get_mut(&queue) else {
            return Err(Error::UnknownQueue(queue));
        };
        if value.0 == u64::MAX {
            self.device_lost = true;
            return Err(Error::DeviceLost);
        }
        if value > fence.signalled {
            let signalled = fence.signalled;
            return Err(Error::CompletedAhead {
                queue,
                completed: value,
                signalled,
            });
        }
        fence.completed = fence.completed.max(value);
        Ok(self.advance())
    }

    /// The value a title fence has reached: landed signals and the title's own writes.
    pub fn reached(&self, fence: TitleFenceId) -> u64 {
        self.reached.get(&fence).copied().unwrap_or(0)
    }

    pub fn counters(&self) -> &Counters {
        &self.counters
    }

    pub fn report(&self) -> Report {
        let mut held = Vec::new();
        let mut in_flight = Vec::new();
        for (index, line) in self.lines.iter().enumerate() {
            let timeline = TimelineId(index as u8);
            if let Some(Op::Execute { waits, .. }) = line.ops.front() {
                for &wait in waits {
                    if let Resolved::Unmet = self.resolve(wait) {
                        let reached = self.reached(wait.fence);
                        held.push(HeldWait {
                            timeline,
                            wait,
                            reached,
                        });
                    }
                }
            }
            for signal in &line.in_flight {
                let missing = signal
                    .join
                    .iter()
                    .filter(|&(queue, &value)| self.queues[queue].completed < value)
                    .map(|(&queue, &value)| (queue, value))
                    .collect();
                in_flight.push(InFlight {
                    timeline,
                    fence: signal.fence,
                    value: signal.value,
                    missing,
                });
            }
        }
        let queues = self
            .queues
            .iter()
            .map(|(&queue, fence)| QueueState {
                queue,
                signalled: fence.signalled,
                completed: fence.completed,
            })
            .collect();
        Report {
            held,
            in_flight,
            queues,
            device_lost: self.device_lost,
        }
    }

    fn alive(&self) -> Result<(), Error> {
        if self.device_lost {
            return Err(Error::DeviceLost);
        }
        Ok(())
    }

    /// Takes `op` behind the rest of its timeline, unless it closes a cycle of holds.
    fn take(&mut self, timeline: TimelineId, op: Op) -> Result<Progress, Error> {
        self.lines[timeline.index()].ops.push_back(op);
        let stuck = self.stuck();
        if !stuck.is_empty() {
            self.lines[timeline.index()].ops.pop_back();
            self.counters.cycles_refused += 1;
            return Err(Error::Cycle(stuck));
        }
        Ok(self.advance())
    }

    /// Submits and lands everything that can go, until nothing more can.
    fn advance(&mut self) -> Progress {
        let mut progress = Progress::default();
        if self.device_lost {
            return progress;
        }
        loop {
            let mut moved = false;
            for index in 0..TIMELINES {
                while self.submit_front(index, &mut progress) {
                    moved = true;
                }
                while self.land_front(index, &mut progress) {
                    moved = true;
                }
            }
            if !moved {
                break;
            }
        }
        for index in 0..TIMELINES {
            for at in 0..self.lines[index].ops.len() {
                let Op::Execute { waits, .. } = &self.lines[index].ops[at] else {
                    continue;
                };
                let unmet: Vec<bool> = waits
                    .iter()
                    .map(|&wait| matches!(self.resolve(wait), Resolved::Unmet))
                    .collect();
                if let Op::Execute { held, .. } = &mut self.lines[index].ops[at] {
                    for (held, unmet) in held.iter_mut().zip(unmet) {
                        *held |= unmet;
                    }
                }
            }
        }
        progress
    }

    fn submit_front(&mut self, index: usize, progress: &mut Progress) -> bool {
        let (queue, mut gpu_waits, counted) = match self.lines[index].ops.front() {
            None => return false,
            Some(&Op::Signal { fence, value }) => {
                let line = &mut self.lines[index];
                line.ops.pop_front();
                let join = line.join.clone();
                line.in_flight.push_back(Signalled { fence, value, join });
                return true;
            }
            Some(Op::Execute { queue, waits, held }) => {
                let mut gpu_waits = Join::new();
                // Each wait with whether it was held and whether it goes on the card.
                let mut counted = Vec::with_capacity(waits.len());
                for (&wait, &held) in waits.iter().zip(held) {
                    match self.resolve(wait) {
                        Resolved::Unmet => return false,
                        Resolved::Met => counted.push((held, false)),
                        Resolved::OnCard(join) => {
                            counted.push((held, true));
                            for (other, at) in join {
                                raise(&mut gpu_waits, other, at);
                            }
                        }
                    }
                }
                (*queue, gpu_waits, counted)
            }
        };
        for held_on_card in counted {
            let count = match held_on_card {
                (false, false) => &mut self.counters.wait_already_met,
                (false, true) => &mut self.counters.wait_promoted_to_gpu_fence,
                (true, true) => &mut self.counters.wait_held_cpu_upgraded,
                (true, false) => &mut self.counters.wait_held_cpu_resolved,
            };
            *count += 1;
        }
        let fence = self
            .queues
            .get_mut(&queue)
            .expect("a queue is known before it is taken");
        fence.signalled = FenceValue(fence.signalled.0 + 1);
        let value = fence.signalled;
        let line = &mut self.lines[index];
        line.ops.pop_front();
        if let Some((last, at)) = line.last
            && last != queue
        {
            raise(&mut gpu_waits, last, at);
            self.counters.route_changes += 1;
        }
        for (&other, &at) in &gpu_waits {
            raise(&mut line.join, other, at);
        }
        raise(&mut line.join, queue, value);
        line.last = Some((queue, value));
        // The queue's own earlier values complete before this one, and a value another queue
        // has completed needs no wait on the card.
        gpu_waits.remove(&queue);
        gpu_waits.retain(|other, at| self.queues[other].completed < *at);
        progress.submitted.push(Submitted {
            timeline: TimelineId(index as u8),
            queue,
            value,
            gpu_waits: gpu_waits.into_iter().collect(),
        });
        true
    }

    fn land_front(&mut self, index: usize, progress: &mut Progress) -> bool {
        let Some(front) = self.lines[index].in_flight.front() else {
            return false;
        };
        if !self.completed(&front.join) {
            return false;
        }
        let signal = self.lines[index]
            .in_flight
            .pop_front()
            .expect("the front was just read");
        if !self.move_title(&signal) {
            self.lines[index].in_flight.push_front(signal);
            return false;
        }
        progress.landed.push(Landed {
            timeline: TimelineId(index as u8),
            fence: signal.fence,
            value: signal.value,
        });
        true
    }

    /// The only place a timeline's signal moves a title fence. It reads every queue in front
    /// of the signal again, and refuses the move if one is short of it (§4.6). Here it reads
    /// the state the caller has just read, so the count stays 0 by construction: it guards a
    /// later change that would split the two, and the caller treats a count above 0 as a
    /// failure. The random test's own check of each landing is the independent one.
    fn move_title(&mut self, signal: &Signalled) -> bool {
        if !self.completed(&signal.join) {
            self.counters.title_fence_early_moves += 1;
            return false;
        }
        self.reach(signal.fence, signal.value);
        true
    }

    fn completed(&self, join: &Join) -> bool {
        !self.device_lost
            && join.iter().all(|(queue, &value)| {
                let completed = self.queues[queue].completed;
                completed.0 != u64::MAX && completed >= value
            })
    }

    fn reach(&mut self, fence: TitleFenceId, value: u64) {
        let at = self.reached.entry(fence).or_insert(0);
        if value > *at {
            *at = value;
        } else {
            self.counters.title_value_not_raised += 1;
        }
    }

    /// Met already, a wait on the card for a submitted signal, or unmet.
    fn resolve(&self, wait: TitleWait) -> Resolved {
        if self.reached(wait.fence) >= wait.value {
            return Resolved::Met;
        }
        self.lines
            .iter()
            .flat_map(|line| &line.in_flight)
            .filter(|signal| signal.fence == wait.fence && signal.value >= wait.value)
            .min_by_key(|signal| signal.value)
            .map_or(Resolved::Unmet, |signal| {
                Resolved::OnCard(signal.join.clone())
            })
    }

    /// The timelines whose held work could never be submitted, even if every wait that no
    /// known signal meets were met later: a cycle of holds, through the waits and each
    /// timeline's order. Only signals already taken count as known.
    fn stuck(&self) -> Vec<TimelineId> {
        let mut next = [0usize; TIMELINES];
        let mut reached = self.reached.clone();
        for signal in self.lines.iter().flat_map(|line| &line.in_flight) {
            raise_title(&mut reached, signal.fence, signal.value);
        }
        loop {
            let mut moved = false;
            for index in 0..TIMELINES {
                while let Some(op) = self.lines[index].ops.get(next[index]) {
                    let free = match op {
                        &Op::Signal { fence, value } => {
                            raise_title(&mut reached, fence, value);
                            true
                        }
                        Op::Execute { waits, .. } => waits.iter().all(|&wait| {
                            let at = reached.get(&wait.fence).copied().unwrap_or(0);
                            at >= wait.value || !self.held_signal_meets(&next, wait)
                        }),
                    };
                    if !free {
                        break;
                    }
                    next[index] += 1;
                    moved = true;
                }
            }
            if !moved {
                break;
            }
        }
        (0..TIMELINES)
            .filter(|&index| next[index] < self.lines[index].ops.len())
            .map(|index| TimelineId(index as u8))
            .collect()
    }

    /// Whether a signal taken, and not yet free in [`Self::stuck`]'s walk, would meet `wait`.
    fn held_signal_meets(&self, next: &[usize; TIMELINES], wait: TitleWait) -> bool {
        let mut held = self
            .lines
            .iter()
            .zip(next)
            .flat_map(|(line, &from)| line.ops.range(from..));
        held.any(|op| op.meets(wait))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIRECT: QueueId = QueueId(0);
    const COMPUTE: QueueId = QueueId(1);
    const STAGING: QueueId = QueueId(11);

    fn line(index: u8) -> TimelineId {
        TimelineId::new(index).unwrap()
    }

    fn wait(fence: u64, value: u64) -> TitleWait {
        let fence = TitleFenceId(fence);
        TitleWait { fence, value }
    }

    fn with_queues(queues: &[QueueId]) -> Timelines {
        let mut timelines = Timelines::default();
        for &queue in queues {
            timelines.add_queue(queue).unwrap();
        }
        timelines
    }

    fn landed(index: u8, fence: u64, value: u64) -> Landed {
        let (timeline, fence) = (line(index), TitleFenceId(fence));
        Landed {
            timeline,
            fence,
            value,
        }
    }

    #[test]
    fn a_timeline_that_alternates_queues_stays_in_order() {
        let mut timelines = with_queues(&[COMPUTE, STAGING]);
        let first = timelines.execute(line(1), COMPUTE, &[]).unwrap();
        assert_eq!(first.submitted[0].gpu_waits, []);
        let staged = timelines.execute(line(1), STAGING, &[]).unwrap();
        assert_eq!(staged.submitted[0].gpu_waits, [(COMPUTE, FenceValue(1))]);
        let back = timelines.execute(line(1), COMPUTE, &[]).unwrap();
        assert_eq!(back.submitted[0].value, FenceValue(2));
        assert_eq!(back.submitted[0].gpu_waits, [(STAGING, FenceValue(1))]);
        assert_eq!(timelines.counters().route_changes, 2);

        let signal = timelines.signal(line(1), TitleFenceId(7), 1).unwrap();
        assert_eq!(signal.landed, []);
        // The last segment's queue alone is not enough: the staged segment is in front.
        let compute_done = timelines.complete(COMPUTE, FenceValue(2)).unwrap();
        assert_eq!(compute_done.landed, []);
        assert_eq!(timelines.reached(TitleFenceId(7)), 0);
        let staged_done = timelines.complete(STAGING, FenceValue(1)).unwrap();
        assert_eq!(staged_done.landed, [landed(1, 7, 1)]);
        assert_eq!(timelines.reached(TitleFenceId(7)), 1);
    }

    #[test]
    fn a_signal_with_no_work_in_front_lands_at_once_and_a_title_value_never_goes_down() {
        let mut timelines = with_queues(&[DIRECT]);
        let first = timelines.signal(line(0), TitleFenceId(1), 5).unwrap();
        assert_eq!(first.landed, [landed(0, 1, 5)]);
        let lower = timelines.signal(line(2), TitleFenceId(1), 3).unwrap();
        assert_eq!(lower.landed, [landed(2, 1, 3)]);
        assert_eq!(timelines.reached(TitleFenceId(1)), 5);
        timelines.cpu_signal(TitleFenceId(1), 4).unwrap();
        assert_eq!(timelines.reached(TitleFenceId(1)), 5);
        assert_eq!(timelines.counters().title_value_not_raised, 2);
    }

    #[test]
    fn a_wait_on_a_submitted_signal_waits_on_the_card_and_an_unsignalled_one_holds() {
        let mut timelines = with_queues(&[DIRECT, COMPUTE]);
        timelines.execute(line(0), DIRECT, &[]).unwrap();
        timelines.signal(line(0), TitleFenceId(3), 1).unwrap();
        let promoted = timelines.execute(line(1), COMPUTE, &[wait(3, 1)]).unwrap();
        assert_eq!(promoted.submitted[0].gpu_waits, [(DIRECT, FenceValue(1))]);

        // Value 2 has no signal yet: timeline 1 holds, with its later work behind it.
        let held = timelines.execute(line(1), COMPUTE, &[wait(3, 2)]).unwrap();
        assert_eq!(held.submitted, []);
        assert_eq!(
            timelines.execute(line(1), COMPUTE, &[]).unwrap().submitted,
            []
        );
        // Other timelines go on.
        assert_eq!(
            timelines
                .execute(line(0), DIRECT, &[])
                .unwrap()
                .submitted
                .len(),
            1
        );

        let released = timelines.signal(line(0), TitleFenceId(3), 2).unwrap();
        let values: Vec<_> = released
            .submitted
            .iter()
            .map(|s| (s.timeline, s.value))
            .collect();
        assert_eq!(values, [(line(1), FenceValue(2)), (line(1), FenceValue(3))]);
        assert_eq!(released.submitted[0].gpu_waits, [(DIRECT, FenceValue(2))]);
        assert_eq!(released.submitted[1].gpu_waits, []);

        // Held, then met by a value the title's CPU wrote: no wait on the card.
        assert_eq!(
            timelines
                .execute(line(2), COMPUTE, &[wait(4, 1)])
                .unwrap()
                .submitted,
            []
        );
        let resolved = timelines.cpu_signal(TitleFenceId(4), 1).unwrap();
        assert_eq!(resolved.submitted[0].gpu_waits, []);
        // A value already reached: no wait on the card either.
        let met = timelines.execute(line(2), COMPUTE, &[wait(4, 1)]).unwrap();
        assert_eq!(met.submitted[0].gpu_waits, []);

        let counters = timelines.counters();
        assert_eq!(counters.wait_promoted_to_gpu_fence, 1);
        assert_eq!(counters.wait_held_cpu_upgraded, 1);
        assert_eq!(counters.wait_held_cpu_resolved, 1);
        assert_eq!(counters.wait_already_met, 1);
    }

    #[test]
    fn a_met_wait_behind_a_held_one_is_counted_as_met() {
        let mut timelines = with_queues(&[DIRECT]);
        timelines.execute(line(1), DIRECT, &[wait(9, 1)]).unwrap();
        timelines.cpu_signal(TitleFenceId(0), 7).unwrap();
        // Met when it is taken, and held only by the segment in front of it.
        timelines.execute(line(1), DIRECT, &[wait(0, 7)]).unwrap();
        let released = timelines.cpu_signal(TitleFenceId(9), 1).unwrap();
        assert_eq!(released.submitted.len(), 2);

        let counters = timelines.counters();
        assert_eq!(counters.wait_held_cpu_resolved, 1);
        assert_eq!(counters.wait_already_met, 1);
    }

    #[test]
    fn a_cycle_of_waits_is_refused_before_submission_and_leaves_no_trace() {
        let mut timelines = with_queues(&[COMPUTE]);
        timelines.execute(line(1), COMPUTE, &[wait(2, 1)]).unwrap();
        timelines.execute(line(2), COMPUTE, &[wait(1, 1)]).unwrap();
        timelines.signal(line(1), TitleFenceId(1), 1).unwrap();
        let refused = timelines.signal(line(2), TitleFenceId(2), 1);
        assert_eq!(refused, Err(Error::Cycle(vec![line(1), line(2)])));
        assert_eq!(timelines.counters().cycles_refused, 1);

        // The refused signal is gone: a value from elsewhere still frees both timelines.
        let freed = timelines.cpu_signal(TitleFenceId(2), 1).unwrap();
        let order: Vec<_> = freed.submitted.iter().map(|s| s.timeline).collect();
        assert_eq!(order, [line(1), line(2)]);
        assert_eq!(timelines.report().held, []);
    }

    #[test]
    fn a_timeline_waiting_for_its_own_later_signal_is_a_cycle() {
        let mut timelines = with_queues(&[COMPUTE]);
        timelines.execute(line(3), COMPUTE, &[wait(5, 1)]).unwrap();
        let refused = timelines.signal(line(3), TitleFenceId(5), 1);
        assert_eq!(refused, Err(Error::Cycle(vec![line(3)])));
        // A second wait for a signal nobody has taken is a hold, not a cycle.
        let taken = timelines.execute(line(3), COMPUTE, &[wait(5, 1)]);
        assert_eq!(taken, Ok(Progress::default()));
    }

    #[test]
    fn a_wait_never_met_is_reported_and_never_forced() {
        let mut timelines = with_queues(&[DIRECT, COMPUTE]);
        timelines.execute(line(2), COMPUTE, &[wait(9, 1)]).unwrap();
        timelines.signal(line(2), TitleFenceId(8), 1).unwrap();
        for value in 1..=50 {
            assert_eq!(
                timelines
                    .execute(line(0), DIRECT, &[])
                    .unwrap()
                    .submitted
                    .len(),
                1
            );
            let done = timelines.complete(DIRECT, FenceValue(value)).unwrap();
            assert_eq!(done.submitted, []);
        }
        let report = timelines.report();
        let held = HeldWait {
            timeline: line(2),
            wait: wait(9, 1),
            reached: 0,
        };
        assert_eq!(report.held, [held]);
        let pair = |queue, value| QueueState {
            queue,
            signalled: FenceValue(value),
            completed: FenceValue(value),
        };
        assert_eq!(report.queues, [pair(DIRECT, 50), pair(COMPUTE, 0)]);
        assert_eq!(timelines.reached(TitleFenceId(8)), 0);
        assert_eq!(timelines.counters().wait_held_cpu_upgraded, 0);
        assert_eq!(timelines.counters().wait_held_cpu_resolved, 0);
    }

    #[test]
    fn a_signal_in_flight_names_the_queues_it_waits_for() {
        let mut timelines = with_queues(&[COMPUTE, STAGING]);
        timelines.execute(line(4), STAGING, &[]).unwrap();
        timelines.execute(line(4), COMPUTE, &[]).unwrap();
        timelines.signal(line(4), TitleFenceId(6), 1).unwrap();
        timelines.complete(STAGING, FenceValue(1)).unwrap();
        let in_flight = InFlight {
            timeline: line(4),
            fence: TitleFenceId(6),
            value: 1,
            missing: vec![(COMPUTE, FenceValue(1))],
        };
        assert_eq!(timelines.report().in_flight, [in_flight]);
    }

    #[test]
    fn a_lost_device_completes_nothing() {
        let mut timelines = with_queues(&[DIRECT, COMPUTE]);
        timelines.execute(line(0), DIRECT, &[]).unwrap();
        timelines.signal(line(0), TitleFenceId(1), 1).unwrap();
        timelines.execute(line(1), COMPUTE, &[wait(1, 1)]).unwrap();
        timelines.signal(line(1), TitleFenceId(2), 1).unwrap();
        let lost = timelines.complete(COMPUTE, FenceValue(u64::MAX));
        assert_eq!(lost, Err(Error::DeviceLost));
        assert_eq!(
            timelines.complete(DIRECT, FenceValue(1)),
            Err(Error::DeviceLost)
        );
        assert_eq!(
            timelines.cpu_signal(TitleFenceId(1), 1),
            Err(Error::DeviceLost)
        );
        let after = timelines.execute(line(0), DIRECT, &[]);
        assert_eq!(after, Err(Error::DeviceLost));
        assert_eq!(timelines.reached(TitleFenceId(1)), 0);
        assert_eq!(timelines.reached(TitleFenceId(2)), 0);
        let report = timelines.report();
        assert!(report.device_lost);
        assert_eq!(report.in_flight.len(), 2);
    }

    #[test]
    fn a_value_already_completed_needs_no_wait_on_the_card() {
        let mut timelines = with_queues(&[COMPUTE, STAGING]);
        timelines.execute(line(1), COMPUTE, &[]).unwrap();
        timelines.complete(COMPUTE, FenceValue(1)).unwrap();
        let staged = timelines.execute(line(1), STAGING, &[]).unwrap();
        assert_eq!(staged.submitted[0].gpu_waits, []);
        assert_eq!(timelines.counters().route_changes, 1);
    }

    #[test]
    fn a_device_lost_by_another_sign_completes_nothing_either() {
        let mut timelines = with_queues(&[DIRECT]);
        timelines.execute(line(0), DIRECT, &[]).unwrap();
        timelines.signal(line(0), TitleFenceId(1), 1).unwrap();
        timelines.lose_device();
        assert_eq!(
            timelines.complete(DIRECT, FenceValue(1)),
            Err(Error::DeviceLost)
        );
        assert_eq!(timelines.reached(TitleFenceId(1)), 0);
        assert!(timelines.report().device_lost);
    }

    #[test]
    fn misuse_is_refused() {
        let mut timelines = with_queues(&[DIRECT]);
        assert_eq!(
            timelines.add_queue(DIRECT),
            Err(Error::QueueAlreadyKnown(DIRECT))
        );
        assert_eq!(TimelineId::new(5), None);
        let unknown = timelines.execute(line(0), COMPUTE, &[]);
        assert_eq!(unknown, Err(Error::UnknownQueue(COMPUTE)));
        let ahead = timelines.complete(DIRECT, FenceValue(1));
        let expected = Error::CompletedAhead {
            queue: DIRECT,
            completed: FenceValue(1),
            signalled: FenceValue(0),
        };
        assert_eq!(ahead, Err(expected));
        timelines.execute(line(0), DIRECT, &[]).unwrap();
        timelines.complete(DIRECT, FenceValue(1)).unwrap();
        // A completed value never goes back.
        timelines.complete(DIRECT, FenceValue(0)).unwrap();
        assert_eq!(timelines.report().queues[0].completed, FenceValue(1));
    }

    /// A small generator of our own (xorshift64*), so a seed gives the same run everywhere.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
        }

        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    /// One segment the run took, as the test follows it.
    struct Segment {
        timeline: usize,
        waits: Vec<TitleWait>,
        done: bool,
    }

    /// One signal the run took, with the segments of its timeline in front of it.
    struct SignalTaken {
        fence: TitleFenceId,
        value: u64,
        before: Vec<usize>,
        landed: bool,
    }

    /// A queue of the card as the test runs it: `(segment, value, waits on the card)`.
    type OnQueue = VecDeque<(usize, FenceValue, Vec<(QueueId, FenceValue)>)>;

    /// The module under test, and the card as the test runs it: each queue completes its
    /// segments in order, each one only once its waits on the card are met.
    struct Run {
        timelines: Timelines,
        rng: Rng,
        card: BTreeMap<QueueId, OnQueue>,
        done: BTreeMap<QueueId, FenceValue>,
        segments: Vec<Segment>,
        not_submitted: [VecDeque<usize>; TIMELINES],
        order: [Vec<usize>; TIMELINES],
        signals: Vec<SignalTaken>,
        not_landed: [VecDeque<usize>; TIMELINES],
        next_value: [u64; TIMELINES],
        cpu: BTreeMap<TitleFenceId, u64>,
        landed: u64,
        /// Title fences that moved before the work in front of them, as the test sees it.
        early: u64,
        /// Segments submitted or completed while a wait of theirs was not met.
        forced: u64,
        /// Segments that completed before an earlier segment of their timeline.
        out_of_order: u64,
    }

    /// Timeline `t` runs on its native queue `t` and its staging queue `10 + t`.
    fn queues_of(timeline: usize) -> [QueueId; 2] {
        let native = timeline as u32;
        [QueueId(native), QueueId(10 + native)]
    }

    impl Run {
        fn new(seed: u64) -> Self {
            let mut timelines = Timelines::default();
            let mut card = BTreeMap::new();
            let mut done = BTreeMap::new();
            for queue in (0..TIMELINES).flat_map(queues_of) {
                timelines.add_queue(queue).unwrap();
                card.insert(queue, VecDeque::new());
                done.insert(queue, FenceValue(0));
            }
            Self {
                timelines,
                rng: Rng(seed),
                card,
                done,
                segments: Vec::new(),
                not_submitted: Default::default(),
                order: Default::default(),
                signals: Vec::new(),
                not_landed: Default::default(),
                next_value: [0; TIMELINES],
                cpu: BTreeMap::new(),
                landed: 0,
                early: 0,
                forced: 0,
                out_of_order: 0,
            }
        }

        /// Whether the title's CPU has met a wait, or nothing had to: a fence starts at 0.
        fn cpu_meets(&self, wait: TitleWait) -> bool {
            wait.value == 0
                || self
                    .cpu
                    .get(&wait.fence)
                    .is_some_and(|&value| value >= wait.value)
        }

        /// Whether a wait has a signal taken, or a value from the title's CPU, that meets it.
        fn signalled(&self, wait: TitleWait) -> bool {
            self.cpu_meets(wait)
                || (self.signals.iter())
                    .any(|signal| signal.fence == wait.fence && signal.value >= wait.value)
        }

        /// Whether a wait is met on the card: by the title's CPU, or by a signal whose work has
        /// all completed.
        fn met(&self, wait: TitleWait) -> bool {
            self.cpu_meets(wait)
                || self.signals.iter().any(|signal| {
                    signal.fence == wait.fence
                        && signal.value >= wait.value
                        && signal
                            .before
                            .iter()
                            .all(|&segment| self.segments[segment].done)
                })
        }

        fn follow(&mut self, progress: Progress) {
            for submitted in progress.submitted {
                let timeline = submitted.timeline.index();
                let segment = self.not_submitted[timeline].pop_front().unwrap();
                let waits = self.segments[segment].waits.clone();
                if !waits.iter().all(|&wait| self.signalled(wait)) {
                    self.forced += 1;
                }
                let queue = self.card.get_mut(&submitted.queue).unwrap();
                queue.push_back((segment, submitted.value, submitted.gpu_waits));
            }
            for landed in progress.landed {
                let timeline = landed.timeline.index();
                let signal = self.not_landed[timeline].pop_front().unwrap();
                let taken = &mut self.signals[signal];
                assert_eq!((taken.fence, taken.value), (landed.fence, landed.value));
                taken.landed = true;
                if !taken
                    .before
                    .iter()
                    .all(|&segment| self.segments[segment].done)
                {
                    self.early += 1;
                }
                self.landed += 1;
            }
        }

        fn execute(&mut self) {
            let timeline = self.rng.below(TIMELINES as u64) as usize;
            let queue = queues_of(timeline)[self.rng.below(2) as usize];
            let mut waits = Vec::new();
            for _ in 0..self.rng.below(3) {
                let fence = self.rng.below(TIMELINES as u64) as usize;
                // Now and then one value past the last signal, so that the timeline holds.
                let value = self.rng.below(self.next_value[fence] + 2);
                waits.push(wait(fence as u64, value));
            }
            let at = TimelineId(timeline as u8);
            match self.timelines.execute(at, queue, &waits) {
                Err(Error::Cycle(_)) => {}
                result => {
                    let segment = self.segments.len();
                    let done = false;
                    self.segments.push(Segment {
                        timeline,
                        waits,
                        done,
                    });
                    self.not_submitted[timeline].push_back(segment);
                    self.order[timeline].push(segment);
                    self.follow(result.unwrap());
                }
            }
        }

        fn signal(&mut self) {
            let timeline = self.rng.below(TIMELINES as u64) as usize;
            self.next_value[timeline] += 1;
            let (fence, value) = (TitleFenceId(timeline as u64), self.next_value[timeline]);
            match self
                .timelines
                .signal(TimelineId(timeline as u8), fence, value)
            {
                Err(Error::Cycle(_)) => {}
                result => {
                    let before = self.order[timeline].clone();
                    let landed = false;
                    self.not_landed[timeline].push_back(self.signals.len());
                    self.signals.push(SignalTaken {
                        fence,
                        value,
                        before,
                        landed,
                    });
                    self.follow(result.unwrap());
                }
            }
        }

        /// The title's CPU writes the next value of a fence, which frees what waits for it.
        fn cpu_signal(&mut self) {
            let fence = self.rng.below(TIMELINES as u64) as usize;
            self.next_value[fence] += 1;
            let (id, value) = (TitleFenceId(fence as u64), self.next_value[fence]);
            self.cpu.insert(id, value);
            let progress = self.timelines.cpu_signal(id, value);
            self.follow(progress.unwrap());
        }

        /// Completes the front segment of a queue whose waits on the card are met, if any.
        fn complete(&mut self, from: u64) -> bool {
            let queues: Vec<QueueId> = self.card.keys().copied().collect();
            for step in 0..queues.len() {
                let queue = queues[(from as usize + step) % queues.len()];
                let Some((_, _, gpu_waits)) = self.card[&queue].front() else {
                    continue;
                };
                if !gpu_waits
                    .iter()
                    .all(|(other, value)| self.done[other] >= *value)
                {
                    continue;
                }
                let on_queue = self.card.get_mut(&queue).unwrap();
                let (segment, value, _) = on_queue.pop_front().unwrap();
                let timeline = self.segments[segment].timeline;
                let order = &self.order[timeline];
                let position = order.iter().position(|&other| other == segment).unwrap();
                if !order[..position]
                    .iter()
                    .all(|&other| self.segments[other].done)
                {
                    self.out_of_order += 1;
                }
                let waits = self.segments[segment].waits.clone();
                if !waits.iter().all(|&wait| self.met(wait)) {
                    self.forced += 1;
                }
                self.segments[segment].done = true;
                self.done.insert(queue, value);
                let progress = self.timelines.complete(queue, value).unwrap();
                self.follow(progress);
                return true;
            }
            false
        }
    }

    #[test]
    fn a_random_run_keeps_each_timeline_in_order_and_never_moves_a_title_fence_early() {
        for seed in [0x5eed_0001_u64, 0x5eed_0002, 0x5eed_0003, 0x5eed_0004] {
            let mut run = Run::new(seed);
            for _ in 0..3_000 {
                match run.rng.below(100) {
                    0..40 => run.execute(),
                    40..55 => run.signal(),
                    55..58 => run.cpu_signal(),
                    _ => {
                        let from = run.rng.next();
                        run.complete(from);
                    }
                }
            }
            while run.complete(0) {}

            let counters = run.timelines.counters().clone();
            assert_eq!(counters.title_fence_early_moves, 0, "seed {seed:#x}");
            let checks = (run.early, run.forced, run.out_of_order);
            assert_eq!(checks, (0, 0, 0), "seed {seed:#x}");
            // The card drains: no segment waits on the card for a value nobody submitted.
            assert!(run.card.values().all(VecDeque::is_empty), "seed {seed:#x}");
            // A timeline left holding has a wait at its front that nothing has met.
            for (timeline, held) in run.not_submitted.iter().enumerate() {
                if let Some(&segment) = held.front() {
                    let waits = &run.segments[segment].waits;
                    let unmet = waits.iter().any(|&wait| !run.met(wait));
                    assert!(
                        unmet,
                        "seed {seed:#x}, timeline {timeline}: held for nothing"
                    );
                }
            }
            // With the card drained, a signal not landed still has a segment held in front.
            for (index, taken) in run.signals.iter().enumerate() {
                let waiting = taken
                    .before
                    .iter()
                    .any(|&segment| !run.segments[segment].done);
                assert!(taken.landed || waiting, "seed {seed:#x}, signal {index}");
            }
            // The run went through every path it checks.
            assert!(run.landed > 100, "seed {seed:#x}: {} landed", run.landed);
            assert!(counters.route_changes > 100, "seed {seed:#x}: {counters:?}");
            assert!(
                counters.wait_promoted_to_gpu_fence > 0,
                "seed {seed:#x}: {counters:?}"
            );
            assert!(
                counters.wait_held_cpu_upgraded > 0,
                "seed {seed:#x}: {counters:?}"
            );
            assert!(
                counters.wait_held_cpu_resolved > 0,
                "seed {seed:#x}: {counters:?}"
            );
            assert!(counters.cycles_refused > 0, "seed {seed:#x}: {counters:?}");
        }
    }
}
