//! One completion event for everything that waits on the card (piece P22, part of N4, N5 and
//! N9; porto#504).
//!
//! Resources waiting to be destroyed (N4), descriptor slots the card may still read (N5) and
//! texture tiles (N9) all wait for the same thing: the lists that may read them to be submitted,
//! and the fences of their queues to pass. [`Completion`] takes those events once, from the one
//! place that sees them, and hands each one to every [`Consumer`], once and in the order it
//! came:
//! - [`Event::Opened`]: a list began recording;
//! - [`Event::Submitted`]: lists went to a queue, complete when its fence reaches a value;
//! - [`Event::Aborted`]: a list will never be submitted;
//! - [`Event::Completed`]: a queue's fence reached a value;
//! - [`Event::DeviceLost`]: a fence said the device was removed (`u64::MAX`, porto's N4 spec
//!   §4.7). From then on no completion is delivered, so no consumer frees anything.
//!
//! **The join stops as a loss does** when the consumers could disagree on what the card may
//! still read: a submission to `u64::MAX`, a submission whose value its queue was already
//! submitted to, or a submission any consumer refused. Each consumer gets
//! [`Event::DeviceLost`], and nothing completes after it. Freeing nothing is the safe
//! answer; a caller that refused a submission by mistake has to make a new join.
//!
//! **Values of two queues are never compared** (`porto-types`' rule for [`FenceValue`]): every
//! value travels with its queue, and a consumer that keeps one number only takes it from one
//! queue ([`OneQueue`]).
//!
//! **Consumers in `main` now:** N4's [`DestructionQueue`] and N5's [`SlotRing`]
//! ([`RingReaders`]). The upload ring, the tile heap and the queue timelines join as they merge.
//!
//! **One join for the life of the device:** [`Completion`] keeps the device-loss latch, and
//! lends itself the consumers on each [`Completion::send`], so their owner can still use them
//! between two events.
//!
//! **Threads:** [`Completion::send`] takes `&mut self`, so the events come from one owner, in
//! one order, or the caller serialises them.

use std::collections::{BTreeMap, BTreeSet};

use porto_descriptors::slot_ring::{RangeId, RingError, SlotRange, SlotRing};
use porto_resources::destruction::{DestructionQueue, EventError};
use porto_types::{FenceValue, ListId, QueueId};

/// The fence value that says the device was removed (porto's N4 spec §4.7). No fence reaches
/// it, so it completes nothing.
pub const DEVICE_REMOVED: FenceValue = FenceValue(u64::MAX);

/// Something that happened to the lists, as every consumer sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event<'a> {
    /// A list began recording.
    Opened(ListId),
    /// The lists went to `queue` in one submission, complete when its fence reaches `value`.
    Submitted {
        /// The lists of the submission.
        lists: &'a [ListId],
        /// The queue they went to.
        queue: QueueId,
        /// The value `queue`'s fence reaches when they are complete.
        value: FenceValue,
    },
    /// The list was dropped before it was submitted.
    Aborted(ListId),
    /// `queue`'s fence reached `value`.
    Completed {
        /// The queue whose fence moved.
        queue: QueueId,
        /// The value it reached.
        value: FenceValue,
    },
    /// `queue`'s fence said the device was removed. Nothing completes after this.
    DeviceLost(QueueId),
}

/// A consumer turned an event down. The others still get it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    /// Which consumer, as it names itself.
    pub consumer: &'static str,
    /// Why, in its own words.
    pub why: String,
}

/// Anything that waits on the card.
pub trait Consumer {
    /// A short name for refusals.
    fn name(&self) -> &'static str;

    /// One event, in the order they happened. Each event comes once.
    fn deliver(&mut self, event: &Event<'_>) -> Result<(), Refusal>;
}

/// Why [`Completion::send`] did not deliver an event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dropped {
    /// The device was lost before: nothing is submitted or completes any more.
    AfterDeviceLost,
    /// A submission to a value no fence ever reaches.
    SubmittedToDeviceRemoved(QueueId),
    /// A submission whose value is not above every value its queue was submitted to: a
    /// consumer could take it as done already and free what its lists read.
    SubmittedNotAhead {
        /// The queue it went to.
        queue: QueueId,
        /// The value it asked for.
        value: FenceValue,
        /// The highest value that queue was submitted to before.
        highest: FenceValue,
    },
}

