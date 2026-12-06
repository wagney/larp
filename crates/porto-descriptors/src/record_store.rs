//! The store of descriptors, one per source record and generation (piece P09, part of N5;
//! porto#477).
//!
//! The title describes a view with a 32-byte record, kept at a place in its memory. The engine
//! makes one host descriptor per source record, once, in a CPU-only heap (V8's mirror,
//! porto#302), and copies it from there. This store says which CPU-only slot holds the
//! descriptor of a source record. It is keyed by the record's **place**, not its content
//! (porto#477, changed on 2026-12-04 to follow porto#302 §4.1):
//! - the same place, with the same record and resource generation, gives the same slot, so the
//!   view is made once;
//! - two places with equal records give two slots: nothing is shared by content;
//! - a place the title rewrote (another record, or another generation of the resource) gives a
//!   new slot, and the old one is retired, so a descriptor never names a resource that was
//!   freed and replaced;
//! - a key that names a generation the caller already ended, or an older one of the same
//!   resource, is refused ([`Refused::Ended`]): a record read before the resource was freed
//!   and looked up after cannot bring the freed resource back;
//! - a full store says so and counts it; it never overwrites a slot that is in use.
//!
//! Sharing by content is kept as an option, off by default ([`Sharing::ByContent`]): places
//! with equal records and generations then share one slot, retired when the last of them goes.
//!
//! It only hands out slot numbers: making the view is the caller's.
//!
//! **A slot is freed in two steps.** When its place goes ([`RecordStore::generation_ended`],
//! [`RecordStore::remove`], or a rewrite) the slot is retired, not reused: the caller may still
//! hold its number, for instance per title slot. Each of the three returns the slots it
//! retired ([`Answer::retired`] for a rewrite), so the caller knows which numbers to drop. Only [`RecordStore::recycle`], called once the
//! caller has dropped every number it was given back, makes retired slots free again, oldest
//! first. So a held [`CpuSlot`] never names another resource's view by surprise. Reuse needs no
//! fence: the slots are CPU-only, a copy out of them happens on the CPU when it is called, and
//! the card never reads them. The slots the card reads are [`crate::slot_ring`]'s.
//!
//! **Threads:** every call that changes the store takes `&mut self` and nothing inside is
//! shared, so one owner calls it, or the caller serialises the calls.
//!
//! [`SamplerHeapMirror`] is the other half of what V8 mirrors: the title's sampler heap, kept slot
//! for slot at the title's own size, with no deduplication (porto's N5 spec §4.1 and §4.6).
//! It is not [`crate::static_samplers::SamplerTable`], which sorts and deduplicates the
//! static samplers of a binding layout.

use std::collections::{HashMap, VecDeque};

use porto_types::{GameAddress, Generation, ResourceId};

/// The title's description of one view, as it wrote it.
pub type Record = [u8; 32];

/// Where the title keeps a record: the address of its 32 bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Place(pub GameAddress);

/// What a record names. A [`Generation`] only tells apart the resources that had the same
/// [`ResourceId`], so both are kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Named {
    /// The resource the record names.
    pub resource: ResourceId,
    /// Which life of that resource id the record names.
    pub generation: Generation,
}

/// One source record as the title holds it now. A record that names no resource (a null
/// view) has `named: None`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Key {
    /// Where the title keeps the record.
    pub place: Place,
    /// The record's bytes as they are now.
    pub record: Record,
    /// The resource the record names, or `None` for a null view.
    pub named: Option<Named>,
}

/// A slot of the CPU-only heap.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CpuSlot(pub u32);

/// A slot that [`RecordStore::slot_for`] gave a key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lookup {
    /// The descriptor already exists in this slot.
    Found(CpuSlot),
    /// A new slot: the caller makes the descriptor in it before anyone copies it.
    New(CpuSlot),
}

impl Lookup {
    /// The slot, found or new.
    pub fn slot(self) -> CpuSlot {
        match self {
            Lookup::Found(slot) | Lookup::New(slot) => slot,
        }
    }
}

