//! What to copy from the engine's context at each draw (pieces P37 and P56, part of N2 and N6;
//! porto#535 and porto#563).
//!
//! The merged decoders ask for their bytes in two ways. [`render_targets`] and
//! [`viewport_scissor`] read a whole context, about 75 KB, by offset. [`input_assembly`] and
//! [`output_state`] read a [`Window`] of it, and the engine objects it points to through
//! [`Fetch`]. A [`Snapshot`] serves all four from one copy: for a dirty word, the context ranges
//! the decoders read, joined, and the objects those ranges point to.
//!
//! **This piece reads nothing itself.** Every byte, the context's included, comes from the
//! caller's [`Fetch`], the checked copy of spec `final-hooks-and-engine-model` §4.3. A context
//! range it cannot give is an [`Error`]. An object it cannot give is left out, and the decoder
//! that needs it returns its own [`Unfetched`], as it does from the full bytes: never zeros.
//!
//! **The ranges come from the decoders' own layouts** ([`Layouts`]), so a moved field moves the
//! copy with it. The window decoders get exactly the span their fields need for the dirty word.
//! The whole-context decoders get their `_with` forms, with a layout moved to where each field
//! sits in the copy; a field that was not copied is moved past its end, so reading it is a
//! [`ShortRead`]. A decoder that read a field its layout does not name would get an error here
//! and a value from the full bytes: the comparison test is what catches that.
//!
//! **The writes too (P56).** [`flush_writes`] turns a flush into the writes it makes on the
//! context, from an [`flush_writes::Image`] of it. The copy also holds every context field it
//! reads, at its own offsets ([`flush_writes::at`]): [`Snapshot::context_image`] hands them over
//! for the state flush, the root flush, [`flush_writes::after_draw`] and
//! [`flush_writes::draw_goes_ahead`], and [`Buffer::take_compute`] copies what the compute flush
//! on the graphics context and [`flush_writes::after_dispatch`] read. A field whose reading
//! depends on the context's own values (the pipeline block, entered by the override; a root
//! group with no cached table) is copied every time. The inputs `flush_writes` takes from the
//! game's objects (the pipelines, the pixel shader's flag, the programs and their groups, the
//! targets' trackers) are not copied here: they come from P03's and P38's decoders.
//!
//! Not here: P03's decoders (they join when they merge), the dirty word itself (P25), and the
//! list's acquisition: a draw entered with no command list is an error.

use porto_types::GameAddress;

use crate::flush_writes::{self, at};
use crate::input_assembly::{self, Fetch, Unfetched, VERTEX_SLOTS, Window};
use crate::output_state;
use crate::reader::{Reader, ShortRead};
use crate::render_targets::{self, RenderTargetsError, RenderTargetsFlush, ViewRecord};
use crate::viewport_scissor::{self, ViewportScissorFlush};

/// Where every field a snapshot copies is: the decoders' own layouts, and the command list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layouts {
    /// The current command list (`u64`, 0 for none; holder `+0x48`, E2d §3, A).
    pub command_list: usize,
    pub render_targets: render_targets::ContextLayout,
    pub view_record: render_targets::ViewRecordLayout,
    pub viewport_scissor: viewport_scissor::ContextLayout,
    pub input_assembly: input_assembly::Layout,
    pub output_state: output_state::Layout,
}

/// Build 1.0.2.1.
pub const BUILD_1_0_2_1: Layouts = Layouts {
    command_list: 0x127c8,
    render_targets: render_targets::ContextLayout::BUILD_1_0_2_1,
    view_record: render_targets::ViewRecordLayout::BUILD_1_0_2_1,
    viewport_scissor: viewport_scissor::ContextLayout::BUILD_1_0_2_1,
    input_assembly: input_assembly::BUILD_1_0_2_1,
    output_state: output_state::BUILD_1_0_2_1,
};

/// The bits that make the output-state flush look at the depth bounds.
const DEPTH_BOUNDS_BITS: u64 = output_state::DEPTH_BOUNDS_DIRTY
    | output_state::DEPTH_STATE_DIRTY
    | output_state::TARGETS_DIRTY;

/// The table groups of a root flush (`flush_writes` takes `&[Group; 4]`).
const ROOT_GROUPS: usize = 4;

/// The context fields `flush_writes` reads for a draw whatever its dirty word: the topology and
/// the shading rate with their shadows; the pipeline block's override, entry cache, slot `0x470`
/// mask and the pixel shader's depth order (the block is entered by the override as well as by
/// its bits); the pipeline-object cache (`draw_goes_ahead`); and the root flush's overrides and
/// table caches (a group with no cached table is rebuilt whatever the bits say).
///
/// A new context read in `flush_writes` needs a row here or in one of the three tables below:
/// the random comparison finds a missing row only when one of its worlds reaches that read.
const DRAW_ALWAYS: [(u32, usize); 11] = [
    (at::TOPOLOGY, 1),
    (at::TOPOLOGY_SHADOW, 1),
    (at::SHADING_RATE, 4),
    (at::SHADING_RATE_SHADOW, 4),
    (at::PSO_OVERRIDE, 8),
    (at::PSO_ENTRY_CACHE, 8),
    (at::SLOT_470, 8),
    (at::PS_DEPTH_ORDER, 1),
    (at::PSO_OBJECT_CACHE, 8),
    (at::STAGE_OVERRIDES, 8 * ROOT_GROUPS),
    (at::STAGE_TABLES, 8 * ROOT_GROUPS),
];

/// The fields it reads for a draw only under some bits of the lower word: the slot `0x470`
/// shadow (21), the stencil reference (25), the blend factor (26), the target block (20, 22),
/// the depth bounds (20, 22, 30), the scissor (27, 28), the viewport (27), and the upper half
/// `after_draw` puts the root bits back into. The shadow is the context's only when the word
/// comes with bit 21: the pipeline block that injects the bit writes the shadow first, so the
/// bit's read then sees that write.
const DRAW_BY_BITS: [(u64, u32, usize); 10] = [
    (1 << 21, at::SLOT_470_SHADOW, 8),
    (1 << 25, at::STENCIL_REF, 4),
    (1 << 26, at::BLEND_FACTOR, 16),
    (0x50_0000, at::TRACKING, 1),
    (0x50_0000, at::DEPTH_STENCIL_ID, 2),
    (0x4050_0000, at::DEPTH_BOUNDS, 8),
    (0x4050_0000, at::DEPTH_BOUNDS_SHADOW, 8),
    (0x1800_0000, at::SCISSOR, 16),
    (1 << 27, at::VIEWPORT, 24),
    (flush_writes::ROOT_RESTORE, at::DIRTY_HIGH, 8),
];

/// The fields the compute flush on the graphics context reads whatever its upper word: the
/// pipeline and root-signature caches decide what it does, and a group with no cached table is
/// rebuilt; the upper half holds the byte a root-signature change ORs into.
const COMPUTE_ALWAYS: [(u32, usize); 5] = [
    (at::PSO_OBJECT_CACHE, 8),
    (at::ROOT_SIGNATURE_CACHE, 8),
    (at::STAGE_OVERRIDES, 8 * ROOT_GROUPS),
    (at::COMPUTE_TABLES, 8 * ROOT_GROUPS),
    (at::DIRTY_HIGH, 8),
];

/// The lower half, which `after_dispatch` reads when the upper word had a root bit.
const COMPUTE_BY_BITS: [(u64, u32, usize); 1] = [(flush_writes::ROOT_RESTORE, at::DIRTY_LOW, 8)];

/// Why a draw's context was not copied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// No command list is bound. The flush then acquires one first, and the acquisition resets
    /// the cached state and the dirty bits in the middle of it (E2e §3, E2f), so the decoders do
    /// not describe that flush.
    NoCommandList,
    /// Context bytes the caller could not give.
    Context(Unfetched),
    /// A context offset past the end of the address space.
    Address { offset: usize },
}

/// Why a view record was not decoded from a snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewError {
    Unfetched(Unfetched),
    Decode(RenderTargetsError),
}

/// `[start, end)` of the context; empty when `start >= end`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Range {
    start: usize,
    end: usize,
}

impl Range {
    const EMPTY: Range = Range {
        start: usize::MAX,
        end: 0,
    };

    fn field(offset: usize, len: usize) -> Range {
        Range {
            start: offset,
            end: offset.saturating_add(len),
        }
    }

    fn join(self, other: Range) -> Range {
        Range {
            start: self.start.min(other.start),
            end: self.end.max(other.end),
        }
    }

    fn is_empty(self) -> bool {
        self.start >= self.end
    }
}

/// Context bytes `[offset, offset + len)`, copied at `pos`.
#[derive(Clone, Copy, Debug)]
struct Span {
    offset: usize,
    len: usize,
    pos: usize,
}

/// The `len` bytes at game address `at`, copied at `pos`.
#[derive(Clone, Copy, Debug)]
struct Object {
    at: u64,
    len: usize,
    pos: usize,
}

