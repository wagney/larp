//! The map from game address to resource (piece P05, part of N4; porto#474).
//!
//! One canonical interval map (porto `docs/specs/native-resources.md` section 4.5): every
//! game range resolves to the resource that owns it, and an address inside a range finds
//! that owner too.
//!
//! - **Second window.** An address in the second window is first folded onto the first.
//!   The window is read at runtime and set with [`AddressMap::set_window`] before the first
//!   insert. A range that runs across the second window's edge is not canonical and is
//!   refused ([`Insert::AcrossWindow`]).
//! - **Each resource is filed with its own range and generation**, even when it shares
//!   memory. Resources whose ranges overlap form one group, and the group spans the union of
//!   their ranges. Groups never overlap.
//! - **Shared addresses.** A resource born over a live group gets one of four answers:
//!   - [`Insert::Shared`] for tier 1 (a compatible form, with the same range, of a resource
//!     in the group) or a buffer inside a live buffer;
//!   - [`Insert::Replaced`] for tier 2: the group is one form over exactly this range, and a
//!     new generation takes it. A live tier 3 pair is never replaced;
//!   - [`Insert::Partner`] for tier 3, a pair that a [`PartnerRule`] lists;
//!   - [`Insert::Refused`] for anything else. It is counted, never guessed, and nothing is
//!     filed.
//! - **Releases.** Releasing one resource leaves every other resource of its group live, and
//!   the group shrinks or splits to what is still live. Memory that no live resource covers
//!   any more is kept as history, so a later birth of another form there counts as reuse
//!   after release.
//!
//! The map does not choose the policy that porto#460 studies. Whether two live incompatible
//! resources take turns (tier 2) or live together (tier 3) is decided by the partner rules
//! that the caller gives. The map only counts which case arrived.
//!
//! **Threads.** The map is a plain structure behind `&mut self`. The piece that owns it
//! decides the locking.
//!
//! **Types kept in this file.** [`Window`], [`Shape`], [`PartnerRule`], [`Handle`] and the
//! answers are not in `porto-types`, because no other piece uses them yet.

use std::collections::{BTreeMap, HashMap, HashSet};

use porto_types::{GameAddress, GameRange, Generation, ResourceId};

/// The second address window: `size` bytes at `second_base` show the same memory as `size`
/// bytes at `base`. Read from the game at runtime.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    base: u64,
    size: u64,
    second_base: u64,
}

impl Window {
    /// `None` if `size` is 0, a window runs past the last address, or the two windows
    /// overlap.
    pub fn new(base: u64, size: u64, second_base: u64) -> Option<Self> {
        let end = base.checked_add(size)?;
        let second_end = second_base.checked_add(size)?;
        let apart = end <= second_base || second_end <= base;
        (size > 0 && apart).then_some(Self {
            base,
            size,
            second_base,
        })
    }

    /// `address` in the first window's terms. Addresses outside the second window are
    /// already canonical.
    pub fn fold(self, address: GameAddress) -> GameAddress {
        if address.0.wrapping_sub(self.second_base) < self.size {
            GameAddress(address.0 - self.second_base + self.base)
        } else {
            address
        }
    }

    /// `[start, end)` in the first window's terms, or `None` if it runs across the second
    /// window's edge.
    fn fold_range(self, start: u64, end: u64) -> Option<(u64, u64)> {
        let second_end = self.second_base + self.size;
        if end <= self.second_base || second_end <= start {
            Some((start, end))
        } else if self.second_base <= start && end <= second_end {
            let to = |a: u64| a - self.second_base + self.base;
            Some((to(start), to(end)))
        } else {
            None
        }
    }
}

/// Why [`AddressMap::set_window`] refused a window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowMoved {
    /// Resources are already filed, and the new window has another first base or size (or
    /// is the first one), or its second window covers filed memory: their canonical
    /// addresses would no longer match.
    WithResourcesFiled,
}

/// What a resource is, as far as sharing memory goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Buffer,
    Texture,
}

/// A resource's form. Format codes and families are the caller's numbers: the map compares
/// them and never reads them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Shape {
    pub kind: Kind,
    /// The format.
    pub format: u32,
    /// The family of formats that one host resource can show with typed views (one
    /// typeless format). Two formats share a family only when the caller says so.
    pub family: u32,
    pub dimension: u32,
    pub width: u32,
    pub height: u32,
    /// Depth, or the number of array layers.
    pub depth: u32,
    pub levels: u32,
    pub samples: u32,
}

impl Shape {
    /// A buffer has no format and no geometry here: its size is in its range.
    pub fn buffer() -> Self {
        Self {
            kind: Kind::Buffer,
            format: 0,
            family: 0,
            dimension: 0,
            width: 0,
            height: 0,
            depth: 0,
            levels: 0,
            samples: 0,
        }
    }

    /// Tier 1: one host resource can show both, through typed views of one family with the
    /// same geometry.
    fn compatible(&self, other: &Self) -> bool {
        Self {
            format: other.format,
            ..*self
        } == *other
    }
}

/// A pair that may live over the same memory at once (tier 3). The caller lists the pairs;
/// any other live incompatible overlap is refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PartnerRule {
    /// Two textures of the same geometry and range, in these two formats, in either order.
    Formats(u32, u32),
    /// A buffer created inside a live texture's memory.
    BufferOverTexture,
}

/// Names one filed resource. Each filing gets its own generation from one counter that only
/// goes up, so a handle is never valid again once its resource is released or replaced, even
/// if the caller reuses the [`ResourceId`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Handle {
    pub owner: ResourceId,
    pub generation: Generation,
}