/// Whether places with equal records share a slot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sharing {
    /// One slot per place (porto#302 §4.1). The default.
    #[default]
    ByPlace,
    /// Places with equal records and generations share one slot. Off unless asked for.
    ByContent,
}

/// Why [`RecordStore::slot_for`] gave a key no slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// Every slot of the store is in use or retired, and nothing was overwritten.
    Full {
        /// The slots the store holds.
        capacity: u32,
    },
    /// The key names a generation that [`RecordStore::generation_ended`] already ended, or
    /// an older one of the same resource.
    Ended(Named),
}

/// The answer to [`RecordStore::slot_for`].
#[must_use]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Answer {
    /// The key's slot, or why it got none.
    pub result: Result<Lookup, Refused>,
    /// The slot the key's place held before, if the title rewrote the place and that slot was
    /// retired. It is set whether the key got a slot or not: either way the place no longer
    /// holds it, and the caller drops the number before [`RecordStore::recycle`].
    pub retired: Option<CpuSlot>,
}

/// What the store has done since it was made.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StoreCounters {
    /// Lookups whose place already held this record.
    pub found: u64,
    /// Lookups served by another place's slot ([`Sharing::ByContent`] only).
    pub shared: u64,
    /// Lookups given a new slot.
    pub made: u64,
    /// Lookups refused because the store was full.
    pub refused_full: u64,
    /// Lookups refused because they named an ended generation.
    pub refused_ended: u64,
    /// Places the title rewrote with another record or generation.
    pub rewritten: u64,
    /// Slots retired because nothing holds them any more.
    pub retired: u64,
    /// Retired slots made free again.
    pub recycled: u64,
    /// The most slots ever held at once, retired ones included.
    pub high_water: u32,
}

/// What a place holds.
#[derive(Clone, Copy, Debug)]
struct Held {
    record: Record,
    named: Option<Named>,
    slot: CpuSlot,
}

/// The CPU-only slots of the source records, keyed by place.
#[derive(Debug)]
pub struct RecordStore {
    capacity: u32,
    sharing: Sharing,
    places: HashMap<Place, Held>,
    /// The places that name each generation, to retire them when it ends.
    by_generation: HashMap<Named, Vec<Place>>,
    /// The highest generation of each resource that the caller ended.
    ended: HashMap<ResourceId, Generation>,
    /// [`Sharing::ByContent`] only: each content's slot and how many places hold it.
    by_content: HashMap<(Record, Option<Named>), (CpuSlot, u32)>,
    /// Slots nothing holds, not yet given back by the caller.
    retired: Vec<CpuSlot>,
    /// Slots free again, handed out oldest first, before new ones.
    free: VecDeque<CpuSlot>,
    /// Slots never handed out start here.
    next: u32,
    counters: StoreCounters,
}

impl RecordStore {
    /// A store of `capacity` CPU-only slots, numbered from 0, one per place.
    pub fn new(capacity: u32) -> Self {
        Self::with_sharing(capacity, Sharing::default())
    }

    /// A store that shares slots as `sharing` says.
    pub fn with_sharing(capacity: u32, sharing: Sharing) -> Self {
        Self {
            capacity,
            sharing,
            places: HashMap::new(),
            by_generation: HashMap::new(),
            ended: HashMap::new(),
            by_content: HashMap::new(),
            retired: Vec::new(),
            free: VecDeque::new(),
            next: 0,
            counters: StoreCounters::default(),
        }
    }

    /// The number of CPU-only slots.
    pub fn capacity(&self) -> u32 {
        self.capacity
    }

    /// Places holding a descriptor now.
    pub fn len(&self) -> usize {
        self.places.len()
    }

    /// No place holds a descriptor.
    pub fn is_empty(&self) -> bool {
        self.places.is_empty()
    }

    /// Slots retired and not yet recycled.
    pub fn retired(&self) -> usize {
        self.retired.len()
    }

    /// What the store has done since it was made.
    pub fn counters(&self) -> StoreCounters {
        self.counters
    }