/// A window decoder's span: context offset `start`, `len` bytes copied at `pos`.
#[derive(Clone, Copy, Debug)]
struct Placed {
    start: usize,
    pos: usize,
    len: usize,
}

/// The storage the snapshots are copied into. It keeps its capacity from draw to draw.
#[derive(Debug, Default)]
pub struct Buffer {
    bytes: Vec<u8>,
    wanted: Vec<Range>,
    spans: Vec<Span>,
    objects: Vec<Object>,
}

/// What the merged decoders read for one draw, copied. Built by [`Buffer::take`].
#[derive(Clone, Copy, Debug)]
pub struct Snapshot<'a> {
    layouts: &'a Layouts,
    bytes: &'a [u8],
    spans: &'a [Span],
    context_len: usize,
    objects: &'a [Object],
    image: GameAddress,
    dirty: u64,
    command_list: GameAddress,
    targets: [usize; 4],
    viewport: usize,
    input_assembly: Placed,
    output_state: Placed,
}

/// What the compute flush on the graphics context and its caller read, copied. Built by
/// [`Buffer::take_compute`].
#[derive(Clone, Copy, Debug)]
pub struct ComputeSnapshot<'a> {
    bytes: &'a [u8],
    spans: &'a [Span],
    dirty: u64,
    command_list: GameAddress,
}

/// The input-assembly flush's context fields for `dirty`.
fn input_assembly_range(layout: &input_assembly::Layout, dirty: u64) -> Range {
    let mut range = Range::field(layout.topology, 1).join(Range::field(layout.topology_shadow, 1));
    if dirty & input_assembly::INDEX_DIRTY != 0 {
        range = range.join(Range::field(layout.index, 8));
    }
    if dirty & input_assembly::VERTEX_DIRTY != 0 {
        range = range
            .join(Range::field(layout.vertex_count, 4))
            .join(Range::field(layout.vertex_slots, 8 * VERTEX_SLOTS))
            .join(Range::field(layout.vertex_words, 8 * VERTEX_SLOTS));
    }
    range
}

/// The output-state flush's context fields for `dirty`.
fn output_state_range(layout: &output_state::Layout, dirty: u64) -> Range {
    let mut range = Range::EMPTY;
    if dirty & output_state::BLEND_FACTOR_DIRTY != 0 {
        range = range.join(Range::field(layout.blend_factor, 16));
    }
    if dirty & output_state::STENCIL_REF_DIRTY != 0 {
        range = range.join(Range::field(layout.stencil_ref, 4));
    }
    if dirty & DEPTH_BOUNDS_BITS != 0 {
        range = range
            .join(Range::field(layout.depth_stencil, 2))
            .join(Range::field(layout.depth_bounds, 8))
            .join(Range::field(layout.depth_bounds_shadow, 8));
    }
    range
}

/// How many bytes of a view record the decoder reads.
fn view_record_len(layout: &render_targets::ViewRecordLayout) -> usize {
    layout
        .fields()
        .iter()
        .map(|f| f.offset.saturating_add(f.size))
        .max()
        .unwrap_or(0)
}

/// Where context bytes `[offset, offset + len)` were copied.
fn place(spans: &[Span], offset: usize, len: usize) -> Option<usize> {
    spans.iter().find_map(|s| {
        let from = offset.checked_sub(s.offset)?;
        (from.checked_add(len)? <= s.len).then_some(s.pos + from)
    })
}

fn read<const N: usize>(bytes: &[u8], spans: &[Span], offset: usize) -> Option<[u8; N]> {
    let pos = place(spans, offset, N)?;
    bytes.get(pos..)?.first_chunk().copied()
}

/// Where the object bytes `[at, at + len)` were copied. A draw copies at most 44 objects (9 view
/// records, 33 buffer objects, the depth-stencil pointer and entry), so a linear search.
fn find(objects: &[Object], at: u64, len: usize) -> Option<usize> {
    objects.iter().find_map(|o| {
        let from = usize::try_from(at.checked_sub(o.at)?).ok()?;
        (from.checked_add(len)? <= o.len).then_some(o.pos + from)
    })
}

/// Appends the first `len` bytes of `from`; on a short reader, appends nothing.
fn append(out: &mut Vec<u8>, from: &Reader<'_>, len: usize) -> bool {
    let start = out.len();
    let mut at = 0;
    while at < len {
        let read = if len - at >= 8 {
            from.bytes::<8>(at)
                .map(|b| out.extend_from_slice(&b))
                .map(|()| 8)
        } else {
            from.u8(at).map(|b| out.push(b)).map(|()| 1)
        };
        match read {
            Ok(step) => at += step,
            Err(_) => {
                out.truncate(start);
                return false;
            }
        }
    }
    true
}

/// Copies an object once; `None` when the caller cannot give it. Only a copied object is kept, so
/// an object the caller could not give is asked for again where it is reached again, and fails the
/// same way.
fn copy_object(
    source: &dyn Fetch,
    bytes: &mut Vec<u8>,
    objects: &mut Vec<Object>,
    at: u64,
    len: usize,
) -> Option<usize> {
    if let Some(pos) = find(objects, at, len) {
        return Some(pos);
    }
    let reader = source.fetch(GameAddress(at), len)?;
    let pos = bytes.len();
    if !append(bytes, &reader, len) {
        return None;
    }
    objects.push(Object { at, len, pos });
    Some(pos)
}

/// Pushes `always`, and each of `by_bits` whose bits meet `dirty`.
fn push_fields(
    wanted: &mut Vec<Range>,
    always: &[(u32, usize)],
    by_bits: &[(u64, u32, usize)],
    dirty: u64,
) {
    for &(offset, len) in always {
        wanted.push(Range::field(offset as usize, len));
    }
    for &(bits, offset, len) in by_bits {
        if dirty & bits != 0 {
            wanted.push(Range::field(offset as usize, len));
        }
    }
}

/// Sorts `wanted`, joins it, and copies each range from the context at `context`.
///
/// Overlapping or touching ranges are joined; a gap is not copied, since nothing reads it.
fn copy_ranges(
    source: &dyn Fetch,
    context: GameAddress,
    wanted: &mut [Range],
    bytes: &mut Vec<u8>,
    spans: &mut Vec<Span>,
) -> Result<(), Error> {
    wanted.sort_unstable_by_key(|r| r.start);
    let mut next = 0;
    while next < wanted.len() {
        let mut range = wanted[next];
        next += 1;
        while next < wanted.len() && wanted[next].start <= range.end {
            range.end = range.end.max(wanted[next].end);
            next += 1;
        }
        let len = range.end - range.start;
        let at = u64::try_from(range.start)
            .ok()
            .and_then(|offset| context.0.checked_add(offset))
            .ok_or(Error::Address {
                offset: range.start,
            })?;
        let unfetched = Error::Context(Unfetched {
            at: GameAddress(at),
            len,
        });
        let reader = source.fetch(GameAddress(at), len).ok_or(unfetched)?;
        let pos = bytes.len();
        if !append(bytes, &reader, len) {
            return Err(unfetched);
        }
        spans.push(Span {
            offset: range.start,
            len,
            pos,
        });
    }
    Ok(())
}

/// The command list at `offset` of the copy; 0 is [`Error::NoCommandList`].
fn bound_list(bytes: &[u8], spans: &[Span], offset: usize) -> Result<GameAddress, Error> {
    match read::<8>(bytes, spans, offset).map(u64::from_le_bytes) {
        Some(list) if list != 0 => Ok(GameAddress(list)),
        _ => Err(Error::NoCommandList),
    }
}

/// The copied context ranges as a [`flush_writes::Image`]: each copied byte at its offset.
fn context_image(bytes: &[u8], spans: &[Span]) -> flush_writes::Image {
    let mut image = flush_writes::Image::new();
    for span in spans {
        if let Ok(offset) = u32::try_from(span.offset) {
            image.set(offset, &bytes[span.pos..span.pos + span.len]);
        }
    }
    image
}

