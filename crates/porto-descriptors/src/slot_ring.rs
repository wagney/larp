//! The ring of descriptor slots, released by fences (piece P09, part of N5; porto#477).
//!
//! The slots here are the ones the card reads: the shader-visible heap. A range of them is
//! handed out, written, and read by the lists that bind it. It is handed out again only once
//! every one of those lists is complete:
//! - each list that may read a range is recorded with its queue and the fence value that
//!   queue reaches when the list is complete ([`SlotRing::read_by`]);
//! - a range takes no more readers once it is closed ([`SlotRing::close`]), and until then it
//!   is never released, so a range is never freed between two of its lists;
//! - a range is released when it is closed and every queue that reads it has completed its
//!   value ([`SlotRing::completed`]). Values of two queues are never compared, and a sample
//!   that says the device was removed (`u64::MAX`) completes nothing.
//!
//! Ranges are released in the order they were handed out, as a ring: a range done before an
//! older one waits for it. **So the ring suits ranges that live about as long as one
//! submission**, such as the copy at submission of porto#302. One range kept open for long
//! (a version that lives until the title rewrites its table, or a copy kept for an unchanged
//! region 2 table) holds every younger range, and the ring fills behind it. Such ranges need
//! another allocator; this one does not decide that.
//!
//! A range never wraps: if it does not fit before the ring's end, it starts at slot 0 and the
//! end is skipped until the range is released. A ring with no room says so, counts it, and can
//! say what it waits for ([`SlotRing::oldest`]); it never hands out a slot that is in use.
//!
//! **Threads:** every call takes `&mut self` and nothing inside is shared, so one owner calls
//! it, or the caller serialises the calls. A [`RangeId`] belongs to the ring that handed it out:
//! another ring refuses it.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU32, Ordering};

use porto_types::{FenceValue, QueueId};

/// The value a fence reports once the device is removed (porto's N4 spec §4.7). It is not a
/// completion.
pub const DEVICE_REMOVED: FenceValue = FenceValue(u64::MAX);

/// Tells the rings of one process apart, so that a range's id is refused by another ring.
static NEXT_RING: AtomicU32 = AtomicU32::new(0);

/// One range handed out, until it is released, in the ring that handed it out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RangeId {
    ring: u32,
    n: u64,
}

/// Slots `first .. first + count` of the shader-visible heap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SlotRange {
    /// The range, as the ring knows it until it is released.
    pub id: RangeId,
    /// The first slot of the range.
    pub first: u32,
    /// How many slots the range holds.
    pub count: u32,
}

/// Why the ring refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RingError {
    /// No room for `wanted` contiguous slots now; nothing in use was touched.
    Full {
        /// The slots asked for.
        wanted: u32,
        /// The slots free in all, contiguous or not.
        free: u32,
    },
    /// A range of 0 slots, or of more than the ring holds.
    BadCount {
        /// The slots asked for.
        wanted: u32,
        /// The slots the ring holds.
        capacity: u32,
    },
    /// The range was released, or never handed out.
    Unknown(RangeId),
    /// The range was handed out by another ring; nothing here changed.
    Foreign(RangeId),
    /// The range is closed and takes no more readers.
    Closed(RangeId),
    /// The fence said the device was removed; nothing was released.
    DeviceRemoved(QueueId),
}

/// What the ring has done since it was made.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RingCounters {
    /// Ranges handed out.
    pub handed_out: u64,
    /// Ranges released, their fences reached.
    pub released: u64,
    /// Ranges refused because the ring had no room.
    pub refused_full: u64,
    /// Slots skipped at the ring's end, so that a range does not wrap.
    pub skipped: u64,
    /// Fence samples refused because they said the device was removed.
    pub device_removed: u64,
}

/// What the oldest live range waits for: the range every younger one waits behind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Waiting {
    /// The oldest live range.
    pub id: RangeId,
    /// Still taking readers: nothing completes it until it is closed.
    pub open: bool,
    /// The queues it reads on whose fence has not reached the value, with that value.
    pub pending: Vec<(QueueId, FenceValue)>,
}