/// The answer to [`AddressMap::insert`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Insert {
    /// No live resource held this memory. `reused` is true when a released resource of an
    /// incompatible form held some of it before (counted as reuse after release).
    New { handle: Handle, reused: bool },
    /// Tier 1, or a buffer inside a live buffer. `owner` can serve this resource. The new
    /// resource is filed too, so the memory stays owned until both are released.
    Shared { handle: Handle, owner: Handle },
    /// Tier 2: a new form took a live group that was one form over exactly this range
    /// (counted as a live overlap). `old` was its first resource. All `retired` resources
    /// of the group are refused from now on.
    Replaced {
        handle: Handle,
        old: Handle,
        retired: usize,
    },
    /// Tier 3: a listed pair. Both stay live.
    Partner { handle: Handle, with: Handle },
    /// Nothing covers this overlap. It is counted, and the caller keeps it on the emulated
    /// path. `first` is true the first time this size and format pair is refused, so the
    /// caller logs it once.
    Refused { first: bool },
    /// The range runs across the second window's edge. Counted apart.
    AcrossWindow,
}

/// Why [`AddressMap::release`] refused a handle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stale {
    /// No live resource has this handle: it was released, or a new generation took its
    /// memory.
    NotLive,
}

/// What [`AddressMap::lookup`] finds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Found {
    /// The first filed live resource whose range holds the address.
    pub handle: Handle,
    /// Bytes from the start of that resource's range.
    pub offset: u64,
}

/// The counts of section 4.5.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    /// Tier 1 and buffers inside buffers.
    pub shared: u64,
    /// Tier 2, the previous owner still live.
    pub live_overlaps: u64,
    /// A birth of another form where a released resource was.
    pub reuse_after_release: u64,
    /// Tier 3 pairs made.
    pub partners: u64,
    /// Overlaps no rule covers.
    pub refused: u64,
    /// Of `refused`: any refusal of a range that starts where a live resource starts (another
    /// size, or another form). With the same size and form it might have been tier 1 or 2.
    pub refused_same_start: u64,
    /// Ranges across the second window's edge (not in `refused`).
    pub across_window: u64,
}

#[derive(Clone, Copy, Debug)]
struct Occupant {
    owner: ResourceId,
    generation: u64,
    shape: Shape,
    start: u64,
    end: u64,
}

impl Occupant {
    fn handle(&self) -> Handle {
        Handle {
            owner: self.owner,
            generation: Generation(self.generation),
        }
    }

    fn holds(&self, start: u64, end: u64) -> bool {
        self.start <= start && end <= self.end
    }
}

/// Live resources whose ranges overlap, keyed by the lowest start. The union of their ranges
/// is `[key, end)`, with no gap.
#[derive(Clone, Debug)]
struct Group {
    end: u64,
    /// In filing order.
    occupants: Vec<Occupant>,
}

/// Memory that a released resource held and no live one covers.
#[derive(Clone, Copy, Debug)]
struct Past {
    end: u64,
    shape: Shape,
}

/// The canonical interval map.
#[derive(Debug, Default)]
pub struct AddressMap {
    window: Option<Window>,
    rules: Vec<PartnerRule>,
    /// Live groups by canonical start. They never overlap.
    groups: BTreeMap<u64, Group>,
    /// Released memory by canonical start. Pieces never overlap each other or a group.
    past: BTreeMap<u64, Past>,
    /// Generation to the start of its group.
    filed: HashMap<u64, u64>,
    next_generation: u64,
    counters: Counters,
    /// `(size, lower format, higher format)` already refused once.
    refused_once: HashSet<(u64, u32, u32)>,
}

/// The keys of the pieces of `map` that overlap `[start, end)`, given that pieces never
/// overlap each other.
fn touching<T>(
    map: &BTreeMap<u64, T>,
    end_of: impl Fn(&T) -> u64,
    start: u64,
    end: u64,
) -> Vec<u64> {
    map.range(..end)
        .rev()
        .take_while(|(_, v)| end_of(v) > start)
        .map(|(&k, _)| k)
        .collect()
}

impl AddressMap {
    /// A map with these tier 3 pairs and no second window yet.
    pub fn new(rules: Vec<PartnerRule>) -> Self {
        Self {
            rules,
            ..Self::default()
        }
    }

    /// Sets the second window, read from the game at runtime. Once resources are filed,
    /// only `second_base` may change, and only to where no filed memory lies.
    pub fn set_window(&mut self, window: Window) -> Result<(), WindowMoved> {
        let filed = !self.groups.is_empty() || !self.past.is_empty();
        let same_first = self
            .window
            .is_some_and(|w| (w.base, w.size) == (window.base, window.size));
        let (second, second_end) = (window.second_base, window.second_base + window.size);
        let covers_filed = !touching(&self.groups, |g| g.end, second, second_end).is_empty()
            || !touching(&self.past, |p| p.end, second, second_end).is_empty();
        if filed && (!same_first || covers_filed) {
            return Err(WindowMoved::WithResourcesFiled);
        }
        self.window = Some(window);
        Ok(())
    }

    /// What the map has counted since it was made.
    pub fn counters(&self) -> Counters {
        self.counters
    }

    fn fold(&self, address: GameAddress) -> u64 {
        self.window.map_or(address, |w| w.fold(address)).0
    }

    fn refuse(&mut self, size: u64, a: u32, b: u32) -> Insert {
        self.counters.refused += 1;
        let first = self.refused_once.insert((size, a.min(b), a.max(b)));
        Insert::Refused { first }
    }

