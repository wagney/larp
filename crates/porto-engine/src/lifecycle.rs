//! A resource's life, from the engine's own object (piece P38, part of N4; porto#536).
//!
//! The game names a resource by the address of its own object, at birth and at release
//! (porto `docs/re/E3-resource-object.md`). [`Lifecycle`] takes those, decodes the object
//! (`porto_model::resource_object`), and drives P21's join ([`Resources`]):
//! - **Birth.** The header is decoded; a buffer gives its range and whether it owns its
//!   memory, and a texture gives its address, with its shape and size from the caller. The
//!   start is folded from the second window to its canonical memory before anything else,
//!   then filed once, with the object's address as its [`ObjectId`]. A nested constructor
//!   with the same object gets the same handle. A range that starts in the second window and
//!   runs past its end is refused, as P05's map refuses one across a window.
//! - **The window.** P21's map has no window of its own, so this is the only fold. Like
//!   P05's [`porto_resources::address_map::AddressMap::set_window`], [`Lifecycle::set_window`]
//!   refuses a window once resources are filed, unless only the second base moves, to memory
//!   where nothing is filed: otherwise a live resource's canonical address would change.
//! - **Release by the object's address only.** [`Lifecycle::release`] finds the handle the
//!   birth filed and releases it once. An object it never filed, or one already released,
//!   is counted and changes nothing.
//! - **One completion event.** [`Lifecycle`] is one [`Consumer`] of P22's [`Completion`]
//!   (`crate::completion`): each event it gets goes to P21's destruction queue once. So one
//!   [`Completion::send`] reaches it next to N5's descriptor ring, with no second set of calls
//!   to keep in step.
//! - **A new texture over memory another one left** (porto's N4 spec §4.5, tier 2): P21's
//!   join refuses a filing that would replace a live one, before either filing changes. So
//!   it is refused, with its reason, and counted. Placing the new generation while the old
//!   one may still be read needs a fresh heap offset or an aliasing barrier, which no piece
//!   gives yet.
//!
//! Does not prove: that these are the game's birth and death points (the hooks are another
//! piece), the shapes a caller gives for textures, or which buffers carry an unnamed value.
//!
//! [`Completion`]: crate::completion::Completion
//! [`Completion::send`]: crate::completion::Completion::send

use std::collections::HashMap;

use porto_model::reader::Reader;
use porto_model::resource_object::{self, Layout, ResourceObject, Undecoded};
use porto_resources::address_map::{PartnerRule, Shape, Window, WindowMoved};
use porto_resources::destruction::{EventError, PinId};
use porto_resources::registry::{Born, ObjectId, Released, ResourceHandle};
use porto_types::{GameAddress, GameRange, ResourceId};

use crate::completion::{Consumer, DEVICE_REMOVED, Event, Refusal};
use crate::resources::Resources;

/// What the caller knows of a texture that its object does not say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextureForm {
    pub shape: Shape,
    /// Its memory's size in bytes.
    pub size: u64,
}

/// Why a birth was not filed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unfiled {
    /// The header could not be decoded.
    Undecoded(Undecoded),
    /// A texture, with no [`TextureForm`] from the caller.
    NoTextureForm,
    /// A texture of no bytes, or one whose end is past the last address.
    BadTextureRange { address: GameAddress, size: u64 },
    /// Ring memory: never filed (porto's N4 spec §4.3).
    Ring,
    /// It starts in the second window and runs past its end.
    AcrossWindow,
    /// It would replace a live resource of another form (tier 2).
    Replacement,
    /// The map refused it, for another reason.
    Refused,
}

/// What [`Lifecycle::release`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Release {
    /// Released now: an owner, or an alias that leaves its owner live.
    Released(Released),
    /// No live birth of that object: counted, nothing changed.
    Unknown,
}

/// The counts since the [`Lifecycle`] was made.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    /// Births filed now, not nested ones.
    pub filed: u64,
    /// Births that were not filed, by reason, in [`Unfiled`]'s order.
    pub undecoded: u64,
    pub no_texture_form: u64,
    pub bad_texture_range: u64,
    pub ring: u64,
    pub across_window: u64,
    pub replacement: u64,
    pub refused: u64,
    /// Releases of an object with no live birth.
    pub unknown_releases: u64,
}

/// Births and releases by the object's address, over P21's join.
pub struct Lifecycle {
    resources: Resources,
    layout: Layout,
    /// The second window, and its `(base, size, second_base)`, which `Window` does not show.
    window: Option<(Window, [u64; 3])>,
    /// The live birth of each object, by its address, and its canonical range.
    objects: HashMap<ObjectId, (ResourceHandle, GameRange)>,
    next_resource: u64,
    counters: Counters,
}

impl Lifecycle {
    /// An empty join, with `ring` never filed and the map's tier 3 pairs.
    pub fn new(layout: Layout, rules: Vec<PartnerRule>, ring: Option<GameRange>) -> Self {
        Self {
            resources: Resources::new(rules, ring),
            layout,
            window: None,
            objects: HashMap::new(),
            next_resource: 0,
            counters: Counters::default(),
        }
    }

    /// The second window, read from the game at runtime: `size` bytes at `base`, seen again at
    /// `second_base`. Every address is folded with it before a lookup or a filing.
    ///
    /// `None` if [`Window::new`] refuses the three values. Once resources are filed, only
    /// `second_base` may change, and only to where no filed memory lies, as P05's map says
    /// ([`WindowMoved::WithResourcesFiled`]).
    pub fn set_window(
        &mut self,
        base: u64,
        size: u64,
        second_base: u64,
    ) -> Option<Result<(), WindowMoved>> {
        let window = Window::new(base, size, second_base)?;
        let same_first = self
            .window
            .is_some_and(|(_, [b, s, _])| (b, s) == (base, size));
        let second_end = second_base + size;
        let covers_filed = self
            .objects
            .values()
            .any(|(_, r)| r.start().0 < second_end && second_base < r.end().0);
        if !self.objects.is_empty() && (!same_first || covers_filed) {
            return Some(Err(WindowMoved::WithResourcesFiled));
        }
        self.window = Some((window, [base, size, second_base]));
        Some(Ok(()))
    }

