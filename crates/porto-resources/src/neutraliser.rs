//! The descriptor neutraliser (piece P08, part of N4; porto#500).
//!
//! A persistent host descriptor slot can keep naming a resource after the title released it.
//! The sharded reverse index of N4's spec section 4.6 maps each live resource generation to
//! the slots that name it, so a release neutralises exactly those slots, and an O(1)
//! `live_slot_count` proves at destruction that none was missed. The cost was measured by the
//! prototype of porto#464.
//!
//! This module decides *when* a slot is written and neutralised; the D3D12 side supplies the
//! views through [`Views`]. The lock order is always a slot lock, then one shard lock; two
//! shard locks are never held together.
//!
//! Not in this piece: the recording horizon's fence logic ([`crate::destruction`]), the
//! per-frame counters `slots_nulled_per_frame` and `condition3_thread_ms_per_frame` (N4
//! measurement), and the choice of the dimension-matched neutral view (D3D12 side).

use std::collections::HashMap;
use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use porto_types::{Generation, ResourceId};

/// One birth of a resource: the engine's id plus the generation, which never repeats.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Key {
    pub resource: ResourceId,
    pub generation: Generation,
}

impl Key {
    pub fn new(resource: ResourceId, generation: Generation) -> Self {
        Self {
            resource,
            generation,
        }
    }
}

/// One persistent descriptor slot of the host heap.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Slot(pub u32);

/// The descriptor writes the neutraliser cannot do itself. Called while the slot's lock is
/// held, so no other thread reads or writes that slot in between.
pub trait Views {
    /// Points `slot` at the view of `key`.
    fn write(&self, slot: Slot, key: Key);
    /// Writes the dimension-matched neutral (null) view into `slot`.
    fn neutral(&self, slot: Slot);
}

/// What the neutraliser did, in the order it did it. The test of the horizon reads the order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    SlotNeutralised {
        key: Key,
        slot: Slot,
    },
    /// Slots the O(1) check still found at free time. Expected never.
    StillNaming {
        key: Key,
        slots: u64,
    },
    HorizonTaken {
        slots_neutralised: u64,
    },
}

/// The answer to [`Neutraliser::free`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Retired {
    /// Slots this call found still naming the resource and neutralised.
    pub neutralised: u64,
    /// Slots this call could not account for. Expected 0; a non-zero value is the defect.
    pub still_naming: u64,
}

/// One live resource generation. Make it with [`Neutraliser::live`] before its first slot
/// write, and release it once with [`Neutraliser::free`]. One handle per generation.
#[derive(Clone)]
pub struct GenerationHandle {
    key: Key,
    live: Arc<Live>,
}

impl GenerationHandle {
    pub fn key(&self) -> Key {
        self.key
    }
}

/// Shared with every slot that names this generation.
struct Live {
    tombstoned: AtomicBool,
    slots: AtomicU64,
}

/// What a slot currently names.
struct Named {
    key: Key,
    live: Arc<Live>,
}

/// The sharded reverse index of spec section 4.6.
///
/// Shared across the recording threads, so `Views` must be `Sync`.
pub struct Neutraliser<W: Views> {
    shards: Vec<Mutex<HashMap<Key, Vec<Slot>>>>,
    slots: Vec<Mutex<Option<Named>>>,
    views: W,
    neutralised: AtomicU64,
    still_naming: AtomicU64,
    events: Mutex<Vec<Event>>,
}

impl<W: Views> Neutraliser<W> {
    pub fn new(slots: usize, shards: usize, views: W) -> Self {
        assert!(slots > 0, "a neutraliser needs at least one slot");
        assert!(shards > 0, "a neutraliser needs at least one shard");
        Self {
            shards: (0..shards).map(|_| Mutex::new(HashMap::new())).collect(),
            slots: (0..slots).map(|_| Mutex::new(None)).collect(),
            views,
            neutralised: AtomicU64::new(0),
            still_naming: AtomicU64::new(0),
            events: Mutex::new(Vec::new()),
        }
    }

    /// Starts tracking one resource generation.
    pub fn live(&self, resource: ResourceId, generation: Generation) -> GenerationHandle {
        GenerationHandle {
            key: Key::new(resource, generation),
            live: Arc::new(Live {
                tombstoned: AtomicBool::new(false),
                slots: AtomicU64::new(0),
            }),
        }
    }