    /// The slot of the descriptor for what `key.place` holds now: the one it already has, or
    /// a new one. If the place held another record or generation, that slot is retired first,
    /// and [`Answer::retired`] says which, also when the key then gets no slot.
    pub fn slot_for(&mut self, key: Key) -> Answer {
        let mut retired = None;
        if let Some(held) = self.places.get(&key.place) {
            if held.record == key.record && held.named == key.named {
                self.counters.found += 1;
                return Answer {
                    result: Ok(Lookup::Found(held.slot)),
                    retired,
                };
            }
            self.counters.rewritten += 1;
            retired = self.drop_place(key.place);
        }
        if let Some(named) = key.named
            && self.has_ended(named)
        {
            self.counters.refused_ended += 1;
            return Answer {
                result: Err(Refused::Ended(named)),
                retired,
            };
        }
        let content = (key.record, key.named);
        let shared = match self.sharing {
            Sharing::ByContent => self.by_content.get_mut(&content),
            Sharing::ByPlace => None,
        };
        let lookup = if let Some((slot, places)) = shared {
            *places += 1;
            self.counters.shared += 1;
            Lookup::Found(*slot)
        } else {
            let slot = match self.free.pop_front() {
                Some(slot) => slot,
                None if self.next < self.capacity => {
                    self.next += 1;
                    CpuSlot(self.next - 1)
                }
                None => {
                    self.counters.refused_full += 1;
                    return Answer {
                        result: Err(Refused::Full {
                            capacity: self.capacity,
                        }),
                        retired,
                    };
                }
            };
            if self.sharing == Sharing::ByContent {
                self.by_content.insert(content, (slot, 1));
            }
            self.counters.made += 1;
            Lookup::New(slot)
        };
        self.places.insert(
            key.place,
            Held {
                record: key.record,
                named: key.named,
                slot: lookup.slot(),
            },
        );
        if let Some(named) = key.named {
            self.by_generation.entry(named).or_default().push(key.place);
        }
        let held = (self.next as usize - self.free.len()) as u32;
        self.counters.high_water = self.counters.high_water.max(held);
        Answer {
            result: Ok(lookup),
            retired,
        }
    }

    /// The caller ended this generation of the resource, or a later one.
    fn has_ended(&self, named: Named) -> bool {
        self.ended
            .get(&named.resource)
            .is_some_and(|last| named.generation <= *last)
    }

    /// The slot of the descriptor `place` holds, if any. Counts nothing.
    pub fn get(&self, place: Place) -> Option<CpuSlot> {
        self.places.get(&place).map(|held| held.slot)
    }

    /// Takes `place` out. Returns its slot if that slot was retired (with
    /// [`Sharing::ByContent`], only when no other place holds it).
    fn drop_place(&mut self, place: Place) -> Option<CpuSlot> {
        let held = self.places.remove(&place)?;
        if let Some(named) = held.named
            && let Some(places) = self.by_generation.get_mut(&named)
        {
            places.retain(|p| *p != place);
            if places.is_empty() {
                self.by_generation.remove(&named);
            }
        }
        if self.sharing == Sharing::ByContent {
            let content = (held.record, held.named);
            let (_, places) = self.by_content.get_mut(&content)?;
            *places -= 1;
            if *places > 0 {
                return None;
            }
            self.by_content.remove(&content);
        }
        self.counters.retired += 1;
        self.retired.push(held.slot);
        Some(held.slot)
    }

    /// Retires the slots of every place that names this generation of the resource, and
    /// returns them, so the caller can drop the numbers it holds. The slots stay unused until
    /// [`RecordStore::recycle`]. From now on a key that names this generation, or an older one
    /// of the resource, is refused ([`Refused::Ended`]): generations only go up, so such a key
    /// is a record read before the resource was freed.
    pub fn generation_ended(&mut self, named: Named) -> Vec<CpuSlot> {
        let last = self.ended.entry(named.resource).or_insert(named.generation);
        *last = (*last).max(named.generation);
        let Some(places) = self.by_generation.remove(&named) else {
            return Vec::new();
        };
        places
            .into_iter()
            .filter_map(|place| self.drop_place(place))
            .collect()
    }