impl Buffer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Copies what the merged decoders read for a state flush entered with the low dirty word
    /// `dirty`, from the context at `context`, in an executable loaded at `image`.
    ///
    /// **Take it at the state flush's hook entry,** with the dirty word that flush is entered
    /// with, not at the draw's entry. For a fan (topology 6) or a quad list (`0x13`), `gfx_draw`
    /// puts a static index buffer in the context's index field before it flushes, and puts the
    /// engine's back afterwards (spec `final-hooks-and-engine-model` §4.4, E2c, A). A snapshot
    /// taken at the draw's entry would copy the engine's index buffer, not the one the flush
    /// sends.
    ///
    /// Copied: the command list's pointer, the render targets' two block flags, the viewport's
    /// live window, the topology and its shadow, and per dirty bit the fields its decoder reads;
    /// with them, the fields `flush_writes` reads for a draw (`DRAW_ALWAYS`, `DRAW_BY_BITS`);
    /// all joined into ranges. Then the objects they point to: the view records of the bound
    /// targets, the index and vertex buffer objects, and the active depth-stencil entry with its
    /// pointer.
    pub fn take<'a>(
        &'a mut self,
        source: &dyn Fetch,
        layouts: &'a Layouts,
        context: GameAddress,
        image: GameAddress,
        dirty: u64,
    ) -> Result<Snapshot<'a>, Error> {
        let Buffer {
            bytes,
            wanted,
            spans,
            objects,
        } = self;
        bytes.clear();
        wanted.clear();
        spans.clear();
        objects.clear();

        let targets = &layouts.render_targets;
        let entered = dirty & render_targets::ENTER_MASK != 0;
        let assembly = input_assembly_range(&layouts.input_assembly, dirty);
        let output = output_state_range(&layouts.output_state, dirty);
        wanted.push(Range::field(layouts.command_list, 8));
        wanted.push(Range::field(
            targets.tracking_enabled.offset,
            targets.tracking_enabled.size,
        ));
        wanted.push(Range::field(
            targets.transitioned_flag.offset,
            targets.transitioned_flag.size,
        ));
        if entered {
            wanted.push(Range::field(
                targets.window_base,
                render_targets::WINDOW_LEN,
            ));
            wanted.push(Range::field(targets.ds_id.offset, targets.ds_id.size));
        }
        wanted.push(Range::field(
            layouts.viewport_scissor.live_base,
            viewport_scissor::LIVE_WINDOW_LEN,
        ));
        wanted.push(assembly);
        push_fields(wanted, &DRAW_ALWAYS, &DRAW_BY_BITS, dirty);
        // With none of its bits, the output state reads nothing: `Range::EMPTY` starts past its
        // end, and its length would underflow.
        if !output.is_empty() {
            wanted.push(output);
        }

        copy_ranges(source, context, wanted, bytes, spans)?;
        let context_len = bytes.len();

        let list = bound_list(bytes, spans, layouts.command_list)?;

        if entered
            && let Some(pos) = place(spans, targets.window_base, render_targets::WINDOW_LEN)
            && let Ok(window) = render_targets::decode_window_with(
                &bytes[pos..pos + render_targets::WINDOW_LEN],
                &targets.window,
            )
        {
            let len = view_record_len(&layouts.view_record);
            for view in window.active_colour_views().chain(window.depth_view()) {
                copy_object(source, bytes, objects, view.0, len);
            }
        }

        let assembly_layout = &layouts.input_assembly;
        if dirty & input_assembly::INDEX_DIRTY != 0
            && let Some(at) = read::<8>(bytes, spans, assembly_layout.index).map(u64::from_le_bytes)
            && at != 0
        {
            copy_object(source, bytes, objects, at, assembly_layout.object_len);
        }
        if dirty & input_assembly::VERTEX_DIRTY != 0
            && let Some(count) =
                read::<4>(bytes, spans, assembly_layout.vertex_count).map(u32::from_le_bytes)
            && count as usize <= VERTEX_SLOTS
        {
            for slot in 0..count as usize {
                let field = assembly_layout.vertex_slots + 8 * slot;
                if let Some(at) = read::<8>(bytes, spans, field).map(u64::from_le_bytes)
                    && at != 0
                {
                    copy_object(source, bytes, objects, at, assembly_layout.object_len);
                }
            }
        }

        let output_layout = &layouts.output_state;
        if dirty & DEPTH_BOUNDS_BITS != 0
            && let Some(index) =
                read::<2>(bytes, spans, output_layout.depth_stencil).map(u16::from_le_bytes)
        {
            let pointer = image
                .0
                .wrapping_add(output_layout.depth_stencil_entries)
                .wrapping_add(8 * u64::from(index));
            if let Some(pos) = copy_object(source, bytes, objects, pointer, 8)
                && let Some(entry) = bytes[pos..].first_chunk().copied().map(u64::from_le_bytes)
            {
                let len = output_layout.depth_bounds_enable + 4;
                copy_object(source, bytes, objects, entry, len);
            }
        }

        let moved = |offset: usize, len: usize| place(spans, offset, len).unwrap_or(usize::MAX);
        let placed = |range: Range, otherwise: usize| {
            let len = range.end.saturating_sub(range.start);
            match place(spans, range.start, len) {
                Some(pos) if len > 0 => Placed {
                    start: range.start,
                    pos,
                    len,
                },
                _ => Placed {
                    start: otherwise,
                    pos: 0,
                    len: 0,
                },
            }
        };
        let targets_at = [
            moved(targets.window_base, render_targets::WINDOW_LEN),
            moved(targets.ds_id.offset, targets.ds_id.size),
            moved(
                targets.tracking_enabled.offset,
                targets.tracking_enabled.size,
            ),
            moved(
                targets.transitioned_flag.offset,
                targets.transitioned_flag.size,
            ),
        ];
        let viewport = moved(
            layouts.viewport_scissor.live_base,
            viewport_scissor::LIVE_WINDOW_LEN,
        );
        let input_assembly = placed(assembly, assembly_layout.window.0);
        let output_state = placed(output, output_layout.window.0);

        let bytes: &'a Vec<u8> = bytes;
        let objects: &'a Vec<Object> = objects;
        let spans: &'a Vec<Span> = spans;
        Ok(Snapshot {
            layouts,
            bytes,
            spans,
            context_len,
            objects,
            image,
            dirty,
            command_list: list,
            targets: targets_at,
            viewport,
            input_assembly,
            output_state,
        })
    }

    /// Copies what the compute flush on the graphics context reads, and what its caller reads
    /// after it ([`flush_writes::compute_flush_on_graphics`], [`flush_writes::after_dispatch`]),
    /// for that flush entered with the upper dirty word `dirty_hi`. Take it at that flush's
    /// hook entry. Copied: the command list's pointer, and the fields of `COMPUTE_ALWAYS` and
    /// `COMPUTE_BY_BITS`, joined into ranges. It copies no object.
    pub fn take_compute<'a>(
        &'a mut self,
        source: &dyn Fetch,
        layouts: &'a Layouts,
        context: GameAddress,
        dirty_hi: u64,
    ) -> Result<ComputeSnapshot<'a>, Error> {
        let Buffer {
            bytes,
            wanted,
            spans,
            objects,
        } = self;
        bytes.clear();
        wanted.clear();
        spans.clear();
        objects.clear();
        wanted.push(Range::field(layouts.command_list, 8));
        push_fields(wanted, &COMPUTE_ALWAYS, &COMPUTE_BY_BITS, dirty_hi);
        copy_ranges(source, context, wanted, bytes, spans)?;
        let command_list = bound_list(bytes, spans, layouts.command_list)?;
        let bytes: &'a Vec<u8> = bytes;
        let spans: &'a Vec<Span> = spans;
        Ok(ComputeSnapshot {
            bytes,
            spans,
            dirty: dirty_hi,
            command_list,
        })
    }
}

impl<'a> Snapshot<'a> {
    /// The low dirty word the draw entered with.
    pub fn dirty(&self) -> u64 {
        self.dirty
    }

    /// The bound command list.
    pub fn command_list(&self) -> GameAddress {
        self.command_list
    }

    /// Bytes copied from the context.
    pub fn context_len(&self) -> usize {
        self.context_len
    }

    /// Bytes copied from the objects the context points to.
    pub fn object_len(&self) -> usize {
        self.bytes.len() - self.context_len
    }

    /// The copied context as a [`flush_writes::Image`], for [`flush_writes::graphics_state_flush`],
    /// [`flush_writes::graphics_root_flush`], [`flush_writes::after_draw`] and
    /// [`flush_writes::draw_goes_ahead`]. It holds the copied bytes and nothing else, so a field
    /// that was not copied is a `MissingField`.
    pub fn context_image(&self) -> flush_writes::Image {
        context_image(self.bytes, self.spans)
    }