    /// Points `slot` at `to` (spec 4.6, "no two-shard deadlock on slot overwrite").
    pub fn write(&self, slot: Slot, to: &GenerationHandle) {
        let mut held = self.lock_slot(slot);
        if held.as_ref().is_some_and(|named| named.key == to.key) {
            return;
        }
        // The previous generation keeps its list entry until the descriptor no longer names
        // it. Detaching first would hide the slot from a concurrent `free`, which drains a
        // list without it, never waits on this slot lock, and reads a count of 0 while the
        // slot still names the freed resource.
        let previous = held
            .as_ref()
            .map(|named| (named.key, Arc::clone(&named.live)));
        // (1) Attach to the new generation, unless it retired while we waited.
        let retired = {
            let mut shard = self.lock_shard(to.key);
            if to.live.tombstoned.load(Ordering::Acquire) {
                true
            } else {
                shard.entry(to.key).or_default().push(slot);
                to.live.slots.fetch_add(1, Ordering::AcqRel);
                false
            }
        };
        // (2) Write the descriptor under the slot lock. Recording waits until the slot lock
        // is dropped: the event log is one global lock, and taking it here would make every
        // writer queue behind it while holding a slot.
        let mut neutralised = false;
        if retired {
            self.views.neutral(slot);
            *held = None;
            self.neutralised.fetch_add(1, Ordering::Relaxed);
            neutralised = true;
        } else {
            self.views.write(slot, to.key);
            *held = Some(Named {
                key: to.key,
                live: Arc::clone(&to.live),
            });
        }
        // (3) Detach from the previous generation, now that no view names it. The decrement
        // happens here and only here: a `free` that drained the list in between sees this
        // slot's new value under the slot lock and skips it.
        if let Some((key, live)) = previous {
            // Removal and decrement share one critical section (spec 4.6 step 1). Split
            // apart, a `free` that drained between them saw a count that still held a slot
            // its list no longer had, and reported a miss that was not there.
            let mut shard = self.lock_shard(key);
            if let Some(list) = shard.get_mut(&key)
                && let Some(at) = list.iter().position(|&s| s == slot)
            {
                list.swap_remove(at);
            }
            live.slots.fetch_sub(1, Ordering::AcqRel);
        }
        drop(held);
        if neutralised {
            self.record(Event::SlotNeutralised { key: to.key, slot });
        }
    }

    /// Retires one resource generation (spec 4.6, "race-free release order").
    pub fn free(&self, handle: &GenerationHandle) -> Retired {
        // 1. Tombstone and drain under the shard lock. A racing writer must take the same
        //    lock while holding its slot lock, so no slot can be inserted after the drain.
        let drained = {
            let mut shard = self.lock_shard(handle.key);
            if handle.live.tombstoned.swap(true, Ordering::AcqRel) {
                return Retired::default();
            }
            shard.remove(&handle.key).unwrap_or_default()
        };
        // 2. Null each drained slot, but never one already reassigned.
        let mut neutralised = 0;
        for slot in drained {
            let mut held = self.lock_slot(slot);
            if held.as_ref().is_some_and(|named| named.key == handle.key) {
                self.views.neutral(slot);
                *held = None;
                handle.live.slots.fetch_sub(1, Ordering::AcqRel);
                neutralised += 1;
                drop(held);
                self.record(Event::SlotNeutralised {
                    key: handle.key,
                    slot,
                });
            }
        }
        self.neutralised.fetch_add(neutralised, Ordering::Relaxed);
        // 3. The O(1) check (step 4 of the spec). Recorded, never asserted in place.
        let still_naming = handle.live.slots.load(Ordering::Acquire);
        if still_naming > 0 {
            self.still_naming.fetch_add(still_naming, Ordering::Relaxed);
            self.record(Event::StillNaming {
                key: handle.key,
                slots: still_naming,
            });
        }
        Retired {
            neutralised,
            still_naming,
        }
    }

    /// Captures the recording horizon, which must happen only after step 2.
    ///
    /// The returned count is the total neutralised since the neutraliser was made, not
    /// since the last `free`: the per-release figures are in [`Retired`].
    pub fn horizon(&self) -> u64 {
        let slots_neutralised = self.neutralised.load(Ordering::Acquire);
        self.record(Event::HorizonTaken { slots_neutralised });
        slots_neutralised
    }

    /// The slots the O(1) check failed to account for. Expected zero.
    pub fn slots_still_naming_at_free(&self) -> u64 {
        self.still_naming.load(Ordering::Acquire)
    }

