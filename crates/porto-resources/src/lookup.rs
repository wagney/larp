//! Address lookups that five threads can make at once (piece P42, part of N4; porto#540).
//!
//! Every draw looks up several game addresses, from five threads, and each lookup of the
//! address map (P05) takes the same lock. Here the map lives behind [`Lookups`], which
//! publishes a read-only [`MapCopy`] of it when it has changed. A command list takes the
//! current copy once ([`Lookups::copy`]) and makes every lookup of its draws on it with
//! [`Lookups::lookup`], without a lock (porto `docs/specs/native-resources.md` section 4.5,
//! `docs/specs/command-recorder.md` section 4.8).
//!
//! - **What the copy holds.** Every edge of a filed range cuts the memory into stretches. A
//!   stretch has one answer, because the same resources cover all of it. The copy is made by
//!   asking the map itself, [`AddressMap::lookup`], once per stretch. So it answers as the
//!   map did when it was published, the offset included, and an address in the second
//!   window is folded with the same [`Window`] first.
//! - **Births inside covered memory.** P05 files a birth into a live group only when it
//!   lies inside one of the group's resources, and appends it, so the map's answer where
//!   memory was covered does not change (`address_map.rs`, `file` and `release`, which
//!   keep filing order). A tier 2 birth replaces the group, whose flags are set. So, while
//!   the second window stays where it is, a lookup on an old copy answers as the map does
//!   now, which a test checks.
//! - **When the second window moves.** P05 lets the second window's base move while
//!   resources are filed (`AddressMap::set_window`), and an old copy would still fold with
//!   the old one. Every copy published before the move is marked, and a lookup on it asks
//!   the map, counted ([`Counters::window_moved`]).
//! - **Births after the copy.** An address the copy does not hold asks the map again, under
//!   its lock, and is counted ([`Counters::asked_again`], and [`Counters::found_late`] when
//!   the map has an owner for it by then). An address that nothing owns asks too: the copy
//!   cannot tell it from a later birth. Draws look up memory that something owns, so this
//!   is the rare case.
//! - **Releases after the copy.** Each filed resource has a flag, set when it is released or
//!   a new generation replaces it. The copy reads it on every hit. A hit on a resource
//!   released since asks the map again and is counted ([`Counters::released_since`]), so
//!   the copy never answers with a resource released before the lookup.
//! - **A release after the lookup.** The answer was right when it was given, and the list
//!   that asked is in the release's horizon in the destruction queue (porto#476): the
//!   resource is not freed before that list is submitted and its fence has completed.
//! - **When a copy is published.** A birth or a release only marks the map changed. The
//!   next list to take a copy publishes a new one, so the game's many births between two
//!   lists cost one publication, not one each. Correctness never waits for it: the
//!   released flags are set at the release itself, and a birth the copy lacks asks the map.
//! - **Cost.** Publishing rebuilds the copy under the map's lock: one map lookup per
//!   stretch, plus a sort of the edges. A lookup in the copy is a binary search and one
//!   atomic load. The ignored test measures both. While a copy is rebuilt, every birth,
//!   every release and every lookup that asks the map again waits on that lock: about
//!   0.46 to 0.50 ms with 4,096 resources filed, on the machine in the PR, and longer with
//!   more. A release costs O(1) beside the map's own work; a tier 2 birth costs a pass over
//!   every filed resource.
//!
//! The copy uses only the map's public answers, so P05's map is unchanged. It also keeps
//! the canonical range of each resource it files, because the map does not show them.
//! [`Lookups::others`] and [`Lookups::lookup_in_map`] pass the map's own answers on, for
//! the code that joins the map to the registry.
//!
//! Does not prove: the cost inside the engine's draws, the number of addresses a real draw
//! looks up, or how often the game's births and releases make the map publish. Nor does it
//! agree with the engine's join (P21, `porto-engine/src/resources.rs`) everywhere: where an
//! owning resource was born inside a leftover alias, the join answers with the owner, found
//! through the map's `others`, and the copy answers with the alias, the map's first
//! resource. The piece that wires `Lookups` into the join must solve this (porto#540).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};

use porto_types::{GameAddress, GameRange, ResourceId};

use crate::address_map::{
    AddressMap, Found, Handle, Insert, PartnerRule, Shape, Stale, Window, WindowMoved,
};

