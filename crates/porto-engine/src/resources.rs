//! One path for births, releases and destruction (P21, N4; porto#503).
//!
//! This join accepts canonical addresses. A birth supplies the shape missing
//! from the registry's index interface. The map decides non-destructive
//! overlaps. Destructive replacements fall back before either filing changes.
//! A larger owner over a leftover, smaller alias can still be refused by the
//! map. The join uses generation-bearing handles for releases and does not
//! expose a raw object-ID death hook or the canonical lookup offset.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use porto_resources::address_map::{AddressMap, Handle, Insert, PartnerRule, Shape};
use porto_resources::destruction::{DestructionQueue, EventError, PinId};
use porto_resources::registry::{
    AddressIndex, Born, Counters, ObjectId, Registry, Released, ResourceHandle,
};
use porto_types::{FenceValue, GameAddress, GameRange, Generation, ListId, QueueId, ResourceId};

struct Filing {
    registry: ResourceHandle,
    range: GameRange,
    shape: Shape,
}

#[derive(Default)]
struct BirthState {
    shape: Option<Shape>,
    server: Option<Generation>,
    replacement_refusals: u64,
}

struct CanonicalIndex {
    map: AddressMap,
    rules: Vec<PartnerRule>,
    birth_state: Arc<Mutex<BirthState>>,
    by_map: HashMap<Handle, Filing>,
    by_registry: HashMap<Generation, Handle>,
}

impl AddressIndex for CanonicalIndex {
    fn insert(&mut self, range: GameRange, registry: ResourceHandle) -> bool {
        let mut birth = self.birth_state.lock().unwrap();
        let shape = birth.shape.take().expect("birth supplies a shape");
        if self.would_replace(range, registry.resource(), shape) {
            birth.replacement_refusals += 1;
            return false;
        }
        let handle = match self.map.insert(range, registry.resource(), shape) {
            Insert::Shared { handle, owner } => {
                birth.server = Some(self.by_map[&owner].registry.generation());
                handle
            }
            Insert::New { handle, .. } | Insert::Partner { handle, .. } => handle,
            Insert::Refused { .. } | Insert::AcrossWindow => return false,
            Insert::Replaced { .. } => unreachable!("the preflight rejects replacements"),
        };
        self.by_registry.insert(registry.generation(), handle);
        self.by_map.insert(
            handle,
            Filing {
                registry,
                range,
                shape,
            },
        );
        true
    }

    fn remove(&mut self, registry: ResourceHandle) {
        let handle = self
            .by_registry
            .remove(&registry.generation())
            .expect("live registry filing");
        self.map.release(handle).expect("live canonical filing");
        self.by_map.remove(&handle);
    }

    fn lookup(&self, address: GameAddress) -> Option<ResourceHandle> {
        let found = self.map.lookup(address)?;
        let first = &self.by_map[&found.handle];
        if !first.registry.owning() {
            if let Some(owner) = self
                .map
                .others(found.handle)
                .into_iter()
                .find_map(|handle| {
                    let candidate = &self.by_map[&handle];
                    (candidate.registry.owning()
                        && candidate.range.start() <= address
                        && address < candidate.range.end())
                    .then_some(&candidate.registry)
                })
            {
                return Some(owner.clone());
            }
        }
        Some(first.registry.clone())
    }
}

impl CanonicalIndex {
    fn would_replace(&self, range: GameRange, id: ResourceId, shape: Shape) -> bool {
        let Some(found) = self.map.lookup(range.start()) else {
            return false;
        };
        let old = &self.by_map[&found.handle];
        if old.range != range || compatible(old.shape, shape) {
            return false;
        }

        // Replacement is possible only when every occupant has this exact
        // range and the same compatible form. Replay that group with its
        // actual formats so configured partners still get the map's verdict.
        let others = self.map.others(found.handle);
        if others.iter().any(|handle| {
            let entry = &self.by_map[handle];
            entry.range != range || !compatible(old.shape, entry.shape)
        }) {
            return false;
        }
        let mut scratch = AddressMap::new(self.rules.clone());
        scratch.insert(range, old.registry.resource(), old.shape);
        for handle in others {
            let entry = &self.by_map[&handle];
            scratch.insert(range, entry.registry.resource(), entry.shape);
        }
        matches!(scratch.insert(range, id, shape), Insert::Replaced { .. })
    }
}

// Match the address map's sharing rule: format may differ within one family.
fn compatible(old: Shape, new: Shape) -> bool {
    Shape {
        format: new.format,
        ..old
    } == new
}

#[derive(Default)]
struct Lifetime {
    server: Option<Generation>,
    dependents: usize,
    fence_ready: Option<ResourceHandle>,
}