    /// The event log, oldest first. It exists for the horizon's order check and grows for
    /// the life of the neutraliser: take it each frame, or keep it off the recording path.
    /// The per-frame runtime counts are `slots_nulled_per_frame` and
    /// `condition3_thread_ms_per_frame` (N4 measurement), not this log.
    pub fn take_events(&self) -> Vec<Event> {
        std::mem::take(&mut *self.lock_events())
    }

    fn record(&self, event: Event) {
        self.lock_events().push(event);
    }

    fn shard_of(&self, key: Key) -> usize {
        key.generation.0 as usize % self.shards.len()
    }

    fn lock_slot(&self, slot: Slot) -> MutexGuard<'_, Option<Named>> {
        let at = slot.0 as usize;
        assert!(at < self.slots.len(), "slot {at} of {}", self.slots.len());
        self.slots[at].lock().unwrap_or_else(|e| e.into_inner())
    }

    fn lock_shard(&self, key: Key) -> ShardGuard<'_> {
        #[cfg(test)]
        shard_locks::enter();
        ShardGuard {
            guard: self.shards[self.shard_of(key)]
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
        }
    }

    fn lock_events(&self) -> MutexGuard<'_, Vec<Event>> {
        self.events.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// A shard lock that, in tests, proves no second shard lock is taken on the same thread.
struct ShardGuard<'a> {
    guard: MutexGuard<'a, HashMap<Key, Vec<Slot>>>,
}

impl Deref for ShardGuard<'_> {
    type Target = HashMap<Key, Vec<Slot>>;

    fn deref(&self) -> &Self::Target {
        &self.guard
    }
}

impl DerefMut for ShardGuard<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.guard
    }
}

#[cfg(test)]
impl Drop for ShardGuard<'_> {
    fn drop(&mut self) {
        shard_locks::leave();
    }
}

/// Turns a nested shard lock into a failed test instead of a hang.
#[cfg(test)]
mod shard_locks {
    use std::cell::Cell;

    thread_local! {
        static HELD: Cell<bool> = const { Cell::new(false) };
    }

    pub fn enter() {
        HELD.with(|held| {
            assert!(!held.get(), "two shard locks held at once");
            held.set(true);
        });
    }