    /// The copied context ranges, end to end: what the whole-context decoders read, with
    /// [`Self::render_targets_layout`] and [`Self::viewport_scissor_layout`].
    pub fn context(&self) -> &'a [u8] {
        &self.bytes[..self.context_len]
    }

    /// The render targets' layout, moved to where its fields sit in [`Self::context`].
    pub fn render_targets_layout(&self) -> render_targets::ContextLayout {
        let mut layout = self.layouts.render_targets;
        let [window, ds_id, tracking, transitioned] = self.targets;
        layout.window_base = window;
        layout.ds_id.offset = ds_id;
        layout.tracking_enabled.offset = tracking;
        layout.transitioned_flag.offset = transitioned;
        layout
    }

    /// The viewport's layout, moved to where its window sits in [`Self::context`].
    pub fn viewport_scissor_layout(&self) -> viewport_scissor::ContextLayout {
        let mut layout = self.layouts.viewport_scissor;
        layout.live_base = self.viewport;
        layout
    }

    fn window(&self, placed: Placed) -> Window<'a> {
        Window {
            start: placed.start,
            reader: Reader::new(&self.bytes[placed.pos..placed.pos + placed.len]),
        }
    }

    /// The span of the context the input-assembly flush reads for this dirty word.
    pub fn input_assembly_window(&self) -> Window<'a> {
        self.window(self.input_assembly)
    }

    /// The span of the context the output-state flush reads for this dirty word; empty when it
    /// reads nothing.
    pub fn output_state_window(&self) -> Window<'a> {
        self.window(self.output_state)
    }

    pub fn render_targets(&self) -> Result<RenderTargetsFlush, RenderTargetsError> {
        render_targets::decode_context_with(
            self.context(),
            self.dirty,
            &self.render_targets_layout(),
        )
    }

    pub fn viewport_scissor(&self) -> Result<ViewportScissorFlush, ShortRead> {
        viewport_scissor::decode_context_with(
            self.context(),
            self.dirty,
            &self.viewport_scissor_layout(),
        )
    }

    pub fn input_assembly(&self) -> Result<input_assembly::Flush, input_assembly::Error> {
        input_assembly::flush(
            &self.input_assembly_window(),
            self,
            &self.layouts.input_assembly,
            self.dirty,
        )
    }

    pub fn output_state(&self) -> Result<output_state::Flush, output_state::Error> {
        output_state::flush(
            &self.output_state_window(),
            self,
            &self.layouts.output_state,
            self.image,
            self.dirty,
        )
    }

    /// The view record at `view`, one of the bound targets.
    pub fn view_record(&self, view: GameAddress) -> Result<ViewRecord, ViewError> {
        let len = view_record_len(&self.layouts.view_record);
        let bytes = self
            .object(view.0, len)
            .ok_or(ViewError::Unfetched(Unfetched { at: view, len }))?;
        render_targets::decode_view_record_with(bytes, &self.layouts.view_record)
            .map_err(ViewError::Decode)
    }

    fn object(&self, at: u64, len: usize) -> Option<&'a [u8]> {
        let pos = find(self.objects, at, len)?;
        self.bytes.get(pos..pos + len)
    }
}

impl ComputeSnapshot<'_> {
    /// The upper dirty word the compute flush was entered with.
    pub fn dirty(&self) -> u64 {
        self.dirty
    }

    /// The bound command list.
    pub fn command_list(&self) -> GameAddress {
        self.command_list
    }

    /// Bytes copied from the context.
    pub fn context_len(&self) -> usize {
        self.bytes.len()
    }

    /// The copied context as a [`flush_writes::Image`], for
    /// [`flush_writes::compute_flush_on_graphics`] and [`flush_writes::after_dispatch`]. A field
    /// that was not copied is a `MissingField`.
    pub fn context_image(&self) -> flush_writes::Image {
        context_image(self.bytes, self.spans)
    }
}

