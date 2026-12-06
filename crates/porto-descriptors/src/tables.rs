//! The descriptor tables of each submission (piece P39, part of N5; porto#537).
//!
//! A list binds descriptor tables. The card reads a table's descriptors from the visible
//! heap while the list runs, and the title rewrites its table memory within one to three
//! frames, so a slot a submitted list may still read is never written again (G7). Each
//! submission therefore gets **its own copy** of the tables its lists bind, in slots of its
//! own (porto's descriptor-mirror spec §4.2, the relocated copy per submission):
//! - a thread that records a list binds its tables on its own [`Binder`]. A bind takes no
//!   lock and touches nothing shared, so five recording threads bind at once; it gives a
//!   [`TableId`] for the recorder's bind command;
//! - the submission thread hands the submission's binders to [`TableMirror::submit`] once,
//!   and makes the copies it returns before it places the next submission.
//!   It reserves the slots, says where each table's copy starts ([`Placement::base`]) and
//!   which copies to make from the CPU-only heap ([`Placement::copies`]): records that are
//!   neighbours in both heaps come out as one copy;
//! - a table one submission binds twice, with the same records, is copied once;
//! - a **persistent** table (one the title keeps from init to teardown, region 2) has a
//!   home of two halves in an area of its own. It is compared with the half copied last:
//!   unchanged, it is not copied again, and the submission reads that half; changed, it is
//!   copied into the other half, if no list may still read it, and otherwise into the
//!   ring like a transient table (§4.2, region 2);
//! - when the ring has no room, that submission alone is refused and counted: nothing else
//!   is touched, and the caller can wait on the oldest fence and try again (§4.3).
//!
//! Transient copies come from a [`SlotRing`], released in order. Persistent copies stay
//! out of it: a copy kept for many frames would hold every younger range behind it (the
//! ring's own note), so they live in their homes, whose halves are tracked by fence here.
//! A table's records are named by their CPU-only slots ([`CpuSlot`], from
//! [`crate::record_store::RecordStore`]), whose number changes when the title rewrites a
//! record, so equal slots mean equal records, as long as no slot is recycled while a home
//! still names it (see [`TableMirror`]). Making views and copying on the card are the
//! caller's, and so are tables the shader picks by an index it computes (they stay
//! positional, §4.2).
//!
//! **Threads:** [`Binder`] is owned by one recording thread. [`TableMirror`] takes
//! `&mut self` and is called by the submission thread, which hands it each placement back,
//! in the order [`TableMirror::submit`] gave them, once the lists are submitted
//! ([`TableMirror::submitted`]) or dropped ([`TableMirror::abandon`]).
//!
//! Pure Rust and std only: no graphics API type enters (ADR 0037). Written for Porto from
//! the descriptor-mirror spec; no code is adapted from another source.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU32, Ordering};

use porto_types::{FenceValue, GameAddress, QueueId};

use crate::record_store::CpuSlot;
use crate::slot_ring::{DEVICE_REMOVED, RangeId, RingError, SlotRing, Waiting};

/// Where the title keeps a table: the address of its first record.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TableKey(pub GameAddress);

/// How long the title keeps a table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Lifetime {
    /// Written for a few draws and rewritten within frames (the title's ring).
    Transient,
    /// Kept from init to teardown (region 2): compared, and copied only when it changed.
    Persistent,
}

/// The id a bind gives a table, for the recorder's bind command. [`Placement::base`] turns it
/// into the first visible slot of the table's copy once its submission is placed. It belongs
/// to the [`Binder`] that gave it, until that binder is cleared.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TableId(pub u64);

/// One copy from the CPU-only heap into the visible heap: `count` slots from `from` on, to
/// visible slot `to` on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SlotCopy {
    /// The first CPU-only slot read.
    pub from: CpuSlot,
    /// The first visible slot written.
    pub to: u32,
    /// How many slots, side by side in both heaps.
    pub count: u32,
}

/// Why a bind was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BindError {
    /// A table of no records.
    Empty,
    /// The binder gave out all the ids it can (2^32) since it was cleared.
    TooManyTables,
    /// A table of more records than a slot number can count.
    TooLong,
}

/// One recording thread's binds for one submission. Nothing in it is shared.
#[derive(Debug)]
pub struct Binder {
    id: u32,
    tables: Vec<(TableKey, Lifetime, Box<[CpuSlot]>)>,
    seen: HashMap<(TableKey, Lifetime, Box<[CpuSlot]>), u32>,
}

/// Tells the binders of one process apart, so an id from one binder never names a table of
/// another. Read once when a binder is made or cleared, never at a bind.
static NEXT_BINDER: AtomicU32 = AtomicU32::new(1);

impl Default for Binder {
    fn default() -> Self {
        Self::new()
    }
}

impl Binder {
    /// A binder with no tables.
    pub fn new() -> Self {
        Self {
            id: NEXT_BINDER.fetch_add(1, Ordering::Relaxed),
            tables: Vec::new(),
            seen: HashMap::new(),
        }
    }