/// What the join has done since it was made.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CompletionCounters {
    /// Events handed to the consumers.
    pub delivered: u64,
    /// Events not delivered ([`Dropped`]).
    pub dropped: u64,
    /// Times a consumer turned an event down.
    pub refused: u64,
}

/// The one place the events come in, and go out to every consumer.
///
/// It keeps only what must outlive one event: whether the device was lost, the highest value
/// each queue was submitted to, and its counters.
/// The consumers are lent to each [`Completion::send`], so their owner can use them between
/// two events (retire a resource, allocate or close a range) without losing the latch. Make
/// one join for the life of the device, and pass it the same consumers, in the same order,
/// every time.
#[derive(Debug, Default)]
pub struct Completion {
    lost: Option<QueueId>,
    highest: BTreeMap<QueueId, FenceValue>,
    counters: CompletionCounters,
}

impl Completion {
    /// A join with no event seen yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// The queue whose fence said the device was removed, or whose submission stopped the
    /// join, if one did.
    pub fn device_lost(&self) -> Option<QueueId> {
        self.lost
    }

    /// What the join has done since it was made.
    pub fn counters(&self) -> CompletionCounters {
        self.counters
    }

    /// Hands `event` to each of `consumers` once, in that order, and returns what they
    /// refused.
    /// - A completion to [`DEVICE_REMOVED`] goes out as [`Event::DeviceLost`], once. After it,
    ///   completions and submissions are dropped, so no consumer frees anything.
    /// - A submission to [`DEVICE_REMOVED`] is dropped, and the join stops as if the device
    ///   were lost: no fence reaches that value, so its lists could never complete.
    /// - A submission whose value is not above every value its queue was submitted to (0 for
    ///   a queue not submitted to yet, a fence's first value) is dropped before any consumer
    ///   sees it, and the join stops the same way. A completion does not count: a poll can
    ///   come before its submission's event, and a value reached but never submitted here is
    ///   done, so releasing what waits for it is right.
    /// - A submission that any consumer refuses is delivered to the others, and then the join
    ///   stops the same way: the consumers no longer agree on which lists are recording.
    pub fn send(
        &mut self,
        event: Event<'_>,
        consumers: &mut [&mut dyn Consumer],
    ) -> Result<Vec<Refusal>, Dropped> {
        let event = match event {
            Event::Completed { queue, value } if value == DEVICE_REMOVED => {
                Event::DeviceLost(queue)
            }
            other => other,
        };
        if self.lost.is_some()
            && matches!(
                event,
                Event::Completed { .. } | Event::Submitted { .. } | Event::DeviceLost(_)
            )
        {
            self.counters.dropped += 1;
            return Err(Dropped::AfterDeviceLost);
        }
        if let Event::Submitted { queue, value, .. } = event
            && value == DEVICE_REMOVED
        {
            self.counters.dropped += 1;
            self.lose(queue, consumers);
            return Err(Dropped::SubmittedToDeviceRemoved(queue));
        }
        // A fence starts at 0, so a queue not submitted to yet has reached 0 already.
        if let Event::Submitted { queue, value, .. } = event
            && let highest = self.highest.get(&queue).copied().unwrap_or(FenceValue(0))
            && value <= highest
        {
            self.counters.dropped += 1;
            self.lose(queue, consumers);
            return Err(Dropped::SubmittedNotAhead {
                queue,
                value,
                highest,
            });
        }
        // Past the check above, a submission's value is always the queue's new highest.
        if let Event::Submitted { queue, value, .. } = event {
            self.highest.insert(queue, value);
        }
        if let Event::DeviceLost(queue) = event {
            self.lost = Some(queue);
        }
        let mut refused = self.deliver(&event, consumers);
        if let Event::Submitted { queue, .. } = event
            && !refused.is_empty()
        {
            refused.extend(self.lose(queue, consumers));
        }
        Ok(refused)
    }

