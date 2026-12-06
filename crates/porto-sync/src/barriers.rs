//! The barrier legaliser (piece P13, part of N7; porto#481).
//!
//! The title's state converters give each barrier the numeric sync, access and layout
//! fields of the PC's enhanced barriers (porto `docs/re/E4-batched-barriers.md`, "State-code
//! translation proposal"). Some of their outputs are not legal on the PC. [`legalise`] takes
//! one barrier as the title describes it and returns one that the PC accepts, with the
//! repairs it made (porto `docs/specs/real-barriers-and-queues.md` §4.3):
//! - **compute queue:** graphics-only sync, access and layout values are removed or
//!   replaced (`barrier_compute_queue_normalised`);
//! - **depth-stencil with the common layout:** the layout becomes the depth-stencil layout
//!   of the access (`barrier_depth_layout_repaired`);
//! - **common access before the barrier:** it becomes the access the caller tracked, when
//!   the layout before allows it (`barrier_access_common_remapped`).
//!
//! It also enforces the pairs §4.3 lists: no sync means no access, and so does an undefined
//! layout on one side only (with both sides undefined, a texture barrier only orders memory
//! and keeps its accesses); the discard flag only on a transition from the undefined layout;
//! and a buffer barrier covers the whole buffer. Beyond §4.3, an access with none of its
//! compatible sync scopes gets one (`barrier_sync_widened`): the barrier then waits for or
//! blocks more work, never less.
//!
//! **Not checked here:** the layout/access pairs of a texture in general (only the ones
//! above), access bits and sync scopes this module does not name, a compute-queue layout
//! on a direct queue (the only one this module gives out is `DIRECT_QUEUE_COMMON`'s twin),
//! and anything between lists. The access a resource had before a barrier is the caller's, passed to
//! [`legalise`]; a rewritten layout before the barrier is flagged
//! ([`Repairs::LAYOUT_BEFORE_REWRITTEN`]) for the state tracker.
//!
//! The numbers are the public values of the enhanced-barrier enumerations. The names follow
//! them so that a reader can check each one.

use std::collections::HashSet;

/// The sync scope of one side of a barrier: which work it waits for, or blocks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SyncScope(pub u32);

impl SyncScope {
    pub const NONE: Self = Self(0);
    pub const ALL: Self = Self(0x1);
    pub const DRAW: Self = Self(0x2);
    pub const INDEX_INPUT: Self = Self(0x4);
    pub const VERTEX_SHADING: Self = Self(0x8);
    pub const PIXEL_SHADING: Self = Self(0x10);
    pub const DEPTH_STENCIL: Self = Self(0x20);
    pub const RENDER_TARGET: Self = Self(0x40);
    pub const COMPUTE_SHADING: Self = Self(0x80);
    pub const COPY: Self = Self(0x200);
    pub const EXECUTE_INDIRECT: Self = Self(0x800);
    pub const ALL_SHADING: Self = Self(0x1000);

    /// The scopes named here. An access whose sync has any other bit (ray tracing,
    /// clearing an unordered-access view, building an acceleration structure, and so on)
    /// is not checked for a compatible scope.
    const NAMED: u32 = Self::ALL.0
        | Self::DRAW.0
        | Self::INDEX_INPUT.0
        | Self::VERTEX_SHADING.0
        | Self::PIXEL_SHADING.0
        | Self::DEPTH_STENCIL.0
        | Self::RENDER_TARGET.0
        | Self::COMPUTE_SHADING.0
        | Self::COPY.0
        | Self::EXECUTE_INDIRECT.0
        | Self::ALL_SHADING.0;

    /// Scopes a compute queue does not have: §4.3's five, and drawing itself.
    const GRAPHICS_ONLY: u32 = Self::DRAW.0
        | Self::INDEX_INPUT.0
        | Self::VERTEX_SHADING.0
        | Self::PIXEL_SHADING.0
        | Self::DEPTH_STENCIL.0
        | Self::RENDER_TARGET.0;
}

/// The access of one side of a barrier. Bits combine, except [`Access::COMMON`] (no bit)
/// and [`Access::NO_ACCESS`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Access(pub u32);

impl Access {
    pub const COMMON: Self = Self(0);
    pub const VERTEX_BUFFER: Self = Self(0x1);
    pub const CONSTANT_BUFFER: Self = Self(0x2);
    pub const INDEX_BUFFER: Self = Self(0x4);
    pub const RENDER_TARGET: Self = Self(0x8);
    pub const UNORDERED_ACCESS: Self = Self(0x10);
    pub const DEPTH_STENCIL_WRITE: Self = Self(0x20);
    pub const DEPTH_STENCIL_READ: Self = Self(0x40);
    pub const SHADER_RESOURCE: Self = Self(0x80);
    pub const INDIRECT_ARGUMENT: Self = Self(0x200);
    pub const COPY_DEST: Self = Self(0x400);
    pub const COPY_SOURCE: Self = Self(0x800);
    pub const SHADING_RATE_SOURCE: Self = Self(0x1_0000);
    pub const NO_ACCESS: Self = Self(0x8000_0000);

    /// Accesses a compute queue does not have (§4.3's list).
    const GRAPHICS_ONLY: u32 = Self::VERTEX_BUFFER.0
        | Self::INDEX_BUFFER.0
        | Self::RENDER_TARGET.0
        | Self::DEPTH_STENCIL_WRITE.0
        | Self::DEPTH_STENCIL_READ.0
        | Self::SHADING_RATE_SOURCE.0;

    /// For each access bit named here: the sync scopes it is compatible with (the public
    /// "Access Bits Barrier Sync Compatibility" table, kept to the scopes named here), and
    /// the scope added when none of them is present.
    const SYNC_OF: [(u32, u32, SyncScope); 12] = {
        const ALL: u32 = SyncScope::ALL.0;
        const DRAW: u32 = SyncScope::DRAW.0;
        const SHADING: u32 = SyncScope::VERTEX_SHADING.0
            | SyncScope::PIXEL_SHADING.0
            | SyncScope::COMPUTE_SHADING.0
            | SyncScope::ALL_SHADING.0;
        const DEPTH: u32 = ALL | DRAW | SyncScope::DEPTH_STENCIL.0;
        const COPY: u32 = ALL | SyncScope::COPY.0;
        [
            (
                Access::VERTEX_BUFFER.0,
                ALL | DRAW | SyncScope::VERTEX_SHADING.0 | SyncScope::ALL_SHADING.0,
                SyncScope::VERTEX_SHADING,
            ),
            (
                Access::CONSTANT_BUFFER.0,
                ALL | DRAW | SHADING,
                SyncScope::ALL_SHADING,
            ),
            (
                Access::INDEX_BUFFER.0,
                ALL | DRAW | SyncScope::INDEX_INPUT.0,
                SyncScope::INDEX_INPUT,
            ),
            (
                Access::RENDER_TARGET.0,
                ALL | DRAW | SyncScope::RENDER_TARGET.0,
                SyncScope::RENDER_TARGET,
            ),
            (
                Access::UNORDERED_ACCESS.0,
                ALL | DRAW | SHADING,
                SyncScope::ALL_SHADING,
            ),
            (
                Access::DEPTH_STENCIL_WRITE.0,
                DEPTH,
                SyncScope::DEPTH_STENCIL,
            ),
            (
                Access::DEPTH_STENCIL_READ.0,
                DEPTH,
                SyncScope::DEPTH_STENCIL,
            ),
            (
                Access::SHADER_RESOURCE.0,
                ALL | DRAW | SHADING,
                SyncScope::ALL_SHADING,
            ),
            (
                Access::INDIRECT_ARGUMENT.0,
                ALL | SyncScope::EXECUTE_INDIRECT.0,
                SyncScope::EXECUTE_INDIRECT,
            ),
            (Access::COPY_DEST.0, COPY, SyncScope::COPY),
            (Access::COPY_SOURCE.0, COPY, SyncScope::COPY),
            (
                Access::SHADING_RATE_SOURCE.0,
                ALL | SyncScope::PIXEL_SHADING.0 | SyncScope::ALL_SHADING.0,
                SyncScope::PIXEL_SHADING,
            ),
        ]
    };

    fn has(self, bits: Self) -> bool {
        self != Self::NO_ACCESS && self.0 & bits.0 != 0
    }
}

/// The layout of a texture on one side of a barrier.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Layout(pub u32);