    /// The list binds the table the title keeps at `key`, whose records sit in `slots` of
    /// the CPU-only heap, in table order. The same table with the same records gives the
    /// same id.
    pub fn bind(
        &mut self,
        key: TableKey,
        lifetime: Lifetime,
        slots: &[CpuSlot],
    ) -> Result<TableId, BindError> {
        if slots.is_empty() {
            return Err(BindError::Empty);
        }
        if u32::try_from(slots.len()).is_err() {
            return Err(BindError::TooLong);
        }
        let entry = (key, lifetime, Box::<[CpuSlot]>::from(slots));
        if let Some(&at) = self.seen.get(&entry) {
            return Ok(self.id_of(at));
        }
        let at = u32::try_from(self.tables.len()).map_err(|_| BindError::TooManyTables)?;
        self.tables.push(entry.clone());
        self.seen.insert(entry, at);
        Ok(self.id_of(at))
    }

    /// How many distinct tables were bound.
    pub fn len(&self) -> usize {
        self.tables.len()
    }

    /// Whether no table was bound.
    pub fn is_empty(&self) -> bool {
        self.tables.is_empty()
    }

    /// Forgets the tables, for the next submission. Ids given before no longer resolve.
    pub fn clear(&mut self) {
        self.id = NEXT_BINDER.fetch_add(1, Ordering::Relaxed);
        self.tables.clear();
        self.seen.clear();
    }

    fn id_of(&self, at: u32) -> TableId {
        TableId((u64::from(self.id) << 32) | u64::from(at))
    }
}

/// Where the mirror's slots sit in the visible heap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    /// The first visible slot of the transient ring.
    pub transient_first: u32,
    /// How many slots the transient ring holds.
    pub transient_slots: u32,
    /// The first visible slot of the persistent area.
    pub persistent_first: u32,
    /// How many slots the persistent area holds.
    pub persistent_slots: u32,
}

/// Why a layout was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayoutError {
    /// The transient ring has no slots.
    Empty,
    /// A part runs past the last visible slot.
    PastTheEnd,
    /// The ring and the persistent area share slots.
    Overlap,
}

impl Layout {
    fn check(&self) -> Result<(), LayoutError> {
        if self.transient_slots == 0 {
            return Err(LayoutError::Empty);
        }
        let t_end = self.transient_first.checked_add(self.transient_slots);
        let p_end = self.persistent_first.checked_add(self.persistent_slots);
        let (Some(t_end), Some(p_end)) = (t_end, p_end) else {
            return Err(LayoutError::PastTheEnd);
        };
        if self.persistent_slots > 0
            && self.transient_first < p_end
            && self.persistent_first < t_end
        {
            return Err(LayoutError::Overlap);
        }
        Ok(())
    }
}

/// Why [`TableMirror::submit`] refused a submission. Nothing was reserved or changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// No room now for `wanted` slots side by side in the transient ring; the caller waits
    /// on its oldest fence ([`TableMirror::oldest`]) and tries again.
    Full {
        /// The slots asked for.
        wanted: u32,
    },
    /// More slots than the transient ring holds: this submission can never fit.
    TooLarge {
        /// The slots asked for.
        wanted: u32,
    },
}

/// Why a placement was not taken back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlacementError {
    /// Placements are taken back in the order [`TableMirror::submit`] gave them; this one is
    /// not the oldest still out. Nothing changed.
    OutOfOrder,
    /// The fence value says the device was removed: nothing reads as complete.
    DeviceRemoved(QueueId),
    /// The ring refused the range.
    Ring(RingError),
}

/// What the mirror has done since it was made.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TableCounters {
    /// Submissions placed.
    pub submissions: u64,
    /// Submissions refused, for lack of room or because they could never fit.
    pub refused: u64,
    /// Tables placed, one per distinct table of a submission.
    pub tables: u64,
    /// Persistent tables found unchanged and not copied again.
    pub unchanged: u64,
    /// Persistent tables copied into the transient ring instead of their home, because the
    /// home's other half was still read, the area was full, or the size changed.
    pub persistent_in_ring: u64,
    /// Copies handed out.
    pub copies: u64,
    /// Slots those copies move.
    pub slots_copied: u64,
}

impl TableCounters {
    /// The mean length of a copy in slots, or 0 before the first copy. Short copies cost
    /// more per slot (porto#457), so this is reported.
    pub fn mean_copy_length(&self) -> f64 {
        if self.copies == 0 {
            0.0
        } else {
            self.slots_copied as f64 / self.copies as f64
        }
    }
}

/// Where one submission's tables were placed, and the copies that fill them.
#[derive(Debug)]
pub struct Placement {
    serial: u64,
    bases: HashMap<TableId, u32>,
    copies: Vec<SlotCopy>,
    transient: Option<RangeId>,
    /// The halves of persistent homes this submission reads.
    homes: Vec<(TableKey, u64, usize)>,
}

impl Placement {
    /// The first visible slot of the copy of the table `id` names, if this submission bound
    /// it.
    pub fn base(&self, id: TableId) -> Option<u32> {
        self.bases.get(&id).copied()
    }

    /// The copies to make, from the CPU-only heap to the visible heap. **They are made as
    /// soon as [`TableMirror::submit`] returns, before the next submission is placed, even if
    /// the placement is later abandoned:** a later submission may read a persistent half
    /// this one filled, as unchanged.
    pub fn copies(&self) -> &[SlotCopy] {
        &self.copies
    }
}