/// One stretch of canonical memory that the same resources cover, and the map's answer for
/// it.
#[derive(Clone, Debug)]
struct Stretch {
    start: u64,
    end: u64,
    handle: Handle,
    /// Where the answering resource's range starts.
    base: u64,
    /// Set when that resource is released or replaced.
    released: Arc<AtomicBool>,
}

/// A read-only copy of the map, as it was when it was published.
#[derive(Debug, Default)]
pub struct MapCopy {
    version: u64,
    window: Option<Window>,
    /// Set when the second window moves after this copy was published.
    moved: Arc<AtomicBool>,
    /// Sorted by start; they never overlap.
    stretches: Vec<Stretch>,
}

/// What the copy says about one address.
enum InCopy {
    Hit(Found),
    /// It held a resource that was released or replaced since.
    Released,
    /// It held nothing there.
    Missing,
    /// It folds with a second window that has moved since.
    Moved,
}

impl MapCopy {
    /// Which publication this is: 1 for the first, one more each time the map changes.
    pub fn version(&self) -> u64 {
        self.version
    }

    fn stretch(&self, address: GameAddress) -> Option<(&Stretch, u64)> {
        let at = self.window.map_or(address, |w| w.fold(address)).0;
        let i = self.stretches.partition_point(|s| s.start <= at);
        let s = &self.stretches[i.checked_sub(1)?];
        (at < s.end).then_some((s, at))
    }

    /// The map's answer for `address` when this copy was published, whether or not that
    /// resource has been released since. A list looks up through [`Lookups::lookup`].
    pub fn as_published(&self, address: GameAddress) -> Option<Found> {
        self.stretch(address).map(|(s, at)| Found {
            handle: s.handle,
            offset: at - s.base,
        })
    }

    fn find(&self, address: GameAddress) -> InCopy {
        if self.moved.load(Ordering::Acquire) {
            return InCopy::Moved;
        }
        match self.stretch(address) {
            None => InCopy::Missing,
            Some((s, _)) if s.released.load(Ordering::Acquire) => InCopy::Released,
            Some((s, at)) => InCopy::Hit(Found {
                handle: s.handle,
                offset: at - s.base,
            }),
        }
    }
}

/// The counts of what the copies could not answer, and of publications, since the
/// [`Lookups`] was made: cumulative, not per frame. A rate needs two reads apart.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    /// Copies published.
    pub published: u64,
    /// Lookups that asked the map again: the copy held nothing at the address, or held a
    /// resource released since.
    pub asked_again: u64,
    /// Of `asked_again`: the copy's resource had been released or replaced.
    pub released_since: u64,
    /// Of `asked_again`: the map had an owner for the address. When the copy held nothing,
    /// that resource was born after the copy was taken.
    pub found_late: u64,
    /// Of `asked_again`: the second window moved after the copy was published.
    pub window_moved: u64,
}

/// One resource filed through [`Lookups`]: its canonical range and its released flag.
#[derive(Debug)]
struct Filed {
    start: u64,
    end: u64,
    released: Arc<AtomicBool>,
}

#[derive(Debug)]
struct Inner {
    map: AddressMap,
    window: Option<Window>,
    /// Shared by every copy published with the current window; set when it moves.
    moved: Arc<AtomicBool>,
    /// Every live resource the map holds.
    filed: HashMap<Handle, Filed>,
    version: u64,
}

impl Inner {
    /// Forgets every resource the map no longer holds, and sets its flag.
    fn forget_released(&mut self) {
        let map = &self.map;
        self.filed.retain(|&handle, filed| {
            let live = map.is_live(handle);
            if !live {
                filed.released.store(true, Ordering::Release);
            }
            live
        });
    }

    /// A copy of the map as it is now.
    fn copy(&mut self) -> MapCopy {
        self.version += 1;
        let mut edges: Vec<u64> = self.filed.values().flat_map(|f| [f.start, f.end]).collect();
        edges.sort_unstable();
        edges.dedup();
        let mut stretches: Vec<Stretch> = Vec::new();
        for pair in edges.windows(2) {
            let (start, end) = (pair[0], pair[1]);
            let Some(found) = self.map.lookup(GameAddress(start)) else {
                continue;
            };
            // A resource filed without this wrapper is left out: its lookups ask the map.
            let Some(filed) = self.filed.get(&found.handle) else {
                continue;
            };
            let base = start - found.offset;
            if let Some(last) = stretches.last_mut()
                && last.end == start
                && last.handle == found.handle
                && last.base == base
            {
                last.end = end;
                continue;
            }
            stretches.push(Stretch {
                start,
                end,
                handle: found.handle,
                base,
                released: Arc::clone(&filed.released),
            });
        }
        MapCopy {
            version: self.version,
            window: self.window,
            moved: Arc::clone(&self.moved),
            stretches,
        }
    }
}