impl Layout {
    pub const UNDEFINED: Self = Self(0xffff_ffff);
    pub const COMMON: Self = Self(0);
    pub const GENERIC_READ: Self = Self(0x1);
    pub const RENDER_TARGET: Self = Self(0x2);
    pub const UNORDERED_ACCESS: Self = Self(0x3);
    pub const DEPTH_STENCIL_WRITE: Self = Self(0x4);
    pub const DEPTH_STENCIL_READ: Self = Self(0x5);
    pub const SHADER_RESOURCE: Self = Self(0x6);
    pub const COPY_SOURCE: Self = Self(0x7);
    pub const COPY_DEST: Self = Self(0x8);
    pub const SHADING_RATE_SOURCE: Self = Self(0xb);
    pub const DIRECT_QUEUE_COMMON: Self = Self(0x12);
    pub const DIRECT_QUEUE_GENERIC_READ: Self = Self(0x13);
    pub const DIRECT_QUEUE_UNORDERED_ACCESS: Self = Self(0x14);
    pub const DIRECT_QUEUE_SHADER_RESOURCE: Self = Self(0x15);
    pub const DIRECT_QUEUE_COPY_SOURCE: Self = Self(0x16);
    pub const DIRECT_QUEUE_COPY_DEST: Self = Self(0x17);
    pub const COMPUTE_QUEUE_COMMON: Self = Self(0x18);
    pub const COMPUTE_QUEUE_GENERIC_READ: Self = Self(0x19);
    pub const COMPUTE_QUEUE_UNORDERED_ACCESS: Self = Self(0x1a);
    pub const COMPUTE_QUEUE_SHADER_RESOURCE: Self = Self(0x1b);
    pub const COMPUTE_QUEUE_COPY_SOURCE: Self = Self(0x1c);
    pub const COMPUTE_QUEUE_COPY_DEST: Self = Self(0x1d);
    pub const DIRECT_QUEUE_GENERIC_READ_COMPUTE_QUEUE_ACCESSIBLE: Self = Self(0x1f);

    /// What a compute queue uses instead of this layout, if it may not use it: §4.3's list
    /// and the shading-rate layout (whose only access is graphics-only) become the common
    /// layout, and so does the direct queue's generic read. The other direct-queue layouts
    /// become the queue-neutral layout with the same accesses, legal on both queues, so a
    /// later barrier on a direct queue can leave it. `DIRECT_QUEUE_COMMON` has no such
    /// layout (the common one does not allow unordered access) and becomes its compute-queue
    /// twin, which a direct queue may not use. The layout
    /// `0x1f` is accessible on a compute queue but may only be transitioned on a direct one
    /// (§4.3), so it is replaced in a `transition` only.
    fn on_compute_queue(self, transition: bool) -> Option<Self> {
        Some(match self {
            Self::RENDER_TARGET
            | Self::DEPTH_STENCIL_WRITE
            | Self::DEPTH_STENCIL_READ
            | Self::SHADING_RATE_SOURCE
            | Self::DIRECT_QUEUE_GENERIC_READ => Self::COMMON,
            Self::DIRECT_QUEUE_GENERIC_READ_COMPUTE_QUEUE_ACCESSIBLE if transition => Self::COMMON,
            Self::DIRECT_QUEUE_COMMON => Self::COMPUTE_QUEUE_COMMON,
            Self::DIRECT_QUEUE_UNORDERED_ACCESS => Self::UNORDERED_ACCESS,
            Self::DIRECT_QUEUE_SHADER_RESOURCE => Self::SHADER_RESOURCE,
            Self::DIRECT_QUEUE_COPY_SOURCE => Self::COPY_SOURCE,
            Self::DIRECT_QUEUE_COPY_DEST => Self::COPY_DEST,
            _ => return None,
        })
    }

    /// The accesses this layout allows (the public "Layout Access Compatibility" table, kept
    /// to the accesses named here), or `None` for a layout this module does not check.
    fn allows(self) -> Option<u32> {
        const SRV: u32 = Access::SHADER_RESOURCE.0;
        const UAV: u32 = Access::UNORDERED_ACCESS.0;
        const DSR: u32 = Access::DEPTH_STENCIL_READ.0;
        const SOURCE: u32 = Access::COPY_SOURCE.0;
        const DEST: u32 = Access::COPY_DEST.0;
        const DIRECT_READ: u32 = SRV | SOURCE | DSR | Access::SHADING_RATE_SOURCE.0;
        Some(match self {
            Self::COMMON => SRV | SOURCE | DEST,
            Self::DIRECT_QUEUE_COMMON | Self::COMPUTE_QUEUE_COMMON => SRV | SOURCE | DEST | UAV,
            Self::GENERIC_READ | Self::COMPUTE_QUEUE_GENERIC_READ => SRV | SOURCE,
            Self::DIRECT_QUEUE_GENERIC_READ
            | Self::DIRECT_QUEUE_GENERIC_READ_COMPUTE_QUEUE_ACCESSIBLE => DIRECT_READ,
            Self::RENDER_TARGET => Access::RENDER_TARGET.0,
            Self::UNORDERED_ACCESS
            | Self::DIRECT_QUEUE_UNORDERED_ACCESS
            | Self::COMPUTE_QUEUE_UNORDERED_ACCESS => UAV,
            Self::DEPTH_STENCIL_WRITE => DSR | Access::DEPTH_STENCIL_WRITE.0,
            Self::DEPTH_STENCIL_READ => DSR,
            Self::SHADER_RESOURCE
            | Self::DIRECT_QUEUE_SHADER_RESOURCE
            | Self::COMPUTE_QUEUE_SHADER_RESOURCE => SRV,
            Self::COPY_SOURCE
            | Self::DIRECT_QUEUE_COPY_SOURCE
            | Self::COMPUTE_QUEUE_COPY_SOURCE => SOURCE,
            Self::COPY_DEST | Self::DIRECT_QUEUE_COPY_DEST | Self::COMPUTE_QUEUE_COPY_DEST => DEST,
            Self::SHADING_RATE_SOURCE => Access::SHADING_RATE_SOURCE.0,
            _ => return None,
        })
    }

    /// Whether this layout allows every bit of `access`. No access is allowed with any
    /// layout, and a layout not checked here allows every access.
    fn admits(self, access: Access) -> bool {
        access == Access::NO_ACCESS || self.allows().is_none_or(|allowed| access.0 & !allowed == 0)
    }
}

/// The kind of queue the barrier's list runs on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Queue {
    Direct,
    Compute,
}

/// One side of a barrier: the work and the access it waits for (before) or blocks (after).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Scope {
    pub sync: SyncScope,
    pub access: Access,
}

/// A barrier with no resource (group type 0).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct GlobalBarrier {
    pub before: Scope,
    pub after: Scope,
}

/// A texture barrier (group type 1). The subresources it covers do not matter here.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TextureBarrier {
    pub before: Scope,
    pub after: Scope,
    pub layout_before: Layout,
    pub layout_after: Layout,
    /// The contents may be dropped. Only legal from [`Layout::UNDEFINED`].
    pub discard: bool,
}

/// A buffer barrier (group type 2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BufferBarrier {
    pub before: Scope,
    pub after: Scope,
    pub offset: u64,
    pub size: u64,
}

/// One barrier, as the title describes it or as the PC accepts it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Barrier {
    Global(GlobalBarrier),
    Texture(TextureBarrier),
    Buffer(BufferBarrier),
}

/// What [`legalise`] changed. Several can apply to one barrier.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Repairs(u8);

impl Repairs {
    pub const NONE: Self = Self(0);
    /// A graphics-only value was removed or replaced on a compute queue.
    pub const COMPUTE_QUEUE_NORMALISED: Self = Self(1);
    /// The common layout with a depth-stencil access became the depth-stencil layout.
    pub const DEPTH_LAYOUT_REPAIRED: Self = Self(1 << 1);
    /// The common access before the barrier became the tracked one, or no access.
    pub const ACCESS_COMMON_REMAPPED: Self = Self(1 << 2);
    /// A pair §4.3 lists was enforced, or a buffer range was widened.
    pub const PAIR_ENFORCED: Self = Self(1 << 3);
    /// An access had none of its compatible sync scopes, and one was added (not in §4.3).
    pub const SYNC_WIDENED: Self = Self(1 << 4);
    /// The layout before the barrier was changed by one of the repairs above. It claims
    /// the texture's current layout, so the state tracker has to know (a signal, not a
    /// repair of its own). A rewritten layout after is not flagged: it is the layout the
    /// texture is left in, and the tracker reads it from the output barrier.
    pub const LAYOUT_BEFORE_REWRITTEN: Self = Self(1 << 5);