#[derive(Debug)]
struct Live {
    n: u64,
    first: u32,
    count: u32,
    /// Slots skipped at the ring's end just before this range, held with it.
    skipped: u32,
    closed: bool,
    /// The highest value of each queue that a reader waits for.
    readers: Vec<(QueueId, FenceValue)>,
}

/// The shader-visible slots, handed out as ranges and released by fences.
#[derive(Debug)]
pub struct SlotRing {
    tag: u32,
    capacity: u32,
    /// Where the next range starts, if it fits.
    head: u32,
    /// Slots held: the live ranges and the slots skipped before them.
    used: u32,
    /// Live ranges, oldest first. Their numbers follow each other, so a number finds its
    /// range by its distance from the oldest.
    live: VecDeque<Live>,
    next: u64,
    completed: HashMap<QueueId, FenceValue>,
    counters: RingCounters,
}

impl SlotRing {
    /// A ring of `capacity` slots, numbered from 0.
    pub fn new(capacity: u32) -> Self {
        Self {
            tag: NEXT_RING.fetch_add(1, Ordering::Relaxed),
            capacity,
            head: 0,
            used: 0,
            live: VecDeque::new(),
            next: 0,
            completed: HashMap::new(),
            counters: RingCounters::default(),
        }
    }

    /// The number of slots.
    pub fn capacity(&self) -> u32 {
        self.capacity
    }

    /// Slots held now, skipped ones included.
    pub fn used(&self) -> u32 {
        self.used
    }

    /// What the ring has done since it was made.
    pub fn counters(&self) -> RingCounters {
        self.counters
    }

    /// Hands out `count` contiguous slots that no list can still read.
    pub fn allocate(&mut self, count: u32) -> Result<SlotRange, RingError> {
        if count == 0 || count > self.capacity {
            return Err(RingError::BadCount {
                wanted: count,
                capacity: self.capacity,
            });
        }
        let free = self.capacity - self.used;
        let placed = match self.live.front() {
            // An empty ring starts again at 0, wherever `head` was.
            None => Some((0, 0)),
            Some(_) if count > free => None,
            Some(oldest) => {
                // The oldest range's skipped slots sit at the ring's end, before it.
                let tail = oldest.first;
                if self.head >= tail {
                    if count <= self.capacity - self.head {
                        Some((self.head, 0))
                    } else if count <= tail {
                        Some((0, self.capacity - self.head))
                    } else {
                        None
                    }
                } else if count <= tail - self.head {
                    Some((self.head, 0))
                } else {
                    // Not reached: here `tail - head` is all the free room, and `count` fits
                    // in it (checked above). Kept so that a change to that check cannot
                    // hand out a slot in use.
                    None
                }
            }
        };
        let Some((first, skipped)) = placed else {
            self.counters.refused_full += 1;
            return Err(RingError::Full {
                wanted: count,
                free,
            });
        };
        let n = self.next;
        self.next += 1;
        self.live.push_back(Live {
            n,
            first,
            count,
            skipped,
            closed: false,
            readers: Vec::new(),
        });
        self.used += count + skipped;
        self.head = (first + count) % self.capacity;
        self.counters.handed_out += 1;
        self.counters.skipped += u64::from(skipped);
        Ok(SlotRange {
            id: RangeId { ring: self.tag, n },
            first,
            count,
        })
    }

    fn find(&mut self, id: RangeId) -> Result<&mut Live, RingError> {
        if id.ring != self.tag {
            return Err(RingError::Foreign(id));
        }
        let oldest = self.live.front().ok_or(RingError::Unknown(id))?.n;
        let at = id.n.checked_sub(oldest).ok_or(RingError::Unknown(id))?;
        let at = usize::try_from(at).map_err(|_| RingError::Unknown(id))?;
        self.live.get_mut(at).ok_or(RingError::Unknown(id))
    }