    /// Takes one place out, for a record the title cleared. Returns its slot if it was
    /// retired. Same rules as [`RecordStore::generation_ended`].
    pub fn remove(&mut self, place: Place) -> Option<CpuSlot> {
        self.drop_place(place)
    }

    /// The caller holds no number of a retired slot any more: they are free again, and
    /// handed out oldest first. Returns how many.
    pub fn recycle(&mut self) -> u32 {
        let count = self.retired.len() as u32;
        self.free.extend(self.retired.drain(..));
        self.counters.recycled += u64::from(count);
        count
    }
}

/// The title's sampler heap, mirrored slot for slot at the title's own size (porto's N5 spec
/// §4.1 and §4.6). Two slots with equal records stay two slots: there is no deduplication,
/// because the title indexes this heap by slot.
#[derive(Debug)]
pub struct SamplerHeapMirror {
    slots: Vec<Option<Record>>,
}

/// Why a [`SamplerHeapMirror`] refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SamplerHeapError {
    /// The title's heap is larger than the host's sampler heap can be.
    TooLarge {
        /// The slots the title's heap holds.
        title: u32,
        /// The most the host's sampler heap gives the title.
        host: u32,
    },
    /// A slot past the title's size.
    OutOfRange {
        /// The slot asked for.
        slot: u32,
        /// The slots the title's heap holds.
        size: u32,
    },
}

impl SamplerHeapMirror {
    /// The slots the host's sampler heap gives the title: it backs 2,048, the last a
    /// permanent null (porto#302 §4.4; porto's N5 spec §4.1).
    pub const HOST_MAX: u32 = 2047;

    /// A table of the title's `size` slots, all empty. Refused if the host cannot hold it.
    pub fn new(size: u32) -> Result<Self, SamplerHeapError> {
        if size > Self::HOST_MAX {
            return Err(SamplerHeapError::TooLarge {
                title: size,
                host: Self::HOST_MAX,
            });
        }
        Ok(Self {
            slots: vec![None; size as usize],
        })
    }

    /// The title's size, which is also the mirror's.
    pub fn size(&self) -> u32 {
        self.slots.len() as u32
    }

    /// The title wrote `record` into `slot`; the mirror's slot `slot` now holds it.
    pub fn write(&mut self, slot: u32, record: Record) -> Result<(), SamplerHeapError> {
        let size = self.size();
        let entry = self
            .slots
            .get_mut(slot as usize)
            .ok_or(SamplerHeapError::OutOfRange { slot, size })?;
        *entry = Some(record);
        Ok(())
    }