    /// These repairs and `other`'s.
    pub const fn with(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    pub fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    fn add(&mut self, other: Self) {
        self.0 |= other.0;
    }
}

/// A barrier that the PC accepts, and what was done to get it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Legalised {
    pub barrier: Barrier,
    pub repairs: Repairs,
    /// The access before the barrier came out as [`Access::COMMON`]: the caller passed no
    /// tracked access, or one the layout before does not allow. It is legal, but it waits
    /// for every access, and the PC's debug layer warns about it.
    pub common_access_kept: bool,
}

/// Returns `barrier` as the PC accepts it on `queue`. `prior` is the resource's last
/// tracked access, used only when the access before the barrier is [`Access::COMMON`] (on a
/// texture, only if the layout before allows it).
///
/// A barrier that breaks none of the rules checked here (see the module doc) comes out
/// unchanged, and so does the result of a call.
pub fn legalise(barrier: Barrier, queue: Queue, prior: Option<Access>) -> Legalised {
    let mut repairs = Repairs::NONE;
    let compute = queue == Queue::Compute;
    let barrier = match barrier {
        Barrier::Global(mut b) => {
            remap_common(&mut b.before, prior, &mut repairs);
            scopes(&mut b.before, &mut b.after, None, compute, &mut repairs);
            Barrier::Global(b)
        }
        Barrier::Texture(mut b) => {
            let given = b.layout_before;
            if compute {
                let transition = b.layout_before != b.layout_after;
                for layout in [&mut b.layout_before, &mut b.layout_after] {
                    if let Some(replaced) = layout.on_compute_queue(transition) {
                        *layout = replaced;
                        repairs.add(Repairs::COMPUTE_QUEUE_NORMALISED);
                    }
                }
            }
            let both = b.layout_before == Layout::UNDEFINED && b.layout_after == Layout::UNDEFINED;
            // A tracked access is taken unless the layout before is undefined alone (no access
            // there), and only if the layout before allows it.
            let prior = prior.filter(|&p| {
                both || (b.layout_before != Layout::UNDEFINED && b.layout_before.admits(p))
            });
            remap_common(&mut b.before, prior, &mut repairs);
            // An undefined layout on one side only means no access on that side; with both
            // sides undefined the barrier only orders memory, and keeps its accesses.
            let undefined = (
                !both && b.layout_before == Layout::UNDEFINED,
                !both && b.layout_after == Layout::UNDEFINED,
            );
            scopes(
                &mut b.before,
                &mut b.after,
                Some(undefined),
                compute,
                &mut repairs,
            );
            if b.discard && b.layout_before != Layout::UNDEFINED {
                b.discard = false;
                repairs.add(Repairs::PAIR_ENFORCED);
            }
            repair_depth_layout(&mut b.layout_before, b.before.access, &mut repairs);
            repair_depth_layout(&mut b.layout_after, b.after.access, &mut repairs);
            if b.layout_before != given {
                repairs.add(Repairs::LAYOUT_BEFORE_REWRITTEN);
            }
            Barrier::Texture(b)
        }
        Barrier::Buffer(mut b) => {
            remap_common(&mut b.before, prior, &mut repairs);
            scopes(&mut b.before, &mut b.after, None, compute, &mut repairs);
            if b.offset != 0 || b.size != u64::MAX {
                b.offset = 0;
                b.size = u64::MAX;
                repairs.add(Repairs::PAIR_ENFORCED);
            }
            Barrier::Buffer(b)
        }
    };
    let before = match barrier {
        Barrier::Global(b) => b.before,
        Barrier::Texture(b) => b.before,
        Barrier::Buffer(b) => b.before,
    };
    Legalised {
        barrier,
        repairs,
        common_access_kept: before.access == Access::COMMON,
    }
}

/// The steps both sides take, in order: compute-queue normalisation, the pairs (`undefined`
/// says which side of a texture has a one-sided undefined layout), then the sync widening.
fn scopes(
    before: &mut Scope,
    after: &mut Scope,
    undefined: Option<(bool, bool)>,
    compute: bool,
    repairs: &mut Repairs,
) {
    let (undefined_before, undefined_after) = undefined.unwrap_or((false, false));
    for (scope, undefined) in [(before, undefined_before), (after, undefined_after)] {
        if compute {
            normalise_scope(scope, repairs);
        }
        enforce_pairs(scope, undefined, repairs);
        widen_sync(scope, compute, repairs);
    }
}

/// Replaces a common access before the barrier: with no access if there is no sync, or
/// with the tracked access if there is one. A sync with a scope this module does not name
/// takes only a tracked no access: the scope another access needs cannot be checked there,
/// and a common access is legal with any sync.
fn remap_common(before: &mut Scope, prior: Option<Access>, repairs: &mut Repairs) {
    if before.access != Access::COMMON {
        return;
    }
    if before.sync == SyncScope::NONE {
        before.access = Access::NO_ACCESS;
        repairs.add(Repairs::ACCESS_COMMON_REMAPPED);
        return;
    }
    let named = before.sync.0 & !SyncScope::NAMED == 0;
    if let Some(access) =
        prior.filter(|&a| a != Access::COMMON && (named || a == Access::NO_ACCESS))
    {
        before.access = access;
        repairs.add(Repairs::ACCESS_COMMON_REMAPPED);
    }
}

/// Removes graphics-only scopes and accesses. What is left empty becomes no work and no
/// access, or compute work if an access remains.
fn normalise_scope(scope: &mut Scope, repairs: &mut Repairs) {
    let mut access = scope.access;
    if scope.access.has(Access(Access::GRAPHICS_ONLY)) {
        access = Access(scope.access.0 & !Access::GRAPHICS_ONLY);
        if access == Access::COMMON {
            access = Access::NO_ACCESS;
        }
    }
    let mut sync = scope.sync;
    if scope.sync.0 & SyncScope::GRAPHICS_ONLY != 0 {
        sync = SyncScope(scope.sync.0 & !SyncScope::GRAPHICS_ONLY);
        if sync == SyncScope::NONE && access != Access::NO_ACCESS {
            sync = SyncScope::COMPUTE_SHADING;
        }
    }
    let normalised = Scope { sync, access };
    if normalised != *scope {
        *scope = normalised;
        repairs.add(Repairs::COMPUTE_QUEUE_NORMALISED);
    }
}

/// No sync means no access, and so does a one-sided `undefined` layout.
fn enforce_pairs(scope: &mut Scope, undefined: bool, repairs: &mut Repairs) {
    let no_access_needed = scope.sync == SyncScope::NONE || undefined;
    if no_access_needed && scope.access != Access::NO_ACCESS {
        scope.access = Access::NO_ACCESS;
        repairs.add(Repairs::PAIR_ENFORCED);
    }
}

/// Each access bit needs one of its compatible sync scopes ([`Access::SYNC_OF`]); one is
/// added where none is present. On a compute queue shading work is compute shading.
fn widen_sync(scope: &mut Scope, compute: bool, repairs: &mut Repairs) {
    let access = scope.access;
    if scope.sync == SyncScope::NONE
        || scope.sync.0 & !SyncScope::NAMED != 0
        || access == Access::NO_ACCESS
        || access == Access::COMMON
    {
        return;
    }
    let mut sync = scope.sync.0;
    for (bit, compatible, added) in Access::SYNC_OF {
        if access.0 & bit != 0 && sync & compatible == 0 {
            let added = if compute && added == SyncScope::ALL_SHADING {
                SyncScope::COMPUTE_SHADING
            } else {
                added
            };
            sync |= added.0;
        }
    }
    if sync != scope.sync.0 {
        scope.sync = SyncScope(sync);
        repairs.add(Repairs::SYNC_WIDENED);
    }
}

/// The common layout is not legal with a depth-stencil access: it becomes the layout of
/// that access, the write one if both are present.
fn repair_depth_layout(layout: &mut Layout, access: Access, repairs: &mut Repairs) {
    if *layout != Layout::COMMON {
        return;
    }
    let repaired = if access.has(Access::DEPTH_STENCIL_WRITE) {
        Layout::DEPTH_STENCIL_WRITE
    } else if access.has(Access::DEPTH_STENCIL_READ) {
        Layout::DEPTH_STENCIL_READ
    } else {
        return;
    };
    *layout = repaired;
    repairs.add(Repairs::DEPTH_LAYOUT_REPAIRED);
}