    /// A list that may read the range was submitted on `queue`, and is complete when that
    /// queue's fence reaches `value`. [`DEVICE_REMOVED`] is refused, as in
    /// [`SlotRing::completed`]: no fence ever reaches it, so a range waiting for it would never
    /// be released.
    pub fn read_by(
        &mut self,
        id: RangeId,
        queue: QueueId,
        value: FenceValue,
    ) -> Result<(), RingError> {
        if value == DEVICE_REMOVED {
            return Err(RingError::DeviceRemoved(queue));
        }
        let live = self.find(id)?;
        if live.closed {
            return Err(RingError::Closed(id));
        }
        match live.readers.iter_mut().find(|(q, _)| *q == queue) {
            Some((_, waits)) => *waits = (*waits).max(value),
            None => live.readers.push((queue, value)),
        }
        Ok(())
    }

    /// No more lists will read the range. Returns how many ranges were released.
    pub fn close(&mut self, id: RangeId) -> Result<u32, RingError> {
        self.find(id)?.closed = true;
        Ok(self.release())
    }

    /// `queue`'s fence reached `value`. A value below one already seen changes nothing.
    /// Returns how many ranges were released. [`DEVICE_REMOVED`] is refused and counted: it
    /// completes nothing, so no range a removed device may still name is handed out again.
    pub fn completed(&mut self, queue: QueueId, value: FenceValue) -> Result<u32, RingError> {
        if value == DEVICE_REMOVED {
            self.counters.device_removed += 1;
            return Err(RingError::DeviceRemoved(queue));
        }
        let seen = self.completed.entry(queue).or_insert(value);
        *seen = (*seen).max(value);
        Ok(self.release())
    }

    /// What the oldest live range waits for, if there is one. When the ring is full, the
    /// caller waits on these values.
    pub fn oldest(&self) -> Option<Waiting> {
        let live = self.live.front()?;
        Some(Waiting {
            id: RangeId {
                ring: self.tag,
                n: live.n,
            },
            open: !live.closed,
            pending: live
                .readers
                .iter()
                .filter(|(queue, value)| !self.reached(*queue, *value))
                .copied()
                .collect(),
        })
    }

    fn reached(&self, queue: QueueId, value: FenceValue) -> bool {
        self.completed.get(&queue).is_some_and(|c| *c >= value)
    }

    fn done(&self, live: &Live) -> bool {
        live.closed
            && live
                .readers
                .iter()
                .all(|(queue, value)| self.reached(*queue, *value))
    }