/// Answers the objects the snapshot copied, and nothing else.
impl Fetch for Snapshot<'_> {
    fn fetch(&self, at: GameAddress, len: usize) -> Option<Reader<'_>> {
        self.object(at.0, len).map(Reader::new)
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::fmt::Debug;

    use super::*;
    use crate::flush_writes::{
        COMPUTE_BITS, ComputeProgram, FlushError, GRAPHICS_BITS, GraphicsInputs, Group, Image,
        Pipeline, Place, ROOT_RESTORE, after_dispatch, after_draw, compute_flush_on_graphics,
        draw_goes_ahead, graphics_root_flush, graphics_state_flush,
    };
    use crate::render_targets::{MAX_COLOUR_TARGETS, decode_view_record_with};

    const L: Layouts = BUILD_1_0_2_1;
    const CONTEXT: u64 = 0x10_0000_0000;
    const CONTEXT_LEN: usize = 0x48000;
    /// The parts of the context any reader here reads: an image of them is the full context
    /// for `flush_writes` (`every_field_flush_writes_names_is_in_the_full_image`).
    const FULL: [(usize, usize); 3] = [(0x12000, 0x800), (0x32100, 0x100), (0x47900, 0x200)];
    const IMAGE: u64 = 0x1_4000_0000;
    /// Depth-stencil entries, `0x100` apart; the table's last pointer is unmapped.
    const ENTRIES: u64 = 0x20_0000_0000;
    const TABLE_LEN: u64 = 8;
    /// Buffer objects and view records, `0x40` apart.
    const OBJECTS: u64 = 0x30_0000_0000;
    const OBJECT_COUNT: u64 = 48;
    const VIEWS: u64 = 0x40_0000_0000;
    const VIEW_COUNT: u64 = 16;
    const UNMAPPED: u64 = 0x50_0000_0000;
    const LIST: u64 = 0x60_0000_0000;

    /// The game's memory, as a few regions. A read must fit in one.
    #[derive(Default)]
    struct Memory {
        regions: Vec<(u64, Vec<u8>)>,
    }

    impl Memory {
        fn region(&mut self, at: u64, len: u64) {
            self.regions.push((at, vec![0; len as usize]));
        }

        fn slice(&self, at: u64, len: usize) -> Option<&[u8]> {
            self.regions.iter().find_map(|(start, bytes)| {
                let from = usize::try_from(at.checked_sub(*start)?).ok()?;
                bytes.get(from..from.checked_add(len)?)
            })
        }

        fn slice_mut(&mut self, at: u64, len: usize) -> &mut [u8] {
            self.regions
                .iter_mut()
                .find_map(|(start, bytes)| {
                    let from = usize::try_from(at.checked_sub(*start)?).ok()?;
                    bytes.get_mut(from..from.checked_add(len)?)
                })
                .unwrap_or_else(|| panic!("no region holds {at:#x}"))
        }

        fn put(&mut self, at: u64, bytes: &[u8]) {
            self.slice_mut(at, bytes.len()).copy_from_slice(bytes);
        }

        fn ctx(&mut self, offset: usize, bytes: &[u8]) {
            self.put(CONTEXT + offset as u64, bytes);
        }

        fn context(&self) -> &[u8] {
            self.slice(CONTEXT, CONTEXT_LEN).unwrap()
        }
    }

    impl Fetch for Memory {
        fn fetch(&self, at: GameAddress, len: usize) -> Option<Reader<'_>> {
            self.slice(at.0, len).map(Reader::new)
        }
    }

    /// SplitMix64: small, std only, and the same on every machine.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^ (z >> 31)
        }

        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }

        fn chance(&mut self, percent: u64) -> bool {
            self.below(100) < percent
        }

        fn fill(&mut self, bytes: &mut [u8]) {
            for chunk in bytes.chunks_mut(8) {
                chunk.copy_from_slice(&self.next().to_le_bytes()[..chunk.len()]);
            }
        }
    }

    fn table(index: u64) -> u64 {
        IMAGE + L.output_state.depth_stencil_entries + 8 * index
    }

    /// The regions, the depth-stencil table, and a bound command list.
    fn world() -> Memory {
        let mut m = Memory::default();
        m.region(CONTEXT, CONTEXT_LEN as u64);
        m.region(table(0), 8 * TABLE_LEN);
        m.region(ENTRIES, 0x100 * TABLE_LEN);
        m.region(OBJECTS, 0x40 * OBJECT_COUNT);
        m.region(VIEWS, 0x40 * VIEW_COUNT);
        for index in 0..TABLE_LEN {
            let entry = if index == TABLE_LEN - 1 {
                UNMAPPED
            } else {
                ENTRIES + 0x100 * index
            };
            m.put(table(index), &entry.to_le_bytes());
        }
        m.ctx(L.command_list, &LIST.to_le_bytes());
        m
    }

    fn buffer_object(m: &mut Memory, n: u64, count: u32, stride: u16, flags: u16) -> u64 {
        let ia = &L.input_assembly;
        let at = OBJECTS + 0x40 * n;
        m.put(at + ia.object_count as u64, &count.to_le_bytes());
        m.put(at + ia.object_stride as u64, &stride.to_le_bytes());
        m.put(at + ia.object_flags as u64, &flags.to_le_bytes());
        let address = 0x7_0000_0000 + (n << 16);
        m.put(at + ia.object_address as u64, &address.to_le_bytes());
        at
    }

    /// A draw that changes everything the merged decoders know: 8 colour targets and a depth
    /// target, 32 vertex buffers and an index buffer, a depth-stencil entry that tests depth
    /// bounds, a blend factor, a stencil reference, a viewport and a scissor.
    fn everything() -> Memory {
        let mut m = world();
        let t = &L.render_targets;
        m.ctx(t.tracking_enabled.offset, &[1]);
        for i in 0..MAX_COLOUR_TARGETS {
            let view = VIEWS + 0x40 * i as u64;
            m.ctx(
                t.window_base + t.window.colour_views.offset + 8 * i,
                &view.to_le_bytes(),
            );
        }
        let depth = VIEWS + 0x40 * MAX_COLOUR_TARGETS as u64;
        m.ctx(
            t.window_base + t.window.depth_view.offset,
            &depth.to_le_bytes(),
        );
        m.ctx(
            t.window_base + t.window.colour_count.offset,
            &8u32.to_le_bytes(),
        );
        let ia = &L.input_assembly;
        m.ctx(ia.topology, &[4]);
        m.ctx(ia.topology_shadow, &[5]);
        for slot in 0..VERTEX_SLOTS {
            let object = buffer_object(&mut m, slot as u64, 100, 16, 0);
            m.ctx(ia.vertex_slots + 8 * slot, &object.to_le_bytes());
            m.ctx(ia.vertex_words + 8 * slot, &16u64.to_le_bytes());
        }
        m.ctx(ia.vertex_count, &32u32.to_le_bytes());
        let index = buffer_object(&mut m, 32, 300, 2, 0);
        m.ctx(ia.index, &index.to_le_bytes());
        let os = &L.output_state;
        m.ctx(os.depth_stencil, &3u16.to_le_bytes());
        m.put(
            ENTRIES + 0x300 + os.depth_bounds_enable as u64,
            &1u32.to_le_bytes(),
        );
        for (i, v) in [0.25f32, 0.75].into_iter().enumerate() {
            m.ctx(os.depth_bounds + 4 * i, &v.to_le_bytes());
        }
        for (i, v) in [0.0f32, 1.0].into_iter().enumerate() {
            m.ctx(os.depth_bounds_shadow + 4 * i, &v.to_le_bytes());
        }
        for i in 0..4 {
            m.ctx(os.blend_factor + 4 * i, &1f32.to_le_bytes());
        }
        m.ctx(os.stencil_ref, &7u32.to_le_bytes());
        let live = L.viewport_scissor.live_base;
        for (i, v) in [0.0f32, 0.0, 1920.0, 1080.0, 0.0, 1.0]
            .into_iter()
            .enumerate()
        {
            m.ctx(live + 4 * i, &v.to_le_bytes());
        }
        for (i, v) in [0i32, 0, 1920, 1080].into_iter().enumerate() {
            m.ctx(live + 0x18 + 4 * i, &v.to_le_bytes());
        }
        m
    }

    /// A pointer field: null `null` percent of the time, else mostly one of `count` objects at
    /// `base`, sometimes a low address, an unmapped one or noise.
    fn pointer(rng: &mut Rng, base: u64, count: u64, null: u64) -> u64 {
        let roll = rng.below(100);
        if roll < null {
            0
        } else if roll < null + 3 {
            rng.below(0x1_0000)
        } else if roll < null + 7 {
            UNMAPPED + 0x40 * rng.below(4)
        } else if roll < null + 9 {
            rng.next()
        } else {
            base + 0x40 * rng.below(count)
        }
    }

    /// Random bytes everywhere, then fields shaped so that each decoder often succeeds.
    fn random_world(rng: &mut Rng) -> Memory {
        let mut m = world();
        for (start, len) in FULL {
            rng.fill(m.slice_mut(CONTEXT + start as u64, len));
        }
        m.ctx(L.command_list, &LIST.to_le_bytes());
        rng.fill(m.slice_mut(VIEWS, 0x40 * VIEW_COUNT as usize));
        for n in 0..OBJECT_COUNT {
            rng.fill(m.slice_mut(OBJECTS + 0x40 * n, 0x40));
            let unverified = if rng.chance(10) { 4 } else { 0 };
            let flags = (rng.next() as u16 & !4) | unverified;
            buffer_object(
                &mut m,
                n,
                rng.below(0x1000) as u32,
                rng.next() as u16,
                flags,
            );
        }
        for index in 0..TABLE_LEN {
            let enable = rng.below(2) as u32;
            let at = ENTRIES + 0x100 * index + L.output_state.depth_bounds_enable as u64;
            m.put(at, &enable.to_le_bytes());
        }

        let t = &L.render_targets;
        if rng.chance(70) {
            m.ctx(t.tracking_enabled.offset, &[1]);
        }
        if rng.chance(50) {
            m.ctx(t.transitioned_flag.offset, &[0]);
        }
        let count = if rng.chance(90) {
            rng.below(9) as u32
        } else {
            rng.next() as u32
        };
        m.ctx(
            t.window_base + t.window.colour_count.offset,
            &count.to_le_bytes(),
        );
        for i in 0..MAX_COLOUR_TARGETS {
            let view = pointer(rng, VIEWS, VIEW_COUNT, 2);
            m.ctx(
                t.window_base + t.window.colour_views.offset + 8 * i,
                &view.to_le_bytes(),
            );
        }
        let depth = pointer(rng, VIEWS, VIEW_COUNT, 50);
        m.ctx(
            t.window_base + t.window.depth_view.offset,
            &depth.to_le_bytes(),
        );

        let ia = &L.input_assembly;
        let topologies = [1u8, 2, 3, 4, 5, 6, 0x11, 0x13];
        let topology = if rng.chance(90) {
            topologies[rng.below(topologies.len() as u64) as usize]
        } else {
            rng.next() as u8
        };
        m.ctx(ia.topology, &[topology]);
        if rng.chance(50) {
            m.ctx(ia.topology_shadow, &[topology]);
        }
        let index = pointer(rng, OBJECTS, OBJECT_COUNT, 30);
        m.ctx(ia.index, &index.to_le_bytes());
        let slots = if rng.chance(90) {
            rng.below(VERTEX_SLOTS as u64 + 1) as u32
        } else {
            rng.next() as u32
        };
        m.ctx(ia.vertex_count, &slots.to_le_bytes());
        for slot in 0..VERTEX_SLOTS {
            let object = pointer(rng, OBJECTS, OBJECT_COUNT, 60);
            m.ctx(ia.vertex_slots + 8 * slot, &object.to_le_bytes());
            let word = (rng.below(0x800) << 32) | rng.below(64);
            m.ctx(ia.vertex_words + 8 * slot, &word.to_le_bytes());
        }

        let os = &L.output_state;
        let entry = if rng.chance(90) {
            rng.below(TABLE_LEN) as u16
        } else {
            rng.next() as u16
        };
        m.ctx(os.depth_stencil, &entry.to_le_bytes());
        let bounds = [0.0f32, 0.25, 0.75, 1.0];
        for at in [os.depth_bounds, os.depth_bounds_shadow] {
            for half in 0..2 {
                let v = bounds[rng.below(4) as usize];
                m.ctx(at + 4 * half, &v.to_le_bytes());
            }
        }

        let field = |offset: u32| offset as usize;
        let entry = rng.next();
        m.ctx(field(at::PSO_ENTRY_CACHE), &entry.to_le_bytes());
        let over = match rng.below(4) {
            0 | 1 => 0,
            2 => entry,
            _ => rng.next(),
        };
        m.ctx(field(at::PSO_OVERRIDE), &over.to_le_bytes());
        let mask = if rng.chance(50) { u64::MAX } else { rng.next() };
        m.ctx(field(at::SLOT_470), &mask.to_le_bytes());
        if rng.chance(50) {
            m.ctx(field(at::SLOT_470_SHADOW), &mask.to_le_bytes());
        }
        if rng.chance(50) {
            let rate = m.context()[field(at::SHADING_RATE)..][..4].to_vec();
            m.ctx(field(at::SHADING_RATE_SHADOW), &rate);
        }
        m.ctx(field(at::PS_DEPTH_ORDER), &[rng.below(2) as u8]);
        if rng.chance(20) {
            m.ctx(field(at::PSO_OBJECT_CACHE), &0u64.to_le_bytes());
        }
        for s in 0..ROOT_GROUPS as u32 {
            for (table, percent) in [
                (at::STAGE_TABLES, 30),
                (at::STAGE_OVERRIDES, 50),
                (at::COMPUTE_TABLES, 30),
            ] {
                if rng.chance(percent) {
                    m.ctx(field(table + 8 * s), &0u64.to_le_bytes());
                }
            }
        }
        m
    }

    /// Debug text, so that a NaN read on both sides compares equal.
    fn same<T: Debug>(what: &str, full: &T, snapshot: &T) {
        assert_eq!(format!("{full:?}"), format!("{snapshot:?}"), "{what}");
    }

    fn full_view(m: &Memory, view: GameAddress) -> Result<ViewRecord, ViewError> {
        let len = view_record_len(&L.view_record);
        match m.slice(view.0, len) {
            Some(bytes) => {
                decode_view_record_with(bytes, &L.view_record).map_err(ViewError::Decode)
            }
            None => Err(ViewError::Unfetched(Unfetched { at: view, len })),
        }
    }

    fn take<'a>(buffer: &'a mut Buffer, m: &Memory, dirty: u64) -> Result<Snapshot<'a>, Error> {
        buffer.take(m, &L, GameAddress(CONTEXT), GameAddress(IMAGE), dirty)
    }

    /// Each merged decoder from the snapshot and from the full bytes; which of them decoded
    /// something: targets, a viewport or scissor, buffers, depth bounds, a view record.
    fn compare(m: &Memory, buffer: &mut Buffer, dirty: u64) -> [bool; 5] {
        let context = m.context();
        let whole = Window {
            start: 0,
            reader: Reader::new(context),
        };
        let snapshot = take(buffer, m, dirty).unwrap();

        let targets = render_targets::decode_context_with(context, dirty, &L.render_targets);
        same("render targets", &targets, &snapshot.render_targets());
        let viewport = viewport_scissor::decode_context_with(context, dirty, &L.viewport_scissor);
        same(
            "viewport and scissor",
            &viewport,
            &snapshot.viewport_scissor(),
        );
        let assembly = input_assembly::flush(&whole, m, &L.input_assembly, dirty);
        same("input assembly", &assembly, &snapshot.input_assembly());
        let image = GameAddress(IMAGE);
        let output = output_state::flush(&whole, m, &L.output_state, image, dirty);
        same("output state", &output, &snapshot.output_state());

        let mut views = 0;
        if let Ok(RenderTargetsFlush {
            targets: Some(t), ..
        }) = targets
        {
            for view in t.active_colour_views().chain(t.depth_view()) {
                let full = full_view(m, view);
                same("view record", &full, &snapshot.view_record(view));
                views += usize::from(full.is_ok());
            }
        }
        [
            targets.is_ok_and(|t| t.targets.is_some()),
            viewport.is_ok_and(|v| v.action != viewport_scissor::DirtyAction::None),
            assembly.is_ok_and(|a| a.index.is_some() || a.vertex.is_some()),
            output.is_ok_and(|o| o.depth_bounds.is_some()),
            views > 0,
        ]
    }

    #[test]
    fn each_merged_decoder_reads_the_same_from_the_snapshot_as_from_the_full_bytes() {
        const RUNS: usize = 2000;
        let mut rng = Rng(0x9137_5eed);
        let mut buffer = Buffer::new();
        let mut decoded = [0; 5];
        for _ in 0..RUNS {
            let m = random_world(&mut rng);
            let dirty = match rng.below(10) {
                0 => 0,
                1 => u64::MAX,
                _ => rng.next(),
            };
            let found = compare(&m, &mut buffer, dirty);
            for (n, found) in decoded.iter_mut().zip(found) {
                *n += usize::from(found);
            }
        }
        println!("decoded something, of {RUNS} runs: {decoded:?}");
        assert!(decoded.iter().all(|&n| n >= RUNS / 10), "{decoded:?}");
    }

    #[test]
    fn a_draw_that_changes_everything_copies_under_4_kb() {
        let m = everything();
        let mut buffer = Buffer::new();
        assert_eq!(compare(&m, &mut buffer, u64::MAX), [true; 5]);
        let snapshot = take(&mut buffer, &m, u64::MAX).unwrap();
        let targets = snapshot.render_targets().unwrap().targets.unwrap();
        assert_eq!(targets.colour_count(), 8);
        assert!(targets.depth_view().is_some());
        let assembly = snapshot.input_assembly().unwrap();
        assert_eq!(assembly.vertex.unwrap().views().len(), VERTEX_SLOTS);
        assert!(snapshot.output_state().unwrap().depth_bounds.is_some());
        println!(
            "every bit set: {} B of the context, {} B of objects",
            snapshot.context_len(),
            snapshot.object_len()
        );
        assert!(snapshot.context_len() < 4096);
        assert_eq!(buffer.spans.len(), 7);
        assert_eq!(buffer.objects.len(), 44);
    }

    #[test]
    fn a_draw_that_changes_nothing_copies_only_what_is_always_read() {
        let m = everything();
        let mut buffer = Buffer::new();
        compare(&m, &mut buffer, 0);
        let snapshot = take(&mut buffer, &m, 0).unwrap();
        let ia = &L.input_assembly;
        let topology = ia.topology_shadow + 1 - ia.topology;
        let decoders = 8 + 1 + 1 + viewport_scissor::LIVE_WINDOW_LEN + topology;
        // P40's: the pipeline override and the slot 0x470 mask (they touch the viewport's
        // window), the shading rate's shadow, the pixel shader's depth order, the pipeline-object
        // cache, and the root overrides and tables. The other fields it always reads lie in the
        // decoders' ranges.
        let writes = 8 + 8 + 4 + 1 + 8 + 64;
        assert_eq!(snapshot.context_len(), decoders + writes);
        assert_eq!(snapshot.object_len(), 0);
        assert_eq!(snapshot.command_list(), GameAddress(LIST));
        assert_eq!(buffer.spans.len(), 9);
    }

    #[test]
    fn a_context_with_no_command_list_is_an_error() {
        let mut m = everything();
        m.ctx(L.command_list, &0u64.to_le_bytes());
        for dirty in [0, u64::MAX] {
            assert!(matches!(
                take(&mut Buffer::new(), &m, dirty),
                Err(Error::NoCommandList)
            ));
            let mut buffer = Buffer::new();
            let compute = buffer.take_compute(&m, &L, GameAddress(CONTEXT), dirty);
            assert!(matches!(compute, Err(Error::NoCommandList)));
        }
    }

    #[test]
    fn a_context_the_caller_cannot_read_is_an_error() {
        let first = L.render_targets.transitioned_flag.offset;
        let nothing = Memory::default();
        let err = take(&mut Buffer::new(), &nothing, 0).unwrap_err();
        let at = GameAddress(CONTEXT + first as u64);
        assert_eq!(err, Error::Context(Unfetched { at, len: 1 }));
        let mut buffer = Buffer::new();
        let high = GameAddress(u64::MAX - 0x100);
        let past = buffer.take(&nothing, &L, high, GameAddress(IMAGE), 0);
        assert_eq!(past.unwrap_err(), Error::Address { offset: first });
    }

    #[test]
    fn a_pointer_the_caller_cannot_read_is_an_error_never_zeros() {
        let ia = &L.input_assembly;
        let os = &L.output_state;
        let unmapped = GameAddress(UNMAPPED);
        let object = input_assembly::Error::Unfetched(Unfetched {
            at: unmapped,
            len: ia.object_len,
        });
        let mut buffer = Buffer::new();

        let mut m = everything();
        m.ctx(ia.index, &UNMAPPED.to_le_bytes());
        compare(&m, &mut buffer, input_assembly::INDEX_DIRTY);
        let snapshot = take(&mut buffer, &m, input_assembly::INDEX_DIRTY).unwrap();
        assert_eq!(snapshot.input_assembly(), Err(object));

        let mut m = everything();
        m.ctx(ia.vertex_slots + 8 * 5, &UNMAPPED.to_le_bytes());
        compare(&m, &mut buffer, input_assembly::VERTEX_DIRTY);
        let snapshot = take(&mut buffer, &m, input_assembly::VERTEX_DIRTY).unwrap();
        assert_eq!(snapshot.input_assembly(), Err(object));

        let mut m = everything();
        m.ctx(os.depth_stencil, &(TABLE_LEN as u16 - 1).to_le_bytes());
        compare(&m, &mut buffer, output_state::DEPTH_BOUNDS_DIRTY);
        let snapshot = take(&mut buffer, &m, output_state::DEPTH_BOUNDS_DIRTY).unwrap();
        let len = os.depth_bounds_enable + 4;
        let entry = output_state::Error::Unfetched(Unfetched { at: unmapped, len });
        assert_eq!(snapshot.output_state(), Err(entry));

        let mut m = everything();
        m.ctx(os.depth_stencil, &0x100u16.to_le_bytes());
        compare(&m, &mut buffer, output_state::DEPTH_BOUNDS_DIRTY);
        let snapshot = take(&mut buffer, &m, output_state::DEPTH_BOUNDS_DIRTY).unwrap();
        let at = GameAddress(table(0x100));
        let pointer = output_state::Error::Unfetched(Unfetched { at, len: 8 });
        assert_eq!(snapshot.output_state(), Err(pointer));

        let mut m = everything();
        let t = &L.render_targets;
        m.ctx(
            t.window_base + t.window.colour_views.offset + 8 * 2,
            &UNMAPPED.to_le_bytes(),
        );
        compare(&m, &mut buffer, render_targets::BIT_RENDER_TARGETS);
        let snapshot = take(&mut buffer, &m, render_targets::BIT_RENDER_TARGETS).unwrap();
        let len = view_record_len(&L.view_record);
        let view = ViewError::Unfetched(Unfetched { at: unmapped, len });
        assert_eq!(snapshot.view_record(unmapped), Err(view));
    }

    #[test]
    fn a_read_past_the_copy_is_an_error_and_no_earlier_draw_is_served() {
        let m = everything();
        let mut buffer = Buffer::new();
        let index = GameAddress(OBJECTS + 0x40 * 32);
        let len = L.input_assembly.object_len;
        let first = take(&mut buffer, &m, u64::MAX).unwrap();
        assert!(first.fetch(index, len).is_some());
        assert!(first.fetch(index, len + 1).is_none());
        assert!(first.fetch(GameAddress(index.0 - 1), len).is_none());

        let snapshot = take(&mut buffer, &m, 0).unwrap();
        assert!(snapshot.fetch(index, len).is_none());
        let assembly = input_assembly::flush(
            &snapshot.input_assembly_window(),
            &snapshot,
            &L.input_assembly,
            input_assembly::INDEX_DIRTY,
        );
        assert!(matches!(assembly, Err(input_assembly::Error::Short(_))));
        let output = output_state::flush(
            &snapshot.output_state_window(),
            &snapshot,
            &L.output_state,
            GameAddress(IMAGE),
            output_state::BLEND_FACTOR_DIRTY,
        );
        assert!(matches!(output, Err(output_state::Error::Short(_))));
        let targets = render_targets::decode_context_with(
            snapshot.context(),
            render_targets::ENTER_MASK,
            &snapshot.render_targets_layout(),
        );
        assert!(matches!(targets, Err(RenderTargetsError::ShortRead(_))));
    }

    #[test]
    fn the_spans_hold_every_field_their_decoder_names() {
        assert_eq!(view_record_len(&L.view_record), 0x28);
        let ia = &L.input_assembly;
        let all = input_assembly_range(ia, u64::MAX);
        assert!(ia.window.0 <= all.start && all.end <= ia.window.1);
        let os = &L.output_state;
        let all = output_state_range(os, u64::MAX);
        assert!(os.window.0 <= all.start && all.end <= os.window.1);
        assert!(output_state_range(os, 0).is_empty());
    }

    /// A [`Fetch`] that logs every call it gets.
    struct Counting<'a> {
        memory: &'a Memory,
        calls: RefCell<Vec<(u64, usize)>>,
    }

    impl Fetch for Counting<'_> {
        fn fetch(&self, at: GameAddress, len: usize) -> Option<Reader<'_>> {
            self.calls.borrow_mut().push((at.0, len));
            self.memory.fetch(at, len)
        }
    }

    #[test]
    fn each_object_and_each_range_is_fetched_once() {
        let mut m = everything();
        let t = &L.render_targets;
        let ia = &L.input_assembly;
        let colour = t.window_base + t.window.colour_views.offset;
        m.ctx(colour + 8, &VIEWS.to_le_bytes());
        m.ctx(ia.vertex_slots + 8, &OBJECTS.to_le_bytes());
        m.ctx(ia.index, &OBJECTS.to_le_bytes());
        let mut buffer = Buffer::new();
        assert_eq!(compare(&m, &mut buffer, u64::MAX), [true; 5]);

        let counting = Counting {
            memory: &m,
            calls: RefCell::default(),
        };
        let (context, image) = (GameAddress(CONTEXT), GameAddress(IMAGE));
        let snapshot = buffer
            .take(&counting, &L, context, image, u64::MAX)
            .unwrap();
        let vertex = snapshot.input_assembly().unwrap().vertex.unwrap();
        assert_eq!(vertex.views()[0], vertex.views()[1]);
        let view = GameAddress(VIEWS);
        assert_eq!(snapshot.view_record(view), full_view(&m, view));
        let calls = counting.calls.into_inner();
        let mut addresses: Vec<u64> = calls.iter().map(|&(at, _)| at).collect();
        addresses.sort_unstable();
        addresses.dedup();
        assert_eq!(addresses.len(), calls.len(), "{calls:x?}");
        let ends = CONTEXT..CONTEXT + CONTEXT_LEN as u64;
        let in_context = calls.iter().filter(|&&(at, _)| ends.contains(&at)).count();
        assert_eq!(in_context, buffer.spans.len());
        assert_eq!(in_context, 7);
        // 8 view records (slot 1 repeats slot 0), 31 buffer objects (slot 1 and the index repeat
        // slot 0), and the depth-stencil pointer and entry.
        assert_eq!(calls.len() - in_context, 8 + 31 + 2);
        assert_eq!(buffer.objects.len(), 8 + 31 + 2);
    }

    /// An image of the whole context for `flush_writes`: the `FULL` parts.
    fn full_image(m: &Memory) -> Image {
        let mut image = Image::new();
        for (start, len) in FULL {
            image.set(start as u32, m.slice(CONTEXT + start as u64, len).unwrap());
        }
        image
    }

    #[test]
    fn every_field_flush_writes_names_is_in_the_full_image() {
        let fields = [
            (at::TOPOLOGY, 1),
            (at::TOPOLOGY_SHADOW, 1),
            (at::SHADING_RATE, 4),
            (at::SHADING_RATE_SHADOW, 4),
            (at::PSO_OVERRIDE, 8),
            (at::PSO_ENTRY_CACHE, 8),
            (at::PSO_OBJECT_CACHE, 8),
            (at::ROOT_SIGNATURE_CACHE, 8),
            (at::STAGE_OVERRIDES, 32),
            (at::STAGE_TABLES, 32),
            (at::COMPUTE_TABLES, 32),
            (at::PS_DEPTH_ORDER, 1),
            (at::SLOT_470, 8),
            (at::SLOT_470_SHADOW, 8),
            (at::STENCIL_REF, 4),
            (at::STENCIL_REF_SHADOW, 4),
            (at::BLEND_FACTOR, 16),
            (at::BLEND_FACTOR_SHADOW, 16),
            (at::DEPTH_BOUNDS, 8),
            (at::DEPTH_BOUNDS_SHADOW, 8),
            (at::DEPTH_STENCIL_ID, 2),
            (at::DEPTH_STENCIL_SHADOW, 2),
            (at::TRACKING, 1),
            (at::BARRIER_FLAG, 1),
            (at::DIRTY_LOW, 8),
            (at::DIRTY_HIGH, 8),
            (at::VIEWPORT, 24),
            (at::VIEWPORT_SHADOW, 24),
            (at::SCISSOR, 16),
            (at::SCISSOR_SHADOW, 16),
        ];
        for (offset, len) in fields {
            let (offset, end) = (offset as usize, offset as usize + len);
            let inside = FULL.iter().any(|&(s, l)| s <= offset && end <= s + l);
            assert!(inside, "{offset:#x}");
        }
        assert!(CONTEXT_LEN >= FULL.iter().map(|&(s, l)| s + l).max().unwrap());
    }

    /// The upper or lower dirty word of a run: mostly the named bits, sometimes none, and
    /// sometimes any bits (which `flush_writes` refuses on both sides).
    fn word(rng: &mut Rng, named: u64) -> u64 {
        match rng.below(10) {
            0 => 0,
            1 => rng.next(),
            _ => rng.next() & named,
        }
    }

    fn pipeline(rng: &mut Rng, entry: u64) -> Pipeline {
        let mut object_bytes = [0; 32];
        rng.fill(&mut object_bytes);
        let object = if rng.chance(10) { 0 } else { rng.next() };
        Pipeline {
            entry,
            object,
            object_bytes,
        }
    }

    fn groups(rng: &mut Rng) -> [Group; ROOT_GROUPS] {
        std::array::from_fn(|_| Group {
            root_index: if rng.chance(25) {
                0xff
            } else {
                rng.below(8) as u8
            },
            descriptors: rng.below(4) as u32,
            allocated: rng.chance(80).then(|| rng.next()),
        })
    }

    /// A draw's flushes from the copy and from the full context, each one's writes applied to
    /// both before the next: whether the state flush and the root flush wrote, whether
    /// `after_draw` put the root bits back (its read of the upper half; it always writes the
    /// barrier flag), and whether the draw went ahead or not.
    fn compare_draw(mut copy: Image, mut full: Image, rng: &mut Rng, dirty: u64) -> [bool; 5] {
        let over = full.u64(at::PSO_OVERRIDE).unwrap();
        let lookup = rng.next();
        let entry = if rng.chance(80) { over } else { rng.next() };
        let inputs = GraphicsInputs {
            dirty_lo: dirty,
            lookup: rng.chance(90).then(|| pipeline(rng, lookup)),
            override_entry: rng.chance(90).then(|| pipeline(rng, entry)),
            ps_depth_flag: rng.below(2) as u8,
            depth_bounds_enabled: rng.chance(50),
            tracked_target: rng.chance(50),
        };
        let state = graphics_state_flush(&full, &inputs);
        assert_eq!(graphics_state_flush(&copy, &inputs), state, "state flush");
        for image in [&mut full, &mut copy] {
            image.apply(state.as_deref().unwrap_or_default(), Place::Context);
        }
        let groups = groups(rng);
        let root_dirty = if rng.chance(50) {
            dirty
        } else {
            dirty | 0x70_0001_0000
        };
        let root = graphics_root_flush(&full, root_dirty, &groups);
        assert_eq!(
            graphics_root_flush(&copy, root_dirty, &groups),
            root,
            "root flush"
        );
        for image in [&mut full, &mut copy] {
            image.apply(root.as_deref().unwrap_or_default(), Place::Context);
        }
        let after = after_draw(&full, dirty);
        assert_eq!(after_draw(&copy, dirty), after, "after the draw");
        for image in [&mut full, &mut copy] {
            image.apply(after.as_deref().unwrap_or_default(), Place::Context);
        }
        let ahead = draw_goes_ahead(&full);
        assert_eq!(draw_goes_ahead(&copy), ahead, "the draw goes ahead");
        [
            state.is_ok_and(|w| !w.is_empty()),
            root.is_ok_and(|w| !w.is_empty()),
            after.is_ok_and(|w| w.iter().any(|w| w.offset == at::DIRTY_HIGH)),
            ahead == Ok(true),
            ahead == Ok(false),
        ]
    }

    /// A dispatch's compute flush on the graphics context, then `after_dispatch`: whether each
    /// wrote.
    fn compare_compute(mut copy: Image, mut full: Image, rng: &mut Rng, dirty: u64) -> [bool; 2] {
        let cached = full.u64(at::PSO_OBJECT_CACHE).unwrap();
        let signature = full.u64(at::ROOT_SIGNATURE_CACHE).unwrap();
        let mut pso_bytes = [0; 32];
        rng.fill(&mut pso_bytes);
        let program = ComputeProgram {
            pso: if rng.chance(30) { cached } else { rng.next() },
            pso_bytes,
            pso_gate_field: rng.below(5) as u8,
            root_signature: if rng.chance(30) {
                signature
            } else {
                rng.next()
            },
            groups: groups(rng),
        };
        let flush = compute_flush_on_graphics(&full, dirty, &program);
        let from_copy = compute_flush_on_graphics(&copy, dirty, &program);
        assert_eq!(from_copy, flush, "compute flush");
        for image in [&mut full, &mut copy] {
            image.apply(flush.as_deref().unwrap_or_default(), Place::Context);
        }
        let after = after_dispatch(&full, dirty);
        assert_eq!(after_dispatch(&copy, dirty), after, "after the dispatch");
        [
            flush.is_ok_and(|w| !w.is_empty()),
            after.is_ok_and(|w| !w.is_empty()),
        ]
    }

    #[test]
    fn flush_writes_reads_the_same_from_the_copy_as_from_the_full_context() {
        const RUNS: usize = 1000;
        let mut rng = Rng(0x5656_f1a5);
        let mut buffer = Buffer::new();
        let mut wrote = [0; 7];
        for _ in 0..RUNS {
            let m = random_world(&mut rng);
            let full = full_image(&m);
            let dirty = word(&mut rng, GRAPHICS_BITS);
            let copy = take(&mut buffer, &m, dirty).unwrap().context_image();
            let draw = compare_draw(copy, full.clone(), &mut rng, dirty);
            let dirty = word(&mut rng, COMPUTE_BITS);
            let context = GameAddress(CONTEXT);
            let compute = buffer.take_compute(&m, &L, context, dirty).unwrap();
            let copy = compute.context_image();
            let compute = compare_compute(copy, full, &mut rng, dirty);
            for (n, wrote) in wrote.iter_mut().zip(draw.into_iter().chain(compute)) {
                *n += usize::from(wrote);
            }
        }
        println!(
            "of {RUNS} runs (state wrote, root wrote, root bits put back, draw went ahead, draw \
             did not, compute wrote, after dispatch wrote): {wrote:?}"
        );
        assert!(wrote.iter().all(|&n| n >= RUNS / 10), "{wrote:?}");
    }

    /// An image of the full context's bytes at the fields `push_fields` names for `dirty`, and
    /// nothing else.
    fn fields_alone(
        m: &Memory,
        always: &[(u32, usize)],
        by_bits: &[(u64, u32, usize)],
        dirty: u64,
    ) -> Image {
        let mut wanted = Vec::new();
        push_fields(&mut wanted, always, by_bits, dirty);
        let mut image = Image::new();
        for range in wanted {
            let len = range.end - range.start;
            let bytes = m.slice(CONTEXT + range.start as u64, len).unwrap();
            image.set(range.start as u32, bytes);
        }
        image
    }

    /// The draw's table is enough for `flush_writes` by itself: no field it reads is left to a
    /// decoder's range that happens to cover it (the viewport's live window covers the viewport
    /// and the scissor today). `take_compute` copies only its own table, so the comparison above
    /// already holds it to this.
    #[test]
    fn the_draw_table_holds_every_field_flush_writes_reads_without_the_decoders() {
        const RUNS: usize = 1000;
        let mut rng = Rng(0x56_7ab1e);
        for _ in 0..RUNS {
            let m = random_world(&mut rng);
            let dirty = word(&mut rng, GRAPHICS_BITS);
            let alone = fields_alone(&m, &DRAW_ALWAYS, &DRAW_BY_BITS, dirty);
            compare_draw(alone, full_image(&m), &mut rng, dirty);
        }
    }

    #[test]
    fn a_field_the_copy_does_not_hold_is_missing_never_zero() {
        let m = everything();
        let mut buffer = Buffer::new();
        let copy = take(&mut buffer, &m, 0).unwrap().context_image();
        let inputs = GraphicsInputs {
            dirty_lo: 1 << 26,
            lookup: None,
            override_entry: None,
            ps_depth_flag: 0,
            depth_bounds_enabled: false,
            tracked_target: false,
        };
        let blend = FlushError::MissingField(at::BLEND_FACTOR);
        assert_eq!(graphics_state_flush(&copy, &inputs), Err(blend));
        let context = GameAddress(CONTEXT);
        let compute = buffer.take_compute(&m, &L, context, 0).unwrap();
        let lower = FlushError::MissingField(at::DIRTY_LOW);
        assert_eq!(
            after_dispatch(&compute.context_image(), ROOT_RESTORE),
            Err(lower)
        );
        assert_eq!(compute.command_list(), GameAddress(LIST));
    }

    #[test]
    fn a_compute_flush_copies_each_range_once() {
        let m = everything();
        let counting = Counting {
            memory: &m,
            calls: RefCell::default(),
        };
        let mut buffer = Buffer::new();
        let context = GameAddress(CONTEXT);
        let compute = buffer
            .take_compute(&counting, &L, context, u64::MAX)
            .unwrap();
        let len = compute.context_len();
        let calls = counting.calls.into_inner();
        let mut addresses: Vec<u64> = calls.iter().map(|&(at, _)| at).collect();
        addresses.sort_unstable();
        addresses.dedup();
        assert_eq!(addresses.len(), calls.len(), "{calls:x?}");
        assert_eq!(calls.len(), buffer.spans.len());
        println!(
            "a compute flush with every bit: {len} B in {} ranges",
            calls.len()
        );
    }

    /// What a draw with every bit costs, per call: the copy, the `flush_writes::Image` made
    /// from it, and one state flush on that image. Not a gate: run with
    /// `cargo test --release -p porto-model what_a_draw_s_copy_and_its_image_cost -- --ignored
    /// --nocapture`.
    #[test]
    #[ignore]
    fn what_a_draw_s_copy_and_its_image_cost() {
        use std::hint::black_box;
        use std::time::Instant;
        const CALLS: u32 = 2000;
        let per_call = |start: Instant| start.elapsed().as_nanos() / u128::from(CALLS);
        let m = everything();
        let mut buffer = Buffer::new();
        let dirty = GRAPHICS_BITS;

        let start = Instant::now();
        for _ in 0..CALLS {
            black_box(
                take(&mut buffer, &m, black_box(dirty))
                    .unwrap()
                    .context_len(),
            );
        }
        let copy = per_call(start);

        let snapshot = take(&mut buffer, &m, dirty).unwrap();
        let start = Instant::now();
        for _ in 0..CALLS {
            black_box(black_box(&snapshot).context_image());
        }
        let image = per_call(start);

        let copied = snapshot.context_image();
        let mut rng = Rng(0x5656);
        let lookup = rng.next();
        let over = copied.u64(at::PSO_OVERRIDE).unwrap();
        let inputs = GraphicsInputs {
            dirty_lo: dirty,
            lookup: Some(pipeline(&mut rng, lookup)),
            override_entry: Some(pipeline(&mut rng, over)),
            ps_depth_flag: 1,
            depth_bounds_enabled: true,
            tracked_target: true,
        };
        let wrote = graphics_state_flush(&copied, &inputs).map(|w| w.len());
        let start = Instant::now();
        for _ in 0..CALLS {
            black_box(graphics_state_flush(black_box(&copied), &inputs).is_ok());
        }
        let flush = per_call(start);
        println!(
            "per draw with every bit: the copy {copy} ns ({} B of context, {} B of objects), \
             its image {image} ns, a state flush on the image {flush} ns (writes: {wrote:?})",
            snapshot.context_len(),
            snapshot.object_len(),
        );
    }
}
