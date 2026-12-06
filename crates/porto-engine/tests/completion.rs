//! The completion join (P22, porto#504): every consumer gets every event once, in order; values
//! of two queues never meet; a lost device frees nothing.

use std::collections::{BTreeMap, BTreeSet};

use porto_descriptors::slot_ring::SlotRing;
use porto_engine::completion::{
    Completion, Consumer, DEVICE_REMOVED, Dropped, Event, OneQueue, ReadsError, Refusal,
    RingReaders,
};
use porto_resources::destruction::DestructionQueue;
use porto_types::{FenceValue, ListId, QueueId};

const DIRECT: QueueId = QueueId(0);
const COPY: QueueId = QueueId(1);

/// Writes down every event it gets. With `skip`, it drops the event of that number, as a
/// consumer that misses one would.
#[derive(Default)]
struct Recorder {
    seen: Vec<String>,
    skip: Option<usize>,
    count: usize,
}

impl Consumer for Recorder {
    fn name(&self) -> &'static str {
        "recorder"
    }

    fn deliver(&mut self, event: &Event<'_>) -> Result<(), Refusal> {
        if self.skip != Some(self.count) {
            self.seen.push(format!("{event:?}"));
        }
        self.count += 1;
        Ok(())
    }
}

/// The join delivered the event and no consumer refused it.
#[track_caller]
fn ok(result: Result<Vec<Refusal>, Dropped>) {
    assert_eq!(result, Ok(Vec::new()));
}

/// A list, as the model knows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ListState {
    Open,
    Submitted(QueueId, FenceValue),
    Aborted,
}

struct Model {
    lists: BTreeMap<ListId, ListState>,
    completed: BTreeMap<QueueId, FenceValue>,
}

impl Model {
    /// The card is done with `list`: it was aborted, or its queue passed its value.
    fn done(&self, list: ListId) -> bool {
        match self.lists[&list] {
            ListState::Open => false,
            ListState::Aborted => true,
            ListState::Submitted(queue, value) => self
                .completed
                .get(&queue)
                .is_some_and(|seen| *seen >= value),
        }
    }