/// Group type 0 of the title's barrier groups (E4, "Batch format"): global barriers.
pub const GROUP_GLOBAL: u32 = 0;
/// Group type 1: texture barriers.
pub const GROUP_TEXTURE: u32 = 1;
/// Group type 2: buffer barriers.
pub const GROUP_BUFFER: u32 = 2;

/// One group of barriers as the title describes it. A group of a type this module does not
/// know keeps its type and its count, so that it can be reported and sent back whole.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GameGroup {
    Global(Vec<GlobalBarrier>),
    Texture(Vec<TextureBarrier>),
    Buffer(Vec<BufferBarrier>),
    Unknown { group_type: u32, count: u32 },
}

/// One legalised barrier of a group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry {
    pub legalised: Legalised,
    /// The first time a barrier like this one, as the title gave it, needed a repair on
    /// this queue (see [`Counters::record`]): the caller logs it once.
    pub first: bool,
}

/// What [`legalise_group`] gives back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GroupOutcome {
    /// The group's barriers, legalised, in their order.
    Legal(Vec<Entry>),
    /// A group type this module does not know. Nothing was dropped: the caller keeps the
    /// group for the fallback. `first` is true the first time this type is seen on this
    /// queue: the caller logs it once.
    Unknown {
        group_type: u32,
        count: u32,
        first: bool,
    },
}

/// The counters of §4.3, and two of this piece. Each counts barriers, not fields; a barrier
/// with two repairs counts in both.
#[derive(Debug, Default)]
pub struct Counters {
    pub compute_queue_normalised: u64,
    pub depth_layout_repaired: u64,
    pub access_common_remapped: u64,
    /// The access before came out common, for lack of a tracked access the layout allows
    /// (not in §4.3).
    pub access_common_kept: u64,
    /// A sync scope was added for an access that had none of its own (not in §4.3).
    pub sync_widened: u64,
    /// Barriers that came out different from how they went in, for any reason.
    pub legaliser_adjustments: u64,
    pub global_groups: u64,
    pub unknown_group_type: u64,
    seen: HashSet<(Queue, Barrier)>,
    seen_groups: HashSet<(Queue, u32)>,
}

impl Counters {
    /// Counts one barrier that went through [`legalise`]. True the first time a barrier like
    /// `input` needed a repair or kept a common access on `queue`.
    ///
    /// "Like" means the same kind, sync, access and layout on both sides and the same
    /// discard flag: §4.3's tuple, taken over the whole barrier because a repair can depend
    /// on both sides. A buffer's range is left out, so the set stays bounded by the number of
    /// distinct field values.
    pub fn record(&mut self, queue: Queue, input: Barrier, out: &Legalised) -> bool {
        let r = out.repairs;
        let counts = [
            (
                Repairs::COMPUTE_QUEUE_NORMALISED,
                &mut self.compute_queue_normalised,
            ),
            (
                Repairs::DEPTH_LAYOUT_REPAIRED,
                &mut self.depth_layout_repaired,
            ),
            (
                Repairs::ACCESS_COMMON_REMAPPED,
                &mut self.access_common_remapped,
            ),
            (Repairs::SYNC_WIDENED, &mut self.sync_widened),
        ];
        for (repair, counter) in counts {
            if r.contains(repair) {
                *counter += 1;
            }
        }
        if out.common_access_kept {
            self.access_common_kept += 1;
        }
        if !r.is_empty() {
            self.legaliser_adjustments += 1;
        }
        let key = match input {
            Barrier::Buffer(b) => Barrier::Buffer(BufferBarrier {
                offset: 0,
                size: 0,
                ..b
            }),
            other => other,
        };
        (!r.is_empty() || out.common_access_kept) && self.seen.insert((queue, key))
    }

