//! The resource registry: births, owners and releases (piece P06, part of N4; porto#475).
//!
//! One engine resource is registered once at birth, with a monotonic generation and an
//! ownership bit. A non-owning alias (a buffer over memory that already has an owner) can
//! be released without touching the owner. Release is idempotent through the registry's
//! birth record under its lock, so the logical release and a later deferred drain cannot
//! retire the same object twice. Ring memory is never registered.
//!
//! The canonical address map is another piece ([`porto#474`](https://github.com/moesuito-dev/porto/issues/474));
//! this module reaches it through [`AddressIndex`], so the registry's tests use a fake and
//! the real map can be plugged in later.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use porto_types::{GameAddress, GameRange, Generation, ResourceId};

/// The engine's identifier for one resource object. The same value is passed by a nested
/// constructor, which is how the registry knows it is the same object and not a second
/// birth. A different id is always a separate birth, even over the same memory.
pub type ObjectId = u64;

/// The address map the registry files births in. The real map is porto#474; tests use a
/// fake.
pub trait AddressIndex {
    /// Files `handle` over `range`. It must accept a range that overlaps a live entry (the
    /// registry files a non-owning alias over its owner). `false` means the map could not
    /// take it.
    fn insert(&mut self, range: GameRange, handle: ResourceHandle) -> bool;
    /// Removes `handle` and the entry it was filed over. The map keeps that range from
    /// `insert`; the handle is unique within the registry.
    fn remove(&mut self, handle: ResourceHandle);
    /// The handle whose range contains `address`. When entries overlap, return the earliest
    /// by insertion order, which is the owner of an alias. The registry checks the handle is
    /// still filed and counts the miss; the map need not track retirement.
    fn lookup(&self, address: GameAddress) -> Option<ResourceHandle>;
}

/// One live resource birth. Resource handles are unique while the process runs; do not mix
/// handles from different registries.
#[derive(Clone, Debug)]
pub struct ResourceHandle {
    id: u64,
    resource: ResourceId,
    generation: Generation,
    owning: bool,
    retired: Arc<AtomicBool>,
}

impl ResourceHandle {
    /// The engine's resource id.
    pub fn resource(&self) -> ResourceId {
        self.resource
    }

    /// The monotonic generation, which is also the handle's unique id.
    pub fn generation(&self) -> Generation {
        self.generation
    }

    /// Whether this birth owns the underlying memory. A non-owning alias never releases
    /// the owner.
    pub fn owning(&self) -> bool {
        self.owning
    }

    /// Whether this handle has been released. A released handle is never live again.
    pub fn retired(&self) -> bool {
        self.retired.load(Ordering::Acquire)
    }
}

impl PartialEq for ResourceHandle {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Eq for ResourceHandle {}

impl Hash for ResourceHandle {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.id.hash(state);
    }
}

/// The id and generation come from one process-wide counter, so a handle from one registry
/// can never look valid in another.
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn next_id() -> u64 {
    NEXT_ID.fetch_add(1, Ordering::Relaxed)
}

/// What the registry keeps for one live engine object.
struct Birth {
    handle: ResourceHandle,
    range: GameRange,
}

/// The answer to [`Registry::birth`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Born {
    /// A new resource.
    New(ResourceHandle),
    /// The same engine object was registered again by a nested constructor.
    Existing(ResourceHandle),
    /// The range is ring memory, which the registry never takes.
    Ring,
    /// The address map refused the birth; no handle was published.
    Refused,
}

/// The answer to [`Registry::release`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Released {
    /// The owner was retired.
    Owner,
    /// The non-owning alias was retired; its owner was untouched.
    Alias,
    /// This handle was already retired, so this call was a counted no-op.
    AlreadyRetired,
}