/// A persistent table's two halves in the persistent area. The table is copied into the
/// half no list may read, and the bind reads the half copied last.
#[derive(Debug)]
struct Home {
    /// Tells a home apart from a later one at the same key, after [`TableMirror::forget`].
    n: u64,
    first: [u32; 2],
    current: usize,
    /// The records the current half holds.
    slots: Box<[CpuSlot]>,
    /// Per half: placements out that read it, and the highest value of each queue that a
    /// submitted list reading it waits for.
    out: [u32; 2],
    readers: [Vec<(QueueId, FenceValue)>; 2],
}

/// A distinct table of one submission, and the ids its binders gave it.
struct Group<'a> {
    key: TableKey,
    lifetime: Lifetime,
    slots: &'a [CpuSlot],
    ids: Vec<TableId>,
}

/// Where one distinct table goes.
enum Where {
    /// A persistent table equal to its home's current half.
    Unchanged,
    /// A persistent table written into its home's other half (or a new home).
    Home,
    /// Copied into the transient ring, at this offset in the submission's range.
    Ring(u32),
}

/// The visible slots of every submission's tables.
///
/// A persistent table's home keeps the slots of its current half, to tell an unchanged table
/// from a changed one. So the caller must not [`RecordStore::recycle`] a slot that a home's
/// current half names: a recycled slot handed back to a rewritten record would make the table
/// compare as unchanged and read the old view. A later submission that copies other records
/// into that home frees its old slots, but a rebind can go to the ring instead (the other half
/// is still read, the length changed, or the key is bound twice in one submission) and leave
/// the home as it was, and the caller cannot see which happened. So in practice: keep those
/// slots until [`TableMirror::forget`] is called for the key.
///
/// [`RecordStore::recycle`]: crate::record_store::RecordStore::recycle
#[derive(Debug)]
pub struct TableMirror {
    layout: Layout,
    transient: SlotRing,
    homes: HashMap<TableKey, Home>,
    /// The next free slot of the persistent area, from its start. It only grows: a home is
    /// never moved or reclaimed, and [`TableMirror::forget`] leaves its slots used.
    persistent_used: u32,
    next_home: u64,
    /// The highest value seen complete on each queue.
    completed: HashMap<QueueId, FenceValue>,
    /// Placements handed out and not yet taken back, oldest first.
    out: VecDeque<u64>,
    next: u64,
    counters: TableCounters,
}

impl TableMirror {
    /// A mirror over the ring and the persistent area of `layout`.
    pub fn new(layout: Layout) -> Result<Self, LayoutError> {
        layout.check()?;
        Ok(Self {
            layout,
            transient: SlotRing::new(layout.transient_slots),
            homes: HashMap::new(),
            persistent_used: 0,
            next_home: 0,
            completed: HashMap::new(),
            out: VecDeque::new(),
            next: 0,
            counters: TableCounters::default(),
        })
    }

    /// What the mirror has done since it was made.
    pub fn counters(&self) -> TableCounters {
        self.counters
    }