/// The address map, and the copy of it that lists look up in.
#[derive(Debug)]
pub struct Lookups {
    inner: Mutex<Inner>,
    current: RwLock<Arc<MapCopy>>,
    /// The map changed since the current copy was published.
    changed: AtomicBool,
    published: AtomicU64,
    asked_again: AtomicU64,
    released_since: AtomicU64,
    found_late: AtomicU64,
    window_moved: AtomicU64,
}

impl Lookups {
    /// An empty map with these tier 3 pairs, and its first copy.
    pub fn new(rules: Vec<PartnerRule>) -> Self {
        let lookups = Self {
            inner: Mutex::new(Inner {
                map: AddressMap::new(rules),
                window: None,
                moved: Arc::default(),
                filed: HashMap::new(),
                version: 0,
            }),
            current: RwLock::new(Arc::default()),
            changed: AtomicBool::new(false),
            published: AtomicU64::new(0),
            asked_again: AtomicU64::new(0),
            released_since: AtomicU64::new(0),
            found_late: AtomicU64::new(0),
            window_moved: AtomicU64::new(0),
        };
        lookups.publish(&mut lookups.lock());
        lookups
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn publish(&self, inner: &mut Inner) {
        let copy = Arc::new(inner.copy());
        *self.current.write().unwrap_or_else(|e| e.into_inner()) = copy;
        self.published.fetch_add(1, Ordering::Relaxed);
    }

    /// [`AddressMap::set_window`]. The window is taken at once, and every copy published
    /// before it is marked: it would fold addresses differently, so its lookups ask the map.
    pub fn set_window(&self, window: Window) -> Result<(), WindowMoved> {
        let mut inner = self.lock();
        inner.map.set_window(window)?;
        if inner.window != Some(window) {
            inner.moved.store(true, Ordering::Release);
            inner.moved = Arc::default();
        }
        inner.window = Some(window);
        self.publish(&mut inner);
        Ok(())
    }

    /// [`AddressMap::insert`]. When the map files the resource, it is marked changed.
    pub fn insert(&self, range: GameRange, owner: ResourceId, shape: Shape) -> Insert {
        let mut inner = self.lock();
        let answer = inner.map.insert(range, owner, shape);
        let handle = match answer {
            Insert::New { handle, .. }
            | Insert::Shared { handle, .. }
            | Insert::Replaced { handle, .. }
            | Insert::Partner { handle, .. } => handle,
            Insert::Refused { .. } | Insert::AcrossWindow => return answer,
        };
        // Filed, so the range lies in one window: its start folds, and its size stays.
        let start = inner
            .window
            .map_or(range.start(), |w| w.fold(range.start()))
            .0;
        let end = start + (range.end().0 - range.start().0);
        inner.filed.insert(
            handle,
            Filed {
                start,
                end,
                released: Arc::default(),
            },
        );
        // Tier 2 retires a whole group at once. It is rare, so a pass over every filed
        // resource finds them.
        if matches!(answer, Insert::Replaced { .. }) {
            inner.forget_released();
        }
        self.changed.store(true, Ordering::Release);
        answer
    }

    /// [`AddressMap::release`]. The resource's flag is set at once, so no copy answers with
    /// it from now on; the map is marked changed.
    pub fn release(&self, handle: Handle) -> Result<(), Stale> {
        let mut inner = self.lock();
        inner.map.release(handle)?;
        // A release leaves every other resource of its group live (P05), so only this
        // one is forgotten: O(1), not a pass over every filed resource.
        if let Some(filed) = inner.filed.remove(&handle) {
            filed.released.store(true, Ordering::Release);
        }
        self.changed.store(true, Ordering::Release);
        Ok(())
    }

    /// The current copy, published first if the map changed since the last one. A list
    /// takes it once, when it starts recording.
    pub fn copy(&self) -> Arc<MapCopy> {
        if self.changed.swap(false, Ordering::AcqRel) {
            // The flag is cleared before the map's lock is taken, not after the copy is
            // built: a birth or release that lands in between sets it again, so the next
            // list publishes once more and nothing is lost. Clearing it after the build (a
            // load, then a store) would drop such a change until the one after it.
            self.publish(&mut self.lock());
        }
        Arc::clone(&self.current.read().unwrap_or_else(|e| e.into_inner()))
    }

    /// The owner of the memory at `address`, from `copy`, without a lock when the copy has
    /// it. Otherwise, from the map under its lock, counted.
    pub fn lookup(&self, copy: &MapCopy, address: GameAddress) -> Option<Found> {
        let reason = match copy.find(address) {
            InCopy::Hit(found) => return Some(found),
            InCopy::Released => Some(&self.released_since),
            InCopy::Moved => Some(&self.window_moved),
            InCopy::Missing => None,
        };
        self.asked_again.fetch_add(1, Ordering::Relaxed);
        if let Some(count) = reason {
            count.fetch_add(1, Ordering::Relaxed);
        }
        let found = self.lock().map.lookup(address);
        if found.is_some() {
            self.found_late.fetch_add(1, Ordering::Relaxed);
        }
        found
    }

    /// [`AddressMap::lookup`]: the map's own answer, under its lock, not counted.
    pub fn lookup_in_map(&self, address: GameAddress) -> Option<Found> {
        self.lock().map.lookup(address)
    }

    /// [`AddressMap::others`]: the other live resources of `handle`'s group, under the
    /// map's lock.
    pub fn others(&self, handle: Handle) -> Vec<Handle> {
        self.lock().map.others(handle)
    }

    /// Whether `handle` still names a live resource, from the map.
    pub fn is_live(&self, handle: Handle) -> bool {
        self.lock().map.is_live(handle)
    }

    /// A snapshot of the counters.
    pub fn counters(&self) -> Counters {
        Counters {
            published: self.published.load(Ordering::Relaxed),
            asked_again: self.asked_again.load(Ordering::Relaxed),
            released_since: self.released_since.load(Ordering::Relaxed),
            found_late: self.found_late.load(Ordering::Relaxed),
            window_moved: self.window_moved.load(Ordering::Relaxed),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::time::Instant;

    use porto_types::{FenceValue, ListId, QueueId};

    use super::*;
    use crate::address_map::Kind;
    use crate::destruction::DestructionQueue;

    /// A small generator, so the runs repeat without a dependency.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    const BASE: u64 = 4 << 30;
    const SIZE: u64 = 16 << 30;
    const SECOND: u64 = 20 << 30;
    const PAGE: u64 = 64 << 10;

    fn window() -> Window {
        Window::new(BASE, SIZE, SECOND).unwrap()
    }

    fn texture(format: u32) -> Shape {
        Shape {
            kind: Kind::Texture,
            format,
            family: format,
            dimension: 2,
            width: 256,
            height: 256,
            depth: 1,
            levels: 1,
            samples: 1,
        }
    }

    fn range(start: u64, size: u64) -> GameRange {
        GameRange::new(GameAddress(start), size).unwrap()
    }

    /// The same memory seen through the second window.
    fn second(address: u64) -> u64 {
        address - BASE + SECOND
    }

    /// One random step on a small stretch of memory, so ranges meet and overlap often.
    fn step(lookups: &Lookups, rng: &mut Rng, live: &mut Vec<Handle>, next_id: &mut u64) {
        if !live.is_empty() && rng.below(3) == 0 {
            let handle = live.swap_remove(rng.below(live.len() as u64) as usize);
            // A replaced resource is already gone from the map.
            let _ = lookups.release(handle);
            return;
        }
        let start = BASE + rng.below(64) * PAGE;
        let size = (1 + rng.below(4)) * PAGE;
        let shape = match rng.below(4) {
            0 => texture(42),
            1 => texture(67),
            2 => texture(9),
            _ => Shape::buffer(),
        };
        // Some births are given in the second window's terms.
        let start = if rng.below(4) == 0 {
            second(start)
        } else {
            start
        };
        *next_id += 1;
        match lookups.insert(range(start, size), ResourceId(*next_id), shape) {
            Insert::New { handle, .. }
            | Insert::Shared { handle, .. }
            | Insert::Replaced { handle, .. }
            | Insert::Partner { handle, .. } => live.push(handle),
            Insert::Refused { .. } | Insert::AcrossWindow => {}
        }
        live.retain(|&h| lookups.is_live(h));
    }

    /// Addresses over the stretch the steps use, both windows, and some past its end.
    fn probes(rng: &mut Rng) -> Vec<GameAddress> {
        (0..64)
            .map(|_| {
                let at = BASE + rng.below(72 * PAGE);
                GameAddress(if rng.below(3) == 0 { second(at) } else { at })
            })
            .collect()
    }

    fn rules() -> Vec<PartnerRule> {
        vec![PartnerRule::Formats(42, 67), PartnerRule::BufferOverTexture]
    }

    #[test]
    fn a_copy_answers_as_the_map_did_when_it_was_published_through_both_windows() {
        let lookups = Lookups::new(rules());
        lookups.set_window(window()).unwrap();
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
        let (mut live, mut next_id) = (Vec::new(), 0);
        // Each kept copy, and what the map answered at its publication.
        let mut kept: Vec<(Arc<MapCopy>, Vec<(GameAddress, Option<Found>)>)> = Vec::new();
        for i in 0..3_000 {
            step(&lookups, &mut rng, &mut live, &mut next_id);
            if i % 10 == 0 {
                let copy = lookups.copy();
                let answers = probes(&mut rng)
                    .into_iter()
                    .map(|a| (a, lookups.lock().map.lookup(a)))
                    .collect();
                kept.push((copy, answers));
            }
        }
        // Whatever happened since, a lookup on any old copy answers as the map does now:
        // births inside covered memory do not change the map's answer there (review of
        // victory-native#284).
        let mut rng_now = Rng(0x0bad_cafe_1234_5678);
        for (copy, _) in &kept {
            for address in probes(&mut rng_now) {
                let now = lookups.lock().map.lookup(address);
                assert_eq!(lookups.lookup(copy, address), now, "{address:?}");
            }
        }
        let mut versions = HashSet::new();
        let mut held = 0;
        for (copy, answers) in &kept {
            versions.insert(copy.version());
            for &(address, answer) in answers {
                assert_eq!(copy.as_published(address), answer, "{address:?}");
                held += usize::from(answer.is_some());
            }
        }
        // The run filed and found things, and every kept copy was another publication.
        assert!(held > 1_000, "{held}");
        assert_eq!(versions.len(), kept.len());
        // One publication for the window, then one per copy taken after a change.
        assert!(lookups.counters().published <= kept.len() as u64 + 2);
    }

    #[test]
    fn an_address_born_after_the_copy_asks_the_map_again_and_is_counted() {
        let lookups = Lookups::new(rules());
        lookups.set_window(window()).unwrap();
        let Insert::New { handle: old, .. } =
            lookups.insert(range(BASE, PAGE), ResourceId(1), Shape::buffer())
        else {
            panic!("a new resource");
        };
        let copy = lookups.copy();

        // Born after the copy: the copy has nothing there, the map has it.
        let Insert::New { handle: late, .. } =
            lookups.insert(range(BASE + 4 * PAGE, PAGE), ResourceId(2), Shape::buffer())
        else {
            panic!("a new resource");
        };
        let found = lookups.lookup(&copy, GameAddress(second(BASE + 4 * PAGE + 8)));
        assert_eq!(found.map(|f| (f.handle, f.offset)), Some((late, 8)));

        // Released and born again over the same memory: never the old resource.
        lookups.release(old).unwrap();
        let Insert::New { handle: new, .. } =
            lookups.insert(range(BASE, PAGE), ResourceId(3), texture(9))
        else {
            panic!("a new resource");
        };
        assert_eq!(
            lookups.lookup(&copy, GameAddress(BASE)).map(|f| f.handle),
            Some(new)
        );

        // Nothing there, then or now.
        assert_eq!(lookups.lookup(&copy, GameAddress(BASE + 9 * PAGE)), None);

        assert_eq!(
            lookups.counters(),
            Counters {
                // The first copy, the window, and the copy taken after the first birth.
                published: 3,
                asked_again: 3,
                released_since: 1,
                found_late: 2,
                window_moved: 0,
            }
        );
        // A fresh copy answers both without asking.
        let fresh = lookups.copy();
        assert_eq!(
            lookups.lookup(&fresh, GameAddress(BASE)).map(|f| f.handle),
            Some(new)
        );
        assert_eq!(lookups.counters().asked_again, 3);
    }

    #[test]
    fn with_the_destruction_queue_no_answer_names_a_freed_resource() {
        let lookups = Lookups::new(rules());
        lookups.set_window(window()).unwrap();
        let mut queue: DestructionQueue<Handle> = DestructionQueue::default();
        let gpu = QueueId(0);
        let mut rng = Rng(0x2545_f491_4f6c_dd1d);
        let (mut live, mut next_id) = (Vec::new(), 0);
        let mut freed: HashSet<Handle> = HashSet::new();
        let (mut fence, mut done, mut list_id) = (0u64, 0u64, 0u64);
        // Each open list, its copy, and the handles its lookups were answered with.
        let mut open: Vec<(ListId, Arc<MapCopy>, Vec<Handle>)> = Vec::new();
        // Each submitted list's fence, and the handles it was answered with.
        let mut submitted: Vec<(u64, Vec<Handle>)> = Vec::new();
        let (mut answers, mut checked) = (0, 0);
        for _ in 0..20_000 {
            match rng.below(10) {
                // A list starts recording and takes the current copy.
                0 => {
                    list_id += 1;
                    queue.open_list(ListId(list_id)).unwrap();
                    open.push((ListId(list_id), lookups.copy(), Vec::new()));
                }
                // A list is submitted with a new fence.
                1 if !open.is_empty() => {
                    let (list, _, held) = open.swap_remove(rng.below(open.len() as u64) as usize);
                    fence += 1;
                    queue.submit(&[list], gpu, FenceValue(fence)).unwrap();
                    submitted.push((fence, held));
                }
                // The card finishes some of the work, and what is ready is freed. Nothing
                // freed was answered to a list that is still open, or submitted with a
                // fence the card has not reached.
                2 if done < fence => {
                    done += 1 + rng.below(fence - done);
                    queue.complete(gpu, FenceValue(done)).unwrap();
                    submitted.retain(|(f, _)| *f > done);
                    for handle in queue.drain_ready() {
                        let in_open = open.iter().any(|(_, _, held)| held.contains(&handle));
                        let in_flight = submitted.iter().any(|(_, held)| held.contains(&handle));
                        assert!(
                            !in_open && !in_flight,
                            "{handle:?} freed while a list holds it"
                        );
                        checked += 1;
                        freed.insert(handle);
                    }
                }
                // A birth or a release; a released resource goes to the queue.
                3..=5 => {
                    let before: HashSet<Handle> = live.iter().copied().collect();
                    step(&lookups, &mut rng, &mut live, &mut next_id);
                    let now: HashSet<Handle> = live.iter().copied().collect();
                    for gone in before.difference(&now) {
                        queue.retire(*gone, []);
                    }
                }
                // A draw of an open list looks up addresses on its copy.
                _ if !open.is_empty() => {
                    let i = rng.below(open.len() as u64) as usize;
                    let (_, copy, held) = &mut open[i];
                    for address in probes(&mut rng).into_iter().take(8) {
                        if let Some(found) = lookups.lookup(copy, address) {
                            assert!(lookups.is_live(found.handle), "{found:?} was released");
                            held.push(found.handle);
                            answers += 1;
                        }
                    }
                }
                _ => {}
            }
        }
        assert!(answers > 10_000 && checked > 100, "{answers} {checked}");
        assert!(lookups.counters().released_since > 0);
    }

    #[test]
    fn five_threads_look_up_on_one_copy_while_the_map_changes() {
        let lookups = Lookups::new(rules());
        lookups.set_window(window()).unwrap();
        let mut ranges: HashMap<Handle, (u64, u64)> = HashMap::new();
        for i in 0..64 {
            let start = BASE + i * 2 * PAGE;
            if let Insert::New { handle, .. } =
                lookups.insert(range(start, PAGE), ResourceId(i), Shape::buffer())
            {
                ranges.insert(handle, (start, start + PAGE));
            }
        }
        let copy = lookups.copy();
        let ranges = &ranges;
        std::thread::scope(|scope| {
            for t in 0..5u64 {
                let (lookups, copy) = (&lookups, &copy);
                scope.spawn(move || {
                    let mut rng = Rng(0x1234_5678 + t);
                    for _ in 0..20_000 {
                        let at = BASE + rng.below(128 * PAGE);
                        let address = if rng.below(2) == 0 { second(at) } else { at };
                        if let Some(found) = lookups.lookup(copy, GameAddress(address)) {
                            // Only the resources filed before the copy cover these.
                            let (start, end) = ranges[&found.handle];
                            assert!(start <= at && at < end && at - start == found.offset);
                        }
                    }
                });
            }
            // Meanwhile, releases on the main thread.
            for (&handle, _) in ranges.iter().take(32) {
                lookups.release(handle).unwrap();
            }
        });
    }

    #[test]
    fn after_the_second_window_moves_an_old_copy_asks_the_map() {
        let lookups = Lookups::new(rules());
        lookups.set_window(window()).unwrap();
        let Insert::New { handle, .. } =
            lookups.insert(range(BASE, PAGE), ResourceId(1), Shape::buffer())
        else {
            panic!("a new resource");
        };
        let old = lookups.copy();
        let (old_second, new_second) = (GameAddress(second(BASE) + 8), GameAddress(24 << 30));
        assert_eq!(old.as_published(old_second).map(|f| f.handle), Some(handle));

        // P05 moves only the second window, to where nothing filed lies (its own test at
        // `address_map.rs` moves it from 20 to 24 GiB).
        lookups
            .set_window(Window::new(BASE, SIZE, 24 << 30).unwrap())
            .unwrap();
        // The map no longer folds the old second window; the old copy does not either.
        assert_eq!(lookups.lookup_in_map(old_second), None);
        assert_eq!(lookups.lookup(&old, old_second), None);
        // The new second window reaches the resource, through the map.
        let found = lookups.lookup(&old, new_second).unwrap();
        assert_eq!((found.handle, found.offset), (handle, 0));
        assert_eq!(lookups.counters().window_moved, 2);

        // A copy taken after the move folds with the new window and asks nothing.
        let fresh = lookups.copy();
        assert_eq!(
            lookups.lookup(&fresh, new_second).map(|f| f.handle),
            Some(handle)
        );
        assert_eq!(lookups.lookup(&fresh, old_second), None);
        assert_eq!(lookups.counters().window_moved, 2);
        // Setting the same window again marks nothing.
        lookups
            .set_window(Window::new(BASE, SIZE, 24 << 30).unwrap())
            .unwrap();
        assert_eq!(
            lookups.lookup(&fresh, new_second).map(|f| f.handle),
            Some(handle)
        );
        assert_eq!(lookups.counters().window_moved, 2);
    }

    #[test]
    fn a_copy_with_nothing_filed_answers_nothing() {
        let lookups = Lookups::new(Vec::new());
        let copy = lookups.copy();
        assert_eq!(copy.version(), 1);
        assert_eq!(copy.as_published(GameAddress(BASE)), None);
        assert_eq!(lookups.lookup(&copy, GameAddress(BASE)), None);
        assert_eq!(lookups.counters().asked_again, 1);
    }

    /// The median of `v`, sorted in place.
    fn median(v: &mut [f64]) -> f64 {
        v.sort_by(f64::total_cmp);
        let n = v.len();
        if n % 2 == 1 {
            v[n / 2]
        } else {
            (v[n / 2 - 1] + v[n / 2]) / 2.0
        }
    }

    /// (slowest - fastest) / median.
    fn spread(mut v: Vec<f64>) -> f64 {
        let m = median(&mut v);
        (v[v.len() - 1] - v[0]) / m
    }

    /// ns per lookup on `threads` threads, each making `per_thread` lookups with `look`.
    fn time_lookups(
        threads: usize,
        per_thread: usize,
        addresses: &[GameAddress],
        look: &(dyn Fn(GameAddress) -> Option<Found> + Sync),
    ) -> f64 {
        let ns: Vec<f64> = std::thread::scope(|scope| {
            let workers: Vec<_> = (0..threads)
                .map(|t| {
                    scope.spawn(move || {
                        let mut found = 0usize;
                        let started = Instant::now();
                        for i in 0..per_thread {
                            let address = addresses[(i * 7 + t * 131) % addresses.len()];
                            found += usize::from(look(address).is_some());
                        }
                        let took = started.elapsed().as_secs_f64() * 1e9 / per_thread as f64;
                        assert!(found > 0);
                        took
                    })
                })
                .collect();
            workers.into_iter().map(|w| w.join().unwrap()).collect()
        });
        ns.iter().sum::<f64>() / ns.len() as f64
    }

    #[test]
    #[ignore = "a measurement: run it with --release -- --ignored --nocapture"]
    fn lookup_cost_on_one_and_five_threads_against_one_lock() {
        const RESOURCES: u64 = 4_096;
        const REPEATS: usize = 7;
        const PER_THREAD: usize = 10_000_000;
        // Each repeat is the median of this many batches of PER_THREAD / BATCHES lookups,
        // so one batch slowed by the rest of the machine does not move the repeat.
        const BATCHES: usize = 5;
        let lookups = Lookups::new(Vec::new());
        lookups.set_window(window()).unwrap();
        let mut shared = AddressMap::new(Vec::new());
        shared.set_window(window()).unwrap();
        for i in 0..RESOURCES {
            let r = range(BASE + i * 2 * PAGE, PAGE);
            lookups.insert(r, ResourceId(i), Shape::buffer());
            shared.insert(r, ResourceId(i), Shape::buffer());
        }
        let shared = Mutex::new(shared);
        let mut rng = Rng(0xdead_beef_cafe_f00d);
        let addresses: Vec<GameAddress> = (0..65_536)
            .map(|_| {
                // Inside a resource: a draw looks up memory that something owns.
                let at = BASE + rng.below(RESOURCES) * 2 * PAGE + rng.below(PAGE);
                GameAddress(if rng.below(4) == 0 { second(at) } else { at })
            })
            .collect();
        let copy = lookups.copy();
        println!(
            "{RESOURCES} buffers filed; {PER_THREAD} lookups a thread a repeat, in {BATCHES} batches \
             (the repeat is their median); {REPEATS} repeats"
        );
        println!(
            "{:<18} {:>3} {:>9} {:>8}  counts",
            "", "thr", "ns md", "spread"
        );
        let row =
            |name: &str, threads: usize, look: &(dyn Fn(GameAddress) -> Option<Found> + Sync)| {
                // Two untimed repeats first: with a short one, the first timed repeat ran
                // faster than the rest (27 against about 34 ns), as the clock settled.
                let batch = PER_THREAD / BATCHES;
                let repeat = || {
                    let mut batches: Vec<f64> = (0..BATCHES)
                        .map(|_| time_lookups(threads, batch, &addresses, look))
                        .collect();
                    median(&mut batches)
                };
                for _ in 0..2 {
                    repeat();
                }
                let runs: Vec<f64> = (0..REPEATS).map(|_| repeat()).collect();
                let s = spread(runs.clone());
                let m = median(&mut runs.clone());
                let counts = if s <= 0.10 { "yes" } else { "no" };
                println!(
                    "{name:<18} {threads:>3} {m:>9.1} {:>7.1}%  {counts}",
                    s * 100.0
                );
                println!("    repeats, ns: {runs:.1?}");
                runs
            };
        for threads in [1, 5] {
            let copied = row("copy", threads, &|a| lookups.lookup(&copy, a));
            let locked = row("one shared lock", threads, &|a| {
                shared.lock().unwrap_or_else(|e| e.into_inner()).lookup(a)
            });
            // The verdict repeat by repeat, for a row whose spread is over 10 %.
            let faster = copied.iter().zip(&locked).filter(|(c, l)| c < l).count();
            println!(
                "    {threads} thread(s): the copy is faster in {faster} of {REPEATS} repeats"
            );
        }
        // Publishing: the whole copy rebuilt, as after each birth or release.
        let _ = lookups.lock().copy();
        let runs: Vec<f64> = (0..REPEATS)
            .map(|_| {
                let mut inner = lookups.lock();
                let started = Instant::now();
                for _ in 0..20 {
                    std::hint::black_box(inner.copy());
                }
                started.elapsed().as_secs_f64() * 1e6 / 20.0
            })
            .collect();
        let s = spread(runs.clone());
        let m = median(&mut runs.clone());
        let counts = if s <= 0.10 { "yes" } else { "no" };
        println!(
            "{:<18} {:>3} {:>9.1} {:>7.1}%  {counts}   (µs per publication, {RESOURCES} resources)",
            "publish",
            1,
            m,
            s * 100.0
        );
        assert_eq!(lookups.counters().asked_again, 0);
    }
}