    fn open(&self) -> Vec<ListId> {
        self.lists
            .iter()
            .filter(|(_, state)| **state == ListState::Open)
            .map(|(list, _)| *list)
            .collect()
    }
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

/// Sends `event` through `join` to the four consumers and writes it down in `sent`.
fn send(
    join: &mut Completion,
    event: Event<'_>,
    sent: &mut Vec<String>,
    consumers: &mut [&mut dyn Consumer],
) {
    sent.push(format!("{event:?}"));
    let refused = join
        .send(event, consumers)
        .expect("nothing is dropped before a loss");
    assert!(refused.is_empty(), "{refused:?}");
}

/// A seeded run of opened, submitted, aborted and completed lists on two queues, with
/// completions out of order, through one join. Each list reads one or two ranges of the ring,
/// and some ranges are closed while their list still records. Every recorder's log must equal
/// what was sent, and the two real consumers must never free what a list that is not done may
/// still read. Returns what was sent and the recorders' logs.
fn random_run(steps: usize, skip: Option<usize>) -> (Vec<String>, Vec<Vec<String>>) {
    let mut rng = Rng(0x2545_F491_4F6C_DD1D);
    let mut first = Recorder::default();
    let mut second = Recorder {
        skip,
        ..Recorder::default()
    };
    let mut destruction = DestructionQueue::<u64>::default();
    let mut ring = RingReaders::new(SlotRing::new(32));
    let mut join = Completion::new();
    let mut sent = Vec::new();
    let mut model = Model {
        lists: BTreeMap::new(),
        completed: BTreeMap::new(),
    };
    let mut signalled: BTreeMap<QueueId, u64> = BTreeMap::new();
    // The lists each retired resource waits on.
    let mut horizons: BTreeMap<u64, BTreeSet<ListId>> = BTreeMap::new();
    // Each list's ranges, and each visible slot's last list.
    let mut ranges: BTreeMap<ListId, Vec<_>> = BTreeMap::new();
    let mut slot_owner: BTreeMap<u32, ListId> = BTreeMap::new();
    let (mut next_list, mut next_resource) = (0u64, 0u64);
    let (mut freed, mut reused, mut early_closes) = (0usize, 0usize, 0usize);

    for _ in 0..steps {
        let roll = rng.next();
        let open = model.open();
        let mut consumers: [&mut dyn Consumer; 4] =
            [&mut first, &mut second, &mut destruction, &mut ring];
        match roll % 10 {
            0..=2 => {
                let list = ListId(next_list);
                next_list += 1;
                model.lists.insert(list, ListState::Open);
                send(&mut join, Event::Opened(list), &mut sent, &mut consumers);
                // The list reads one or two new ranges, and a resource is retired while it may
                // still name it.
                for _ in 0..1 + (roll >> 40) % 2 {
                    let count = 1 + (roll >> 32) as u32 % 4;
                    if let Ok(range) = ring.allocate(count) {
                        for slot in range.first..range.first + range.count {
                            if let Some(before) = slot_owner.insert(slot, list) {
                                reused += 1;
                                assert!(
                                    model.done(before),
                                    "slot {slot} handed out again while {before:?} may read it"
                                );
                            }
                        }
                        ring.reads(list, range.id).unwrap();
                        // At times the caller closes the range while the list still records:
                        // it must still wait for the list.
                        if (roll >> 44).is_multiple_of(4) {
                            assert_eq!(ring.close(range.id), Ok(0));
                            early_closes += 1;
                        } else {
                            ranges.entry(list).or_default().push(range.id);
                        }
                    }
                }
                let resource = next_resource;
                next_resource += 1;
                horizons.insert(resource, open.iter().copied().chain([list]).collect());
                destruction.retire(resource, []);
            }
            3..=5 if !open.is_empty() => {
                let queue = if roll & 0x100 == 0 { DIRECT } else { COPY };
                let take = 1 + (roll >> 12) as usize % open.len().min(3);
                let lists: Vec<ListId> = open.iter().copied().take(take).collect();
                let value = signalled.entry(queue).or_insert(0);
                *value += 1 + (roll >> 20) % 3;
                let value = FenceValue(*value);
                for list in &lists {
                    model
                        .lists
                        .insert(*list, ListState::Submitted(queue, value));
                }
                let event = Event::Submitted {
                    lists: &lists,
                    queue,
                    value,
                };
                send(&mut join, event, &mut sent, &mut consumers);
                // No more lists read their ranges.
                for list in &lists {
                    for range in ranges.remove(list).unwrap_or_default() {
                        ring.close(range).unwrap();
                    }
                }
            }
            6 if !open.is_empty() => {
                let list = open[(roll >> 12) as usize % open.len()];
                model.lists.insert(list, ListState::Aborted);
                send(&mut join, Event::Aborted(list), &mut sent, &mut consumers);
                for range in ranges.remove(&list).unwrap_or_default() {
                    ring.close(range).unwrap();
                }
            }
            _ => {
                // A completion, at times below one already seen.
                let queue = if roll & 0x200 == 0 { DIRECT } else { COPY };
                let top = signalled.get(&queue).copied().unwrap_or(0);
                let value = FenceValue((roll >> 24) % (top + 1));
                let seen = model.completed.entry(queue).or_insert(value);
                *seen = (*seen).max(value);
                send(
                    &mut join,
                    Event::Completed { queue, value },
                    &mut sent,
                    &mut consumers,
                );
            }
        }
        for resource in destruction.drain_ready() {
            for list in &horizons[&resource] {
                assert!(
                    model.done(*list),
                    "resource {resource} freed while {list:?} may name it"
                );
            }
            freed += 1;
        }
    }
    assert!(freed > 0, "the run never freed a resource");
    assert!(reused > 0, "the run never handed a slot out twice");
    assert!(early_closes > 0, "the run never closed a range early");

    // The end: every open list is aborted and every queue passes its last value. A consumer
    // that missed an event would now still hold something.
    let open = model.open();
    for list in &open {
        let mut consumers: [&mut dyn Consumer; 4] =
            [&mut first, &mut second, &mut destruction, &mut ring];
        send(&mut join, Event::Aborted(*list), &mut sent, &mut consumers);
        for range in ranges.remove(list).unwrap_or_default() {
            ring.close(range).unwrap();
        }
    }
    for (queue, top) in signalled.clone() {
        let mut consumers: [&mut dyn Consumer; 4] =
            [&mut first, &mut second, &mut destruction, &mut ring];
        let event = Event::Completed {
            queue,
            value: FenceValue(top),
        };
        send(&mut join, event, &mut sent, &mut consumers);
    }
    freed += destruction.drain_ready().len();
    assert_eq!(
        freed as u64, next_resource,
        "a retired resource was never freed"
    );
    assert!(ring.allocate(32).is_ok(), "a range was never released");
    assert_eq!(
        ring.recording(),
        0,
        "the ring still tracks a list that is gone"
    );
    assert_eq!(join.counters().delivered as usize, sent.len());
    assert_eq!(
        first.seen, sent,
        "a consumer's log differs from what was sent"
    );
    (sent, vec![first.seen, second.seen])
}

#[test]
fn each_consumer_gets_each_event_once_in_order_over_a_random_run() {
    let (sent, logs) = random_run(20_000, None);
    for log in &logs {
        assert_eq!(log, &sent);
    }
    assert!(sent.iter().any(|event| event.starts_with("Aborted")));
    assert!(sent.iter().any(|event| event.contains("QueueId(1)")));
}

#[test]
fn a_consumer_that_misses_one_event_fails_the_check() {
    let (sent, logs) = random_run(2_000, Some(500));
    assert_ne!(logs[1], sent, "a missed event went unnoticed");
    assert_eq!(logs[1].len(), sent.len() - 1);
}

#[test]
fn values_of_two_queues_are_never_compared() {
    let mut destruction = DestructionQueue::<&str>::default();
    let mut ring = RingReaders::new(SlotRing::new(4));
    let mut direct_values = Vec::new();
    let mut one = OneQueue::new(DIRECT, |value| direct_values.push(value));
    let mut join = Completion::new();
    ok(join.send(
        Event::Opened(ListId(1)),
        &mut [&mut destruction, &mut ring, &mut one],
    ));
    let range = ring.allocate(4).unwrap();
    ring.reads(ListId(1), range.id).unwrap();
    let submitted = Event::Submitted {
        lists: &[ListId(1)],
        queue: DIRECT,
        value: FenceValue(5),
    };
    ok(join.send(submitted, &mut [&mut destruction, &mut ring, &mut one]));
    destruction.retire("texture", []);
    ring.close(range.id).unwrap();
    // The copy queue passing 1,000 says nothing about the direct queue's 5.
    let copy_done = Event::Completed {
        queue: COPY,
        value: FenceValue(1_000),
    };
    ok(join.send(copy_done, &mut [&mut destruction, &mut ring, &mut one]));
    assert!(destruction.drain_ready().is_empty());
    assert!(ring.allocate(1).is_err());
    let direct_done = Event::Completed {
        queue: DIRECT,
        value: FenceValue(5),
    };
    ok(join.send(direct_done, &mut [&mut destruction, &mut ring, &mut one]));
    assert_eq!(destruction.drain_ready(), ["texture"]);
    assert!(ring.allocate(1).is_ok());
    // The one-number consumer only ever saw its own queue's value.
    assert_eq!(direct_values, [FenceValue(5)]);
}

/// A destruction queue, a ring of `slots` and a one-queue consumer, with list 1 recording and
/// reading the whole ring, and a resource retired while it records.
struct Waiting {
    destruction: DestructionQueue<&'static str>,
    ring: RingReaders,
    range: porto_descriptors::slot_ring::RangeId,
    join: Completion,
}

impl Waiting {
    fn new(slots: u32) -> Self {
        let mut destruction = DestructionQueue::default();
        let mut ring = RingReaders::new(SlotRing::new(slots));
        let mut join = Completion::new();
        ok(join.send(Event::Opened(ListId(1)), &mut [&mut destruction, &mut ring]));
        let range = ring.allocate(slots).unwrap();
        ring.reads(ListId(1), range.id).unwrap();
        destruction.retire("texture", []);
        Self {
            destruction,
            ring,
            range: range.id,
            join,
        }
    }