    /// Places the tables a submission's lists bound, one binder per list. Refuses this
    /// submission alone when the ring has no room, and counts it.
    pub fn submit(&mut self, lists: &[&Binder]) -> Result<Placement, Refused> {
        // The distinct tables, in the order the lists bound them.
        let mut groups: Vec<Group<'_>> = Vec::new();
        let mut index: HashMap<(TableKey, Lifetime, &[CpuSlot]), usize> = HashMap::new();
        for list in lists {
            for (at, (key, lifetime, slots)) in list.tables.iter().enumerate() {
                let id = list.id_of(at as u32);
                match index.get(&(*key, *lifetime, &slots[..])) {
                    Some(&g) => groups[g].ids.push(id),
                    None => {
                        index.insert((*key, *lifetime, &slots[..]), groups.len());
                        groups.push(Group {
                            key: *key,
                            lifetime: *lifetime,
                            slots,
                            ids: vec![id],
                        });
                    }
                }
            }
        }

        // Where each goes, decided before anything changes. A persistent table has one home
        // per key: the first records this submission binds for a key are compared with it;
        // other records bound for the same key in the same submission go to the ring.
        let mut wheres = Vec::with_capacity(groups.len());
        let mut keyed: HashMap<TableKey, ()> = HashMap::new();
        let mut ring_count: u32 = 0;
        let mut persistent_in_ring: u64 = 0;
        let mut area_left = self
            .layout
            .persistent_slots
            .saturating_sub(self.persistent_used);
        for group in &groups {
            let len = group.slots.len() as u32;
            let first_for_key =
                group.lifetime == Lifetime::Persistent && keyed.insert(group.key, ()).is_none();
            let place = if !first_for_key {
                None
            } else {
                match self.homes.get(&group.key) {
                    Some(h) if h.slots.len() as u32 != len => None,
                    Some(h) if *h.slots == *group.slots => Some(Where::Unchanged),
                    Some(h) if self.free(h, 1 - h.current) => Some(Where::Home),
                    Some(_) => None,
                    None if len.checked_mul(2).is_some_and(|two| two <= area_left) => {
                        area_left -= 2 * len;
                        Some(Where::Home)
                    }
                    None => None,
                }
            };
            let place = place.unwrap_or_else(|| {
                if group.lifetime == Lifetime::Persistent {
                    persistent_in_ring += 1;
                }
                let at = ring_count;
                ring_count = ring_count.saturating_add(len);
                Where::Ring(at)
            });
            wheres.push(place);
        }

        // The ring's range: the only thing that can refuse.
        let transient = if ring_count > 0 {
            match self.transient.allocate(ring_count) {
                Ok(range) => Some(range),
                Err(err) => {
                    self.counters.refused += 1;
                    return Err(match err {
                        RingError::BadCount { wanted, .. } => Refused::TooLarge { wanted },
                        RingError::Full { wanted, .. } => Refused::Full { wanted },
                        // `allocate` returns only the two above.
                        _ => Refused::Full { wanted: ring_count },
                    });
                }
            }
        } else {
            None
        };

        let mut placement = Placement {
            serial: self.next,
            bases: HashMap::new(),
            copies: Vec::new(),
            transient: transient.map(|r| r.id),
            homes: Vec::new(),
        };
        for (group, place) in groups.iter().zip(&wheres) {
            let base = match place {
                Where::Unchanged => {
                    let home = self.homes.get_mut(&group.key).expect("compared above");
                    self.counters.unchanged += 1;
                    home.out[home.current] += 1;
                    placement.homes.push((group.key, home.n, home.current));
                    home.first[home.current]
                }
                Where::Home => {
                    let home = match self.homes.get_mut(&group.key) {
                        Some(home) => {
                            home.current = 1 - home.current;
                            home.slots = group.slots.into();
                            home
                        }
                        None => {
                            let len = group.slots.len() as u32;
                            let first = self.layout.persistent_first + self.persistent_used;
                            self.persistent_used += 2 * len;
                            self.next_home += 1;
                            self.homes.entry(group.key).or_insert(Home {
                                n: self.next_home,
                                first: [first, first + len],
                                current: 0,
                                slots: group.slots.into(),
                                out: [0, 0],
                                readers: [Vec::new(), Vec::new()],
                            })
                        }
                    };
                    home.out[home.current] += 1;
                    placement.homes.push((group.key, home.n, home.current));
                    let first = home.first[home.current];
                    push_copies(&mut placement.copies, group.slots, first);
                    first
                }
                Where::Ring(at) => {
                    let range = transient.expect("reserved above");
                    let first = self.layout.transient_first + range.first + at;
                    push_copies(&mut placement.copies, group.slots, first);
                    first
                }
            };
            for id in &group.ids {
                placement.bases.insert(*id, base);
            }
        }
        self.next += 1;
        self.out.push_back(placement.serial);
        self.counters.submissions += 1;
        self.counters.persistent_in_ring += persistent_in_ring;
        self.counters.tables += groups.len() as u64;
        self.counters.copies += placement.copies.len() as u64;
        self.counters.slots_copied += placement
            .copies
            .iter()
            .map(|c| u64::from(c.count))
            .sum::<u64>();
        Ok(placement)
    }

    /// The submission's lists were submitted on `queue`, and are complete when its fence
    /// reaches `value`. Its slots are released once that value is reached.
    pub fn submitted(
        &mut self,
        placement: &Placement,
        queue: QueueId,
        value: FenceValue,
    ) -> Result<(), PlacementError> {
        if self.out.front() != Some(&placement.serial) {
            return Err(PlacementError::OutOfOrder);
        }
        if value == DEVICE_REMOVED {
            return Err(PlacementError::DeviceRemoved(queue));
        }
        if let Some(range) = placement.transient {
            self.transient
                .read_by(range, queue, value)
                .map_err(PlacementError::Ring)?;
        }
        for (key, n, half) in &placement.homes {
            if let Some(home) = self.homes.get_mut(key).filter(|h| h.n == *n) {
                let readers = &mut home.readers[*half];
                match readers.iter_mut().find(|(q, _)| *q == queue) {
                    Some((_, v)) => *v = (*v).max(value),
                    None => readers.push((queue, value)),
                }
            }
        }
        self.take_back(placement);
        Ok(())
    }

    /// The submission's lists were dropped and never submitted: nothing reads its slots.
    /// Its copies were still made (see [`Placement::copies`]), because a persistent half it
    /// filled may be read by a later submission.
    pub fn abandon(&mut self, placement: &Placement) -> Result<(), PlacementError> {
        if self.out.front() != Some(&placement.serial) {
            return Err(PlacementError::OutOfOrder);
        }
        self.take_back(placement);
        Ok(())
    }

    /// `queue`'s fence reached `value`. Returns how many ring ranges were released.
    pub fn completed(&mut self, queue: QueueId, value: FenceValue) -> Result<u32, RingError> {
        let released = self.transient.completed(queue, value)?;
        let seen = self.completed.entry(queue).or_insert(value);
        *seen = (*seen).max(value);
        Ok(released)
    }

    /// What the oldest live range of the ring waits for, if there is one: when a submission
    /// is refused as [`Refused::Full`], the caller waits on these values.
    pub fn oldest(&self) -> Option<Waiting> {
        self.transient.oldest()
    }

    /// The title freed the persistent table at `key`. Its home is not reused (the area is
    /// handed out once, for tables kept from init to teardown); the next table at that key
    /// gets a new home. After this, the slots its home named may be recycled.
    pub fn forget(&mut self, key: TableKey) {
        self.homes.remove(&key);
    }

    /// Whether no list may read half `half` of `home`: no placement out names it, and every
    /// list submitted with it is complete.
    fn free(&self, home: &Home, half: usize) -> bool {
        home.out[half] == 0
            && home.readers[half]
                .iter()
                .all(|(q, v)| self.completed.get(q).is_some_and(|c| c >= v))
    }