    fn fold(&self, address: GameAddress) -> GameAddress {
        self.window.map_or(address, |(w, _)| w.fold(address))
    }

    /// The object at `object` was born; `header` is a copy of its [`Layout::size`] bytes.
    /// `texture` is the caller's form for a texture, and unused for a buffer.
    pub fn birth(
        &mut self,
        object: GameAddress,
        header: Reader<'_>,
        texture: Option<TextureForm>,
    ) -> Result<ResourceHandle, Unfiled> {
        let filed = self.file(object, header, texture);
        if let Err(why) = filed {
            let c = &mut self.counters;
            *match why {
                Unfiled::Undecoded(_) => &mut c.undecoded,
                Unfiled::NoTextureForm => &mut c.no_texture_form,
                Unfiled::BadTextureRange { .. } => &mut c.bad_texture_range,
                Unfiled::Ring => &mut c.ring,
                Unfiled::AcrossWindow => &mut c.across_window,
                Unfiled::Replacement => &mut c.replacement,
                Unfiled::Refused => &mut c.refused,
            } += 1;
        }
        filed
    }

    fn file(
        &mut self,
        object: GameAddress,
        header: Reader<'_>,
        texture: Option<TextureForm>,
    ) -> Result<ResourceHandle, Unfiled> {
        let decoded = resource_object::decode(header, &self.layout).map_err(Unfiled::Undecoded)?;
        let (start, size, owning, shape) = match decoded {
            ResourceObject::Buffer { range, owning, .. } => (
                range.start(),
                range.end().0 - range.start().0,
                owning,
                Shape::buffer(),
            ),
            ResourceObject::Texture { address } => {
                let form = texture.ok_or(Unfiled::NoTextureForm)?;
                // Taken as owning its memory for now. E3 reads that the generic creator can
                // keep an address its caller gives (bit 4 of `+0x10`), so the hooks may later
                // pass the ownership with the form.
                (address, form.size, true, form.shape)
            }
        };
        if let Some((_, [_, wsize, second])) = self.window
            && start.0.wrapping_sub(second) < wsize
            && start.0 - second + size > wsize
        {
            return Err(Unfiled::AcrossWindow);
        }
        let start = self.fold(start);
        let range = GameRange::new(start, size).ok_or(Unfiled::BadTextureRange {
            address: start,
            size,
        })?;
        let replacements = self.resources.replacement_refusals();
        // A nested constructor of a live object names the same resource.
        let resource = self
            .objects
            .get(&object.0)
            .map_or(ResourceId(self.next_resource), |(h, _)| h.resource());
        match self
            .resources
            .birth(object.0, range, resource, owning, shape)
        {
            Born::New(handle) => {
                self.next_resource += 1;
                self.objects.insert(object.0, (handle.clone(), range));
                self.counters.filed += 1;
                Ok(handle)
            }
            Born::Existing(handle) => Ok(handle),
            Born::Ring => Err(Unfiled::Ring),
            Born::Refused if self.resources.replacement_refusals() > replacements => {
                Err(Unfiled::Replacement)
            }
            Born::Refused => Err(Unfiled::Refused),
        }
    }

    /// The object at `object` was released. Its resource goes to the destruction queue once,
    /// waiting for the lists that may read it and for `pins`.
    pub fn release(
        &mut self,
        object: GameAddress,
        pins: impl IntoIterator<Item = PinId>,
    ) -> Release {
        let Some((handle, _)) = self.objects.remove(&object.0) else {
            self.counters.unknown_releases += 1;
            return Release::Unknown;
        };
        Release::Released(self.resources.release(handle, pins))
    }

    /// The live resource at `address`, folded first.
    pub fn lookup(&self, address: GameAddress) -> Option<ResourceHandle> {
        self.resources.lookup(self.fold(address))
    }

    /// The resources whose lists and fences have passed: free them now.
    pub fn drain_ready(&mut self) -> Vec<ResourceHandle> {
        self.resources.drain_ready()
    }

    /// End a pin, after the signals of its last users.
    pub fn release_pin(&mut self, pin: PinId) {
        self.resources.release_pin(pin);
    }

    /// The counts of this join.
    pub fn counters(&self) -> Counters {
        self.counters
    }

    /// P21's join, for its own counters.
    pub fn resources(&self) -> &Resources {
        &self.resources
    }
}

/// P21's destruction queue, fed once per event by P22's join.
impl Consumer for Lifecycle {
    fn name(&self) -> &'static str {
        "lifecycle"
    }

    fn deliver(&mut self, event: &Event<'_>) -> Result<(), Refusal> {
        let r = &mut self.resources;
        let done: Result<(), EventError> = match *event {
            Event::Opened(list) => r.open_list(list),
            Event::Submitted {
                lists,
                queue,
                value,
            } => r.submit(lists, queue, value),
            Event::Aborted(list) => r.abort(list),
            Event::Completed { queue, value } => r.complete(queue, value),
            // The queue latches the loss and frees nothing after it.
            Event::DeviceLost(queue) => match r.complete(queue, DEVICE_REMOVED) {
                Err(EventError::DeviceLost) => Ok(()),
                other => other,
            },
        };
        done.map_err(|why| Refusal {
            consumer: "lifecycle",
            why: format!("{why:?}"),
        })
    }
}