    fn send(&mut self, event: Event<'_>) -> Result<Vec<Refusal>, Dropped> {
        self.join
            .send(event, &mut [&mut self.destruction, &mut self.ring])
    }

    /// Nothing was freed: the resource is still retired and the ring has no free slot.
    fn nothing_freed(&mut self) {
        assert!(self.destruction.drain_ready().is_empty());
        assert!(self.ring.allocate(1).is_err());
    }
}

#[test]
fn a_lost_device_frees_nothing_in_any_consumer() {
    let mut waiting = Waiting::new(2);
    let submitted = Event::Submitted {
        lists: &[ListId(1)],
        queue: DIRECT,
        value: FenceValue(3),
    };
    ok(waiting.send(submitted));
    let lost = Event::Completed {
        queue: DIRECT,
        value: DEVICE_REMOVED,
    };
    assert_eq!(waiting.send(lost), Ok(Vec::new()));
    assert_eq!(waiting.join.device_lost(), Some(DIRECT));
    // The owner uses its consumers between two events, as it must: the join keeps its latch.
    waiting.destruction.retire("buffer", []);
    assert_eq!(waiting.ring.close(waiting.range), Ok(0));
    let mut direct_values = Vec::new();
    let mut one = OneQueue::new(DIRECT, |value| direct_values.push(value));
    // After the loss, nothing completes and nothing is submitted, on any queue.
    for event in [
        Event::Completed {
            queue: DIRECT,
            value: FenceValue(3),
        },
        Event::Completed {
            queue: COPY,
            value: FenceValue(9),
        },
        Event::Submitted {
            lists: &[],
            queue: COPY,
            value: FenceValue(1),
        },
        Event::DeviceLost(COPY),
    ] {
        let result = waiting.join.send(
            event,
            &mut [&mut waiting.destruction, &mut waiting.ring, &mut one],
        );
        assert_eq!(result, Err(Dropped::AfterDeviceLost));
    }
    let counters = waiting.join.counters();
    assert_eq!((counters.delivered, counters.dropped), (3, 4));
    waiting.nothing_freed();
    assert!(direct_values.is_empty());
}

#[test]
fn a_range_whose_submission_was_dropped_by_a_loss_is_never_released() {
    let mut waiting = Waiting::new(2);
    ok(waiting.send(Event::DeviceLost(COPY)));
    let submitted = Event::Submitted {
        lists: &[ListId(1)],
        queue: DIRECT,
        value: FenceValue(3),
    };
    assert_eq!(waiting.send(submitted), Err(Dropped::AfterDeviceLost));
    // The caller closes the range after the submission, as the ring's contract says.
    assert_eq!(waiting.ring.close(waiting.range), Ok(0));
    waiting.nothing_freed();
}

#[test]
fn a_range_whose_submission_no_fence_reaches_is_never_released() {
    let mut waiting = Waiting::new(2);
    let submitted = Event::Submitted {
        lists: &[ListId(1)],
        queue: COPY,
        value: DEVICE_REMOVED,
    };
    assert_eq!(
        waiting.send(submitted),
        Err(Dropped::SubmittedToDeviceRemoved(COPY))
    );
    // The join stops as a loss does: every consumer was told, and later completions drop.
    assert_eq!(waiting.join.device_lost(), Some(COPY));
    assert_eq!(waiting.ring.close(waiting.range), Ok(0));
    let done = Event::Completed {
        queue: COPY,
        value: FenceValue(1_000),
    };
    assert_eq!(waiting.send(done), Err(Dropped::AfterDeviceLost));
    let counters = waiting.join.counters();
    // Opened and the DeviceLost the join sent itself; the submission and the completion drop.
    assert_eq!((counters.delivered, counters.dropped), (2, 2));
    waiting.nothing_freed();
}

#[test]
fn a_range_closed_while_its_list_records_waits_for_the_list() {
    let mut waiting = Waiting::new(2);
    assert_eq!(waiting.ring.close(waiting.range), Ok(0));
    assert!(waiting.ring.allocate(1).is_err());
    // Submitted: now it waits for the fence, and only the fence releases it.
    let submitted = Event::Submitted {
        lists: &[ListId(1)],
        queue: DIRECT,
        value: FenceValue(4),
    };
    ok(waiting.send(submitted));
    assert!(waiting.ring.allocate(1).is_err());
    let done = Event::Completed {
        queue: DIRECT,
        value: FenceValue(4),
    };
    ok(waiting.send(done));
    assert!(waiting.ring.allocate(2).is_ok());
}

#[test]
fn a_refused_submission_stops_the_join_and_a_retry_frees_nothing() {
    let mut destruction = DestructionQueue::<&str>::default();
    let mut ring = RingReaders::new(SlotRing::new(4));
    let mut join = Completion::new();
    ok(join.send(Event::Opened(ListId(2)), &mut [&mut destruction, &mut ring]));
    let range = ring.allocate(4).unwrap();
    ring.reads(ListId(2), range.id).unwrap();
    destruction.retire("texture", []);
    // List 2 twice in one batch: the destruction queue refuses the batch, the ring takes it.
    // The consumers now disagree on list 2, so the join stops as a loss does.
    let twice = Event::Submitted {
        lists: &[ListId(2), ListId(2)],
        queue: DIRECT,
        value: FenceValue(4),
    };
    let refused = join
        .send(twice, &mut [&mut destruction, &mut ring])
        .unwrap();
    assert_eq!(refused.len(), 1);
    assert_eq!(refused[0].consumer, "destruction");
    assert_eq!(join.device_lost(), Some(DIRECT));
    // The caller retries: it is dropped, and nothing is freed early.
    let retry = Event::Submitted {
        lists: &[ListId(2)],
        queue: DIRECT,
        value: FenceValue(6),
    };
    assert_eq!(
        join.send(retry, &mut [&mut destruction, &mut ring]),
        Err(Dropped::AfterDeviceLost)
    );
    assert_eq!(ring.close(range.id), Ok(0));
    let done = Event::Completed {
        queue: DIRECT,
        value: FenceValue(6),
    };
    assert_eq!(
        join.send(done, &mut [&mut destruction, &mut ring]),
        Err(Dropped::AfterDeviceLost)
    );
    assert!(destruction.drain_ready().is_empty());
    assert!(ring.allocate(1).is_err());
}

#[test]
fn a_submission_not_ahead_of_its_queue_reaches_no_consumer() {
    // Behind a value the queue was submitted to, or equal to it, with or without its
    // completion seen, or after a stale, lower completion.
    for (completed, value) in [
        (None, 4),
        (None, 5),
        (Some(5), 5),
        (Some(5), 4),
        (Some(3), 4),
    ] {
        let highest = FenceValue(5);
        let mut destruction = DestructionQueue::<&str>::default();
        let mut ring = RingReaders::new(SlotRing::new(4));
        let mut join = Completion::new();
        for list in [ListId(1), ListId(2)] {
            ok(join.send(Event::Opened(list), &mut [&mut destruction, &mut ring]));
        }
        let first = Event::Submitted {
            lists: &[ListId(1)],
            queue: DIRECT,
            value: FenceValue(5),
        };
        ok(join.send(first, &mut [&mut destruction, &mut ring]));
        if let Some(completed) = completed {
            let done = Event::Completed {
                queue: DIRECT,
                value: FenceValue(completed),
            };
            ok(join.send(done, &mut [&mut destruction, &mut ring]));
        }
        // List 2's range is closed while it records, and a resource retired.
        let range = ring.allocate(4).unwrap();
        ring.reads(ListId(2), range.id).unwrap();
        assert_eq!(ring.close(range.id), Ok(0));
        destruction.retire("texture", []);
        let behind = Event::Submitted {
            lists: &[ListId(2)],
            queue: DIRECT,
            value: FenceValue(value),
        };
        assert_eq!(
            join.send(behind, &mut [&mut destruction, &mut ring]),
            Err(Dropped::SubmittedNotAhead {
                queue: DIRECT,
                value: FenceValue(value),
                highest,
            })
        );
        // The ring never took a value it had already reached, and the join stopped.
        assert_eq!(join.device_lost(), Some(DIRECT));
        assert!(
            ring.allocate(1).is_err(),
            "released at {value} after {completed:?}"
        );
        assert!(destruction.drain_ready().is_empty());
    }
}

#[test]
fn a_completion_seen_before_its_submission_is_accepted() {
    // A poll can come before the submission's event: the card already passed 5. The join
    // must not take it as a falling value, and what waits for 5 is free at once.
    let mut destruction = DestructionQueue::<&str>::default();
    let mut ring = RingReaders::new(SlotRing::new(4));
    let mut join = Completion::new();
    ok(join.send(Event::Opened(ListId(1)), &mut [&mut destruction, &mut ring]));
    let range = ring.allocate(4).unwrap();
    ring.reads(ListId(1), range.id).unwrap();
    destruction.retire("texture", []);
    let done = Event::Completed {
        queue: DIRECT,
        value: FenceValue(5),
    };
    ok(join.send(done, &mut [&mut destruction, &mut ring]));
    let submitted = Event::Submitted {
        lists: &[ListId(1)],
        queue: DIRECT,
        value: FenceValue(5),
    };
    ok(join.send(submitted, &mut [&mut destruction, &mut ring]));
    assert_eq!(join.device_lost(), None);
    assert_eq!(ring.close(range.id), Ok(1));
    assert_eq!(destruction.drain_ready(), ["texture"]);
    // A value reached but never submitted here is done too: 6 after a poll of 7 is accepted.
    let later = Event::Completed {
        queue: DIRECT,
        value: FenceValue(7),
    };
    ok(join.send(later, &mut [&mut destruction, &mut ring]));
    ok(join.send(Event::Opened(ListId(2)), &mut [&mut destruction, &mut ring]));
    let six = Event::Submitted {
        lists: &[ListId(2)],
        queue: DIRECT,
        value: FenceValue(6),
    };
    ok(join.send(six, &mut [&mut destruction, &mut ring]));
    assert_eq!(join.device_lost(), None);
}

#[test]
fn a_first_submission_to_zero_reaches_no_consumer() {
    // A fence starts at 0: a queue's first submission to 0 is already reached.
    let mut destruction = DestructionQueue::<&str>::default();
    let mut ring = RingReaders::new(SlotRing::new(4));
    let mut join = Completion::new();
    ok(join.send(Event::Opened(ListId(1)), &mut [&mut destruction, &mut ring]));
    let range = ring.allocate(4).unwrap();
    ring.reads(ListId(1), range.id).unwrap();
    assert_eq!(ring.close(range.id), Ok(0));
    let zero = Event::Submitted {
        lists: &[ListId(1)],
        queue: COPY,
        value: FenceValue(0),
    };
    assert_eq!(
        join.send(zero, &mut [&mut destruction, &mut ring]),
        Err(Dropped::SubmittedNotAhead {
            queue: COPY,
            value: FenceValue(0),
            highest: FenceValue(0),
        })
    );
    assert_eq!(join.device_lost(), Some(COPY));
    assert!(ring.allocate(1).is_err());
}

#[test]
fn a_range_read_by_two_lists_on_two_queues_waits_for_both() {
    let mut ring = RingReaders::new(SlotRing::new(4));
    let mut join = Completion::new();
    for list in [ListId(1), ListId(2)] {
        ok(join.send(Event::Opened(list), &mut [&mut ring]));
    }
    let range = ring.allocate(4).unwrap();
    ring.reads(ListId(1), range.id).unwrap();
    ring.reads(ListId(2), range.id).unwrap();
    let on_direct = Event::Submitted {
        lists: &[ListId(1)],
        queue: DIRECT,
        value: FenceValue(3),
    };
    ok(join.send(on_direct, &mut [&mut ring]));
    let on_copy = Event::Submitted {
        lists: &[ListId(2)],
        queue: COPY,
        value: FenceValue(8),
    };
    ok(join.send(on_copy, &mut [&mut ring]));
    assert_eq!(ring.close(range.id), Ok(0));
    for (queue, value) in [(DIRECT, 3), (COPY, 7)] {
        let done = Event::Completed {
            queue,
            value: FenceValue(value),
        };
        ok(join.send(done, &mut [&mut ring]));
        assert!(
            ring.allocate(1).is_err(),
            "released before {queue:?} passed"
        );
    }
    let done = Event::Completed {
        queue: COPY,
        value: FenceValue(8),
    };
    ok(join.send(done, &mut [&mut ring]));
    assert!(ring.allocate(4).is_ok());
}

#[test]
fn a_range_closed_while_two_lists_record_waits_for_both() {
    let mut ring = RingReaders::new(SlotRing::new(4));
    let mut join = Completion::new();
    for list in [ListId(1), ListId(2)] {
        ok(join.send(Event::Opened(list), &mut [&mut ring]));
    }
    let range = ring.allocate(4).unwrap();
    ring.reads(ListId(1), range.id).unwrap();
    ring.reads(ListId(2), range.id).unwrap();
    // Closed while both lists record: the close waits for the last reader.
    assert_eq!(ring.close(range.id), Ok(0));
    let on_direct = Event::Submitted {
        lists: &[ListId(1)],
        queue: DIRECT,
        value: FenceValue(3),
    };
    ok(join.send(on_direct, &mut [&mut ring]));
    let done = Event::Completed {
        queue: DIRECT,
        value: FenceValue(3),
    };
    ok(join.send(done, &mut [&mut ring]));
    assert!(ring.allocate(1).is_err(), "released while list 2 records");
    let on_copy = Event::Submitted {
        lists: &[ListId(2)],
        queue: COPY,
        value: FenceValue(8),
    };
    ok(join.send(on_copy, &mut [&mut ring]));
    assert!(ring.allocate(1).is_err(), "released before COPY passed 8");
    let done = Event::Completed {
        queue: COPY,
        value: FenceValue(8),
    };
    ok(join.send(done, &mut [&mut ring]));
    assert!(ring.allocate(4).is_ok());
}

#[test]
fn a_range_is_read_only_while_open() {
    let mut ring = RingReaders::new(SlotRing::new(4));
    let mut other_ring = RingReaders::new(SlotRing::new(4));
    let mut join = Completion::new();
    ok(join.send(Event::Opened(ListId(1)), &mut [&mut ring]));
    // A range of another ring was never handed out here.
    let foreign = other_ring.allocate(2).unwrap();
    let range = ring.allocate(1).unwrap();
    assert_ne!(foreign.id, range.id);
    assert_eq!(
        ring.reads(ListId(1), foreign.id),
        Err(ReadsError::NotOpen(foreign.id))
    );
    // A closed range is not read any more.
    ring.close(range.id).unwrap();
    assert_eq!(
        ring.reads(ListId(1), range.id),
        Err(ReadsError::NotOpen(range.id))
    );
}

#[test]
fn a_range_is_read_only_by_a_recording_list() {
    let mut ring = RingReaders::new(SlotRing::new(4));
    let mut join = Completion::new();
    let range = ring.allocate(1).unwrap();
    assert_eq!(
        ring.reads(ListId(1), range.id),
        Err(ReadsError::NotRecording(ListId(1)))
    );
    ok(join.send(Event::Opened(ListId(1)), &mut [&mut ring]));
    assert_eq!(ring.reads(ListId(1), range.id), Ok(()));
    let submitted = Event::Submitted {
        lists: &[ListId(1)],
        queue: DIRECT,
        value: FenceValue(1),
    };
    ok(join.send(submitted, &mut [&mut ring]));
    assert_eq!(
        ring.reads(ListId(1), range.id),
        Err(ReadsError::NotRecording(ListId(1)))
    );
}

#[test]
fn a_refusal_is_reported_and_the_others_still_get_the_event() {
    let mut destruction = DestructionQueue::<u8>::default();
    let mut recorder = Recorder::default();
    let mut join = Completion::new();
    // The destruction queue never saw list 9 open, so it refuses the abort.
    let refused = join
        .send(
            Event::Aborted(ListId(9)),
            &mut [&mut destruction, &mut recorder],
        )
        .unwrap();
    assert_eq!(refused.len(), 1);
    assert_eq!(refused[0].consumer, "destruction");
    assert_eq!(join.counters().refused, 1);
    assert_eq!(recorder.seen, ["Aborted(ListId(9))"]);
}

#[test]
fn an_abort_after_a_loss_releases_nothing() {
    // The range closed first, then its list aborted.
    let mut waiting = Waiting::new(2);
    ok(waiting.send(Event::DeviceLost(DIRECT)));
    assert_eq!(waiting.ring.close(waiting.range), Ok(0));
    ok(waiting.send(Event::Aborted(ListId(1))));
    waiting.nothing_freed();
    // The range closed while its list recorded, then the loss, then the abort.
    let mut waiting = Waiting::new(2);
    assert_eq!(waiting.ring.close(waiting.range), Ok(0));
    ok(waiting.send(Event::DeviceLost(DIRECT)));
    ok(waiting.send(Event::Aborted(ListId(1))));
    waiting.nothing_freed();
    // The list aborted first, then its range closed.
    let mut waiting = Waiting::new(2);
    ok(waiting.send(Event::DeviceLost(DIRECT)));
    ok(waiting.send(Event::Aborted(ListId(1))));
    assert_eq!(waiting.ring.close(waiting.range), Ok(0));
    waiting.nothing_freed();
}

#[test]
fn the_one_queue_consumer_passes_only_rising_values() {
    let mut values = Vec::new();
    let mut one = OneQueue::new(DIRECT, |value| values.push(value));
    let mut join = Completion::new();
    for value in [5, 3, 5, 9, 1] {
        let done = Event::Completed {
            queue: DIRECT,
            value: FenceValue(value),
        };
        ok(join.send(done, &mut [&mut one]));
    }
    assert_eq!(values, [FenceValue(5), FenceValue(9)]);
}

#[test]
fn the_ring_releases_nothing_on_a_completion_after_its_loss() {
    // Delivered straight to the ring, past the join's own latch.
    let mut ring = RingReaders::new(SlotRing::new(2));
    ring.deliver(&Event::Opened(ListId(1))).unwrap();
    let range = ring.allocate(2).unwrap();
    ring.reads(ListId(1), range.id).unwrap();
    let submitted = Event::Submitted {
        lists: &[ListId(1)],
        queue: DIRECT,
        value: FenceValue(2),
    };
    ring.deliver(&submitted).unwrap();
    assert_eq!(ring.close(range.id), Ok(0));
    ring.deliver(&Event::DeviceLost(COPY)).unwrap();
    let done = Event::Completed {
        queue: DIRECT,
        value: FenceValue(2),
    };
    assert_eq!(ring.deliver(&done), Ok(()));
    assert!(ring.allocate(1).is_err());
}