    /// The counters under the names §4.3 and Seam 4 use.
    pub fn named(&self) -> [(&'static str, u64); 8] {
        [
            (
                "barrier_compute_queue_normalised",
                self.compute_queue_normalised,
            ),
            ("barrier_depth_layout_repaired", self.depth_layout_repaired),
            (
                "barrier_access_common_remapped",
                self.access_common_remapped,
            ),
            ("barrier_access_common_kept", self.access_common_kept),
            ("barrier_sync_widened", self.sync_widened),
            ("barrier_legaliser_adjustments", self.legaliser_adjustments),
            ("barrier_global_groups", self.global_groups),
            ("barrier_unknown_group_type", self.unknown_group_type),
        ]
    }
}

/// Legalises every barrier of `group` for `queue`, and counts. `prior[i]` is the tracked
/// access of barrier `i`'s resource, if the caller has one. `prior` may be shorter than the
/// group, or empty: a barrier with no entry has nothing tracked.
pub fn legalise_group(
    group: GameGroup,
    queue: Queue,
    prior: &[Option<Access>],
    counters: &mut Counters,
) -> GroupOutcome {
    let barriers: Vec<Barrier> = match group {
        GameGroup::Unknown { group_type, count } => {
            counters.unknown_group_type += 1;
            let first = counters.seen_groups.insert((queue, group_type));
            return GroupOutcome::Unknown {
                group_type,
                count,
                first,
            };
        }
        GameGroup::Global(list) => {
            counters.global_groups += 1;
            list.into_iter().map(Barrier::Global).collect()
        }
        GameGroup::Texture(list) => list.into_iter().map(Barrier::Texture).collect(),
        GameGroup::Buffer(list) => list.into_iter().map(Barrier::Buffer).collect(),
    };
    let entries = barriers
        .into_iter()
        .enumerate()
        .map(|(i, input)| {
            let legalised = legalise(input, queue, prior.get(i).copied().flatten());
            let first = counters.record(queue, input, &legalised);
            Entry { legalised, first }
        })
        .collect();
    GroupOutcome::Legal(entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NA: u32 = Access::NO_ACCESS.0;
    const UNDEF: u32 = Layout::UNDEFINED.0;
    const N: Repairs = Repairs::NONE;
    const C: Repairs = Repairs::COMPUTE_QUEUE_NORMALISED;
    const D: Repairs = Repairs::DEPTH_LAYOUT_REPAIRED;
    const S: Repairs = Repairs::SYNC_WIDENED;

    /// Which barriers a row of E4's table is checked on.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum On {
        /// A texture: the row's access is legal with its layout.
        Texture,
        /// A buffer: the row names a buffer-only access, which no texture layout allows.
        Buffer,
        Both,
    }
    const T: On = On::Texture;
    const B: On = On::Buffer;
    const TB: On = On::Both;

    /// One output of E4's converters, and what it must become on each queue.
    struct Row {
        codes: &'static str,
        given: (u32, u32, u32),
        direct: (u32, u32, u32, Repairs),
        compute: (u32, u32, u32, Repairs),
        on: On,
    }

    const fn row(
        codes: &'static str,
        given: (u32, u32, u32),
        direct: (u32, u32, u32, Repairs),
        compute: (u32, u32, u32, Repairs),
        on: On,
    ) -> Row {
        Row {
            codes,
            given,
            direct,
            compute,
            on,
        }
    }

    /// Every row of E4's "State-code translation proposal", one line per `m` and `v` that
    /// gives a different output, as (sync, access, layout). The expected results were
    /// written by hand from the public enhanced-barrier rules, as §4.3 applies them:
    /// - direct: the common layout with a depth-stencil access is repaired, and an access
    ///   with none of its compatible sync scopes gets one (depth-stencil, or all shading);
    /// - compute: graphics-only sync and access bits go; an access left empty becomes no
    ///   access, and a sync left empty becomes compute shading if an access is left and no
    ///   sync otherwise; layouts of §4.3's list, the direct queue's generic read and the
    ///   shading-rate one become common, and the other direct-queue layouts become the
    ///   queue-neutral ones (`DIRECT_QUEUE_COMMON` its compute-queue twin).
    #[rustfmt::skip]
    const ROWS: &[Row] = &[
        row("0x01",               (0x1000, 0x80, 0x06),      (0x1000, 0x80, 0x06, N),      (0x1000, 0x80, 0x06, N), TB),
        row("0x02 m=0",           (0x80, 0x80, 0x06),        (0x80, 0x80, 0x06, N),        (0x80, 0x80, 0x06, N),   TB),
        row("0x02 m=1",           (0x88, 0x80, 0x06),        (0x88, 0x80, 0x06, N),        (0x80, 0x80, 0x06, C),   TB),
        row("0x05",               (0x1000, 0x10, 0x03),      (0x1000, 0x10, 0x03, N),      (0x1000, 0x10, 0x03, N), TB),
        row("0x06",               (0x800, 0x200, 0x00),      (0x800, 0x200, 0x00, N),      (0x800, 0x200, 0x00, N), B),
        row("0x07",               (0x1000, 0x02, 0x00),      (0x1000, 0x02, 0x00, N),      (0x1000, 0x02, 0x00, N), B),
        row("0x08",               (0x04, 0x04, 0x00),        (0x04, 0x04, 0x00, N),        (0x00, NA, 0x00, C),     B),
        row("0x09",               (0x08, 0x01, 0x00),        (0x08, 0x01, 0x00, N),        (0x00, NA, 0x00, C),     B),
        row("0x0a",               (0x1004, 0x84, 0x00),      (0x1004, 0x84, 0x00, N),      (0x1000, 0x80, 0x00, C), B),
        row("0x0b",               (0x1000, 0x81, 0x00),      (0x1000, 0x81, 0x00, N),      (0x1000, 0x80, 0x00, C), B),
        row("0x0e, 0x1d",         (0x40, 0x08, 0x02),        (0x40, 0x08, 0x02, N),        (0x00, NA, 0x00, C),     T),
        row("0x0f, 0x1e",         (0x20, 0x20, 0x04),        (0x20, 0x20, 0x04, N),        (0x00, NA, 0x00, C),     T),
        row("0x10",               (0x20, 0x40, 0x05),        (0x20, 0x40, 0x05, N),        (0x00, NA, 0x00, C),     T),
        row("0x11 m=0",           (0x20, 0x40, 0x00),        (0x20, 0x40, 0x05, D),        (0x00, NA, 0x00, C),     T),
        row("0x11 m=1",           (0x20, 0x20, 0x00),        (0x20, 0x20, 0x04, D),        (0x00, NA, 0x00, C),     T),
        row("0x12 m=0",           (0x20, 0x20, 0x00),        (0x20, 0x20, 0x04, D),        (0x00, NA, 0x00, C),     T),
        row("0x12 m=1",           (0x20, 0x40, 0x00),        (0x20, 0x40, 0x05, D),        (0x00, NA, 0x00, C),     T),
        row("0x13",               (0x1020, 0xc0, 0x13),      (0x1020, 0xc0, 0x13, N),      (0x1000, 0x80, 0x00, C), T),
        row("0x14, 0x20 v=0 m=0", (0x1000, 0xc0, 0x13),      (0x1020, 0xc0, 0x13, S),      (0x1000, 0x80, 0x00, C), T),
        row("0x14, 0x20 v=0 m=1", (0x1000, 0x20, 0x04),      (0x1020, 0x20, 0x04, S),      (0x1000, NA, 0x00, C),   T),
        row("0x14, 0x20 v=1 m=0", (0x20, 0xc0, 0x13),        (0x1020, 0xc0, 0x13, S),      (0x80, 0x80, 0x00, C),   T),
        row("0x14, 0x20 v=1 m=1", (0x20, 0x20, 0x04),        (0x20, 0x20, 0x04, N),        (0x00, NA, 0x00, C),     T),
        row("0x15, 0x21 v=0 m=0", (0x20, 0x20, 0x04),        (0x20, 0x20, 0x04, N),        (0x00, NA, 0x00, C),     T),
        row("0x15, 0x21 v=0 m=1", (0x20, 0xc0, 0x13),        (0x1020, 0xc0, 0x13, S),      (0x80, 0x80, 0x00, C),   T),
        row("0x15, 0x21 v=1 m=0", (0x1000, 0x20, 0x04),      (0x1020, 0x20, 0x04, S),      (0x1000, NA, 0x00, C),   T),
        row("0x15, 0x21 v=1 m=1", (0x1000, 0xc0, 0x13),      (0x1020, 0xc0, 0x13, S),      (0x1000, 0x80, 0x00, C), T),
        row("0x16",               (0x00, NA, 0x1f),          (0x00, NA, 0x1f, N),          (0x00, NA, 0x00, C),     T),
        row("0x17",               (0x10, 0x1_0000, 0x0b),    (0x10, 0x1_0000, 0x0b, N),    (0x00, NA, 0x00, C),     T),
        row("0x18, 0x1a",         (0x200, 0x800, 0x07),      (0x200, 0x800, 0x07, N),      (0x200, 0x800, 0x07, N), TB),
        row("0x19, 0x1b",         (0x200, 0x400, 0x08),      (0x200, 0x400, 0x08, N),      (0x200, 0x400, 0x08, N), TB),
        row("0x1c",               (0x00, NA, UNDEF),         (0x00, NA, UNDEF, N),         (0x00, NA, UNDEF, N),    T),
        row("default, 0x11c",     (0x01, 0x00, 0x00),        (0x01, 0x00, 0x00, N),        (0x01, 0x00, 0x00, N),   TB),
    ];

    /// A side that is legal on both queues and needs nothing: a copy into the resource.
    const COPY_IN: (Scope, Layout) = (
        Scope {
            sync: SyncScope::COPY,
            access: Access::COPY_DEST,
        },
        Layout::COPY_DEST,
    );

    fn scope(sync: u32, access: u32) -> Scope {
        Scope {
            sync: SyncScope(sync),
            access: Access(access),
        }
    }

    fn texture(before: (Scope, Layout), after: (Scope, Layout)) -> Barrier {
        Barrier::Texture(TextureBarrier {
            before: before.0,
            after: after.0,
            layout_before: before.1,
            layout_after: after.1,
            discard: false,
        })
    }

    fn buffer(before: Scope, after: Scope) -> Barrier {
        Barrier::Buffer(BufferBarrier {
            before,
            after,
            offset: 0,
            size: u64::MAX,
        })
    }

    fn expected(row: &Row, queue: Queue) -> (u32, u32, u32, Repairs) {
        match queue {
            Queue::Direct => row.direct,
            Queue::Compute => row.compute,
        }
    }

    fn side(t: (u32, u32, u32, Repairs)) -> (Scope, Layout) {
        (scope(t.0, t.1), Layout(t.2))
    }

    #[test]
    fn every_e4_row_after_a_barrier_becomes_what_the_table_says_on_both_queues() {
        for row in ROWS.iter().filter(|r| r.on != B) {
            for queue in [Queue::Direct, Queue::Compute] {
                let (s, a, l) = row.given;
                let out = legalise(texture(COPY_IN, (scope(s, a), Layout(l))), queue, None);
                let want = expected(row, queue);
                assert_eq!(
                    out.barrier,
                    texture(COPY_IN, side(want)),
                    "{} {queue:?}",
                    row.codes
                );
                assert_eq!(out.repairs, want.3, "{} {queue:?}", row.codes);
                assert!(!out.common_access_kept, "{} {queue:?}", row.codes);
            }
        }
    }

    #[test]
    fn every_e4_row_before_a_barrier_becomes_what_the_table_says_on_both_queues() {
        for row in ROWS.iter().filter(|r| r.on != B) {
            for queue in [Queue::Direct, Queue::Compute] {
                let (s, a, l) = row.given;
                let out = legalise(texture((scope(s, a), Layout(l)), COPY_IN), queue, None);
                let want = expected(row, queue);
                assert_eq!(
                    out.barrier,
                    texture(side(want), COPY_IN),
                    "{} {queue:?}",
                    row.codes
                );
                // A layout changed before the barrier is flagged for the tracker.
                let mut repairs = want.3;
                if want.2 != l {
                    repairs.add(Repairs::LAYOUT_BEFORE_REWRITTEN);
                }
                assert_eq!(out.repairs, repairs, "{} {queue:?}", row.codes);
                // Only the default row leaves a common access, and nothing was tracked.
                let common_before = a == Access::COMMON.0;
                assert_eq!(
                    out.common_access_kept, common_before,
                    "{} {queue:?}",
                    row.codes
                );
            }
        }
    }

    #[test]
    fn every_e4_buffer_row_keeps_its_sync_and_access_rule_on_a_buffer() {
        for row in ROWS.iter().filter(|r| r.on != T) {
            for queue in [Queue::Direct, Queue::Compute] {
                let (s, a, _) = row.given;
                let want = expected(row, queue);
                let copy = COPY_IN.0;
                let out = legalise(buffer(copy, scope(s, a)), queue, None);
                assert_eq!(
                    out.barrier,
                    buffer(copy, scope(want.0, want.1)),
                    "{}",
                    row.codes
                );
                assert_eq!(out.repairs, want.3, "{} {queue:?}", row.codes);
            }
        }
    }

    #[test]
    fn a_legal_barrier_comes_out_unchanged_and_legalising_twice_changes_nothing() {
        for row in ROWS.iter().filter(|r| r.on != B) {
            for queue in [Queue::Direct, Queue::Compute] {
                let (s, a, l) = row.given;
                let given = (scope(s, a), Layout(l));
                for prior in [
                    None,
                    Some(Access::SHADER_RESOURCE),
                    Some(Access::RENDER_TARGET),
                ] {
                    for input in [texture(COPY_IN, given), texture(given, COPY_IN)] {
                        let once = legalise(input, queue, prior);
                        let twice = legalise(once.barrier, queue, prior);
                        assert_eq!(twice.barrier, once.barrier, "{} {queue:?}", row.codes);
                        assert!(twice.repairs.is_empty(), "{} {queue:?}", row.codes);
                    }
                }
            }
        }
        let legal = texture(
            (scope(0x1000, 0x80), Layout::SHADER_RESOURCE),
            (scope(0x80, 0x10), Layout::UNORDERED_ACCESS),
        );
        for queue in [Queue::Direct, Queue::Compute] {
            let out = legalise(legal, queue, None);
            assert_eq!((out.barrier, out.repairs), (legal, N));
        }
        // Sync scopes this module does not name are left as they are: unordered access with
        // ray tracing or a view clear, a shader read with ray tracing or an acceleration
        // structure build.
        for (sync, access, layout) in [
            (0x100, 0x10, Layout::UNORDERED_ACCESS),
            (0x8000, 0x10, Layout::UNORDERED_ACCESS),
            (0x100, 0x80, Layout::SHADER_RESOURCE),
            (0x80_0000, 0x80, Layout::SHADER_RESOURCE),
        ] {
            let legal = texture((scope(sync, access), layout), COPY_IN);
            for queue in [Queue::Direct, Queue::Compute] {
                let out = legalise(legal, queue, None);
                assert_eq!((out.barrier, out.repairs), (legal, N), "{sync:#x}");
            }
        }
    }

    #[test]
    fn graphics_work_on_a_compute_queue_is_normalised_and_counted() {
        let mut counters = Counters::default();
        let depth_write = TextureBarrier {
            before: scope(0x20, 0x20),
            after: scope(0x1000, 0x80),
            layout_before: Layout::DEPTH_STENCIL_WRITE,
            layout_after: Layout::SHADER_RESOURCE,
            discard: false,
        };
        let group = GameGroup::Texture(vec![depth_write]);
        let GroupOutcome::Legal(entries) =
            legalise_group(group, Queue::Compute, &[], &mut counters)
        else {
            panic!("a texture group is known");
        };
        let out = entries[0].legalised.barrier;
        let want = texture(
            (scope(0, NA), Layout::COMMON),
            (scope(0x1000, 0x80), Layout::SHADER_RESOURCE),
        );
        assert_eq!(out, want);
        assert_eq!(counters.compute_queue_normalised, 1);
        assert_eq!(counters.legaliser_adjustments, 1);
        // On a direct queue the same barrier is legal.
        let group = GameGroup::Texture(vec![depth_write]);
        legalise_group(group, Queue::Direct, &[], &mut counters);
        assert_eq!(counters.compute_queue_normalised, 1);
        assert_eq!(counters.legaliser_adjustments, 1);
        // Drawing is graphics work too: alone it leaves compute shading for the access
        // that remains, and beside compute shading it just goes.
        for (given, want) in [(0x02, 0x80), (0x82, 0x80)] {
            let read = |sync| texture((scope(sync, 0x80), Layout::SHADER_RESOURCE), COPY_IN);
            let out = legalise(read(given), Queue::Compute, None);
            assert_eq!((out.barrier, out.repairs), (read(want), C), "{given:#x}");
        }
    }

    #[test]
    fn the_common_layout_with_a_depth_stencil_access_is_repaired_and_counted() {
        let mut counters = Counters::default();
        // E4's 0x11 with m = 1 and 0x12 with m = 1, read then write.
        let to_write = TextureBarrier {
            before: scope(0x20, 0x40),
            after: scope(0x20, 0x20),
            layout_before: Layout::COMMON,
            layout_after: Layout::COMMON,
            discard: false,
        };
        let group = GameGroup::Texture(vec![to_write]);
        let GroupOutcome::Legal(entries) = legalise_group(group, Queue::Direct, &[], &mut counters)
        else {
            panic!("a texture group is known");
        };
        let Barrier::Texture(out) = entries[0].legalised.barrier else {
            panic!("a texture stays a texture");
        };
        assert_eq!(out.layout_before, Layout::DEPTH_STENCIL_READ);
        assert_eq!(out.layout_after, Layout::DEPTH_STENCIL_WRITE);
        assert_eq!(
            counters.depth_layout_repaired, 1,
            "one barrier, counted once"
        );
        // Both accesses at once take the write layout.
        let both = texture(COPY_IN, (scope(0x20, 0x60), Layout::COMMON));
        let Barrier::Texture(out) = legalise(both, Queue::Direct, None).barrier else {
            panic!("a texture stays a texture");
        };
        assert_eq!(out.layout_after, Layout::DEPTH_STENCIL_WRITE);
    }

    #[test]
    fn a_common_access_before_takes_the_tracked_one_and_is_counted() {
        let mut counters = Counters::default();
        // E4's default row before the barrier, on a buffer and on a texture.
        let default = scope(0x01, 0x00);
        let group = GameGroup::Buffer(vec![
            BufferBarrier {
                before: default,
                after: COPY_IN.0,
                offset: 0,
                size: u64::MAX,
            },
            BufferBarrier {
                before: default,
                after: COPY_IN.0,
                offset: 0,
                size: u64::MAX,
            },
        ]);
        let prior = [Some(Access::UNORDERED_ACCESS), None];
        let GroupOutcome::Legal(entries) =
            legalise_group(group, Queue::Direct, &prior, &mut counters)
        else {
            panic!("a buffer group is known");
        };
        assert_eq!(
            entries[0].legalised.barrier,
            buffer(scope(0x01, 0x10), COPY_IN.0)
        );
        assert!(!entries[0].legalised.common_access_kept);
        // With nothing tracked, the access stays common: legal, and counted apart.
        assert_eq!(entries[1].legalised.barrier, buffer(default, COPY_IN.0));
        assert!(entries[1].legalised.common_access_kept);
        assert_eq!(counters.access_common_remapped, 1);
        assert_eq!(counters.access_common_kept, 1);
        // With no sync before, a common access becomes no access, tracked or not.
        let idle = texture((scope(0, 0), Layout::COMMON), COPY_IN);
        let out = legalise(idle, Queue::Direct, Some(Access::SHADER_RESOURCE));
        assert_eq!(
            out.barrier,
            texture((scope(0, NA), Layout::COMMON), COPY_IN)
        );
        assert!(out.repairs.contains(Repairs::ACCESS_COMMON_REMAPPED));
        // With a scope this module does not name, the common access is kept: the scope the
        // tracked access needs is not checked there.
        // (A depth-stencil layout is not a compute queue's, so the texture is on a direct one.)
        let ray = texture((scope(0x100, 0), Layout::DEPTH_STENCIL_WRITE), COPY_IN);
        let clear = buffer(scope(0x8000, 0), COPY_IN.0);
        for (input, prior, queue) in [
            (ray, Access::DEPTH_STENCIL_WRITE, Queue::Direct),
            (clear, Access::SHADER_RESOURCE, Queue::Direct),
            (clear, Access::SHADER_RESOURCE, Queue::Compute),
        ] {
            let out = legalise(input, queue, Some(prior));
            assert_eq!((out.barrier, out.repairs), (input, N), "{queue:?}");
            assert!(out.common_access_kept, "{queue:?}");
        }
        // A tracked graphics access before is still normalised on a compute queue.
        let on_compute = legalise(
            buffer(default, COPY_IN.0),
            Queue::Compute,
            Some(Access::VERTEX_BUFFER),
        );
        assert_eq!(on_compute.barrier, buffer(scope(0x01, NA), COPY_IN.0));
        assert!(on_compute.repairs.contains(Repairs::ACCESS_COMMON_REMAPPED));
        assert!(on_compute.repairs.contains(C));
    }

    #[test]
    fn the_pairs_of_section_4_3_are_enforced() {
        // An undefined layout before means no access before.
        let from_undefined = texture((scope(0x1000, 0x80), Layout::UNDEFINED), COPY_IN);
        let out = legalise(from_undefined, Queue::Direct, None);
        assert_eq!(
            out.barrier,
            texture((scope(0x1000, NA), Layout::UNDEFINED), COPY_IN)
        );
        assert_eq!(out.repairs, Repairs::PAIR_ENFORCED);
        // No sync means no access.
        let global = Barrier::Global(GlobalBarrier {
            before: scope(0, 0x80),
            after: scope(0x80, 0x10),
        });
        let out = legalise(global, Queue::Compute, None);
        let want = GlobalBarrier {
            before: scope(0, NA),
            after: scope(0x80, 0x10),
        };
        assert_eq!(out.barrier, Barrier::Global(want));
        // Discard only from the undefined layout.
        let mut discard = TextureBarrier {
            before: scope(0, NA),
            after: COPY_IN.0,
            layout_before: Layout::SHADER_RESOURCE,
            layout_after: Layout::COPY_DEST,
            discard: true,
        };
        let Barrier::Texture(out) =
            legalise(Barrier::Texture(discard), Queue::Direct, None).barrier
        else {
            panic!("a texture stays a texture");
        };
        assert!(!out.discard);
        discard.layout_before = Layout::UNDEFINED;
        let kept = legalise(Barrier::Texture(discard), Queue::Direct, None);
        assert_eq!((kept.barrier, kept.repairs), (Barrier::Texture(discard), N));
        // A buffer barrier covers the whole buffer.
        let part = Barrier::Buffer(BufferBarrier {
            before: COPY_IN.0,
            after: scope(0x1000, 0x80),
            offset: 256,
            size: 64,
        });
        let out = legalise(part, Queue::Direct, None);
        assert_eq!(out.barrier, buffer(COPY_IN.0, scope(0x1000, 0x80)));
        assert_eq!(out.repairs, Repairs::PAIR_ENFORCED);
    }

    #[test]
    fn an_unknown_group_type_is_reported_and_never_dropped() {
        let mut counters = Counters::default();
        let group = GameGroup::Unknown {
            group_type: 7,
            count: 3,
        };
        for queue in [Queue::Direct, Queue::Compute] {
            for first in [true, false] {
                let out = legalise_group(group.clone(), queue, &[], &mut counters);
                let want = GroupOutcome::Unknown {
                    group_type: 7,
                    count: 3,
                    first,
                };
                assert_eq!(out, want, "logged once per queue");
            }
        }
        assert_eq!(counters.unknown_group_type, 4);
        assert_eq!(counters.legaliser_adjustments, 0);
    }

    #[test]
    fn a_global_group_is_counted_and_legalised() {
        let mut counters = Counters::default();
        let all = GlobalBarrier {
            before: scope(0x1000, 0x10),
            after: scope(0x1000, 0x10),
        };
        let out = legalise_group(
            GameGroup::Global(vec![all]),
            Queue::Compute,
            &[],
            &mut counters,
        );
        let GroupOutcome::Legal(entries) = out else {
            panic!("a global group is known");
        };
        assert_eq!(entries[0].legalised.barrier, Barrier::Global(all));
        assert_eq!(counters.global_groups, 1);
        assert_eq!(GROUP_GLOBAL, 0);
    }

    #[test]
    fn a_repaired_barrier_is_logged_once_per_queue() {
        let mut counters = Counters::default();
        let e4_0x11 = TextureBarrier {
            before: COPY_IN.0,
            after: scope(0x20, 0x40),
            layout_before: Layout::COPY_DEST,
            layout_after: Layout::COMMON,
            discard: false,
        };
        let firsts = |counters: &mut Counters, queue| {
            let group = GameGroup::Texture(vec![e4_0x11, e4_0x11]);
            match legalise_group(group, queue, &[], counters) {
                GroupOutcome::Legal(entries) => entries.iter().map(|e| e.first).collect::<Vec<_>>(),
                GroupOutcome::Unknown { .. } => panic!("a texture group is known"),
            }
        };
        assert_eq!(firsts(&mut counters, Queue::Direct), [true, false]);
        assert_eq!(firsts(&mut counters, Queue::Direct), [false, false]);
        assert_eq!(firsts(&mut counters, Queue::Compute), [true, false]);
        assert_eq!(counters.depth_layout_repaired, 4);
        assert_eq!(counters.compute_queue_normalised, 2);
        // A legal barrier is never logged.
        let legal = GameGroup::Buffer(vec![BufferBarrier {
            before: COPY_IN.0,
            after: scope(0x1000, 0x80),
            offset: 0,
            size: u64::MAX,
        }]);
        let GroupOutcome::Legal(entries) = legalise_group(legal, Queue::Direct, &[], &mut counters)
        else {
            panic!("a buffer group is known");
        };
        assert!(!entries[0].first);
    }

    #[test]
    fn the_counters_carry_the_names_of_the_spec() {
        let names: Vec<&str> = Counters::default()
            .named()
            .iter()
            .map(|(n, _)| *n)
            .collect();
        for name in [
            "barrier_compute_queue_normalised",
            "barrier_depth_layout_repaired",
            "barrier_access_common_remapped",
            "barrier_access_common_kept",
            "barrier_sync_widened",
            "barrier_legaliser_adjustments",
            "barrier_global_groups",
            "barrier_unknown_group_type",
        ] {
            assert!(names.contains(&name), "{name}");
        }
    }

    #[test]
    fn with_both_layouts_undefined_a_texture_barrier_keeps_its_accesses() {
        // A memory-only barrier: the write is flushed for the read.
        let memory = texture(
            (scope(0x1000, 0x10), Layout::UNDEFINED),
            (scope(0x1000, 0x80), Layout::UNDEFINED),
        );
        for queue in [Queue::Direct, Queue::Compute] {
            let out = legalise(memory, queue, None);
            assert_eq!((out.barrier, out.repairs), (memory, N), "{queue:?}");
        }
        // Undefined on one side only: that side has no access.
        let one = texture(
            (scope(0x1000, 0x10), Layout::UNDEFINED),
            (scope(0x1000, 0x80), Layout::SHADER_RESOURCE),
        );
        let out = legalise(one, Queue::Direct, None);
        assert_eq!(
            out.barrier,
            texture(
                (scope(0x1000, NA), Layout::UNDEFINED),
                (scope(0x1000, 0x80), Layout::SHADER_RESOURCE)
            )
        );
        assert_eq!(out.repairs, Repairs::PAIR_ENFORCED);
    }

    #[test]
    fn an_access_without_a_sync_of_its_own_gets_one_and_is_counted() {
        let mut counters = Counters::default();
        // A depth read with all shading only: the depth-stencil scope is added.
        let read = TextureBarrier {
            before: COPY_IN.0,
            after: scope(0x1000, 0x40),
            layout_before: Layout::COPY_DEST,
            layout_after: Layout::DEPTH_STENCIL_READ,
            discard: false,
        };
        let GroupOutcome::Legal(entries) = legalise_group(
            GameGroup::Texture(vec![read]),
            Queue::Direct,
            &[],
            &mut counters,
        ) else {
            panic!("a texture group is known");
        };
        let Barrier::Texture(out) = entries[0].legalised.barrier else {
            panic!("a texture stays a texture");
        };
        assert_eq!(out.after, scope(0x1020, 0x40));
        assert_eq!(entries[0].legalised.repairs, S);
        assert_eq!(counters.sync_widened, 1);
        // On a compute queue, shading work is compute shading.
        let uav = buffer(COPY_IN.0, scope(0x200, 0x10));
        let out = legalise(uav, Queue::Compute, None);
        assert_eq!(out.barrier, buffer(COPY_IN.0, scope(0x280, 0x10)));
        // A sync that covers the access is left alone.
        let all = buffer(COPY_IN.0, scope(0x01, 0x40 | 0x80));
        assert_eq!(legalise(all, Queue::Direct, None).repairs, N);
    }

    #[test]
    fn a_tracked_access_the_layout_before_does_not_allow_is_not_taken() {
        let default = (scope(0x01, 0x00), Layout::COMMON);
        // The common layout allows a shader read, not a render target or a depth write.
        let out = legalise(
            texture(default, COPY_IN),
            Queue::Direct,
            Some(Access::SHADER_RESOURCE),
        );
        assert_eq!(
            out.barrier,
            texture((scope(0x01, 0x80), Layout::COMMON), COPY_IN)
        );
        for prior in [Access::RENDER_TARGET, Access::DEPTH_STENCIL_WRITE] {
            let out = legalise(texture(default, COPY_IN), Queue::Direct, Some(prior));
            assert_eq!((out.barrier, out.repairs), (texture(default, COPY_IN), N));
            assert!(out.common_access_kept, "{prior:?}");
        }
        // No access is allowed with any layout, so a tracked one is taken, as on a buffer.
        let out = legalise(
            texture(default, COPY_IN),
            Queue::Direct,
            Some(Access::NO_ACCESS),
        );
        assert_eq!(
            (out.barrier, out.repairs),
            (
                texture((scope(0x01, NA), Layout::COMMON), COPY_IN),
                Repairs::ACCESS_COMMON_REMAPPED
            )
        );
        assert!(!out.common_access_kept);
        // From an undefined layout the access is none, so nothing is taken or kept.
        let from_undefined = texture((scope(0x01, 0x00), Layout::UNDEFINED), COPY_IN);
        for prior in [None, Some(Access::SHADER_RESOURCE)] {
            let out = legalise(from_undefined, Queue::Direct, prior);
            assert_eq!(
                out.barrier,
                texture((scope(0x01, NA), Layout::UNDEFINED), COPY_IN)
            );
            assert_eq!(out.repairs, Repairs::PAIR_ENFORCED, "{prior:?}");
            assert!(!out.common_access_kept, "{prior:?}");
        }
        // Into an undefined layout, the side before keeps its own rule: the tracked access
        // is taken if the layout before allows it.
        let discard_after = (scope(0x01, NA), Layout::UNDEFINED);
        let out = legalise(
            texture(default, discard_after),
            Queue::Direct,
            Some(Access::SHADER_RESOURCE),
        );
        assert_eq!(
            (out.barrier, out.repairs),
            (
                texture((scope(0x01, 0x80), Layout::COMMON), discard_after),
                Repairs::ACCESS_COMMON_REMAPPED
            )
        );
    }

    #[test]
    fn direct_queue_layouts_on_a_compute_queue_keep_their_accesses() {
        let uav = texture(
            (scope(0x80, 0x10), Layout::DIRECT_QUEUE_UNORDERED_ACCESS),
            COPY_IN,
        );
        let out = legalise(uav, Queue::Compute, None);
        assert_eq!(
            out.barrier,
            texture((scope(0x80, 0x10), Layout::UNORDERED_ACCESS), COPY_IN)
        );
        assert_eq!(out.repairs, C.with(Repairs::LAYOUT_BEFORE_REWRITTEN));
        // The queue-neutral layouts are legal on both queues: a direct queue leaves them as is.
        for (direct, neutral) in [
            (
                Layout::DIRECT_QUEUE_SHADER_RESOURCE,
                Layout::SHADER_RESOURCE,
            ),
            (Layout::DIRECT_QUEUE_COPY_SOURCE, Layout::COPY_SOURCE),
            (Layout::DIRECT_QUEUE_COPY_DEST, Layout::COPY_DEST),
        ] {
            assert_eq!(direct.on_compute_queue(false), Some(neutral));
            assert_eq!(neutral.on_compute_queue(false), None);
        }
        // No queue-neutral layout allows the direct queue's common accesses.
        assert_eq!(
            Layout::DIRECT_QUEUE_COMMON.on_compute_queue(false),
            Some(Layout::COMPUTE_QUEUE_COMMON)
        );
        // `0x1f` is accessible on a compute queue: only a transition of it is replaced.
        let read = (
            scope(0x80, 0x80),
            Layout::DIRECT_QUEUE_GENERIC_READ_COMPUTE_QUEUE_ACCESSIBLE,
        );
        let out = legalise(texture(read, read), Queue::Compute, None);
        assert_eq!((out.barrier, out.repairs), (texture(read, read), N));
    }

    #[test]
    fn a_buffer_barrier_is_logged_once_whatever_its_range() {
        let mut counters = Counters::default();
        let part = |offset| BufferBarrier {
            before: COPY_IN.0,
            after: scope(0x1000, 0x80),
            offset,
            size: 64,
        };
        let group = GameGroup::Buffer(vec![part(0), part(256), part(512)]);
        let GroupOutcome::Legal(entries) = legalise_group(group, Queue::Direct, &[], &mut counters)
        else {
            panic!("a buffer group is known");
        };
        let firsts: Vec<bool> = entries.iter().map(|e| e.first).collect();
        assert_eq!(firsts, [true, false, false]);
    }

    /// Checks one side of an output against the rules this module enforces.
    fn obeys(scope: Scope, undefined_alone: bool, queue: Queue) -> Result<(), &'static str> {
        if scope.sync == SyncScope::NONE && scope.access != Access::NO_ACCESS {
            return Err("no sync with an access");
        }
        if undefined_alone && scope.access != Access::NO_ACCESS {
            return Err("a one-sided undefined layout with an access");
        }
        let access = if scope.access == Access::NO_ACCESS {
            0
        } else {
            scope.access.0
        };
        if scope.sync.0 & !SyncScope::NAMED == 0 {
            for (bit, compatible, _) in Access::SYNC_OF {
                if access & bit != 0 && scope.sync.0 & compatible == 0 {
                    return Err("an access with none of its sync scopes");
                }
            }
        }
        if queue == Queue::Compute
            && (access & Access::GRAPHICS_ONLY != 0 || scope.sync.0 & SyncScope::GRAPHICS_ONLY != 0)
        {
            return Err("graphics work on a compute queue");
        }
        Ok(())
    }