    pub fn leave() {
        HELD.with(|held| held.set(false));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Remembers what each slot names, as a fake host heap would.
    #[derive(Clone)]
    struct FakeViews {
        written: Arc<Mutex<Vec<Option<Key>>>>,
    }

    impl FakeViews {
        fn new(slots: usize) -> Self {
            Self {
                written: Arc::new(Mutex::new(vec![None; slots])),
            }
        }

        fn written(&self) -> Vec<Option<Key>> {
            self.written.lock().unwrap().clone()
        }
    }

    impl Views for FakeViews {
        fn write(&self, slot: Slot, key: Key) {
            self.written.lock().unwrap()[slot.0 as usize] = Some(key);
        }

        fn neutral(&self, slot: Slot) {
            self.written.lock().unwrap()[slot.0 as usize] = None;
        }
    }

    fn xorshift(state: &mut u64) -> u64 {
        let mut x = *state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        *state = x;
        x
    }

    #[test]
    fn the_o1_check_says_so_when_a_slot_is_left_counted() {
        // The check at the end of `free` is the one thing that would go silent if a slot were
        // counted with no list entry: nothing else reads the count. Bumping it by hand is the
        // only way to reach that state, since `write` and `free` keep the two in step.
        let views = FakeViews::new(2);
        let neutraliser = Neutraliser::new(2, 1, views.clone());
        let key = neutraliser.live(ResourceId(1), Generation(1));
        neutraliser.write(Slot(0), &key);
        neutraliser.write(Slot(1), &key);
        key.live.slots.fetch_add(1, Ordering::AcqRel); // a slot that is not in the list
        let retired = neutraliser.free(&key);
        assert_eq!(retired.neutralised, 2);
        assert_eq!(retired.still_naming, 1);
        assert_eq!(neutraliser.slots_still_naming_at_free(), 1);
        assert!(
            neutraliser
                .take_events()
                .iter()
                .any(|e| matches!(e, Event::StillNaming { slots: 1, .. }))
        );
    }

    #[test]
    fn a_slot_already_given_to_a_newer_resource_is_left_alone() {
        let views = FakeViews::new(1);
        let neutraliser = Neutraliser::new(1, 1, views.clone());
        let old = neutraliser.live(ResourceId(1), Generation(1));
        let new = neutraliser.live(ResourceId(1), Generation(2));
        neutraliser.write(Slot(0), &old);
        neutraliser.write(Slot(0), &new);
        assert_eq!(neutraliser.free(&old), Retired::default());
        assert_eq!(views.written(), vec![Some(new.key())]);
        assert_eq!(neutraliser.slots_still_naming_at_free(), 0);
        assert_eq!(neutraliser.free(&new).neutralised, 1);
        assert_eq!(views.written(), vec![None]);
    }

    #[test]
    fn writing_the_same_slot_twice_names_the_resource_once() {
        let views = FakeViews::new(1);
        let neutraliser = Neutraliser::new(1, 1, views.clone());
        let key = neutraliser.live(ResourceId(1), Generation(1));
        neutraliser.write(Slot(0), &key);
        neutraliser.write(Slot(0), &key);
        assert_eq!(neutraliser.free(&key).neutralised, 1);
        assert_eq!(neutraliser.slots_still_naming_at_free(), 0);
    }

    #[test]
    fn every_slot_is_neutral_before_the_horizon_is_taken() {
        let views = FakeViews::new(3);
        let neutraliser = Neutraliser::new(3, 2, views.clone());
        let key = neutraliser.live(ResourceId(1), Generation(1));
        for slot in 0..3 {
            neutraliser.write(Slot(slot), &key);
        }
        assert_eq!(neutraliser.free(&key).neutralised, 3);
        neutraliser.horizon();
        let events = neutraliser.take_events();
        let horizon = events
            .iter()
            .position(|e| matches!(e, Event::HorizonTaken { .. }))
            .unwrap();
        let neutralised = events[..horizon]
            .iter()
            .filter(|e| matches!(e, Event::SlotNeutralised { .. }))
            .count();
        assert_eq!(neutralised, 3);
        assert!(views.written().iter().all(Option::is_none));
    }

    #[test]
    fn eight_threads_leave_no_slot_naming_a_freed_resource() {
        const SLOTS: usize = 128;
        const RESOURCES: u64 = 32;
        let views = FakeViews::new(SLOTS);
        let neutraliser = Arc::new(Neutraliser::new(SLOTS, 8, views.clone()));
        let live = Arc::new(Mutex::new(
            (1..=RESOURCES)
                .map(|id| neutraliser.live(ResourceId(id), Generation(id)))
                .collect::<Vec<_>>(),
        ));
        let next = Arc::new(Mutex::new(RESOURCES + 1));
        let mut threads = Vec::new();
        for thread in 0..8u64 {
            let neutraliser = Arc::clone(&neutraliser);
            let live = Arc::clone(&live);
            let next = Arc::clone(&next);
            let views = views.clone();
            threads.push(std::thread::spawn(move || {
                let mut rng = thread.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
                // 20,000 rounds, not 2,000: at 2,000 a regression of the detach
                // order was seen to fail in 4 of 5 runs, which leaves a
                // green build that hides it.
                for round in 0..20_000 {
                    let retires = round % 7 == 6;
                    let handle = {
                        let mut handles = live.lock().unwrap();
                        if retires {
                            handles.pop()
                        } else {
                            let at = (xorshift(&mut rng) % handles.len() as u64) as usize;
                            Some(handles[at].clone())
                        }
                    };
                    let Some(handle) = handle else { continue };
                    if retires {
                        neutraliser.free(&handle);
                        // The issue's criterion, checked when it matters: the moment `free`
                        // returned, not after everything has been freed.
                        let key = handle.key();
                        assert!(
                            !views.written().contains(&Some(key)),
                            "a slot still names {key:?} after its free returned"
                        );
                        let mut next = next.lock().unwrap();
                        let fresh = neutraliser.live(ResourceId(*next), Generation(*next));
                        *next += 1;
                        live.lock().unwrap().push(fresh);
                    } else {
                        let slot = Slot((xorshift(&mut rng) % SLOTS as u64) as u32);
                        neutraliser.write(slot, &handle);
                    }
                }
            }));
        }
        for thread in threads {
            thread.join().unwrap();
        }
        for handle in live.lock().unwrap().drain(..) {
            neutraliser.free(&handle);
        }
        assert_eq!(neutraliser.slots_still_naming_at_free(), 0);
        assert!(views.written().iter().all(Option::is_none));
    }
}