    fn take_back(&mut self, placement: &Placement) {
        self.out.pop_front();
        if let Some(range) = placement.transient {
            // A range of this ring, still open: close cannot fail.
            let _ = self.transient.close(range);
        }
        for (key, n, half) in &placement.homes {
            if let Some(home) = self.homes.get_mut(key).filter(|h| h.n == *n) {
                home.out[*half] -= 1;
            }
        }
    }
}

/// Appends the copies of one table placed at visible slot `first`, joining records that are
/// neighbours in both heaps, also across the end of the previous table.
fn push_copies(copies: &mut Vec<SlotCopy>, slots: &[CpuSlot], first: u32) {
    for (i, slot) in slots.iter().enumerate() {
        let to = first + i as u32;
        if let Some(last) = copies.last_mut()
            && last.from.0.checked_add(last.count) == Some(slot.0)
            && last.to + last.count == to
        {
            last.count += 1;
            continue;
        }
        copies.push(SlotCopy {
            from: *slot,
            to,
            count: 1,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, VecDeque};

    const DIRECT: QueueId = QueueId(0);
    const COMPUTE: QueueId = QueueId(1);

    fn layout(transient: u32, persistent: u32) -> Layout {
        Layout {
            transient_first: 0,
            transient_slots: transient,
            persistent_first: transient,
            persistent_slots: persistent,
        }
    }

    fn slots(numbers: &[u32]) -> Vec<CpuSlot> {
        numbers.iter().map(|n| CpuSlot(*n)).collect()
    }

    fn key(n: u64) -> TableKey {
        TableKey(GameAddress(0x1_0000 + n * 0x100))
    }

    #[test]
    fn neighbours_come_out_as_one_copy_and_the_mean_length_is_reported() {
        let mut mirror = TableMirror::new(layout(100, 100)).unwrap();
        let mut list = Binder::new();
        let a = list
            .bind(key(1), Lifetime::Transient, &slots(&[5, 6, 7, 9]))
            .unwrap();
        // Starts where the first table ended, in both heaps: joins the run of 9.
        let b = list
            .bind(key(2), Lifetime::Transient, &slots(&[10, 11]))
            .unwrap();
        let placed = mirror.submit(&[&list]).unwrap();
        assert_eq!(placed.base(a), Some(0));
        assert_eq!(placed.base(b), Some(4));
        assert_eq!(
            placed.copies(),
            &[
                SlotCopy {
                    from: CpuSlot(5),
                    to: 0,
                    count: 3
                },
                SlotCopy {
                    from: CpuSlot(9),
                    to: 3,
                    count: 3
                },
            ]
        );
        let c = mirror.counters();
        assert_eq!((c.copies, c.slots_copied), (2, 6));
        assert_eq!(c.mean_copy_length(), 3.0);
    }

    #[test]
    fn a_table_bound_twice_in_one_submission_is_copied_once() {
        let mut mirror = TableMirror::new(layout(100, 100)).unwrap();
        let (mut one, mut two) = (Binder::new(), Binder::new());
        let a = one
            .bind(key(1), Lifetime::Transient, &slots(&[1, 2]))
            .unwrap();
        assert_eq!(
            one.bind(key(1), Lifetime::Transient, &slots(&[1, 2])),
            Ok(a)
        );
        let b = two
            .bind(key(1), Lifetime::Transient, &slots(&[1, 2]))
            .unwrap();
        assert_ne!(a, b, "two binders never give the same id");
        let placed = mirror.submit(&[&one, &two]).unwrap();
        assert_eq!(placed.base(a), placed.base(b));
        assert_eq!(mirror.counters().slots_copied, 2);
        assert_eq!(mirror.counters().tables, 1);
    }

    #[test]
    fn an_unchanged_persistent_table_is_compared_and_not_copied_again() {
        let mut mirror = TableMirror::new(layout(100, 100)).unwrap();
        let records = slots(&[40, 41, 42]);
        let mut list = Binder::new();
        let id = list.bind(key(7), Lifetime::Persistent, &records).unwrap();
        let first = mirror.submit(&[&list]).unwrap();
        let base = first.base(id).unwrap();
        assert!(base >= 100, "a persistent copy sits in the persistent area");
        assert_eq!(first.copies().len(), 1);
        mirror.submitted(&first, DIRECT, FenceValue(1)).unwrap();

        list.clear();
        let id = list.bind(key(7), Lifetime::Persistent, &records).unwrap();
        let second = mirror.submit(&[&list]).unwrap();
        assert_eq!(second.base(id), Some(base), "the same copy is read again");
        assert!(second.copies().is_empty());
        assert_eq!(mirror.counters().unchanged, 1);
        mirror.submitted(&second, DIRECT, FenceValue(2)).unwrap();

        // Changed: a new copy, and the old one is not rewritten.
        list.clear();
        let id = list
            .bind(key(7), Lifetime::Persistent, &slots(&[40, 43, 42]))
            .unwrap();
        let third = mirror.submit(&[&list]).unwrap();
        assert_ne!(third.base(id), Some(base));
        assert_eq!(third.copies().len(), 3);
    }

    #[test]
    fn a_full_ring_refuses_that_submission_only_and_counts_it() {
        let mut mirror = TableMirror::new(layout(10, 10)).unwrap();
        let mut list = Binder::new();
        list.bind(key(1), Lifetime::Transient, &slots(&[1, 2, 3, 4, 5, 6]))
            .unwrap();
        let held = mirror.submit(&[&list]).unwrap();
        mirror.submitted(&held, DIRECT, FenceValue(1)).unwrap();

        // A persistent table would fit in its home, but the ring has no room: nothing is kept.
        let mut big = Binder::new();
        big.bind(key(2), Lifetime::Persistent, &slots(&[20, 21]))
            .unwrap();
        big.bind(
            key(3),
            Lifetime::Transient,
            &slots(&[30, 31, 32, 33, 34, 35]),
        )
        .unwrap();
        assert_eq!(
            mirror.submit(&[&big]).unwrap_err(),
            Refused::Full { wanted: 6 }
        );
        assert_eq!(mirror.counters().refused, 1);
        assert_eq!(mirror.counters().submissions, 1);
        // A refusal changes no other counter, even for a persistent table bound for the ring.
        let mut odd = Binder::new();
        odd.bind(key(6), Lifetime::Persistent, &[CpuSlot(0); 11])
            .unwrap();
        let before = mirror.counters();
        assert!(mirror.submit(&[&odd]).is_err());
        assert_eq!(
            mirror.counters(),
            TableCounters {
                refused: before.refused + 1,
                ..before
            }
        );
        assert!(mirror.homes.is_empty(), "the refused home is not kept");
        assert_eq!(mirror.persistent_used, 0);

        // A smaller submission still fits beside the held one.
        let mut small = Binder::new();
        small
            .bind(key(4), Lifetime::Transient, &slots(&[1, 2]))
            .unwrap();
        let placed = mirror.submit(&[&small]).unwrap();
        mirror.submitted(&placed, DIRECT, FenceValue(2)).unwrap();

        // Once the held one completes, the big one fits.
        assert_eq!(mirror.completed(DIRECT, FenceValue(2)), Ok(2));
        assert!(mirror.submit(&[&big]).is_ok());

        let mut huge = Binder::new();
        huge.bind(key(5), Lifetime::Transient, &[CpuSlot(0); 11])
            .unwrap();
        assert_eq!(
            mirror.submit(&[&huge]).unwrap_err(),
            Refused::TooLarge { wanted: 11 }
        );
    }

    #[test]
    fn placements_are_taken_back_in_order() {
        let mut mirror = TableMirror::new(layout(10, 10)).unwrap();
        let mut list = Binder::new();
        list.bind(key(1), Lifetime::Transient, &slots(&[1]))
            .unwrap();
        let first = mirror.submit(&[&list]).unwrap();
        let second = mirror.submit(&[&list]).unwrap();
        assert_eq!(
            mirror.submitted(&second, DIRECT, FenceValue(1)),
            Err(PlacementError::OutOfOrder)
        );
        assert_eq!(mirror.abandon(&first), Ok(()));
        assert_eq!(mirror.submitted(&second, DIRECT, FenceValue(1)), Ok(()));
        assert_eq!(
            mirror.abandon(&second),
            Err(PlacementError::OutOfOrder),
            "a placement is taken back once"
        );
    }

    #[test]
    fn a_changed_persistent_table_goes_to_the_ring_while_its_other_half_is_read() {
        let mut mirror = TableMirror::new(layout(100, 4)).unwrap();
        let mut list = Binder::new();
        let mut submit = |mirror: &mut TableMirror, records: &[u32], value: u64| {
            list.clear();
            let id = list
                .bind(key(1), Lifetime::Persistent, &slots(records))
                .unwrap();
            let placed = mirror.submit(&[&list]).unwrap();
            let base = placed.base(id).unwrap();
            mirror
                .submitted(&placed, DIRECT, FenceValue(value))
                .unwrap();
            base
        };
        let a = submit(&mut mirror, &[1, 2], 1); // half 0
        let b = submit(&mut mirror, &[3, 4], 2); // half 1
        assert!(a >= 100 && b >= 100 && a != b);
        // Half 0 is still read by the list of value 1: the next change goes to the ring.
        let c = submit(&mut mirror, &[5, 6], 3);
        assert!(c < 100, "copied into the ring, base {c}");
        assert_eq!(mirror.counters().persistent_in_ring, 1);
        // Value 1 completes: half 0 is free, and the table goes home again.
        mirror.completed(DIRECT, FenceValue(1)).unwrap();
        assert_eq!(submit(&mut mirror, &[7, 8], 4), a);
        // A table of another size never fits its home, nor a new one when the area is full.
        assert!(submit(&mut mirror, &[1, 2, 3], 5) < 100);
    }

    #[test]
    fn a_forgotten_table_gets_a_new_home() {
        let mut mirror = TableMirror::new(layout(10, 8)).unwrap();
        let mut list = Binder::new();
        let id = list
            .bind(key(1), Lifetime::Persistent, &slots(&[1, 2]))
            .unwrap();
        let out = mirror.submit(&[&list]).unwrap();
        let old = out.base(id).unwrap();
        mirror.forget(key(1));
        // The placement out still names the forgotten home: taking it back changes nothing.
        assert_eq!(mirror.submitted(&out, DIRECT, FenceValue(1)), Ok(()));
        list.clear();
        let id = list
            .bind(key(1), Lifetime::Persistent, &slots(&[1, 2]))
            .unwrap();
        let placed = mirror.submit(&[&list]).unwrap();
        assert_ne!(
            placed.base(id),
            Some(old),
            "a new home, the old one never rewritten"
        );
        assert_eq!(placed.copies().len(), 1);
    }

    #[test]
    fn a_half_named_by_a_placement_not_yet_submitted_is_not_taken() {
        let mut mirror = TableMirror::new(layout(100, 4)).unwrap();
        let bind = |records: &[u32]| {
            let mut list = Binder::new();
            let id = list
                .bind(key(1), Lifetime::Persistent, &slots(records))
                .unwrap();
            (list, id)
        };
        let (la, ia) = bind(&[1, 2]);
        let a = mirror.submit(&[&la]).unwrap(); // half 0, out
        let (lb, ib) = bind(&[3, 4]);
        let b = mirror.submit(&[&lb]).unwrap(); // half 1, out
        let (lc, ic) = bind(&[5, 6]);
        let c = mirror.submit(&[&lc]).unwrap();
        // Half 0 is still named by A, which is not submitted: C goes to the ring.
        assert!(a.base(ia).unwrap() >= 100 && b.base(ib).unwrap() >= 100);
        assert!(c.base(ic).unwrap() < 100);
        assert_eq!(mirror.counters().persistent_in_ring, 1);
        for p in [&a, &b, &c] {
            mirror.abandon(p).unwrap();
        }
    }

    #[test]
    fn one_key_bound_with_two_contents_in_one_submission_keeps_both() {
        let mut mirror = TableMirror::new(layout(100, 8)).unwrap();
        let (mut one, mut two) = (Binder::new(), Binder::new());
        let a = one
            .bind(key(1), Lifetime::Persistent, &slots(&[1, 2]))
            .unwrap();
        let b = two
            .bind(key(1), Lifetime::Persistent, &slots(&[3, 4]))
            .unwrap();
        let placed = mirror.submit(&[&one, &two]).unwrap();
        // The first content goes home, the second to the ring: each list reads its own.
        let (base_a, base_b) = (placed.base(a).unwrap(), placed.base(b).unwrap());
        assert!(base_a >= 100 && base_b < 100);
        assert_eq!(
            placed.copies(),
            &[
                SlotCopy {
                    from: CpuSlot(1),
                    to: base_a,
                    count: 2
                },
                SlotCopy {
                    from: CpuSlot(3),
                    to: base_b,
                    count: 2
                },
            ]
        );
        assert_eq!(mirror.counters().persistent_in_ring, 1);
    }

    #[test]
    fn layouts_whose_rings_share_slots_are_refused() {
        assert_eq!(
            TableMirror::new(Layout {
                transient_first: 0,
                transient_slots: 10,
                persistent_first: 5,
                persistent_slots: 10,
            })
            .unwrap_err(),
            LayoutError::Overlap
        );
        assert_eq!(
            TableMirror::new(layout(0, 10)).unwrap_err(),
            LayoutError::Empty
        );
        assert_eq!(
            TableMirror::new(Layout {
                transient_first: u32::MAX,
                transient_slots: 2,
                persistent_first: 0,
                persistent_slots: 1,
            })
            .unwrap_err(),
            LayoutError::PastTheEnd
        );
    }

    /// Five threads bind at once, each on its own binder, with nothing shared; the
    /// submission thread then places them all.
    #[test]
    fn five_threads_bind_at_once_without_a_shared_lock() {
        let start = std::sync::Barrier::new(5);
        let binders: Vec<Binder> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..5u32)
                .map(|t| {
                    let start = &start;
                    s.spawn(move || {
                        let mut list = Binder::new();
                        // All five bind at the same time.
                        start.wait();
                        for n in 0..200u32 {
                            let first = t * 10_000 + n * 4;
                            list.bind(
                                key(u64::from(t) * 1000 + u64::from(n)),
                                Lifetime::Transient,
                                &slots(&[first, first + 1]),
                            )
                            .unwrap();
                        }
                        list
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        let mut mirror = TableMirror::new(layout(4000, 10)).unwrap();
        let refs: Vec<&Binder> = binders.iter().collect();
        let placed = mirror.submit(&refs).unwrap();
        let mut bases: Vec<u32> = Vec::new();
        for list in &binders {
            for at in 0..list.len() as u32 {
                bases.push(placed.base(list.id_of(at)).unwrap());
            }
        }
        bases.sort_unstable();
        bases.dedup();
        assert_eq!(bases.len(), 1000, "every table has its own copy");
    }

    /// A seeded run of submissions on two queues, persistent tables that change now and
    /// then, and fences that complete in their own time, checked against a plain model of
    /// the visible heap: every slot a submission reads holds its table's record at that
    /// submission until the submission completes, and no slot is written while a submitted
    /// list may read it.
    #[test]
    fn every_submission_reads_its_own_records_over_a_random_run() {
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        const TRANSIENT: u32 = 500;
        const PERSISTENT: u32 = 120;
        let mut mirror = TableMirror::new(layout(TRANSIENT, PERSISTENT)).unwrap();
        // The visible heap: the CPU-only slot each visible slot was last filled from.
        let mut heap = vec![u32::MAX; (TRANSIENT + PERSISTENT) as usize];
        // Persistent tables, as the title holds them now.
        let mut persistent: Vec<Vec<CpuSlot>> = (0..6)
            .map(|t| (0..4).map(|i| CpuSlot(100_000 + t * 10 + i)).collect())
            .collect();
        let mut fresh = 200_000u32;
        // In flight: (queue, value, the visible slots read and what each must hold).
        let mut in_flight: Vec<(usize, u64, Vec<(u32, u32)>)> = Vec::new();
        // Placed and not yet submitted: up to four at once, taken back in order.
        let mut out: VecDeque<(Placement, Vec<(u32, u32)>)> = VecDeque::new();
        let mut most_out = 0usize;
        let mut submitted = [0u64; 2];
        let mut completed = [0u64; 2];
        let (mut placed_count, mut refused, mut differences) = (0u64, 0u64, 0u64);
        for _ in 0..20_000 {
            let roll = next();
            if roll % 5 < 2 {
                // A queue's fence moves on; the submissions it completes are checked first.
                let q = ((roll >> 8) % 2) as usize;
                if completed[q] < submitted[q] {
                    let value = completed[q] + 1 + (roll >> 16) % (submitted[q] - completed[q]);
                    in_flight.retain(|(fq, fv, reads)| {
                        if *fq == q && *fv <= value {
                            differences += reads
                                .iter()
                                .filter(|(slot, want)| heap[*slot as usize] != *want)
                                .count() as u64;
                            false
                        } else {
                            true
                        }
                    });
                    completed[q] = value;
                    let queue = if q == 0 { DIRECT } else { COMPUTE };
                    mirror.completed(queue, FenceValue(value)).unwrap();
                }
                continue;
            }
            if roll % 7 == 1 {
                // The title rewrites one record of a persistent table.
                let t = ((roll >> 8) % 6) as usize;
                let i = ((roll >> 16) % 4) as usize;
                fresh += 1;
                persistent[t][i] = CpuSlot(fresh);
            }
            // A submission of one to three lists.
            let mut lists: Vec<Binder> = Vec::new();
            let mut bound: Vec<(TableId, Vec<CpuSlot>)> = Vec::new();
            for l in 0..1 + (roll >> 8) % 3 {
                let mut list = Binder::new();
                for b in 0..1 + (roll >> (12 + l)) % 5 {
                    let pick = next();
                    let (k, lifetime, records) = if pick % 3 == 0 {
                        let t = (pick >> 8) % 6;
                        (key(t), Lifetime::Persistent, persistent[t as usize].clone())
                    } else {
                        // A run, sometimes broken, of fresh or reused records.
                        let len = 1 + (pick >> 8) % 24;
                        let start = ((pick >> 16) % 50_000) as u32;
                        let records = (0..len as u32)
                            .map(|i| CpuSlot(start + i + u32::from(i % 7 == 6)))
                            .collect();
                        (
                            key(1000 + (pick >> 24) % 40 + b),
                            Lifetime::Transient,
                            records,
                        )
                    };
                    let id = list.bind(k, lifetime, &records).unwrap();
                    bound.push((id, records));
                }
                lists.push(list);
            }
            let refs: Vec<&Binder> = lists.iter().collect();
            let placement = match mirror.submit(&refs) {
                Ok(p) => p,
                Err(_) => {
                    refused += 1;
                    continue;
                }
            };
            placed_count += 1;
            // The copies land; none may touch a slot an in-flight list reads.
            for copy in placement.copies() {
                for i in 0..copy.count {
                    let to = copy.to + i;
                    for reads in in_flight
                        .iter()
                        .map(|(_, _, r)| r)
                        .chain(out.iter().map(|(_, r)| r))
                    {
                        assert!(
                            !reads.iter().any(|(slot, _)| *slot == to),
                            "slot {to} written while a submitted list may read it"
                        );
                    }
                    heap[to as usize] = copy.from.0 + i;
                }
            }
            // Every bound table reads its own records now.
            let mut reads = BTreeMap::new();
            for (id, records) in &bound {
                let base = placement.base(*id).unwrap();
                for (i, record) in records.iter().enumerate() {
                    let slot = base + i as u32;
                    assert_eq!(
                        heap[slot as usize], record.0,
                        "table {id:?} at its submission"
                    );
                    reads.insert(slot, record.0);
                }
            }
            out.push_back((placement, reads.into_iter().collect()));
            most_out = most_out.max(out.len());
            let hold = ((roll >> 44) % 4) as usize;
            while out.len() > hold {
                let (placement, reads) = out.pop_front().unwrap();
                if next() % 23 == 0 {
                    mirror.abandon(&placement).unwrap();
                    continue;
                }
                let q = (next() % 2) as usize;
                submitted[q] += 1;
                let queue = if q == 0 { DIRECT } else { COMPUTE };
                mirror
                    .submitted(&placement, queue, FenceValue(submitted[q]))
                    .unwrap();
                in_flight.push((q, submitted[q], reads));
            }
        }
        assert_eq!(differences, 0);
        assert_eq!(most_out, 4, "up to four placements were out at once");
        let c = mirror.counters();
        assert!(
            placed_count > 5_000 && refused > 100,
            "{placed_count} placed, {refused} refused"
        );
        assert_eq!((c.submissions, c.refused), (placed_count, refused));
        assert!(c.unchanged > 100 && c.persistent_in_ring > 10, "{c:?}");
        assert!(c.mean_copy_length() > 2.0, "{c:?}");
    }
}