    /// Stops the join: every consumer gets [`Event::DeviceLost`] for `queue`.
    fn lose(&mut self, queue: QueueId, consumers: &mut [&mut dyn Consumer]) -> Vec<Refusal> {
        self.lost = Some(queue);
        self.deliver(&Event::DeviceLost(queue), consumers)
    }

    fn deliver(&mut self, event: &Event<'_>, consumers: &mut [&mut dyn Consumer]) -> Vec<Refusal> {
        self.counters.delivered += 1;
        let mut refused = Vec::new();
        for consumer in consumers.iter_mut() {
            if let Err(refusal) = consumer.deliver(event) {
                refused.push(refusal);
            }
        }
        self.counters.refused += refused.len() as u64;
        refused
    }
}

fn refusal(consumer: &'static str, why: impl std::fmt::Debug) -> Refusal {
    Refusal {
        consumer,
        why: format!("{why:?}"),
    }
}

/// N4's destruction queue, fed by the join.
impl<T> Consumer for DestructionQueue<T> {
    fn name(&self) -> &'static str {
        "destruction"
    }

    fn deliver(&mut self, event: &Event<'_>) -> Result<(), Refusal> {
        let done: Result<(), EventError> = match *event {
            Event::Opened(list) => self.open_list(list),
            Event::Submitted {
                lists,
                queue,
                value,
            } => self.submit(lists, queue, value),
            Event::Aborted(list) => self.abort(list),
            Event::Completed { queue, value } => self.complete(queue, value),
            // The queue latches the loss and frees nothing after it.
            Event::DeviceLost(queue) => match self.complete(queue, DEVICE_REMOVED) {
                Err(EventError::DeviceLost) => Ok(()),
                other => other,
            },
        };
        done.map_err(|why| refusal("destruction", why))
    }
}

/// N5's ring of shader-visible slots, fed by the join.
///
/// The caller hands out and closes ranges through it, never through the ring itself, and says
/// which ranges each recording list reads ([`RingReaders::reads`]). Then:
/// - a submission makes every range of its lists wait for the submission's queue and value;
/// - a range is closed in the ring only once no recording list reads it, so a range whose list
///   is still recording, or whose submission was dropped, is never released;
/// - after [`Event::DeviceLost`] nothing is closed any more, so nothing is released.
#[derive(Debug)]
pub struct RingReaders {
    ring: SlotRing,
    /// The ranges each list reads, from [`Event::Opened`] until it is submitted or aborted.
    lists: BTreeMap<ListId, BTreeSet<RangeId>>,
    /// Ranges handed out through [`RingReaders::allocate`] and not yet closed by the caller.
    handed: BTreeSet<RangeId>,
    /// Ranges the caller closed while a recording list still read them.
    closing: BTreeSet<RangeId>,
    lost: bool,
}

/// Why [`RingReaders::reads`] refused. The range does not wait for the list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadsError {
    /// The list is not recording: never opened, or already submitted or aborted.
    NotRecording(ListId),
    /// The range was not handed out here, or the caller already closed it, so it may be free
    /// again.
    NotOpen(RangeId),
}

impl RingReaders {
    /// The join's view of `ring`.
    pub fn new(ring: SlotRing) -> Self {
        Self {
            ring,
            lists: BTreeMap::new(),
            handed: BTreeSet::new(),
            closing: BTreeSet::new(),
            lost: false,
        }
    }

    /// The ring, to read: what it waits for, its counters.
    pub fn ring(&self) -> &SlotRing {
        &self.ring
    }

    /// Lists the join still tracks: opened, and neither submitted nor aborted.
    pub fn recording(&self) -> usize {
        self.lists.len()
    }

    /// Hands out `count` contiguous slots ([`SlotRing::allocate`]).
    pub fn allocate(&mut self, count: u32) -> Result<SlotRange, RingError> {
        let range = self.ring.allocate(count)?;
        self.handed.insert(range.id);
        Ok(range)
    }

    /// The recording `list` reads `range`, which was handed out here and is not closed yet.
    pub fn reads(&mut self, list: ListId, range: RangeId) -> Result<(), ReadsError> {
        if !self.handed.contains(&range) {
            return Err(ReadsError::NotOpen(range));
        }
        self.lists
            .get_mut(&list)
            .ok_or(ReadsError::NotRecording(list))?
            .insert(range);
        Ok(())
    }