    /// Whether a rule lets `shape` over `[start, end)` live with `held`. `either_order` also
    /// takes a texture over a buffer for `BufferOverTexture`: only to check that a texture
    /// over a pair covers the pair's buffer, never to make a pair.
    fn partner_allowed(
        &self,
        held: &Occupant,
        shape: &Shape,
        start: u64,
        end: u64,
        either_order: bool,
    ) -> bool {
        let same_range = (held.start, held.end) == (start, end);
        let h = &held.shape;
        self.rules.iter().any(|rule| match *rule {
            PartnerRule::Formats(a, b) => {
                same_range
                    && h.kind == Kind::Texture
                    && shape.kind == Kind::Texture
                    && Shape {
                        format: shape.format,
                        family: shape.family,
                        ..*h
                    } == *shape
                    && ((h.format, shape.format) == (a, b) || (h.format, shape.format) == (b, a))
            }
            PartnerRule::BufferOverTexture => {
                (h.kind == Kind::Texture && shape.kind == Kind::Buffer && held.holds(start, end))
                    || (either_order
                        && h.kind == Kind::Buffer
                        && shape.kind == Kind::Texture
                        && start <= held.start
                        && held.end <= end)
            }
        })
    }

    /// Tier 3 needs every live resource the new range overlaps to be covered: by a rule
    /// with the new form, or as a tier 1 form of a covered one.
    fn all_covered(&self, group: &Group, shape: &Shape, start: u64, end: u64) -> bool {
        let overlapping: Vec<&Occupant> = group
            .occupants
            .iter()
            .filter(|o| o.start < end && start < o.end)
            .collect();
        let covered: Vec<bool> = overlapping
            .iter()
            .map(|o| self.partner_allowed(o, shape, start, end, true))
            .collect();
        overlapping.iter().enumerate().all(|(i, o)| {
            covered[i]
                || overlapping.iter().enumerate().any(|(j, c)| {
                    covered[j]
                        && (c.start, c.end) == (o.start, o.end)
                        && c.shape.compatible(&o.shape)
                })
        })
    }

    /// Files a resource into the group at `key`, or into a new group.
    fn file(
        &mut self,
        key: Option<u64>,
        owner: ResourceId,
        shape: Shape,
        start: u64,
        end: u64,
    ) -> Handle {
        self.next_generation += 1;
        let occupant = Occupant {
            owner,
            generation: self.next_generation,
            shape,
            start,
            end,
        };
        let key = match key {
            // Only ever inside a resource of the group, so the group's span holds.
            Some(key) => {
                self.groups.get_mut(&key).unwrap().occupants.push(occupant);
                key
            }
            None => {
                self.groups.insert(
                    start,
                    Group {
                        end,
                        occupants: vec![occupant],
                    },
                );
                start
            }
        };
        self.filed.insert(occupant.generation, key);
        occupant.handle()
    }

    /// Files a resource born over `range`.
    pub fn insert(&mut self, range: GameRange, owner: ResourceId, shape: Shape) -> Insert {
        let (start, end) = (range.start().0, range.end().0);
        let Some((start, end)) = self
            .window
            .map_or(Some((start, end)), |w| w.fold_range(start, end))
        else {
            self.counters.across_window += 1;
            return Insert::AcrossWindow;
        };
        let groups = touching(&self.groups, |g| g.end, start, end);
        match groups.as_slice() {
            [] => {
                let past = touching(&self.past, |p| p.end, start, end);
                let reused = past.iter().any(|k| !self.past[k].shape.compatible(&shape));
                // The parts of each piece outside the new range stay history.
                for k in past {
                    let piece = self.past.remove(&k).unwrap();
                    if k < start {
                        self.past.insert(
                            k,
                            Past {
                                end: start,
                                ..piece
                            },
                        );
                    }
                    if end < piece.end {
                        self.past.insert(end, piece);
                    }
                }
                if reused {
                    self.counters.reuse_after_release += 1;
                }
                let handle = self.file(None, owner, shape, start, end);
                Insert::New { handle, reused }
            }
            [key] => self.insert_over(*key, owner, shape, start, end),
            [key, ..] => {
                let held = self.groups[key].occupants[0].shape.format;
                if groups
                    .iter()
                    .any(|k| self.groups[k].occupants.iter().any(|o| o.start == start))
                {
                    self.counters.refused_same_start += 1;
                }
                self.refuse(end - start, held, shape.format)
            }
        }
    }

    /// A birth over the live group at `key`. Each check uses each resource's own range.
    fn insert_over(
        &mut self,
        key: u64,
        owner: ResourceId,
        shape: Shape,
        start: u64,
        end: u64,
    ) -> Insert {
        let group = &self.groups[&key];
        let host = group.occupants.iter().find(|o| {
            let tier_1 = (o.start, o.end) == (start, end) && o.shape.compatible(&shape);
            let buffer_in_buffer =
                o.shape.kind == Kind::Buffer && shape.kind == Kind::Buffer && o.holds(start, end);
            tier_1 || buffer_in_buffer
        });
        if let Some(host) = host {
            let owner_handle = host.handle();
            self.counters.shared += 1;
            let handle = self.file(Some(key), owner, shape, start, end);
            return Insert::Shared {
                handle,
                owner: owner_handle,
            };
        }
        let pair = group
            .occupants
            .iter()
            .find(|o| o.holds(start, end) && self.partner_allowed(o, &shape, start, end, false));
        if let Some(pair) = pair.filter(|_| self.all_covered(group, &shape, start, end)) {
            let with = pair.handle();
            self.counters.partners += 1;
            let handle = self.file(Some(key), owner, shape, start, end);
            return Insert::Partner { handle, with };
        }
        let first = group.occupants[0];
        let one_form_here = group
            .occupants
            .iter()
            .all(|o| (o.start, o.end) == (start, end) && o.shape.compatible(&first.shape));
        if one_form_here {
            // Tier 2: the old generations are retired, the range binds a new one.
            self.counters.live_overlaps += 1;
            let group = self.groups.remove(&key).unwrap();
            for o in &group.occupants {
                self.filed.remove(&o.generation);
            }
            let handle = self.file(None, owner, shape, start, end);
            return Insert::Replaced {
                handle,
                old: first.handle(),
                retired: group.occupants.len(),
            };
        }
        if group.occupants.iter().any(|o| o.start == start) {
            self.counters.refused_same_start += 1;
        }
        self.refuse(end - start, first.shape.format, shape.format)
    }