    /// The record in `slot`: `Ok(None)` for an empty slot, an error past the title's size.
    pub fn get(&self, slot: u32) -> Result<Option<&Record>, SamplerHeapError> {
        let size = self.size();
        self.slots
            .get(slot as usize)
            .map(Option::as_ref)
            .ok_or(SamplerHeapError::OutOfRange { slot, size })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(byte: u8) -> Record {
        [byte; 32]
    }

    /// The key's slot, or why it got none.
    fn look(store: &mut RecordStore, key: Key) -> Result<Lookup, Refused> {
        store.slot_for(key).result
    }

    fn named(resource: u64, generation: u64) -> Named {
        Named {
            resource: ResourceId(resource),
            generation: Generation(generation),
        }
    }

    fn place(at: u64) -> Place {
        Place(GameAddress(0x1000 + at * 32))
    }

    /// Place `at` holds record `byte`, naming generation `generation` of `resource`.
    fn key(at: u64, byte: u8, resource: u64, generation: u64) -> Key {
        Key {
            place: place(at),
            record: record(byte),
            named: Some(named(resource, generation)),
        }
    }

    #[test]
    fn the_same_source_record_twice_gives_one_descriptor() {
        let mut store = RecordStore::new(8);
        assert_eq!(
            look(&mut store, key(0, 1, 7, 1)),
            Ok(Lookup::New(CpuSlot(0)))
        );
        assert_eq!(
            look(&mut store, key(0, 1, 7, 1)),
            Ok(Lookup::Found(CpuSlot(0)))
        );
        assert_eq!(store.len(), 1);
        let counters = store.counters();
        assert_eq!((counters.made, counters.found), (1, 1));
    }

    #[test]
    fn two_places_with_equal_records_give_two_descriptors() {
        let mut store = RecordStore::new(8);
        let a = look(&mut store, key(0, 1, 7, 1)).unwrap();
        let b = look(&mut store, key(1, 1, 7, 1)).unwrap();
        assert_eq!((a, b), (Lookup::New(CpuSlot(0)), Lookup::New(CpuSlot(1))));
        assert_eq!(store.counters().shared, 0);
    }

    #[test]
    fn a_new_generation_at_the_same_place_gives_a_new_descriptor() {
        let mut store = RecordStore::new(8);
        let old = look(&mut store, key(0, 1, 7, 1)).unwrap().slot();
        let new = look(&mut store, key(0, 1, 7, 2)).unwrap();
        assert!(matches!(new, Lookup::New(slot) if slot != old));
        // The old one is retired: nothing names it any more.
        assert_eq!(store.retired(), 1);
        assert_eq!(store.counters().rewritten, 1);
    }

    #[test]
    fn a_place_rewritten_with_another_record_gives_a_new_descriptor() {
        let mut store = RecordStore::new(8);
        let old = look(&mut store, key(0, 1, 7, 1)).unwrap().slot();
        let new = look(&mut store, key(0, 2, 7, 1)).unwrap();
        assert!(matches!(new, Lookup::New(slot) if slot != old));
        assert_eq!(store.get(place(0)), Some(new.slot()));
        assert_eq!(store.len(), 1);
        // A null view at a place is a record like any other.
        let null = Key {
            place: place(0),
            record: record(2),
            named: None,
        };
        assert!(matches!(look(&mut store, null), Ok(Lookup::New(_))));
        assert_eq!(
            look(&mut store, null),
            Ok(Lookup::Found(store.get(place(0)).unwrap()))
        );
    }

    #[test]
    fn a_full_store_says_so_counts_it_and_never_overwrites() {
        let mut store = RecordStore::new(2);
        let a = look(&mut store, key(0, 1, 7, 1)).unwrap().slot();
        let b = look(&mut store, key(1, 2, 7, 1)).unwrap().slot();
        assert_eq!(
            look(&mut store, key(2, 3, 7, 1)),
            Err(Refused::Full { capacity: 2 })
        );
        assert_eq!(store.counters().refused_full, 1);
        // The places already in keep their slots, and the refused one got none.
        assert_eq!(store.get(place(0)), Some(a));
        assert_eq!(store.get(place(1)), Some(b));
        assert_eq!(store.get(place(2)), None);
        // A place already in is still found when the store is full.
        assert_eq!(look(&mut store, key(0, 1, 7, 1)), Ok(Lookup::Found(a)));
    }

    #[test]
    fn an_ended_generation_retires_its_places_and_only_them() {
        // Five slots: the rewrite of place 3 retires one, which comes back only on recycle.
        let mut store = RecordStore::new(5);
        let a = look(&mut store, key(0, 1, 7, 1)).unwrap().slot();
        let b = look(&mut store, key(1, 2, 7, 1)).unwrap().slot();
        let other = look(&mut store, key(2, 1, 8, 1)).unwrap().slot();
        // Place 3 named generation 1 of resource 7, then was rewritten to resource 8.
        look(&mut store, key(3, 1, 7, 1)).unwrap();
        let moved = look(&mut store, key(3, 1, 8, 1)).unwrap().slot();
        assert_eq!(store.retired(), 1);
        let mut gone = store.generation_ended(named(7, 1));
        gone.sort();
        assert_eq!(gone, vec![a, b]);
        assert_eq!(store.get(place(0)), None);
        assert_eq!(store.get(place(2)), Some(other));
        assert_eq!(store.get(place(3)), Some(moved));
        // Ending a generation twice, or one never seen, retires nothing.
        assert!(store.generation_ended(named(7, 1)).is_empty());
        assert!(store.generation_ended(named(9, 1)).is_empty());
    }

    #[test]
    fn a_retired_slot_is_not_handed_out_before_it_is_recycled() {
        // A caller holding the old number must not find another resource's view in it.
        let mut store = RecordStore::new(2);
        let held = look(&mut store, key(0, 1, 7, 1)).unwrap().slot();
        let other = look(&mut store, key(1, 2, 8, 1)).unwrap().slot();
        store.generation_ended(named(7, 1));
        assert_eq!(
            look(&mut store, key(2, 1, 9, 1)),
            Err(Refused::Full { capacity: 2 })
        );
        assert_eq!(store.recycle(), 1);
        assert_eq!(look(&mut store, key(2, 1, 9, 1)), Ok(Lookup::New(held)));
        assert_ne!(held, other);
        assert_eq!(store.counters().recycled, 1);
    }

    #[test]
    fn recycled_slots_are_handed_out_oldest_first() {
        let mut store = RecordStore::new(3);
        let a = look(&mut store, key(0, 1, 7, 1)).unwrap().slot();
        let b = look(&mut store, key(1, 1, 8, 1)).unwrap().slot();
        let c = look(&mut store, key(2, 1, 9, 1)).unwrap().slot();
        store.generation_ended(named(8, 1));
        store.generation_ended(named(7, 1));
        store.generation_ended(named(9, 1));
        store.recycle();
        let order: Vec<CpuSlot> = (10..13)
            .map(|at| look(&mut store, key(at, 1, at, 1)).unwrap().slot())
            .collect();
        assert_eq!(order, vec![b, a, c]);
    }

    #[test]
    fn one_place_can_go_while_its_generation_lives_on() {
        let mut store = RecordStore::new(4);
        let a = look(&mut store, key(0, 1, 7, 1)).unwrap().slot();
        let b = look(&mut store, key(1, 2, 7, 1)).unwrap().slot();
        assert_eq!(store.remove(place(0)), Some(a));
        assert_eq!(store.remove(place(0)), None);
        assert_eq!(store.counters().retired, 1);
        // The generation's other place is still there, and is retired with it.
        assert_eq!(store.generation_ended(named(7, 1)), vec![b]);
        assert_eq!(store.counters().high_water, 2);
    }

    #[test]
    fn a_lookup_after_its_generation_ended_is_refused() {
        // A record read before the destruction queue ran, looked up after it ran.
        let mut store = RecordStore::new(4);
        let a = look(&mut store, key(0, 1, 7, 1)).unwrap().slot();
        assert_eq!(store.generation_ended(named(7, 1)), vec![a]);
        assert_eq!(
            look(&mut store, key(0, 1, 7, 1)),
            Err(Refused::Ended(named(7, 1)))
        );
        // An older generation of the resource is ended too, at any place.
        store.generation_ended(named(7, 3));
        assert_eq!(
            look(&mut store, key(1, 1, 7, 2)),
            Err(Refused::Ended(named(7, 2)))
        );
        // Ending an older generation later does not bring a newer ended one back.
        store.generation_ended(named(7, 2));
        assert_eq!(
            look(&mut store, key(2, 1, 7, 3)),
            Err(Refused::Ended(named(7, 3)))
        );
        assert_eq!(store.counters().refused_ended, 3);
        assert_eq!((store.len(), store.retired()), (0, 1));
        // A later generation, and other resources, are not.
        assert!(matches!(
            look(&mut store, key(0, 1, 7, 4)),
            Ok(Lookup::New(_))
        ));
        assert!(matches!(
            look(&mut store, key(1, 1, 8, 1)),
            Ok(Lookup::New(_))
        ));
        // A place rewritten to an ended generation loses its slot and says which.
        let held = store.get(place(1)).unwrap();
        let answer = store.slot_for(key(1, 1, 7, 1));
        assert_eq!(answer.result, Err(Refused::Ended(named(7, 1))));
        assert_eq!(answer.retired, Some(held));
        assert_eq!(store.get(place(1)), None);
    }

    #[test]
    fn a_rewrite_says_which_slot_it_retired() {
        let mut store = RecordStore::new(4);
        let old = look(&mut store, key(0, 1, 7, 1)).unwrap().slot();
        let answer = store.slot_for(key(0, 2, 7, 1));
        assert!(matches!(answer.result, Ok(Lookup::New(slot)) if slot != old));
        assert_eq!(answer.retired, Some(old));
        // A found key and a new place retire nothing.
        assert_eq!(store.slot_for(key(0, 2, 7, 1)).retired, None);
        assert_eq!(store.slot_for(key(1, 2, 7, 1)).retired, None);
    }

    #[test]
    fn a_place_rewritten_in_a_full_store_loses_its_slot_and_says_which() {
        let mut store = RecordStore::new(2);
        let a = look(&mut store, key(0, 1, 7, 1)).unwrap().slot();
        let b = look(&mut store, key(1, 2, 7, 1)).unwrap().slot();
        let answer = store.slot_for(key(0, 3, 7, 1));
        // The retired slot is not reused before recycle, so the rewrite finds no room.
        assert_eq!(answer.result, Err(Refused::Full { capacity: 2 }));
        assert_eq!(answer.retired, Some(a));
        assert_eq!(store.get(place(0)), None);
        assert_eq!(store.get(place(1)), Some(b));
        assert_eq!((store.retired(), store.counters().retired), (1, 1));
        store.recycle();
        assert_eq!(look(&mut store, key(0, 3, 7, 1)), Ok(Lookup::New(a)));
    }

    #[test]
    fn the_high_water_counts_retired_slots() {
        // One place rewritten three times holds one slot and has retired three.
        let mut store = RecordStore::new(8);
        for byte in 1..=4 {
            look(&mut store, key(0, byte, 7, 1)).unwrap();
        }
        assert_eq!((store.len(), store.retired()), (1, 3));
        assert_eq!(store.counters().high_water, 4);
        store.recycle();
        look(&mut store, key(1, 1, 7, 1)).unwrap();
        assert_eq!(store.counters().high_water, 4);
    }

    #[test]
    fn sharing_by_content_is_off_unless_asked_for() {
        assert_eq!(Sharing::default(), Sharing::ByPlace);
        assert_eq!(RecordStore::new(4).sharing, Sharing::ByPlace);
        let mut store = RecordStore::with_sharing(4, Sharing::ByContent);
        let a = look(&mut store, key(0, 1, 7, 1)).unwrap();
        let b = look(&mut store, key(1, 1, 7, 1)).unwrap();
        assert_eq!(a, Lookup::New(CpuSlot(0)));
        assert_eq!(b, Lookup::Found(CpuSlot(0)));
        assert_eq!(store.counters().shared, 1);
        // Another generation is another content.
        assert!(matches!(
            look(&mut store, key(2, 1, 7, 2)),
            Ok(Lookup::New(_))
        ));
        // The shared slot is retired only when the last place that holds it goes.
        assert_eq!(store.remove(place(0)), None);
        assert_eq!(store.retired(), 0);
        assert_eq!(store.remove(place(1)), Some(CpuSlot(0)));
        assert_eq!(store.retired(), 1);
    }

    /// A seeded run of lookups, rewrites, removals and ended generations, in both modes:
    /// no slot is held by two places unless they share content, and no held slot is free or
    /// retired.
    #[test]
    fn no_slot_is_held_twice_over_a_random_run() {
        for sharing in [Sharing::ByPlace, Sharing::ByContent] {
            let mut state = 0x9E37_79B9_7F4A_7C15u64;
            let mut next = || {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state
            };
            let mut store = RecordStore::with_sharing(64, sharing);
            let mut generation = [1u64; 8];
            let mut full = 0;
            let mut ended = 0;
            for _ in 0..20_000 {
                let roll = next();
                let resource = (roll % 8) as usize;
                let at = (roll >> 16) % 96;
                match (roll >> 32) % 50 {
                    0 => {
                        store.recycle();
                    }
                    1..=4 => {
                        store.generation_ended(named(resource as u64, generation[resource]));
                        generation[resource] += 1;
                    }
                    5 => {
                        store.remove(place(at));
                    }
                    6 if generation[resource] > 1 => {
                        // A late lookup: a generation this run already ended.
                        let late = generation[resource] - 1;
                        let key = key(at, 1, resource as u64, late);
                        let answer = store.slot_for(key);
                        assert_eq!(
                            answer.result,
                            Err(Refused::Ended(named(resource as u64, late)))
                        );
                        assert_eq!(store.get(place(at)), None);
                        ended += 1;
                    }
                    _ => {
                        let byte = ((roll >> 8) % 4) as u8;
                        let mut key = key(at, byte, resource as u64, generation[resource]);
                        if (roll >> 40) % 8 == 0 {
                            // A null view names no resource.
                            key.named = None;
                        }
                        let before = store.get(place(at));
                        let answer = store.slot_for(key);
                        match answer.result {
                            Ok(lookup) => assert_eq!(store.get(place(at)), Some(lookup.slot())),
                            Err(Refused::Full { .. }) => full += 1,
                            Err(Refused::Ended(_)) => {
                                panic!("{sharing:?}: a live generation refused")
                            }
                        }
                        if let Some(slot) = answer.retired {
                            // A retired slot came from this place, and nothing holds it now.
                            assert_eq!(before, Some(slot));
                            assert!(store.retired.contains(&slot));
                        }
                    }
                }
                let mut owners: HashMap<CpuSlot, (Record, Option<Named>)> = HashMap::new();
                for held in store.places.values() {
                    let content = (held.record, held.named);
                    if let Some(other) = owners.insert(held.slot, content) {
                        assert!(
                            sharing == Sharing::ByContent && other == content,
                            "{sharing:?}: a slot held by two places"
                        );
                    }
                    assert!(held.slot.0 < store.capacity());
                    assert!(!store.free.contains(&held.slot));
                    assert!(!store.retired.contains(&held.slot));
                }
                let accounted = owners.len() + store.free.len() + store.retired.len();
                assert_eq!(accounted, store.next as usize, "{sharing:?}: a slot lost");
            }
            let counters = store.counters();
            assert_eq!(counters.refused_full, full);
            assert_eq!(counters.refused_ended, ended);
            assert!(
                ended > 0,
                "{sharing:?}: the run never looked up an ended generation"
            );
            assert!(full > 0, "{sharing:?}: the run never filled the store");
            assert!(counters.retired > 0 && counters.rewritten > 0);
        }
    }

    #[test]
    fn the_sampler_table_keeps_the_titles_order_and_size() {
        let mut table = SamplerHeapMirror::new(128).unwrap();
        assert_eq!(table.size(), 128);
        // Equal records in two slots stay in both, where the title put them.
        table.write(5, record(9)).unwrap();
        table.write(2, record(9)).unwrap();
        table.write(40, record(3)).unwrap();
        assert_eq!(table.get(2), Ok(Some(&record(9))));
        assert_eq!(table.get(5), Ok(Some(&record(9))));
        assert_eq!(table.get(40), Ok(Some(&record(3))));
        assert_eq!(table.get(3), Ok(None));
        assert_eq!(
            table.get(128),
            Err(SamplerHeapError::OutOfRange {
                slot: 128,
                size: 128
            })
        );
        assert_eq!(
            table.write(128, record(1)),
            Err(SamplerHeapError::OutOfRange {
                slot: 128,
                size: 128
            })
        );
        assert_eq!(table.size(), 128);
    }

    #[test]
    fn a_sampler_heap_larger_than_the_hosts_is_refused() {
        assert!(SamplerHeapMirror::new(SamplerHeapMirror::HOST_MAX).is_ok());
        assert_eq!(
            SamplerHeapMirror::new(SamplerHeapMirror::HOST_MAX + 1).unwrap_err(),
            SamplerHeapError::TooLarge {
                title: 2048,
                host: 2047
            }
        );
    }
}