    /// No more lists will be told to read `range`. It is closed in the ring now if no
    /// recording list reads it, or once the last of them is submitted or aborted. Returns how
    /// many ranges the ring released. After a lost device it closes nothing.
    pub fn close(&mut self, range: RangeId) -> Result<u32, RingError> {
        self.handed.remove(&range);
        if self.lost {
            return Ok(0);
        }
        if self.read_while_recording(range) {
            self.closing.insert(range);
            return Ok(0);
        }
        self.ring.close(range)
    }

    fn read_while_recording(&self, range: RangeId) -> bool {
        self.lists.values().any(|ranges| ranges.contains(&range))
    }

    /// Closes the ranges the caller closed that no recording list reads any more.
    fn close_ready(&mut self) -> Result<(), RingError> {
        if self.lost {
            return Ok(());
        }
        let ready: Vec<RangeId> = self
            .closing
            .iter()
            .copied()
            .filter(|range| !self.read_while_recording(*range))
            .collect();
        let mut first_error = Ok(());
        for range in ready {
            self.closing.remove(&range);
            if let Err(error) = self.ring.close(range) {
                first_error = first_error.and(Err(error));
            }
        }
        first_error
    }
}

impl Consumer for RingReaders {
    fn name(&self) -> &'static str {
        "slot_ring"
    }

    fn deliver(&mut self, event: &Event<'_>) -> Result<(), Refusal> {
        let done: Result<(), RingError> = match *event {
            Event::Opened(list) => {
                self.lists.entry(list).or_default();
                Ok(())
            }
            Event::Submitted {
                lists,
                queue,
                value,
            } => {
                // Every range waits, even when another is refused: one error must not leave
                // the others free to be released while the card reads them.
                let mut first_error = Ok(());
                for list in lists {
                    for range in self.lists.remove(list).unwrap_or_default() {
                        if let Err(error) = self.ring.read_by(range, queue, value) {
                            first_error = first_error.and(Err(error));
                        }
                    }
                }
                let closed = self.close_ready();
                first_error.and(closed)
            }
            // An aborted list never reads its ranges: they wait for it no more.
            Event::Aborted(list) => {
                self.lists.remove(&list);
                self.close_ready()
            }
            // After a loss the ring takes no completion, even from another join.
            Event::Completed { .. } if self.lost => Ok(()),
            Event::Completed { queue, value } => self.ring.completed(queue, value).map(drop),
            // The ring refuses the removed device's value and releases nothing, and from now on
            // no range is closed.
            Event::DeviceLost(queue) => {
                self.lost = true;
                match self.ring.completed(queue, DEVICE_REMOVED) {
                    Err(RingError::DeviceRemoved(_)) => Ok(()),
                    other => other.map(drop),
                }
            }
        };
        done.map_err(|why| refusal("slot_ring", why))
    }
}

/// A consumer that keeps one fence value only, so it takes the completions of one queue and
/// never sees another's (a value of another queue would compare as if it were its own). It
/// passes a value only when it is higher than the last one, so the number it feeds never goes
/// back.
pub struct OneQueue<F: FnMut(FenceValue)> {
    queue: QueueId,
    last: Option<FenceValue>,
    completed: F,
}

impl<F: FnMut(FenceValue)> OneQueue<F> {
    /// Calls `completed` with each new highest value `queue`'s fence reaches, and with
    /// nothing else.
    pub fn new(queue: QueueId, completed: F) -> Self {
        Self {
            queue,
            last: None,
            completed,
        }
    }
}

impl<F: FnMut(FenceValue)> Consumer for OneQueue<F> {
    fn name(&self) -> &'static str {
        "one_queue"
    }

    fn deliver(&mut self, event: &Event<'_>) -> Result<(), Refusal> {
        if let Event::Completed { queue, value } = *event
            && queue == self.queue
            && self.last.is_none_or(|last| value > last)
        {
            self.last = Some(value);
            (self.completed)(value);
        }
        Ok(())
    }
}