/// The registry's counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    /// New resources registered.
    pub births: u64,
    /// Nested registrations of an object that was already live, over the same range.
    pub nested: u64,
    /// Same-id registrations where the range differs from the live birth. A hook gap.
    pub nested_mismatch: u64,
    /// Births refused because they were ring memory.
    pub ring_skipped: u64,
    /// Births refused by the address map.
    pub map_refused: u64,
    /// Owners retired.
    pub owners_released: u64,
    /// Non-owning aliases retired.
    pub aliases_released: u64,
    /// Releases of an already retired handle.
    pub double_releases: u64,
    /// Lookups with no live birth at the address.
    pub misses: u64,
}

struct Inner<M> {
    map: M,
    objects: HashMap<ObjectId, Birth>,
    /// Handle id to its object and the ownership recorded at birth.
    by_id: HashMap<u64, (ObjectId, bool)>,
    counters: Counters,
}

/// The registry. All methods take `&self`; the state is behind a mutex, so two threads can
/// release the same handle at once.
pub struct Registry<M: AddressIndex> {
    ring: Option<GameRange>,
    inner: Mutex<Inner<M>>,
}

impl<M: AddressIndex> Registry<M> {
    /// A registry over `map`, with `ring` exempt from registration.
    pub fn new(map: M, ring: Option<GameRange>) -> Self {
        Self {
            ring,
            inner: Mutex::new(Inner {
                map,
                objects: HashMap::new(),
                by_id: HashMap::new(),
                counters: Counters::default(),
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner<M>> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Registers `object` born over `range`. A nested constructor passes the same `object`
    /// and range and gets the existing handle. The same id with another range also returns
    /// the existing handle, but is counted in `nested_mismatch` instead of `nested`; the
    /// first filing stands. A ring range is refused before the nested lookup, so a nested
    /// call over the ring still answers [`Born::Ring`].
    pub fn birth(
        &self,
        object: ObjectId,
        range: GameRange,
        resource: ResourceId,
        owning: bool,
    ) -> Born {
        if self
            .ring
            .is_some_and(|ring| range.start().0 < ring.end().0 && ring.start().0 < range.end().0)
        {
            self.lock().counters.ring_skipped += 1;
            return Born::Ring;
        }
        let mut inner = self.lock();
        if let Some((existing, existing_range)) = inner
            .objects
            .get(&object)
            .map(|birth| (birth.handle.clone(), birth.range))
        {
            if existing_range == range
                && existing.resource() == resource
                && existing.owning() == owning
            {
                inner.counters.nested += 1;
            } else {
                inner.counters.nested_mismatch += 1;
            }
            return Born::Existing(existing);
        }
        let id = next_id();
        let handle = ResourceHandle {
            id,
            resource,
            generation: Generation(id),
            owning,
            retired: Arc::new(AtomicBool::new(false)),
        };
        if !inner.map.insert(range, handle.clone()) {
            inner.counters.map_refused += 1;
            return Born::Refused;
        }
        inner.objects.insert(
            object,
            Birth {
                handle: handle.clone(),
                range,
            },
        );
        inner.by_id.insert(id, (object, owning));
        inner.counters.births += 1;
        Born::New(handle)
    }

    /// Releases one handle, at most once. The ownership comes from the registry's own
    /// record, not the caller's copy. A non-owning alias leaves its owner live. A handle
    /// this registry never filed answers [`Released::AlreadyRetired`] and is counted as a
    /// double release.
    pub fn release(&self, handle: ResourceHandle) -> Released {
        let mut inner = self.lock();
        let Some(&(object, owning)) = inner.by_id.get(&handle.id) else {
            inner.counters.double_releases += 1;
            return Released::AlreadyRetired;
        };
        // Remove first: if the map panics, the handle stays filed and a retry is safe.
        inner.map.remove(handle.clone());
        inner.objects.remove(&object);
        inner.by_id.remove(&handle.id);
        handle.retired.store(true, Ordering::Release);
        if owning {
            inner.counters.owners_released += 1;
            Released::Owner
        } else {
            inner.counters.aliases_released += 1;
            Released::Alias
        }
    }

    /// The live resource at `address`, or `None` and one more miss.
    pub fn lookup(&self, address: GameAddress) -> Option<ResourceHandle> {
        let mut inner = self.lock();
        match inner.map.lookup(address) {
            Some(handle) if inner.by_id.contains_key(&handle.id) => Some(handle),
            _ => {
                inner.counters.misses += 1;
                None
            }
        }
    }

    /// Whether `handle` is still filed in this registry and has not been released.
    pub fn is_live(&self, handle: &ResourceHandle) -> bool {
        !handle.retired() && self.lock().by_id.contains_key(&handle.id)
    }

    /// A snapshot of the counters.
    pub fn counters(&self) -> Counters {
        self.lock().counters
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn range(start: u64, size: u64) -> GameRange {
        GameRange::new(GameAddress(start), size).unwrap()
    }

    #[derive(Default)]
    struct FakeMap {
        entries: Vec<(GameRange, ResourceHandle)>,
    }

    impl AddressIndex for FakeMap {
        fn insert(&mut self, range: GameRange, handle: ResourceHandle) -> bool {
            self.entries.push((range, handle));
            true
        }

        fn remove(&mut self, handle: ResourceHandle) {
            self.entries.retain(|(_, live)| *live != handle);
        }

        fn lookup(&self, address: GameAddress) -> Option<ResourceHandle> {
            self.entries
                .iter()
                .find(|(range, _)| range.start().0 <= address.0 && address.0 < range.end().0)
                .map(|(_, handle)| handle.clone())
        }
    }

    fn born(born: Born) -> ResourceHandle {
        match born {
            Born::New(handle) => handle,
            other => panic!("not a new birth: {other:?}"),
        }
    }

    #[test]
    fn a_nested_constructor_registers_once() {
        let registry = Registry::new(FakeMap::default(), None);
        let range = range(0x1000, 0x100);
        let first = born(registry.birth(7, range, ResourceId(1), true));
        let again = registry.birth(7, range, ResourceId(1), true);
        assert_eq!(again, Born::Existing(first.clone()));
        assert_eq!(registry.counters().births, 1);
        assert_eq!(registry.counters().nested, 1);
        assert_eq!(registry.lookup(GameAddress(0x1000)), Some(first));
    }

    #[test]
    fn releasing_an_alias_leaves_the_owner_live() {
        let registry = Registry::new(FakeMap::default(), None);
        let owner = born(registry.birth(1, range(0x1000, 0x1000), ResourceId(1), true));
        let alias = born(registry.birth(2, range(0x1400, 0x100), ResourceId(2), false));
        assert_eq!(registry.release(alias), Released::Alias);
        assert!(registry.is_live(&owner));
        assert_eq!(registry.lookup(GameAddress(0x1400)), Some(owner.clone()));
        assert_eq!(registry.release(owner), Released::Owner);
        assert_eq!(registry.lookup(GameAddress(0x1400)), None);
    }

    #[test]
    fn a_second_release_is_a_counted_no_op_from_two_threads() {
        for _ in 0..100 {
            let registry = Arc::new(Registry::new(FakeMap::default(), None));
            let handle = born(registry.birth(1, range(0x1000, 0x100), ResourceId(1), true));
            let barrier = Arc::new(std::sync::Barrier::new(2));
            let mut threads = Vec::new();
            for _ in 0..2 {
                let registry = registry.clone();
                let handle = handle.clone();
                let barrier = barrier.clone();
                threads.push(std::thread::spawn(move || {
                    barrier.wait();
                    registry.release(handle)
                }));
            }
            let answers: Vec<Released> = threads.into_iter().map(|t| t.join().unwrap()).collect();
            assert!(answers.contains(&Released::Owner));
            assert!(answers.contains(&Released::AlreadyRetired));
            let counters = registry.counters();
            assert_eq!(counters.owners_released, 1);
            assert_eq!(counters.double_releases, 1);
        }
    }

    #[test]
    fn ring_memory_is_never_registered() {
        let registry = Registry::new(FakeMap::default(), Some(range(0x8000, 0x1000)));
        assert_eq!(
            registry.birth(1, range(0x8800, 0x100), ResourceId(1), true),
            Born::Ring
        );
        assert_eq!(registry.counters().ring_skipped, 1);
        let outside = born(registry.birth(2, range(0x1000, 0x100), ResourceId(2), true));
        assert_eq!(registry.lookup(GameAddress(0x1000)), Some(outside));
    }

    #[test]
    fn an_address_with_no_birth_is_a_miss() {
        let registry = Registry::new(FakeMap::default(), None);
        assert_eq!(registry.lookup(GameAddress(0x1000)), None);
        assert_eq!(registry.counters().misses, 1);
        let handle = born(registry.birth(1, range(0x1000, 0x100), ResourceId(1), true));
        assert_eq!(registry.lookup(GameAddress(0x1000)), Some(handle));
        assert_eq!(registry.lookup(GameAddress(0x2000)), None);
        assert_eq!(registry.counters().misses, 2);
    }

    #[test]
    fn a_new_birth_gets_a_new_generation() {
        let registry = Registry::new(FakeMap::default(), None);
        let first = born(registry.birth(1, range(0x1000, 0x100), ResourceId(1), true));
        registry.release(first.clone());
        let second = born(registry.birth(2, range(0x1000, 0x100), ResourceId(2), true));
        assert!(second.generation() > first.generation());
    }

    #[test]
    fn ring_edges_are_half_open() {
        let registry = Registry::new(FakeMap::default(), Some(range(0x8000, 0x1000)));
        // Ends exactly where the ring starts: no overlap, so it registers.
        let before = born(registry.birth(1, range(0x7f00, 0x100), ResourceId(1), true));
        assert_eq!(registry.lookup(GameAddress(0x7f00)), Some(before));
        // Starts inside and runs past the ring's end: refused.
        assert_eq!(
            registry.birth(2, range(0x8f00, 0x200), ResourceId(2), true),
            Born::Ring
        );
        assert_eq!(registry.counters().ring_skipped, 1);
    }

    #[test]
    fn a_nested_birth_over_the_ring_answers_ring() {
        let registry = Registry::new(FakeMap::default(), Some(range(0x8000, 0x1000)));
        let live = born(registry.birth(1, range(0x1000, 0x100), ResourceId(1), true));
        assert_eq!(
            registry.birth(1, range(0x8800, 0x100), ResourceId(1), true),
            Born::Ring
        );
        assert_eq!(registry.counters().nested, 0);
        assert_eq!(registry.counters().ring_skipped, 1);
        assert!(registry.is_live(&live));
    }

    #[test]
    fn ring_far_edge_registers_and_the_whole_ring_is_refused() {
        let ring = range(0x8000, 0x1000);
        let registry = Registry::new(FakeMap::default(), Some(ring));
        // Starts exactly at the ring's end: no overlap, so it registers.
        let after = born(registry.birth(1, range(0x9000, 0x100), ResourceId(1), true));
        assert_eq!(registry.lookup(GameAddress(0x9000)), Some(after));
        // Exactly the ring is refused.
        assert_eq!(registry.birth(2, ring, ResourceId(2), true), Born::Ring);
        assert_eq!(registry.counters().ring_skipped, 1);
    }

    #[test]
    fn the_same_object_after_release_is_a_new_birth() {
        let registry = Registry::new(FakeMap::default(), None);
        let first = born(registry.birth(1, range(0x1000, 0x100), ResourceId(1), true));
        assert_eq!(registry.release(first.clone()), Released::Owner);
        let second = born(registry.birth(1, range(0x1000, 0x100), ResourceId(2), true));
        assert_ne!(second, first);
        assert!(second.generation() > first.generation());
        assert_eq!(registry.counters().births, 2);
    }

    #[test]
    fn a_nested_birth_with_another_range_is_counted_apart() {
        let registry = Registry::new(FakeMap::default(), None);
        let first = born(registry.birth(7, range(0x1000, 0x100), ResourceId(1), true));
        assert_eq!(
            registry.birth(7, range(0x9000, 0x100), ResourceId(2), false),
            Born::Existing(first.clone())
        );
        let counters = registry.counters();
        assert_eq!((counters.nested, counters.nested_mismatch), (0, 1));
        assert_eq!(registry.lookup(GameAddress(0x9000)), None);
    }

    #[test]
    fn a_nested_birth_with_another_form_is_counted_apart() {
        let registry = Registry::new(FakeMap::default(), None);
        let first = born(registry.birth(7, range(0x1000, 0x100), ResourceId(1), true));
        assert_eq!(
            registry.birth(7, range(0x1000, 0x100), ResourceId(2), false),
            Born::Existing(first.clone())
        );
        let counters = registry.counters();
        assert_eq!((counters.nested, counters.nested_mismatch), (0, 1));
        assert_eq!(first.resource(), ResourceId(1));
        assert!(first.owning());
    }

    #[test]
    fn releasing_the_owner_leaves_the_alias_live() {
        let registry = Registry::new(FakeMap::default(), None);
        let owner = born(registry.birth(1, range(0x1000, 0x1000), ResourceId(1), true));
        let alias = born(registry.birth(2, range(0x1400, 0x100), ResourceId(2), false));
        assert_eq!(registry.release(owner), Released::Owner);
        assert!(registry.is_live(&alias));
        assert_eq!(registry.lookup(GameAddress(0x1400)), Some(alias.clone()));
        assert_eq!(registry.release(alias), Released::Alias);
        assert_eq!(registry.lookup(GameAddress(0x1400)), None);
    }

    #[test]
    fn a_release_and_a_replacement_birth_do_not_hide_each_other() {
        for _ in 0..100 {
            let registry = Arc::new(Registry::new(FakeMap::default(), None));
            let old = born(registry.birth(1, range(0x1000, 0x100), ResourceId(1), true));
            let barrier = Arc::new(std::sync::Barrier::new(2));
            let releasing = {
                let registry = registry.clone();
                let barrier = barrier.clone();
                let old = old.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    registry.release(old)
                })
            };
            let birthing = {
                let registry = registry.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    registry.birth(2, range(0x1000, 0x100), ResourceId(2), true)
                })
            };
            releasing.join().unwrap();
            let new = match birthing.join().unwrap() {
                Born::New(handle) => handle,
                other => panic!("replacement was not a new birth: {other:?}"),
            };
            assert_eq!(registry.lookup(GameAddress(0x1000)), Some(new));
        }
    }

    #[test]
    fn a_second_alias_release_counts_once() {
        let registry = Registry::new(FakeMap::default(), None);
        let owner = born(registry.birth(1, range(0x1000, 0x1000), ResourceId(1), true));
        let alias = born(registry.birth(2, range(0x1400, 0x100), ResourceId(2), false));
        assert_eq!(registry.release(alias.clone()), Released::Alias);
        assert_eq!(registry.release(alias), Released::AlreadyRetired);
        let counters = registry.counters();
        assert_eq!(counters.aliases_released, 1);
        assert_eq!(counters.double_releases, 1);
        assert!(registry.is_live(&owner));
    }

    struct RefusingMap;

    impl AddressIndex for RefusingMap {
        fn insert(&mut self, _: GameRange, _: ResourceHandle) -> bool {
            false
        }

        fn remove(&mut self, _: ResourceHandle) {}

        fn lookup(&self, _: GameAddress) -> Option<ResourceHandle> {
            None
        }
    }

    #[test]
    fn a_map_refusal_publishes_no_handle() {
        let registry = Registry::new(RefusingMap, None);
        assert_eq!(
            registry.birth(1, range(0x1000, 0x100), ResourceId(1), true),
            Born::Refused
        );
        assert_eq!(registry.counters().map_refused, 1);
        assert_eq!(registry.counters().births, 0);
        assert_eq!(registry.lookup(GameAddress(0x1000)), None);
    }
}