    #[test]
    fn every_combination_comes_out_obeying_the_rules_and_stays_put() {
        let syncs = [
            0, 0x1, 0x2, 0x4, 0x8, 0x10, 0x20, 0x40, 0x80, 0x200, 0x800, 0x1000, 0x1020, 0x88,
            0x100, 0x8000,
        ];
        let accesses = [
            0, NA, 0x1, 0x2, 0x4, 0x8, 0x10, 0x20, 0x40, 0x80, 0x200, 0x400, 0x800, 0x1_0000, 0xc0,
            0x60, 0x84,
        ];
        let layouts = [
            UNDEF, 0x0, 0x1, 0x2, 0x3, 0x4, 0x5, 0x6, 0x7, 0x8, 0xb, 0x12, 0x13, 0x14, 0x15, 0x16,
            0x17, 0x18, 0x1a, 0x1f,
        ];
        let mut checked = 0usize;
        for queue in [Queue::Direct, Queue::Compute] {
            for prior in [
                None,
                Some(Access::SHADER_RESOURCE),
                Some(Access::UNORDERED_ACCESS),
            ] {
                for &s in &syncs {
                    for &a in &accesses {
                        for &l in &layouts {
                            let side = (scope(s, a), Layout(l));
                            let others = [COPY_IN, (scope(0x1000, 0x10), Layout(UNDEF))];
                            for other in others {
                                for input in [texture(side, other), texture(other, side)] {
                                    let once = legalise(input, queue, prior);
                                    let twice = legalise(once.barrier, queue, prior);
                                    assert_eq!(twice.barrier, once.barrier, "{input:?} {queue:?}");
                                    assert!(twice.repairs.is_empty(), "{input:?} {queue:?}");
                                    let Barrier::Texture(b) = once.barrier else {
                                        panic!("a texture stays a texture");
                                    };
                                    let alone = (b.layout_before == Layout::UNDEFINED)
                                        != (b.layout_after == Layout::UNDEFINED);
                                    for (scope, layout) in
                                        [(b.before, b.layout_before), (b.after, b.layout_after)]
                                    {
                                        let undefined_alone = alone && layout == Layout::UNDEFINED;
                                        if let Err(why) = obeys(scope, undefined_alone, queue) {
                                            panic!("{why}: {input:?} -> {b:?} {queue:?}");
                                        }
                                        if queue == Queue::Compute {
                                            let transition = b.layout_before != b.layout_after;
                                            assert_eq!(
                                                layout.on_compute_queue(transition),
                                                None,
                                                "{b:?}"
                                            );
                                        }
                                    }
                                    checked += 1;
                                }
                            }
                        }
                    }
                }
            }
        }
        assert_eq!(
            checked,
            2 * 3 * syncs.len() * accesses.len() * layouts.len() * 4
        );
    }
}