    /// The owner of the memory at `address`, either window.
    pub fn lookup(&self, address: GameAddress) -> Option<Found> {
        let at = self.fold(address);
        let (_, group) = self.groups.range(..=at).next_back()?;
        if at >= group.end {
            return None;
        }
        let o = group
            .occupants
            .iter()
            .find(|o| o.start <= at && at < o.end)?;
        Some(Found {
            handle: o.handle(),
            offset: at - o.start,
        })
    }

    fn group_of(&self, handle: Handle) -> Option<(u64, &Group)> {
        let key = *self.filed.get(&handle.generation.0)?;
        let group = self.groups.get(&key)?;
        group
            .occupants
            .iter()
            .any(|o| o.handle() == handle)
            .then_some((key, group))
    }

    /// Whether `handle` still names a live resource.
    pub fn is_live(&self, handle: Handle) -> bool {
        self.group_of(handle).is_some()
    }

    /// The other live resources of `handle`'s group: those whose ranges overlap it, directly or
    /// through other members.
    pub fn others(&self, handle: Handle) -> Vec<Handle> {
        self.group_of(handle).map_or_else(Vec::new, |(_, g)| {
            g.occupants
                .iter()
                .map(Occupant::handle)
                .filter(|h| *h != handle)
                .collect()
        })
    }