    fn release(&mut self) -> u32 {
        let mut released = 0;
        while let Some(oldest) = self.live.front() {
            if !self.done(oldest) {
                break;
            }
            self.used -= oldest.count + oldest.skipped;
            self.live.pop_front();
            released += 1;
        }
        self.counters.released += u64::from(released);
        released
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    const DIRECT: QueueId = QueueId(0);
    const COMPUTE: QueueId = QueueId(1);

    #[test]
    fn a_range_waits_for_every_reader_on_every_queue() {
        let mut ring = SlotRing::new(16);
        let range = ring.allocate(4).unwrap();
        ring.read_by(range.id, DIRECT, FenceValue(5)).unwrap();
        ring.read_by(range.id, COMPUTE, FenceValue(2)).unwrap();
        ring.read_by(range.id, DIRECT, FenceValue(3)).unwrap();
        assert_eq!(ring.close(range.id), Ok(0));
        assert_eq!(ring.completed(DIRECT, FenceValue(4)), Ok(0));
        // A value of the compute queue says nothing about the direct one.
        assert_eq!(ring.completed(COMPUTE, FenceValue(9)), Ok(0));
        assert_eq!(ring.completed(DIRECT, FenceValue(5)), Ok(1));
        assert_eq!(ring.used(), 0);
    }

    #[test]
    fn an_open_range_is_never_released() {
        let mut ring = SlotRing::new(16);
        let range = ring.allocate(4).unwrap();
        ring.read_by(range.id, DIRECT, FenceValue(1)).unwrap();
        assert_eq!(ring.completed(DIRECT, FenceValue(10)), Ok(0));
        // A list submitted later still finds the range.
        ring.read_by(range.id, DIRECT, FenceValue(11)).unwrap();
        assert_eq!(ring.close(range.id), Ok(0));
        assert_eq!(ring.completed(DIRECT, FenceValue(11)), Ok(1));
    }

    #[test]
    fn a_closed_range_takes_no_reader_and_a_released_one_is_unknown() {
        let mut ring = SlotRing::new(16);
        let range = ring.allocate(4).unwrap();
        ring.read_by(range.id, DIRECT, FenceValue(1)).unwrap();
        ring.close(range.id).unwrap();
        assert_eq!(
            ring.read_by(range.id, DIRECT, FenceValue(2)),
            Err(RingError::Closed(range.id))
        );
        ring.completed(DIRECT, FenceValue(1)).unwrap();
        assert_eq!(
            ring.read_by(range.id, DIRECT, FenceValue(2)),
            Err(RingError::Unknown(range.id))
        );
        assert_eq!(ring.close(range.id), Err(RingError::Unknown(range.id)));
    }

    #[test]
    fn a_closed_range_no_list_read_is_released_at_once() {
        let mut ring = SlotRing::new(16);
        let range = ring.allocate(4).unwrap();
        assert_eq!(ring.close(range.id), Ok(1));
        assert_eq!(ring.used(), 0);
    }

    #[test]
    fn a_full_ring_says_so_counts_it_and_never_overwrites() {
        let mut ring = SlotRing::new(8);
        let a = ring.allocate(5).unwrap();
        ring.read_by(a.id, DIRECT, FenceValue(1)).unwrap();
        ring.close(a.id).unwrap();
        assert_eq!(
            ring.allocate(4),
            Err(RingError::Full { wanted: 4, free: 3 })
        );
        assert_eq!(ring.counters().refused_full, 1);
        let b = ring.allocate(3).unwrap();
        assert_eq!((b.first, b.count), (5, 3));
        assert_eq!(
            ring.allocate(1),
            Err(RingError::Full { wanted: 1, free: 0 })
        );
        assert_eq!(ring.counters().refused_full, 2);
        assert_eq!(
            ring.allocate(0),
            Err(RingError::BadCount {
                wanted: 0,
                capacity: 8
            })
        );
        assert_eq!(
            ring.allocate(9),
            Err(RingError::BadCount {
                wanted: 9,
                capacity: 8
            })
        );
    }

    #[test]
    fn a_range_that_does_not_fit_at_the_end_starts_at_zero() {
        let mut ring = SlotRing::new(10);
        let a = ring.allocate(4).unwrap();
        let b = ring.allocate(4).unwrap();
        ring.close(a.id).unwrap();
        // Slots 8 and 9 are free but too few: the range starts at 0 and skips them.
        let c = ring.allocate(3).unwrap();
        assert_eq!((c.first, c.count), (0, 3));
        assert_eq!(ring.counters().skipped, 2);
        assert_eq!(ring.used(), 4 + 2 + 3);
        // The skipped slots are held until the range after them is released.
        assert!(ring.allocate(2).is_err());
        ring.close(b.id).unwrap();
        ring.close(c.id).unwrap();
        assert_eq!(ring.used(), 0);
    }

    #[test]
    fn a_range_done_early_waits_for_an_older_one() {
        let mut ring = SlotRing::new(8);
        let a = ring.allocate(4).unwrap();
        let b = ring.allocate(4).unwrap();
        ring.read_by(a.id, DIRECT, FenceValue(2)).unwrap();
        ring.read_by(b.id, COMPUTE, FenceValue(1)).unwrap();
        ring.close(a.id).unwrap();
        ring.close(b.id).unwrap();
        assert_eq!(ring.completed(COMPUTE, FenceValue(1)), Ok(0));
        assert!(ring.allocate(1).is_err());
        assert_eq!(ring.completed(DIRECT, FenceValue(2)), Ok(2));
    }

    #[test]
    fn a_fence_value_never_goes_back() {
        let mut ring = SlotRing::new(8);
        assert_eq!(ring.completed(DIRECT, FenceValue(5)), Ok(0));
        assert_eq!(ring.completed(DIRECT, FenceValue(2)), Ok(0));
        // Still 5: a range that waits for 3 is released as soon as it is closed.
        let a = ring.allocate(4).unwrap();
        ring.read_by(a.id, DIRECT, FenceValue(3)).unwrap();
        assert_eq!(ring.close(a.id), Ok(1));
    }

    #[test]
    fn a_removed_device_completes_nothing() {
        let mut ring = SlotRing::new(1);
        let a = ring.allocate(1).unwrap();
        ring.read_by(a.id, DIRECT, FenceValue(5)).unwrap();
        ring.close(a.id).unwrap();
        assert_eq!(
            ring.completed(DIRECT, DEVICE_REMOVED),
            Err(RingError::DeviceRemoved(DIRECT))
        );
        assert_eq!(ring.counters().device_removed, 1);
        assert!(ring.allocate(1).is_err());
        assert_eq!(ring.completed(DIRECT, FenceValue(5)), Ok(1));
    }

    #[test]
    fn a_range_never_waits_for_a_removed_device() {
        // No fence reaches u64::MAX, so a range waiting for it would never be released.
        let mut ring = SlotRing::new(2);
        let a = ring.allocate(1).unwrap();
        assert_eq!(
            ring.read_by(a.id, DIRECT, DEVICE_REMOVED),
            Err(RingError::DeviceRemoved(DIRECT))
        );
        assert_eq!(ring.oldest().unwrap().pending, Vec::new());
        assert_eq!(ring.close(a.id), Ok(1));
    }

    #[test]
    fn a_range_id_from_another_ring_is_refused_and_changes_nothing() {
        let mut first = SlotRing::new(4);
        let mut second = SlotRing::new(4);
        let a = first.allocate(1).unwrap();
        let b = second.allocate(1).unwrap();
        assert_eq!(second.close(a.id), Err(RingError::Foreign(a.id)));
        assert_eq!(
            second.read_by(a.id, DIRECT, FenceValue(1)),
            Err(RingError::Foreign(a.id))
        );
        assert_eq!(second.used(), 1);
        assert_eq!(second.oldest().map(|w| (w.id, w.open)), Some((b.id, true)));
        assert_eq!(first.close(a.id), Ok(1));
    }

    #[test]
    fn one_long_lived_range_holds_every_younger_one() {
        // A range kept open, as a version or a kept region 2 copy would be, holds the ring:
        // the younger ranges are done, but none is released behind it.
        let mut ring = SlotRing::new(8);
        let long = ring.allocate(1).unwrap();
        for _ in 0..7 {
            let short = ring.allocate(1).unwrap();
            ring.close(short.id).unwrap();
        }
        assert_eq!(ring.used(), 8);
        assert_eq!(
            ring.allocate(1),
            Err(RingError::Full { wanted: 1, free: 0 })
        );
        assert_eq!(
            ring.oldest(),
            Some(Waiting {
                id: long.id,
                open: true,
                pending: Vec::new()
            })
        );
        assert_eq!(ring.close(long.id), Ok(8));
    }

    #[test]
    fn a_full_ring_says_what_it_waits_for() {
        let mut ring = SlotRing::new(4);
        let a = ring.allocate(4).unwrap();
        ring.read_by(a.id, DIRECT, FenceValue(3)).unwrap();
        ring.read_by(a.id, COMPUTE, FenceValue(7)).unwrap();
        ring.close(a.id).unwrap();
        ring.completed(DIRECT, FenceValue(3)).unwrap();
        assert!(ring.allocate(1).is_err());
        assert_eq!(
            ring.oldest(),
            Some(Waiting {
                id: a.id,
                open: false,
                pending: vec![(COMPUTE, FenceValue(7))]
            })
        );
        assert_eq!(ring.completed(COMPUTE, FenceValue(7)), Ok(1));
        assert_eq!(ring.oldest(), None);
    }

    /// A seeded run of ranges, lists on two queues and fences that complete out of order,
    /// checked against a plain model: no slot is ever handed out while a list that may read
    /// it is incomplete, or while the range that holds it is still open.
    #[test]
    fn no_slot_is_handed_out_while_a_list_may_read_it_over_a_random_run() {
        struct Model {
            first: u32,
            count: u32,
            closed: bool,
            readers: Vec<(QueueId, FenceValue)>,
        }
        let mut state = 0x2545_F491_4F6C_DD1Du64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let queues = [DIRECT, COMPUTE];
        let mut ring = SlotRing::new(1000);
        // A BTreeMap, so the run replays the same way in every process.
        let mut model: BTreeMap<RangeId, Model> = BTreeMap::new();
        // Per queue: the last value submitted, and the last completed.
        let mut submitted = [0u64; 2];
        let mut completed = [0u64; 2];
        let (mut refused, mut handed_out) = (0u64, 0u64);
        for _ in 0..50_000 {
            let roll = next();
            match roll % 8 {
                0..=2 => {
                    let count = 1 + ((roll >> 8) % 120) as u32;
                    match ring.allocate(count) {
                        Ok(range) => {
                            handed_out += 1;
                            let end = range.first + range.count;
                            assert!(end <= ring.capacity());
                            for (id, m) in &model {
                                let in_use = !m.closed
                                    || m.readers.iter().any(|(q, v)| completed[q.0 as usize] < v.0);
                                let overlaps = range.first < m.first + m.count && m.first < end;
                                assert!(
                                    !(in_use && overlaps),
                                    "{range:?} overlaps {id:?}, which a list may still read"
                                );
                            }
                            model.retain(|_, m| range.first >= m.first + m.count || m.first >= end);
                            model.insert(
                                range.id,
                                Model {
                                    first: range.first,
                                    count: range.count,
                                    closed: false,
                                    readers: Vec::new(),
                                },
                            );
                        }
                        Err(RingError::Full { .. }) => refused += 1,
                        Err(e) => panic!("{e:?}"),
                    }
                }
                3 | 4 => {
                    // A list on one queue reads some open range.
                    let q = ((roll >> 8) % 2) as usize;
                    let open: Vec<RangeId> = model
                        .iter()
                        .filter(|(_, m)| !m.closed)
                        .map(|(id, _)| *id)
                        .collect();
                    if let Some(&id) = open.get(((roll >> 16) as usize) % open.len().max(1)) {
                        submitted[q] += 1;
                        let value = FenceValue(submitted[q]);
                        ring.read_by(id, queues[q], value).unwrap();
                        model.get_mut(&id).unwrap().readers.push((queues[q], value));
                    }
                }
                5 => {
                    let open: Vec<RangeId> = model
                        .iter()
                        .filter(|(_, m)| !m.closed)
                        .map(|(id, _)| *id)
                        .collect();
                    if let Some(&id) = open.get(((roll >> 16) as usize) % open.len().max(1)) {
                        ring.close(id).unwrap();
                        model.get_mut(&id).unwrap().closed = true;
                    }
                }
                _ => {
                    // One queue completes some of what it was given.
                    let q = ((roll >> 8) % 2) as usize;
                    let ahead = submitted[q] - completed[q];
                    if ahead > 0 {
                        completed[q] += 1 + (roll >> 16) % ahead;
                        ring.completed(queues[q], FenceValue(completed[q])).unwrap();
                    }
                }
            }
        }
        let counters = ring.counters();
        assert_eq!(counters.handed_out, handed_out);
        assert_eq!(counters.refused_full, refused);
        assert!(refused > 0, "the run never filled the ring");
        assert!(counters.released > 0, "the run never released a range");
        assert!(counters.skipped > 0, "the run never skipped the ring's end");
    }
}