/// The joined lifetime of resource objects, including the dependencies
/// between a shared filing and the resource that serves it.
pub struct Resources {
    registry: Registry<CanonicalIndex>,
    birth_state: Arc<Mutex<BirthState>>,
    destruction: DestructionQueue<ResourceHandle>,
    lifetimes: HashMap<Generation, Lifetime>,
}

impl Resources {
    /// Build an empty join with an optional excluded ring and overlap rules.
    pub fn new(rules: Vec<PartnerRule>, ring: Option<GameRange>) -> Self {
        let birth_state = Arc::new(Mutex::new(BirthState::default()));
        let registry = Registry::new(
            CanonicalIndex {
                map: AddressMap::new(rules.clone()),
                rules,
                birth_state: Arc::clone(&birth_state),
                by_map: HashMap::new(),
                by_registry: HashMap::new(),
            },
            ring,
        );
        Self {
            registry,
            birth_state,
            destruction: DestructionQueue::default(),
            lifetimes: HashMap::new(),
        }
    }

    /// Register both sides of a birth, or refuse without a live filing.
    pub fn birth(
        &mut self,
        object: ObjectId,
        range: GameRange,
        resource: ResourceId,
        owning: bool,
        shape: Shape,
    ) -> Born {
        self.birth_state.lock().unwrap().shape = Some(shape);
        let outcome = self.registry.birth(object, range, resource, owning);
        // An exempt range or a nested birth never invokes the adapter.
        let mut birth = self.birth_state.lock().unwrap();
        birth.shape = None;
        let server = birth.server.take();
        if let Born::New(handle) = &outcome {
            if let Some(server) = server {
                self.lifetimes
                    .get_mut(&server)
                    .expect("sharing server is live")
                    .dependents += 1;
            }
            self.lifetimes.insert(
                handle.generation(),
                Lifetime {
                    server,
                    ..Lifetime::default()
                },
            );
        }
        outcome
    }

    /// Remove both live filings and enqueue only this object's first release.
    /// Call after descriptor neutralisation when wired at runtime.
    pub fn release(
        &mut self,
        handle: ResourceHandle,
        pins: impl IntoIterator<Item = PinId>,
    ) -> Released {
        let outcome = self.registry.release(handle.clone());
        if matches!(outcome, Released::Owner | Released::Alias) {
            self.destruction.retire(handle, pins);
        }
        outcome
    }

    /// Look up a canonical address, preferring a covering owner to a leftover alias.
    pub fn lookup(&self, address: GameAddress) -> Option<ResourceHandle> {
        self.registry.lookup(address)
    }

    /// Registration and release counters from the registry.
    pub fn registry_counters(&self) -> Counters {
        self.registry.counters()
    }

    /// Refusals that would otherwise have replaced an existing filing.
    pub fn replacement_refusals(&self) -> u64 {
        self.birth_state.lock().unwrap().replacement_refusals
    }

    /// Publish a signal outside the tracked list horizon.
    pub fn signal(&mut self, queue: QueueId, fence: FenceValue) -> Result<(), EventError> {
        self.destruction.signal(queue, fence)
    }

    /// Track a list until it is submitted or aborted.
    pub fn open_list(&mut self, list: ListId) -> Result<(), EventError> {
        self.destruction.open_list(list)
    }

    /// Publish the host fence for the whole submission.
    pub fn submit(
        &mut self,
        lists: &[ListId],
        queue: QueueId,
        fence: FenceValue,
    ) -> Result<(), EventError> {
        self.destruction.submit(lists, queue, fence)
    }

    /// Remove an unsubmitted list from the horizon.
    pub fn abort(&mut self, list: ListId) -> Result<(), EventError> {
        self.destruction.abort(list)
    }

    /// End the pin after publishing the signals of its last users.
    pub fn release_pin(&mut self, pin: PinId) {
        self.destruction.release_pin(pin);
    }

    /// Observe a host completion or device loss.
    pub fn complete(&mut self, queue: QueueId, fence: FenceValue) -> Result<(), EventError> {
        self.destruction.complete(queue, fence)
    }

    /// Take the objects whose recorded dependencies have cleared.
    pub fn drain_ready(&mut self) -> Vec<ResourceHandle> {
        let mut ready = Vec::new();
        for handle in self.destruction.drain_ready() {
            let generation = handle.generation();
            self.lifetimes
                .get_mut(&generation)
                .expect("retired filing")
                .fence_ready = Some(handle);
            let mut next = Some(generation);
            while let Some(generation) = next {
                let lifetime = &self.lifetimes[&generation];
                if lifetime.dependents != 0 || lifetime.fence_ready.is_none() {
                    break;
                }
                let lifetime = self.lifetimes.remove(&generation).expect("ready filing");
                ready.extend(lifetime.fence_ready);
                next = lifetime.server;
                if let Some(server) = next {
                    self.lifetimes
                        .get_mut(&server)
                        .expect("dependent keeps server alive")
                        .dependents -= 1;
                }
            }
        }
        ready
    }
}