    /// Releases one resource. Every other resource of its group stays live, and the group
    /// shrinks or splits to what they still cover.
    pub fn release(&mut self, handle: Handle) -> Result<(), Stale> {
        let Some((key, _)) = self.group_of(handle) else {
            return Err(Stale::NotLive);
        };
        self.filed.remove(&handle.generation.0);
        // Another live resource still holds the released range: the group is unchanged.
        let group = self.groups.get_mut(&key).unwrap();
        let i = group
            .occupants
            .iter()
            .position(|o| o.handle() == handle)
            .unwrap();
        let (start, end) = (group.occupants[i].start, group.occupants[i].end);
        let held = group
            .occupants
            .iter()
            .enumerate()
            .any(|(j, o)| j != i && o.holds(start, end));
        if held {
            group.occupants.remove(i);
            return Ok(());
        }
        let mut group = self.groups.remove(&key).unwrap();
        let i = group
            .occupants
            .iter()
            .position(|o| o.handle() == handle)
            .unwrap();
        let gone = group.occupants.remove(i);
        let rest = group.occupants;
        // The rest, in pieces with no gap, each in filing order.
        let mut order: Vec<usize> = (0..rest.len()).collect();
        order.sort_by_key(|&i| rest[i].start);
        let mut pieces: Vec<(u64, u64, Vec<usize>)> = Vec::new();
        for i in order {
            let o = &rest[i];
            match pieces.last_mut() {
                Some(p) if o.start < p.1 => {
                    p.1 = p.1.max(o.end);
                    p.2.push(i);
                }
                _ => pieces.push((o.start, o.end, vec![i])),
            }
        }
        // What the released resource held and nothing live covers becomes history.
        let mut from = gone.start;
        for &(start, end, _) in &pieces {
            if from < start.min(gone.end) {
                self.past.insert(
                    from,
                    Past {
                        end: start.min(gone.end),
                        shape: gone.shape,
                    },
                );
            }
            from = from.max(end);
        }
        if from < gone.end {
            self.past.insert(
                from,
                Past {
                    end: gone.end,
                    shape: gone.shape,
                },
            );
        }
        for (start, end, mut members) in pieces {
            members.sort_unstable();
            let occupants: Vec<Occupant> = members.iter().map(|&i| rest[i]).collect();
            for o in &occupants {
                self.filed.insert(o.generation, start);
            }
            self.groups.insert(start, Group { end, occupants });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1 << 30;
    const KIB: u64 = 1 << 10;

    fn range(start: u64, size: u64) -> GameRange {
        GameRange::new(GameAddress(start), size).unwrap()
    }

    fn texture(format: u32, family: u32) -> Shape {
        Shape {
            kind: Kind::Texture,
            format,
            family,
            dimension: 3,
            width: 256,
            height: 256,
            depth: 1,
            levels: 9,
            samples: 1,
        }
    }

    fn new_handle(i: Insert) -> Handle {
        match i {
            Insert::New { handle, .. } => handle,
            other => panic!("not new: {other:?}"),
        }
    }

    fn partner(i: Insert) -> Handle {
        match i {
            Insert::Partner { handle, .. } => handle,
            other => panic!("not a partner: {other:?}"),
        }
    }

    fn owner_at(map: &AddressMap, address: u64) -> Option<Handle> {
        map.lookup(GameAddress(address)).map(|f| f.handle)
    }

    #[test]
    fn a_lookup_inside_a_range_finds_the_owner_and_one_byte_past_does_not() {
        let mut map = AddressMap::new(Vec::new());
        let h = new_handle(map.insert(range(0x1000, 0x100), ResourceId(1), Shape::buffer()));
        assert_eq!(owner_at(&map, 0x1000), Some(h));
        let last = map.lookup(GameAddress(0x10ff)).unwrap();
        assert_eq!((last.handle, last.offset), (h, 0xff));
        assert_eq!(owner_at(&map, 0x1100), None);
        assert_eq!(owner_at(&map, 0xfff), None);
    }

    #[test]
    fn both_windows_give_the_same_owner_with_the_window_set_at_runtime() {
        let mut map = AddressMap::new(Vec::new());
        map.set_window(Window::new(4 * GIB, 16 * GIB, 20 * GIB).unwrap())
            .unwrap();
        // Born through the second window, found through both.
        let h = new_handle(map.insert(
            range(20 * GIB + 0x2000, 0x100),
            ResourceId(7),
            texture(71, 1),
        ));
        assert_eq!(owner_at(&map, 4 * GIB + 0x2010), Some(h));
        assert_eq!(owner_at(&map, 20 * GIB + 0x2010), Some(h));
        // The second window may move: the same memory, through the new numbers.
        map.set_window(Window::new(4 * GIB, 16 * GIB, 24 * GIB).unwrap())
            .unwrap();
        assert_eq!(owner_at(&map, 24 * GIB + 0x2000), Some(h));
    }

    #[test]
    fn the_first_window_cannot_move_once_resources_are_filed() {
        let mut map = AddressMap::new(Vec::new());
        // A window set before the first insert is fine, and so is the same one again.
        map.set_window(Window::new(4 * GIB, 16 * GIB, 20 * GIB).unwrap())
            .unwrap();
        map.set_window(Window::new(4 * GIB, 16 * GIB, 20 * GIB).unwrap())
            .unwrap();
        let h = new_handle(map.insert(
            range(20 * GIB + 0x2000, 0x100),
            ResourceId(1),
            Shape::buffer(),
        ));
        let moved = Window::new(8 * GIB, 16 * GIB, 24 * GIB).unwrap();
        assert_eq!(map.set_window(moved), Err(WindowMoved::WithResourcesFiled));
        assert_eq!(owner_at(&map, 20 * GIB + 0x2000), Some(h));
        // Nor can the first window be set after resources are filed.
        let mut late = AddressMap::new(Vec::new());
        let _ = late.insert(range(0x1000, 0x10), ResourceId(1), Shape::buffer());
        let w = Window::new(4 * GIB, 16 * GIB, 20 * GIB).unwrap();
        assert_eq!(late.set_window(w), Err(WindowMoved::WithResourcesFiled));
    }

    #[test]
    fn windows_that_overlap_or_overflow_are_refused() {
        assert_eq!(Window::new(4 * GIB, 0, 20 * GIB), None);
        assert_eq!(Window::new(4 * GIB, 16 * GIB, 8 * GIB), None);
        assert_eq!(Window::new(u64::MAX - 1, 16, 0), None);
    }

    #[test]
    fn a_range_across_the_second_windows_edge_is_refused() {
        let mut map = AddressMap::new(Vec::new());
        map.set_window(Window::new(0x1000, 0x1000, 0x8000).unwrap())
            .unwrap();
        // Running out of it, and running into it.
        let out = map.insert(range(0x8f00, 0x200), ResourceId(1), Shape::buffer());
        let into = map.insert(range(0x7ff0, 0x20), ResourceId(2), Shape::buffer());
        assert_eq!((out, into), (Insert::AcrossWindow, Insert::AcrossWindow));
        let c = map.counters();
        assert_eq!((c.across_window, c.refused), (2, 0));
        // The same memory through the first window is still free.
        assert!(matches!(
            map.insert(range(0x1000, 0x10), ResourceId(3), Shape::buffer()),
            Insert::New { .. }
        ));
    }

    #[test]
    fn a_new_incompatible_resource_at_a_live_range_gets_a_new_generation() {
        let mut map = AddressMap::new(Vec::new());
        let old = new_handle(map.insert(range(0x4000, 0x400), ResourceId(1), texture(71, 1)));
        let Insert::Replaced {
            handle,
            old: was,
            retired,
        } = map.insert(range(0x4000, 0x400), ResourceId(2), texture(28, 2))
        else {
            panic!("not replaced");
        };
        assert_eq!((was, retired), (old, 1));
        assert!(handle.generation > old.generation);
        assert!(!map.is_live(old));
        assert_eq!(map.release(old), Err(Stale::NotLive));
        assert_eq!(owner_at(&map, 0x4000), Some(handle));
        assert_eq!(map.counters().live_overlaps, 1);
        assert_eq!(map.counters().reuse_after_release, 0);
    }

    #[test]
    fn live_overlaps_and_reuse_after_release_are_counted_apart() {
        let mut map = AddressMap::new(Vec::new());
        let a = new_handle(map.insert(range(0x4000, 0x400), ResourceId(1), texture(71, 1)));
        map.release(a).unwrap();
        assert_eq!(owner_at(&map, 0x4000), None);
        let Insert::New { handle: b, reused } =
            map.insert(range(0x4000, 0x400), ResourceId(2), texture(28, 2))
        else {
            panic!("not new");
        };
        assert!(reused);
        assert!(b.generation > a.generation);
        assert!(!map.is_live(a));
        // A live one replaced: the other counter.
        let _ = map.insert(range(0x4000, 0x400), ResourceId(3), texture(71, 1));
        let c = map.counters();
        assert_eq!((c.reuse_after_release, c.live_overlaps), (1, 1));
        // The same form again after release is a new birth, not reuse of another form.
        let d = new_handle(map.insert(range(0x9000, 0x100), ResourceId(4), Shape::buffer()));
        map.release(d).unwrap();
        let Insert::New { reused, .. } =
            map.insert(range(0x9000, 0x100), ResourceId(5), Shape::buffer())
        else {
            panic!("not new");
        };
        assert!(!reused);
        assert_eq!(map.counters().reuse_after_release, 1);
    }

    #[test]
    fn a_compatible_view_shares_the_owner_and_keeps_the_memory_owned() {
        let mut map = AddressMap::new(Vec::new());
        // A linear and an sRGB form of one block format: one family.
        let owner = new_handle(map.insert(range(0x4000, 0x400), ResourceId(1), texture(71, 1)));
        let Insert::Shared {
            handle: view,
            owner: o,
        } = map.insert(range(0x4000, 0x400), ResourceId(2), texture(72, 1))
        else {
            panic!("not shared");
        };
        assert_eq!(o, owner);
        assert_eq!(map.counters().shared, 1);
        // The owner goes first: the view still holds the memory.
        map.release(owner).unwrap();
        assert_eq!(owner_at(&map, 0x4000), Some(view));
        // So a birth of another form is a live overlap, not reuse after release.
        assert!(matches!(
            map.insert(range(0x4000, 0x400), ResourceId(3), texture(28, 2)),
            Insert::Replaced { .. }
        ));
        let c = map.counters();
        assert_eq!((c.live_overlaps, c.reuse_after_release), (1, 0));
        assert!(!map.is_live(view));
    }

    #[test]
    fn another_geometry_is_not_compatible() {
        let mut map = AddressMap::new(Vec::new());
        let _ = map.insert(range(0x4000, 0x400), ResourceId(1), texture(71, 1));
        let mut other = texture(72, 1);
        other.levels = 1;
        assert!(matches!(
            map.insert(range(0x4000, 0x400), ResourceId(2), other),
            Insert::Replaced { .. }
        ));
    }

    #[test]
    fn a_buffer_inside_a_buffer_resolves_to_the_enclosing_one() {
        let mut map = AddressMap::new(Vec::new());
        let h = new_handle(map.insert(range(0x1000, 0x1000), ResourceId(1), Shape::buffer()));
        let Insert::Shared { owner, .. } =
            map.insert(range(0x1400, 0x100), ResourceId(2), Shape::buffer())
        else {
            panic!("not shared");
        };
        assert_eq!(owner, h);
        let found = map.lookup(GameAddress(0x1450)).unwrap();
        assert_eq!((found.handle, found.offset), (h, 0x450));
    }

    #[test]
    fn listed_pairs_live_together_and_release_apart() {
        let rules = vec![PartnerRule::Formats(42, 67), PartnerRule::BufferOverTexture];
        let mut map = AddressMap::new(rules);
        let light = new_handle(map.insert(range(0x8000, 0x800), ResourceId(1), texture(42, 4)));
        let pair = partner(map.insert(range(0x8000, 0x800), ResourceId(2), texture(67, 5)));
        assert_eq!(map.others(light), vec![pair]);
        // A buffer over the texture is a partner too.
        let buffer = partner(map.insert(range(0x8100, 0x100), ResourceId(3), Shape::buffer()));
        // Releasing the buffer leaves the textures.
        map.release(buffer).unwrap();
        assert!(map.is_live(light) && map.is_live(pair));
        // Releasing one texture leaves the other, over the whole range.
        map.release(light).unwrap();
        assert!(!map.is_live(light));
        assert_eq!(owner_at(&map, 0x8000), Some(pair));
        assert_eq!(owner_at(&map, 0x87ff), Some(pair));
        assert_eq!(map.counters().partners, 2);
    }

    #[test]
    fn a_view_compatible_with_the_partner_shares_it() {
        let mut map = AddressMap::new(vec![PartnerRule::Formats(42, 67)]);
        let _ = map.insert(range(0x8000, 0x800), ResourceId(1), texture(42, 4));
        let pair = partner(map.insert(range(0x8000, 0x800), ResourceId(2), texture(67, 5)));
        let Insert::Shared { owner, .. } =
            map.insert(range(0x8000, 0x800), ResourceId(3), texture(68, 5))
        else {
            panic!("not shared");
        };
        assert_eq!(owner, pair);
    }

    /// Review case: releasing the first texture of a pair, with a smaller buffer partner,
    /// must leave the other texture owning all of its memory.
    #[test]
    fn releasing_the_first_resource_keeps_every_live_partners_memory() {
        let rules = vec![PartnerRule::Formats(1, 2), PartnerRule::BufferOverTexture];
        let mut map = AddressMap::new(rules);
        let mut shape = texture(1, 1);
        shape.width = 512;
        let t1 = new_handle(map.insert(range(0, 1024 * KIB), ResourceId(1), shape));
        let b = partner(map.insert(range(0, 64 * KIB), ResourceId(2), Shape::buffer()));
        shape.format = 2;
        shape.family = 2;
        let t2 = partner(map.insert(range(0, 1024 * KIB), ResourceId(3), shape));
        map.release(t1).unwrap();
        assert!(map.is_live(b) && map.is_live(t2));
        assert_eq!(owner_at(&map, 512 * KIB), Some(t2));
        // A texture inside the live one is not a listed pair: refused, not filed as new.
        let before = map.counters();
        let i = map.insert(range(512 * KIB, 64 * KIB), ResourceId(4), texture(9, 9));
        assert!(matches!(i, Insert::Refused { .. }));
        assert_eq!(map.counters().refused, before.refused + 1);
    }

    /// Review case: after the texture is released, only the buffer's own range is live.
    #[test]
    fn after_a_release_the_tiers_use_each_resources_own_range() {
        let mut map = AddressMap::new(vec![PartnerRule::BufferOverTexture]);
        let a = new_handle(map.insert(range(0x8000, 0x800), ResourceId(1), texture(71, 1)));
        let b = partner(map.insert(range(0x8100, 0x100), ResourceId(2), Shape::buffer()));
        map.release(a).unwrap();
        assert_eq!(owner_at(&map, 0x8050), None);
        assert_eq!(owner_at(&map, 0x8150), Some(b));
        // A buffer that ends where the live one starts is not inside it: the memory is
        // free, and the texture held it before.
        let Insert::New { reused, .. } =
            map.insert(range(0x8050, 0xb0), ResourceId(3), Shape::buffer())
        else {
            panic!("not new");
        };
        assert!(reused);
        // A texture in what the released texture held, past the buffer, is free too.
        assert!(matches!(
            map.insert(range(0x8200, 0x80), ResourceId(4), texture(71, 1)),
            Insert::New { reused: false, .. }
        ));
    }

    #[test]
    fn a_release_can_split_a_group() {
        let mut map = AddressMap::new(vec![PartnerRule::BufferOverTexture]);
        let t = new_handle(map.insert(range(0, 1024 * KIB), ResourceId(1), texture(71, 1)));
        let low = partner(map.insert(range(0, 64 * KIB), ResourceId(2), Shape::buffer()));
        let high = partner(map.insert(range(512 * KIB, 64 * KIB), ResourceId(3), Shape::buffer()));
        map.release(t).unwrap();
        assert_eq!(owner_at(&map, 32 * KIB), Some(low));
        assert_eq!(owner_at(&map, 256 * KIB), None);
        assert_eq!(owner_at(&map, 520 * KIB), Some(high));
        assert!(map.others(low).is_empty() && map.others(high).is_empty());
        map.release(low).unwrap();
        map.release(high).unwrap();
        assert_eq!(owner_at(&map, 520 * KIB), None);
    }

    /// Review case: a third form is a partner only if every live resource it overlaps is
    /// covered by a rule.
    #[test]
    fn a_partner_must_be_covered_with_every_live_resource() {
        let rules = vec![PartnerRule::Formats(1, 2), PartnerRule::Formats(1, 3)];
        let mut map = AddressMap::new(rules);
        let _ = map.insert(range(0x8000, 0x800), ResourceId(1), texture(1, 1));
        let _ = partner(map.insert(range(0x8000, 0x800), ResourceId(2), texture(2, 2)));
        let i = map.insert(range(0x8000, 0x800), ResourceId(3), texture(3, 3));
        assert!(matches!(i, Insert::Refused { .. }));
        // A buffer over a texture and across a buffer inside it: the two buffers are not a
        // listed pair.
        let mut map = AddressMap::new(vec![PartnerRule::BufferOverTexture]);
        let _ = map.insert(range(0, 1024 * KIB), ResourceId(1), texture(71, 1));
        let _ = partner(map.insert(range(0, 64 * KIB), ResourceId(2), Shape::buffer()));
        let i = map.insert(range(32 * KIB, 64 * KIB), ResourceId(3), Shape::buffer());
        assert!(matches!(i, Insert::Refused { .. }));
        assert_eq!(map.counters().refused, 1);
        // A tier 1 form of a covered texture is covered too.
        let mut map = AddressMap::new(vec![PartnerRule::BufferOverTexture]);
        let _ = map.insert(range(0, 1024 * KIB), ResourceId(1), texture(71, 1));
        let _ = map.insert(range(0, 1024 * KIB), ResourceId(2), texture(72, 1));
        let _ = partner(map.insert(range(0, 64 * KIB), ResourceId(3), Shape::buffer()));
    }

    /// Review case: a birth over part of released memory keeps the rest as history.
    #[test]
    fn reuse_is_counted_on_each_part_of_released_memory() {
        let mut map = AddressMap::new(Vec::new());
        let t = new_handle(map.insert(range(0, 1024 * KIB), ResourceId(1), texture(71, 1)));
        map.release(t).unwrap();
        for (i, at) in [0, 64 * KIB, 512 * KIB].into_iter().enumerate() {
            let Insert::New { reused, .. } = map.insert(
                range(at, 64 * KIB),
                ResourceId(2 + i as u64),
                Shape::buffer(),
            ) else {
                panic!("not new");
            };
            assert!(reused, "buffer at {at:#x}");
        }
        assert_eq!(map.counters().reuse_after_release, 3);
    }

    /// Review case: a texture born exactly over a lone live buffer is not a pair (the rule
    /// is a buffer inside a texture), so it replaces the buffer.
    #[test]
    fn a_texture_over_a_lone_buffer_is_not_a_partner() {
        let mut map = AddressMap::new(vec![PartnerRule::BufferOverTexture]);
        let _ = map.insert(range(0, 64 * KIB), ResourceId(1), Shape::buffer());
        let i = map.insert(range(0, 64 * KIB), ResourceId(2), texture(71, 1));
        assert!(matches!(i, Insert::Replaced { .. }), "{i:?}");
        let c = map.counters();
        assert_eq!((c.partners, c.live_overlaps), (0, 1));
    }

    /// Review case: the second window cannot move over filed memory.
    #[test]
    fn the_second_window_cannot_move_over_filed_memory() {
        let mut map = AddressMap::new(Vec::new());
        map.set_window(Window::new(0x1000, 0x1000, 0x8000).unwrap())
            .unwrap();
        let h = new_handle(map.insert(range(0x9000, 0x100), ResourceId(1), Shape::buffer()));
        let over = Window::new(0x1000, 0x1000, 0x8800).unwrap();
        assert_eq!(map.set_window(over), Err(WindowMoved::WithResourcesFiled));
        assert_eq!(owner_at(&map, 0x9000), Some(h));
        // Elsewhere is fine.
        map.set_window(Window::new(0x1000, 0x1000, 0x20000).unwrap())
            .unwrap();
    }

    /// Releasing one of many buffers inside a buffer leaves the group as it is.
    #[test]
    fn a_release_inside_a_held_range_keeps_the_group() {
        let mut map = AddressMap::new(Vec::new());
        let outer = new_handle(map.insert(range(0, 0x10000), ResourceId(0), Shape::buffer()));
        let inner: Vec<Handle> = (1..100u64)
            .map(
                |i| match map.insert(range(i * 0x100, 0x80), ResourceId(i), Shape::buffer()) {
                    Insert::Shared { handle, .. } => handle,
                    other => panic!("not shared: {other:?}"),
                },
            )
            .collect();
        for h in &inner {
            map.release(*h).unwrap();
        }
        assert_eq!(owner_at(&map, 0x150), Some(outer));
        assert!(map.others(outer).is_empty());
    }

    #[test]
    fn a_reused_resource_id_never_revives_an_old_handle() {
        let mut map = AddressMap::new(vec![PartnerRule::Formats(42, 67)]);
        let _ = map.insert(range(0x8000, 0x800), ResourceId(1), texture(42, 4));
        let old = partner(map.insert(range(0x8000, 0x800), ResourceId(2), texture(67, 5)));
        map.release(old).unwrap();
        let new = partner(map.insert(range(0x8000, 0x800), ResourceId(2), texture(67, 5)));
        assert_ne!(old, new);
        assert!(!map.is_live(old));
        assert_eq!(map.release(old), Err(Stale::NotLive));
        assert!(map.is_live(new));
    }

    #[test]
    fn an_overlap_no_rule_covers_is_refused_and_counted() {
        let mut map = AddressMap::new(vec![PartnerRule::Formats(42, 67)]);
        let h = new_handle(map.insert(range(0x8000, 0x800), ResourceId(1), texture(42, 4)));
        // Crossing the owner's end.
        let i = map.insert(range(0x8400, 0x800), ResourceId(2), texture(10, 6));
        assert_eq!(i, Insert::Refused { first: true });
        // The same size and pair again: counted, not logged again.
        let i = map.insert(range(0x8400, 0x800), ResourceId(3), texture(10, 6));
        assert_eq!(i, Insert::Refused { first: false });
        // A texture inside another texture, not a listed pair.
        let i = map.insert(range(0x8100, 0x100), ResourceId(4), texture(10, 6));
        assert_eq!(i, Insert::Refused { first: true });
        // A buffer over a texture, with no rule for it.
        let i = map.insert(range(0x8100, 0x100), ResourceId(5), Shape::buffer());
        assert!(matches!(i, Insert::Refused { .. }));
        // Spanning two live owners.
        let _ = map.insert(range(0x9000, 0x100), ResourceId(6), Shape::buffer());
        let i = map.insert(range(0x8000, 0x1100), ResourceId(7), Shape::buffer());
        assert!(matches!(i, Insert::Refused { .. }));
        assert_eq!(map.counters().refused, 5);
        // Nothing was filed or retired.
        assert!(map.is_live(h));
        assert!(map.others(h).is_empty());
        assert_eq!(owner_at(&map, 0x8500), Some(h));
        assert_eq!(owner_at(&map, 0x8c00), None);
    }

    #[test]
    fn a_new_form_at_the_same_start_with_another_size_is_refused_and_counted_apart() {
        let mut map = AddressMap::new(Vec::new());
        let h = new_handle(map.insert(range(0x4000, 0x400), ResourceId(1), texture(71, 1)));
        let i = map.insert(range(0x4000, 0x200), ResourceId(2), texture(83, 3));
        assert!(matches!(i, Insert::Refused { .. }));
        let c = map.counters();
        assert_eq!(
            (c.refused, c.refused_same_start, c.live_overlaps),
            (1, 1, 0)
        );
        assert!(map.is_live(h));
    }

    #[test]
    fn a_new_form_over_two_groups_from_a_live_start_is_counted_apart() {
        let mut map = AddressMap::new(Vec::new());
        new_handle(map.insert(range(0x0, 0x8), ResourceId(1), Shape::buffer()));
        new_handle(map.insert(range(0x8, 0x8), ResourceId(2), Shape::buffer()));
        let i = map.insert(range(0x0, 0x10), ResourceId(3), texture(28, 1));
        assert!(matches!(i, Insert::Refused { .. }));
        let c = map.counters();
        assert_eq!((c.refused, c.refused_same_start), (1, 1));
    }

    #[test]
    fn a_live_pair_is_not_replaced() {
        let mut map = AddressMap::new(vec![PartnerRule::Formats(42, 67)]);
        let a = new_handle(map.insert(range(0x8000, 0x800), ResourceId(1), texture(42, 4)));
        let _ = map.insert(range(0x8000, 0x800), ResourceId(2), texture(67, 5));
        let i = map.insert(range(0x8000, 0x800), ResourceId(3), texture(10, 6));
        assert!(matches!(i, Insert::Refused { .. }));
        assert!(map.is_live(a));
    }

    #[test]
    fn a_new_range_over_released_ones_drops_them() {
        let mut map = AddressMap::new(Vec::new());
        let a = new_handle(map.insert(range(0x1000, 0x100), ResourceId(1), texture(71, 1)));
        let b = new_handle(map.insert(range(0x1100, 0x100), ResourceId(2), texture(71, 1)));
        map.release(a).unwrap();
        map.release(b).unwrap();
        let Insert::New { handle, reused } =
            map.insert(range(0x1000, 0x200), ResourceId(3), Shape::buffer())
        else {
            panic!("not new");
        };
        assert!(reused);
        assert_eq!(owner_at(&map, 0x11ff), Some(handle));
        assert!(!map.is_live(a) && !map.is_live(b));
        // Released, the buffer leaves one piece of history: a buffer again is not reuse.
        map.release(handle).unwrap();
        assert!(matches!(
            map.insert(range(0x1080, 0x10), ResourceId(4), Shape::buffer()),
            Insert::New { reused: false, .. }
        ));
    }
}
