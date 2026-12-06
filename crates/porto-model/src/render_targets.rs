//! The decoder of the render targets (piece P02, part of N2; porto#471).
//!
//! Decodes E2a's context window `[ctx+0x12640, ctx+0x12690)` and view-record fields from
//! build `1.0.2.1` into our own types (`docs/re/E02a-render-targets.md`, verified against
//! `v4_render_targets.rs`). Pure Rust (`std` + `porto_types`), no `unsafe`, no graphics API types.

use std::fmt;

use porto_types::GameAddress;

use crate::reader::{Reader, ShortRead};

/// Evidence level carried by every decoded field (Porto `PLAN.md` / `AGENTS.md` §5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EvidenceLevel {
    /// Measured at runtime or read directly in code with matching constants.
    A,
    /// Strong by structure (vtable, call pattern, offset consistency).
    B,
    /// Hypothesis or unidentified meaning.
    C,
}

/// Static provenance record for one field of an engine layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FieldSpec {
    pub name: &'static str,
    pub offset: usize,
    pub size: usize,
    pub source: &'static str,
    pub level: EvidenceLevel,
}

pub(crate) const fn spec(
    name: &'static str,
    offset: usize,
    size: usize,
    source: &'static str,
    level: EvidenceLevel,
) -> FieldSpec {
    FieldSpec {
        name,
        offset,
        size,
        source,
        level,
    }
}

/// Maximum number of bound colour targets (E02a §The fields, level A).
pub const MAX_COLOUR_TARGETS: usize = 8;

/// Dirty bit 20 (depth-stencil state differs from targets' shadow; E02a §The dirty bits, A).
pub const BIT_DEPTH_STENCIL_STATE: u64 = 1 << 20;
/// Dirty bit 22 (colour or depth target changed; E02a §The dirty bits, A).
pub const BIT_RENDER_TARGETS: u64 = 1 << 22;
/// Mask tested to enter the render-target block (`0x50_0000`; E02a §The dirty bits, A).
pub const ENTER_MASK: u64 = BIT_DEPTH_STENCIL_STATE | BIT_RENDER_TARGETS;
/// Command-list slot emitted under bit 22 (`0x190`; E02a §What the block does, A).
pub const SLOT_SET_RENDER_TARGETS: u32 = 0x190;
/// Lowest address a view record can have: the first 64 KiB are never mapped. Not from E02a:
/// it is the V4 oracle's `bad_view` bound (`v4_render_targets.rs`), kept so a broken pointer
/// is an error rather than a target.
pub const LOWEST_VIEW_ADDRESS: u64 = 0x1_0000;

/// Base offset of E2a's contiguous context window `[+0x12640, +0x12690)` (E02a §The fields, A).
pub const WINDOW_BASE: usize = 0x12640;
/// Length of E2a's contiguous context window in bytes (`0x50`; E02a §The fields, A).
pub const WINDOW_LEN: usize = 0x50;

const SRC_FIELDS: &str = "docs/re/E02a-render-targets.md §The fields";
const SRC_DIRTY: &str = "docs/re/E02a-render-targets.md §The dirty bits";
const SRC_BLOCK: &str = "docs/re/E02a-render-targets.md §What the block does";
const SRC_VIEW: &str = "docs/re/E02a-render-targets.md §The view record the flush reads";

/// Write-only depth-stencil shadow written at block exit (`ctx+0x123ee`, `u16`; E02a, A).
pub const DS_SHADOW: FieldSpec = spec("ds_shadow", 0x123ee, 2, SRC_DIRTY, EvidenceLevel::A);

/// Offsets and provenance inside E2a's 80-byte window `[ctx+0x12640, ctx+0x12690)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowLayout {
    pub colour_views: FieldSpec,
    pub depth_view: FieldSpec,
    pub depth_flag: FieldSpec,
    pub colour_count: FieldSpec,
}

impl WindowLayout {
    /// Build `1.0.2.1` window layout relative to `ctx+0x12640`.
    pub const BUILD_1_0_2_1: Self = Self {
        colour_views: spec(
            "colour_views",
            0x00,
            8 * MAX_COLOUR_TARGETS,
            SRC_FIELDS,
            EvidenceLevel::A,
        ),
        depth_view: spec("depth_view", 0x40, 8, SRC_FIELDS, EvidenceLevel::A),
        depth_flag: spec(
            "depth_flag_raw",
            0x48,
            1,
            "docs/re/E02a-render-targets.md §The fields (stored/used A; meaning C)",
            EvidenceLevel::C,
        ),
        colour_count: spec("colour_count", 0x4c, 4, SRC_FIELDS, EvidenceLevel::A),
    };

    /// All window fields with their provenance metadata.
    pub const fn fields(&self) -> [FieldSpec; 4] {
        [
            self.colour_views,
            self.depth_view,
            self.depth_flag,
            self.colour_count,
        ]
    }
}

/// Offsets and provenance relative to the start of the graphics context (`ctx`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContextLayout {
    pub window_base: usize,
    pub window: WindowLayout,
    pub ds_id: FieldSpec,
    pub tracking_enabled: FieldSpec,
    pub transitioned_flag: FieldSpec,
}

impl ContextLayout {
    /// Build `1.0.2.1` context layout (`docs/re/E02a-render-targets.md`).
    pub const BUILD_1_0_2_1: Self = Self {
        window_base: WINDOW_BASE,
        window: WindowLayout::BUILD_1_0_2_1,
        ds_id: spec("ds_id", 0x1236e, 2, SRC_DIRTY, EvidenceLevel::A),
        tracking_enabled: spec("tracking_enabled", 0x1220c, 1, SRC_BLOCK, EvidenceLevel::A),
        transitioned_flag: spec("transitioned_flag", 0x121a4, 1, SRC_BLOCK, EvidenceLevel::A),
    };

    /// Context-level fields read directly by the flush (outside the target window).
    pub const fn fields(&self) -> [FieldSpec; 3] {
        [self.ds_id, self.tracking_enabled, self.transitioned_flag]
    }
}

/// Offsets and provenance relative to an engine view record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ViewRecordLayout {
    pub resource: FieldSpec,
    pub depth_view_flags: FieldSpec,
    pub format_byte: FieldSpec,
    pub subresource_range_lo: FieldSpec,
    pub subresource_range_hi: FieldSpec,
    pub descriptor_handle: FieldSpec,
}

impl ViewRecordLayout {
    /// Build `1.0.2.1` view-record layout (`docs/re/E02a-render-targets.md`).
    pub const BUILD_1_0_2_1: Self = Self {
        resource: spec("resource", 0x08, 8, SRC_VIEW, EvidenceLevel::A),
        depth_view_flags: spec(
            "depth_view_flags_raw",
            0x12,
            1,
            "docs/re/E02a-render-targets.md §The view record (read A; meaning C)",
            EvidenceLevel::C,
        ),
        format_byte: spec("format_byte", 0x13, 1, SRC_VIEW, EvidenceLevel::A),
        subresource_range_lo: spec("subresource_range_lo", 0x18, 4, SRC_VIEW, EvidenceLevel::B),
        subresource_range_hi: spec("subresource_range_hi", 0x1c, 2, SRC_VIEW, EvidenceLevel::B),
        descriptor_handle: spec("descriptor_handle", 0x20, 8, SRC_VIEW, EvidenceLevel::A),
    };

    /// All view-record fields with their provenance metadata.
    pub const fn fields(&self) -> [FieldSpec; 6] {
        [
            self.resource,
            self.depth_view_flags,
            self.format_byte,
            self.subresource_range_lo,
            self.subresource_range_hi,
            self.descriptor_handle,
        ]
    }
}

/// What `gfx_flush_state` does for E2a given `dirty_lo` (`ctx+0x12520`; E02a §The dirty bits, A).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DirtyAction {
    /// Neither bit 20 nor bit 22 is set: target block is skipped.
    None,
    /// Bit 20 alone: runs pending barriers/transitions and copies `ds_id` into `ds_shadow`;
    /// makes no slot `0x190` call.
    TransitionsAndShadowOnly,
    /// Bit 22 set (with or without bit 20): copies `ds_id` into `ds_shadow` and emits
    /// slot `0x190`, even when `colour_count == 0` and `depth_view` is `None`.
    EmitTargets,
}

impl DirtyAction {
    /// List slots emitted by this action in flush order.
    pub fn emitted_slots(self) -> &'static [u32] {
        match self {
            Self::None | Self::TransitionsAndShadowOnly => &[],
            Self::EmitTargets => &[SLOT_SET_RENDER_TARGETS],
        }
    }
}

/// Decodes E2a's dirty bits from `dirty_lo` (E02a §The dirty bits, A).
pub fn decode_dirty(dirty_lo: u64) -> DirtyAction {
    if dirty_lo & ENTER_MASK == 0 {
        DirtyAction::None
    } else if dirty_lo & BIT_RENDER_TARGETS != 0 {
        DirtyAction::EmitTargets
    } else {
        DirtyAction::TransitionsAndShadowOnly
    }
}

/// Errors produced when decoding E2a render-target state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RenderTargetsError {
    /// Input buffer ended before a required field.
    ShortRead(ShortRead),
    /// Colour-target count exceeded the 8-slot array in `[ctx+0x12640, ctx+0x12680)`.
    ColourCountOutOfRange { count: u32, max: usize },
    /// A null view pointer appeared at `index < count`. E02a leaves holes at level C:
    /// the flush stops filling its handle array at the first null but passes the full count.
    UnidentifiedNullHole { index: usize, count: usize },
    /// A bound colour view (below the count) or depth view is non-null but below
    /// [`LOWEST_VIEW_ADDRESS`], so it cannot be a view record.
    InvalidView { address: u64 },
}

impl fmt::Display for RenderTargetsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ShortRead(e) => write!(f, "short read while decoding render targets: {e}"),
            Self::ColourCountOutOfRange { count, max } => {
                write!(f, "colour target count {count} exceeds maximum {max}")
            }
            Self::UnidentifiedNullHole { index, count } => write!(
                f,
                "null colour target view at slot {index} below count {count} \
                 (unidentified hole, E02a level C)"
            ),
            Self::InvalidView { address } => {
                write!(f, "view pointer {address:#x} cannot be a view record")
            }
        }
    }
}

impl std::error::Error for RenderTargetsError {}

impl From<ShortRead> for RenderTargetsError {
    fn from(err: ShortRead) -> Self {
        Self::ShortRead(err)
    }
}

/// Decoded contents of `[ctx+0x12640, ctx+0x12690)` (E02a §The fields). Only
/// [`decode_window`] builds one, so every slot below the count holds a valid view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RenderTargetsWindow {
    colour_views: [Option<GameAddress>; MAX_COLOUR_TARGETS],
    colour_count: u8,
    depth_view: Option<GameAddress>,
    depth_flag_raw: u8,
}

impl RenderTargetsWindow {
    /// Colour-target view pointers by slot (`+0x12640`, 8 × 8 B; level A), including the
    /// slots past the count, which the flush does not send.
    pub fn colour_views(&self) -> &[Option<GameAddress>; MAX_COLOUR_TARGETS] {
        &self.colour_views
    }

    /// Number of active colour targets (`+0x1268c`, `0..=8`; level A).
    pub fn colour_count(&self) -> u8 {
        self.colour_count
    }

    /// Active colour-target views, slots `0..colour_count`, in slot order. The decoder
    /// refuses a null below the count, so this yields exactly `colour_count` views.
    pub fn active_colour_views(&self) -> impl Iterator<Item = GameAddress> + '_ {
        self.colour_views[..usize::from(self.colour_count)]
            .iter()
            .flatten()
            .copied()
    }

    /// Depth-target view pointer (`+0x12680`, 8 B; level A).
    pub fn depth_view(&self) -> Option<GameAddress> {
        self.depth_view
    }

    /// Raw depth-flag byte (`+0x12688`, 1 B; stored and used level A, meaning level C).
    pub fn depth_flag_raw(&self) -> u8 {
        self.depth_flag_raw
    }

    /// True when bit 22 still emits slot `0x190` to unbind every target
    /// (E02a §What the block does, A).
    pub fn is_unbind_all(&self) -> bool {
        self.colour_count == 0 && self.depth_view.is_none()
    }
}

/// Decoded flush decision and state read from a full graphics context image (E02a).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RenderTargetsFlush {
    /// Dirty-bit action for this flush (E02a §The dirty bits, level A).
    pub action: DirtyAction,
    /// Value copied from `ctx+0x1236e` into `ctx+0x123ee` when the block is entered (level A).
    pub ds_shadow_write: Option<u16>,
    /// The targets, decoded whenever the block is entered (bit 20 or 22): bit 20 alone runs
    /// their transitions, bit 22 also sends them to slot `0x190` (see [`DirtyAction`]).
    pub targets: Option<RenderTargetsWindow>,
    /// Whether state tracking (`ctx+0x1220c == 1`) is enabled (level A).
    pub tracking_enabled: bool,
    /// Pre-flush value of `ctx+0x121a4` (level A).
    pub transitioned_before: u8,
    /// Known post-flush value of `ctx+0x121a4` (`None` when it depends on resource tracker IDs).
    pub transitioned_after_known: Option<u8>,
}

/// Decoded fields of an engine view record read by the render-target flush
/// (E02a §The view record the flush reads).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ViewRecord {
    /// Engine resource header pointer (`+0x08`, 8 B; level A).
    pub resource: Option<GameAddress>,
    /// Depth-view flag byte (`+0x12`, 1 B; read level A, bit meanings level C, kept opaque).
    pub depth_view_flags_raw: u8,
    /// Target format byte copied into `ctx+0x12410..0x12418` (`+0x13`, 1 B; level A).
    pub format_byte: u8,
    /// First 32 bits of the subresource range (`+0x18`, 4 B; level B). E02a does not say
    /// which part is a start or a count, so the two parts keep neutral names.
    pub subresource_range_lo: u32,
    /// Last 16 bits of the subresource range (`+0x1c`, 2 B; level B).
    pub subresource_range_hi: u16,
    /// CPU descriptor handle passed to list slot `0x190` (`+0x20`, 8 B; level A).
    pub descriptor_handle: u64,
}

fn opt_addr(raw: u64) -> Option<GameAddress> {
    (raw != 0).then_some(GameAddress(raw))
}

fn check_view(view: GameAddress) -> Result<(), RenderTargetsError> {
    if view.0 < LOWEST_VIEW_ADDRESS {
        return Err(RenderTargetsError::InvalidView { address: view.0 });
    }
    Ok(())
}

/// Decodes E2a's 80-byte target window `[ctx+0x12640, ctx+0x12690)` with build `1.0.2.1`'s
/// layout.
pub fn decode_window(window_bytes: &[u8]) -> Result<RenderTargetsWindow, RenderTargetsError> {
    decode_window_with(window_bytes, &WindowLayout::BUILD_1_0_2_1)
}

/// Decodes E2a's target window with an explicit [`WindowLayout`].
pub fn decode_window_with(
    window_bytes: &[u8],
    layout: &WindowLayout,
) -> Result<RenderTargetsWindow, RenderTargetsError> {
    let reader = Reader::new(window_bytes);

    let mut colour_views = [None; MAX_COLOUR_TARGETS];
    for (i, slot) in colour_views.iter_mut().enumerate() {
        *slot = opt_addr(reader.u64(layout.colour_views.offset.saturating_add(8 * i))?);
    }

    let depth_view = opt_addr(reader.u64(layout.depth_view.offset)?);
    let depth_flag_raw = reader.u8(layout.depth_flag.offset)?;
    let count_raw = reader.u32(layout.colour_count.offset)?;

    if count_raw as usize > MAX_COLOUR_TARGETS {
        return Err(RenderTargetsError::ColourCountOutOfRange {
            count: count_raw,
            max: MAX_COLOUR_TARGETS,
        });
    }
    let count = count_raw as usize;

    // Slots past the count are not sent, so they stay unchecked, as in the V4 oracle.
    for (index, slot) in colour_views[..count].iter().enumerate() {
        match slot {
            None => return Err(RenderTargetsError::UnidentifiedNullHole { index, count }),
            Some(view) => check_view(*view)?,
        }
    }
    if let Some(view) = depth_view {
        check_view(view)?;
    }

    Ok(RenderTargetsWindow {
        colour_views,
        colour_count: count as u8,
        depth_view,
        depth_flag_raw,
    })
}

/// Decodes E2a's flush behaviour from a full graphics context image with build `1.0.2.1`'s
/// layout.
///
/// **Precondition: a command list is already bound** (`ctx+0x127c8 != 0`). A flush entered
/// with none acquires one first, and the acquisition resets the cached state and the dirty
/// bits in the middle of the flush (E2e §3, as the V4 oracle notes). That field is not in this
/// image, so the caller must check it; without a list the result does not describe the flush.
pub fn decode_context(
    ctx_bytes: &[u8],
    dirty_lo: u64,
) -> Result<RenderTargetsFlush, RenderTargetsError> {
    decode_context_with(ctx_bytes, dirty_lo, &ContextLayout::BUILD_1_0_2_1)
}

/// Decodes E2a's flush behaviour with an explicit [`ContextLayout`]. Same precondition as
/// [`decode_context`]: a command list is already bound.
pub fn decode_context_with(
    ctx_bytes: &[u8],
    dirty_lo: u64,
    layout: &ContextLayout,
) -> Result<RenderTargetsFlush, RenderTargetsError> {
    let reader = Reader::new(ctx_bytes);
    let action = decode_dirty(dirty_lo);
    let tracking_enabled = reader.u8(layout.tracking_enabled.offset)? == 1;
    let transitioned_before = reader.u8(layout.transitioned_flag.offset)?;

    // Bits 20 and 22 both enter the block, which runs the same colour loop and depth choice
    // (E02a §What the block does), so the window is decoded and checked for both.
    let (ds_shadow_write, targets) = if action == DirtyAction::None {
        (None, None)
    } else {
        let window: [u8; WINDOW_LEN] = reader.bytes(layout.window_base)?;
        let targets = decode_window_with(&window, &layout.window)?;
        (Some(reader.u16(layout.ds_id.offset)?), Some(targets))
    };

    // A transition can run only for a bound target (v4_render_targets::transitioned).
    let has_target = targets.is_some_and(|t| t.colour_count > 0 || t.depth_view.is_some());
    let transitioned_after_known = if transitioned_before != 0 || !tracking_enabled || !has_target {
        Some(transitioned_before)
    } else {
        None
    };

    Ok(RenderTargetsFlush {
        action,
        ds_shadow_write,
        targets,
        tracking_enabled,
        transitioned_before,
        transitioned_after_known,
    })
}

/// Decodes an engine view record using build `1.0.2.1`'s layout (E02a §The view record).
pub fn decode_view_record(view_bytes: &[u8]) -> Result<ViewRecord, RenderTargetsError> {
    decode_view_record_with(view_bytes, &ViewRecordLayout::BUILD_1_0_2_1)
}

/// Decodes an engine view record with an explicit [`ViewRecordLayout`].
pub fn decode_view_record_with(
    view_bytes: &[u8],
    layout: &ViewRecordLayout,
) -> Result<ViewRecord, RenderTargetsError> {
    let reader = Reader::new(view_bytes);
    Ok(ViewRecord {
        resource: opt_addr(reader.u64(layout.resource.offset)?),
        depth_view_flags_raw: reader.u8(layout.depth_view_flags.offset)?,
        format_byte: reader.u8(layout.format_byte.offset)?,
        subresource_range_lo: reader.u32(layout.subresource_range_lo.offset)?,
        subresource_range_hi: reader.u16(layout.subresource_range_hi.offset)?,
        descriptor_handle: reader.u64(layout.descriptor_handle.offset)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put_u16(buf: &mut [u8], off: usize, v: u16) {
        buf[off..off + 2].copy_from_slice(&v.to_le_bytes());
    }

    fn put_u32(buf: &mut [u8], off: usize, v: u32) {
        buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
    }

    fn put_u64(buf: &mut [u8], off: usize, v: u64) {
        buf[off..off + 8].copy_from_slice(&v.to_le_bytes());
    }

    /// Hand-placed bytes using literal E02a offsets (never derived from layout constants).
    fn sample_window() -> [u8; 0x50] {
        let mut buf = [0xa5u8; 0x50];
        put_u64(&mut buf, 0x00, 0x20_1011);
        put_u64(&mut buf, 0x08, 0x20_2022);
        put_u64(&mut buf, 0x10, 0x20_3033);
        for off in [0x18, 0x20, 0x28, 0x30, 0x38] {
            put_u64(&mut buf, off, 0);
        }
        put_u64(&mut buf, 0x40, 0x30_4455_6677);
        buf[0x48] = 0x01;
        put_u32(&mut buf, 0x4c, 3);
        buf
    }

    fn expected_window() -> RenderTargetsWindow {
        RenderTargetsWindow {
            colour_views: [
                Some(GameAddress(0x20_1011)),
                Some(GameAddress(0x20_2022)),
                Some(GameAddress(0x20_3033)),
                None,
                None,
                None,
                None,
                None,
            ],
            colour_count: 3,
            depth_view: Some(GameAddress(0x30_4455_6677)),
            depth_flag_raw: 0x01,
        }
    }

    /// Hand-placed full context using literal E02a offsets (0x121a4, 0x1220c, 0x1236e, 0x12640).
    fn sample_context() -> Vec<u8> {
        let mut ctx = vec![0x5au8; 0x12690];
        ctx[0x121a4] = 0;
        ctx[0x1220c] = 1;
        put_u16(&mut ctx, 0x1236e, 0x1234);
        ctx[0x12640..0x12690].copy_from_slice(&sample_window());
        ctx
    }

    /// Hand-placed view record using literal E02a offsets (0x08, 0x12, 0x13, 0x18, 0x1c, 0x20).
    fn sample_view_record() -> [u8; 0x28] {
        let mut buf = [0xc3u8; 0x28];
        put_u64(&mut buf, 0x08, 0x40_1122_3344);
        buf[0x12] = 0x60;
        buf[0x13] = 0x1c;
        put_u32(&mut buf, 0x18, 0x0001_0002);
        put_u16(&mut buf, 0x1c, 0x0006);
        put_u64(&mut buf, 0x20, 0xdead_beef_cafe_babe);
        buf
    }

    fn expected_view_record() -> ViewRecord {
        ViewRecord {
            resource: Some(GameAddress(0x40_1122_3344)),
            depth_view_flags_raw: 0x60,
            format_byte: 0x1c,
            subresource_range_lo: 0x0001_0002,
            subresource_range_hi: 0x0006,
            descriptor_handle: 0xdead_beef_cafe_babe,
        }
    }

    #[test]
    fn every_field_spec_pins_source_offset_and_level() {
        let w = WindowLayout::BUILD_1_0_2_1;
        let c = ContextLayout::BUILD_1_0_2_1;
        let v = ViewRecordLayout::BUILD_1_0_2_1;

        assert_eq!(WINDOW_BASE, 0x12640);
        assert_eq!(WINDOW_LEN, 0x50);
        assert_eq!(DS_SHADOW.offset, 0x123ee);
        assert_eq!(DS_SHADOW.level, EvidenceLevel::A);

        assert_eq!(DS_SHADOW.size, 2);

        // (field, size in bytes from E02a's tables, level).
        let expected = [
            (w.colour_views, 64, EvidenceLevel::A),
            (w.depth_view, 8, EvidenceLevel::A),
            (w.depth_flag, 1, EvidenceLevel::C),
            (w.colour_count, 4, EvidenceLevel::A),
            (c.ds_id, 2, EvidenceLevel::A),
            (c.tracking_enabled, 1, EvidenceLevel::A),
            (c.transitioned_flag, 1, EvidenceLevel::A),
            (v.resource, 8, EvidenceLevel::A),
            (v.depth_view_flags, 1, EvidenceLevel::C),
            (v.format_byte, 1, EvidenceLevel::A),
            (v.subresource_range_lo, 4, EvidenceLevel::B),
            (v.subresource_range_hi, 2, EvidenceLevel::B),
            (v.descriptor_handle, 8, EvidenceLevel::A),
        ];
        assert_eq!(
            w.fields().len() + c.fields().len() + v.fields().len(),
            expected.len()
        );
        for (field, size, level) in expected {
            assert!(!field.name.is_empty());
            assert_eq!(field.size, size, "size of {}", field.name);
            assert!(field.source.contains("E02a-render-targets.md"));
            assert_eq!(field.level, level, "level of {}", field.name);
        }
    }

    #[test]
    fn dirty_bits_distinguish_none_bit_20_and_bit_22() {
        assert_eq!(decode_dirty(0), DirtyAction::None);
        assert_eq!(decode_dirty((1 << 21) | (1 << 23)), DirtyAction::None);
        assert_eq!(decode_dirty(1 << 20), DirtyAction::TransitionsAndShadowOnly);
        assert_eq!(decode_dirty(1 << 22), DirtyAction::EmitTargets);
        assert_eq!(
            decode_dirty((1 << 20) | (1 << 22)),
            DirtyAction::EmitTargets
        );

        assert_eq!(DirtyAction::None.emitted_slots(), &[]);
        assert_eq!(DirtyAction::TransitionsAndShadowOnly.emitted_slots(), &[]);
        assert_eq!(
            DirtyAction::EmitTargets.emitted_slots(),
            &[SLOT_SET_RENDER_TARGETS]
        );
    }

    #[test]
    fn decodes_window_context_and_view_record_at_hand_written_offsets() {
        let win = decode_window(&sample_window()).unwrap();
        assert_eq!(win, expected_window());
        assert_eq!(
            win.active_colour_views().collect::<Vec<_>>(),
            vec![
                GameAddress(0x20_1011),
                GameAddress(0x20_2022),
                GameAddress(0x20_3033),
            ]
        );
        assert!(!win.is_unbind_all());

        let flush = decode_context(&sample_context(), BIT_RENDER_TARGETS).unwrap();
        assert_eq!(
            flush,
            RenderTargetsFlush {
                action: DirtyAction::EmitTargets,
                ds_shadow_write: Some(0x1234),
                targets: Some(expected_window()),
                tracking_enabled: true,
                transitioned_before: 0,
                transitioned_after_known: None,
            }
        );

        assert_eq!(
            decode_view_record(&sample_view_record()).unwrap(),
            expected_view_record()
        );
    }

    #[test]
    fn dirty_zero_and_bit_20_transition_paths_match_e2a() {
        // dirty == 0: block not entered, ds_shadow_write is None, flag stays 0.
        let ctx = sample_context();
        let none = decode_context(&ctx, 0).unwrap();
        assert_eq!(none.action, DirtyAction::None);
        assert_eq!(none.ds_shadow_write, None);
        assert_eq!(none.targets, None);
        assert_eq!(none.transitioned_after_known, Some(0));

        // bit 20 alone: ds_shadow written, no 0x190, the targets decoded for their
        // transitions; tracking on with targets bound => the flag is unknown.
        let b20 = decode_context(&ctx, BIT_DEPTH_STENCIL_STATE).unwrap();
        assert_eq!(b20.action, DirtyAction::TransitionsAndShadowOnly);
        assert_eq!(b20.action.emitted_slots(), &[]);
        assert_eq!(b20.ds_shadow_write, Some(0x1234));
        assert_eq!(b20.targets, Some(expected_window()));
        assert_eq!(b20.transitioned_after_known, None);

        // bit 20 checks the window as bit 22 does: a bad count or a hole is an error.
        let mut neg_ctx = sample_context();
        put_u32(&mut neg_ctx, 0x1268c, u32::MAX);
        assert_eq!(
            decode_context(&neg_ctx, BIT_DEPTH_STENCIL_STATE),
            Err(RenderTargetsError::ColourCountOutOfRange {
                count: u32::MAX,
                max: 8
            })
        );
        let mut hole_ctx = sample_context();
        put_u64(&mut hole_ctx, 0x12648, 0);
        assert_eq!(
            decode_context(&hole_ctx, BIT_DEPTH_STENCIL_STATE),
            Err(RenderTargetsError::UnidentifiedNullHole { index: 1, count: 3 })
        );
        // ... but the window is not read when the block is not entered.
        assert!(decode_context(&neg_ctx, 0).is_ok());

        // bit 20 with count == 0 and non-null depth => depth can transition (None).
        let mut depth_only = sample_context();
        put_u32(&mut depth_only, 0x1268c, 0);
        put_u64(&mut depth_only, 0x12640, 0);
        assert_eq!(
            decode_context(&depth_only, BIT_DEPTH_STENCIL_STATE)
                .unwrap()
                .transitioned_after_known,
            None
        );

        // transitioned_before != 0 stays set even when tracking is on and targets are bound.
        let mut pre_set = sample_context();
        pre_set[0x121a4] = 1;
        assert_eq!(
            decode_context(&pre_set, BIT_RENDER_TARGETS)
                .unwrap()
                .transitioned_after_known,
            Some(1)
        );
    }

    #[test]
    fn zero_count_and_no_depth_still_emits_unbind_under_bit_22() {
        let mut ctx = sample_context();
        put_u64(&mut ctx, 0x12680, 0);
        put_u32(&mut ctx, 0x1268c, 0);

        let flush = decode_context(&ctx, BIT_RENDER_TARGETS).unwrap();
        assert_eq!(flush.action, DirtyAction::EmitTargets);
        assert_eq!(flush.ds_shadow_write, Some(0x1234));
        let targets = flush.targets.unwrap();
        assert!(targets.is_unbind_all());
        assert_eq!(targets.active_colour_views().count(), 0);
        assert_eq!(flush.transitioned_after_known, Some(0));
    }

    #[test]
    fn invalid_count_null_hole_and_short_buffers_return_errors() {
        let mut bad_count = sample_window();
        put_u32(&mut bad_count, 0x4c, 9);
        assert_eq!(
            decode_window(&bad_count),
            Err(RenderTargetsError::ColourCountOutOfRange { count: 9, max: 8 })
        );
        put_u32(&mut bad_count, 0x4c, u32::MAX);
        assert_eq!(
            decode_window(&bad_count),
            Err(RenderTargetsError::ColourCountOutOfRange {
                count: u32::MAX,
                max: 8
            })
        );

        // A view below 0x1_0000 cannot be a view record (V4's bad_view): colour or depth.
        let mut bad_colour = sample_window();
        put_u64(&mut bad_colour, 0x10, 0xffff); // slot 2, below the count of 3
        assert_eq!(
            decode_window(&bad_colour),
            Err(RenderTargetsError::InvalidView { address: 0xffff })
        );
        let mut bad_depth = sample_window();
        put_u64(&mut bad_depth, 0x40, 0x40);
        assert_eq!(
            decode_window(&bad_depth),
            Err(RenderTargetsError::InvalidView { address: 0x40 })
        );
        // 0x1_0000 itself is accepted, and a slot past the count is not checked.
        let mut lowest = sample_window();
        put_u64(&mut lowest, 0x00, 0x1_0000);
        put_u64(&mut lowest, 0x40, 0x1_0000);
        put_u64(&mut lowest, 0x18, 0x40); // slot 3, past the count
        let lowest = decode_window(&lowest).unwrap();
        assert_eq!(lowest.colour_views()[0], Some(GameAddress(0x1_0000)));
        assert_eq!(lowest.colour_views()[3], Some(GameAddress(0x40)));
        assert_eq!(lowest.depth_view(), Some(GameAddress(0x1_0000)));

        let mut hole = sample_window();
        put_u64(&mut hole, 0x08, 0); // slot 1 null while count is 3
        assert_eq!(
            decode_window(&hole),
            Err(RenderTargetsError::UnidentifiedNullHole { index: 1, count: 3 })
        );

        let win = sample_window();
        for len in [0, 7, 0x40, 0x4f] {
            assert!(matches!(
                decode_window(&win[..len]),
                Err(RenderTargetsError::ShortRead(_))
            ));
        }

        let ctx = sample_context();
        for len in [0, 0x121a4, 0x1236f, 0x12640, 0x1268f] {
            assert!(matches!(
                decode_context(&ctx[..len], BIT_RENDER_TARGETS),
                Err(RenderTargetsError::ShortRead(_))
            ));
        }

        let view = sample_view_record();
        for len in [0, 0x08, 0x13, 0x20, 0x27] {
            assert!(matches!(
                decode_view_record(&view[..len]),
                Err(RenderTargetsError::ShortRead(_))
            ));
        }
    }

    fn shift(mut f: FieldSpec, delta: isize) -> FieldSpec {
        f.offset = f.offset.checked_add_signed(delta).unwrap();
        f
    }

    #[test]
    fn changing_any_single_offset_breaks_hand_written_expectations() {
        // 1. Window layout (compared against hand-written expected_window).
        let win_buf = sample_window();
        let expected_w = expected_window();
        let bw = WindowLayout::BUILD_1_0_2_1;
        let win_mutations = [
            (
                "colour_views+1",
                WindowLayout {
                    colour_views: shift(bw.colour_views, 1),
                    ..bw
                },
            ),
            (
                "depth_view-1",
                WindowLayout {
                    depth_view: shift(bw.depth_view, -1),
                    ..bw
                },
            ),
            (
                "depth_view+1",
                WindowLayout {
                    depth_view: shift(bw.depth_view, 1),
                    ..bw
                },
            ),
            (
                "depth_flag-1",
                WindowLayout {
                    depth_flag: shift(bw.depth_flag, -1),
                    ..bw
                },
            ),
            (
                "depth_flag+1",
                WindowLayout {
                    depth_flag: shift(bw.depth_flag, 1),
                    ..bw
                },
            ),
            (
                "colour_count-1",
                WindowLayout {
                    colour_count: shift(bw.colour_count, -1),
                    ..bw
                },
            ),
            (
                "colour_count+1",
                WindowLayout {
                    colour_count: shift(bw.colour_count, 1),
                    ..bw
                },
            ),
        ];
        for (label, mutated) in win_mutations {
            assert_ne!(
                decode_window_with(&win_buf, &mutated).ok(),
                Some(expected_w),
                "mutation {label} went undetected"
            );
        }

        // 2. Context layout (both bit 22 and bit 20 depth-only paths).
        let ctx_buf = sample_context();
        let expected_c = RenderTargetsFlush {
            action: DirtyAction::EmitTargets,
            ds_shadow_write: Some(0x1234),
            targets: Some(expected_w),
            tracking_enabled: true,
            transitioned_before: 0,
            transitioned_after_known: None,
        };
        let bc = ContextLayout::BUILD_1_0_2_1;
        let ctx_mutations = [
            (
                "window_base-1",
                ContextLayout {
                    window_base: bc.window_base - 1,
                    ..bc
                },
            ),
            (
                "window_base+1",
                ContextLayout {
                    window_base: bc.window_base + 1,
                    ..bc
                },
            ),
            (
                "ds_id-1",
                ContextLayout {
                    ds_id: shift(bc.ds_id, -1),
                    ..bc
                },
            ),
            (
                "ds_id+1",
                ContextLayout {
                    ds_id: shift(bc.ds_id, 1),
                    ..bc
                },
            ),
            (
                "tracking-1",
                ContextLayout {
                    tracking_enabled: shift(bc.tracking_enabled, -1),
                    ..bc
                },
            ),
            (
                "tracking+1",
                ContextLayout {
                    tracking_enabled: shift(bc.tracking_enabled, 1),
                    ..bc
                },
            ),
            (
                "transitioned-1",
                ContextLayout {
                    transitioned_flag: shift(bc.transitioned_flag, -1),
                    ..bc
                },
            ),
            (
                "transitioned+1",
                ContextLayout {
                    transitioned_flag: shift(bc.transitioned_flag, 1),
                    ..bc
                },
            ),
        ];
        // Bit 20 decodes through the same layout, so every mutation must show there too.
        let expected_b20 = RenderTargetsFlush {
            action: DirtyAction::TransitionsAndShadowOnly,
            ..expected_c
        };
        for (label, mutated) in ctx_mutations {
            assert_ne!(
                decode_context_with(&ctx_buf, BIT_RENDER_TARGETS, &mutated).ok(),
                Some(expected_c),
                "mutation {label} went undetected"
            );
            assert_ne!(
                decode_context_with(&ctx_buf, BIT_DEPTH_STENCIL_STATE, &mutated).ok(),
                Some(expected_b20),
                "mutation {label} went undetected under bit 20"
            );
        }

        // 3. View-record layout (compared against hand-written expected_view_record).
        let view_buf = sample_view_record();
        let expected_v = expected_view_record();
        let bv = ViewRecordLayout::BUILD_1_0_2_1;
        let view_mutations = [
            (
                "resource-1",
                ViewRecordLayout {
                    resource: shift(bv.resource, -1),
                    ..bv
                },
            ),
            (
                "resource+1",
                ViewRecordLayout {
                    resource: shift(bv.resource, 1),
                    ..bv
                },
            ),
            (
                "depth_view_flags-1",
                ViewRecordLayout {
                    depth_view_flags: shift(bv.depth_view_flags, -1),
                    ..bv
                },
            ),
            (
                "depth_view_flags+1",
                ViewRecordLayout {
                    depth_view_flags: shift(bv.depth_view_flags, 1),
                    ..bv
                },
            ),
            (
                "format_byte-1",
                ViewRecordLayout {
                    format_byte: shift(bv.format_byte, -1),
                    ..bv
                },
            ),
            (
                "format_byte+1",
                ViewRecordLayout {
                    format_byte: shift(bv.format_byte, 1),
                    ..bv
                },
            ),
            (
                "subresource_range_lo-1",
                ViewRecordLayout {
                    subresource_range_lo: shift(bv.subresource_range_lo, -1),
                    ..bv
                },
            ),
            (
                "subresource_range_lo+1",
                ViewRecordLayout {
                    subresource_range_lo: shift(bv.subresource_range_lo, 1),
                    ..bv
                },
            ),
            (
                "subresource_range_hi-1",
                ViewRecordLayout {
                    subresource_range_hi: shift(bv.subresource_range_hi, -1),
                    ..bv
                },
            ),
            (
                "subresource_range_hi+1",
                ViewRecordLayout {
                    subresource_range_hi: shift(bv.subresource_range_hi, 1),
                    ..bv
                },
            ),
            (
                "descriptor_handle-1",
                ViewRecordLayout {
                    descriptor_handle: shift(bv.descriptor_handle, -1),
                    ..bv
                },
            ),
            (
                "descriptor_handle+1",
                ViewRecordLayout {
                    descriptor_handle: shift(bv.descriptor_handle, 1),
                    ..bv
                },
            ),
        ];
        for (label, mutated) in view_mutations {
            assert_ne!(
                decode_view_record_with(&view_buf, &mutated).ok(),
                Some(expected_v),
                "mutation {label} went undetected"
            );
        }
    }

    #[test]
    fn matches_v4_render_targets_reference_vectors() {
        // Mirrors v4_render_targets::tests
        // (0x1234 ds_id, 0x20_0000 -> 0xaaaa, 0x21_0000 -> 0xcccc).
        let mut ctx = vec![0u8; 0x12690];
        put_u16(&mut ctx, 0x1236e, 0x1234);
        put_u64(&mut ctx, 0x12640, 0x20_0000);
        put_u64(&mut ctx, 0x12680, 0x21_0000);
        put_u32(&mut ctx, 0x1268c, 1);

        let flush = decode_context(&ctx, BIT_RENDER_TARGETS).unwrap();
        assert_eq!(flush.action.emitted_slots(), &[0x190]);
        assert_eq!(flush.ds_shadow_write, Some(0x1234));
        let targets = flush.targets.unwrap();
        assert_eq!(
            targets.active_colour_views().collect::<Vec<_>>(),
            vec![GameAddress(0x20_0000)]
        );
        assert_eq!(targets.depth_view, Some(GameAddress(0x21_0000)));
        assert_eq!(flush.transitioned_after_known, Some(0));

        let mut colour_view = [0u8; 0x28];
        put_u64(&mut colour_view, 0x20, 0xaaaa);
        assert_eq!(
            decode_view_record(&colour_view).unwrap().descriptor_handle,
            0xaaaa
        );

        let mut depth_view = [0u8; 0x28];
        put_u64(&mut depth_view, 0x20, 0xcccc);
        assert_eq!(
            decode_view_record(&depth_view).unwrap().descriptor_handle,
            0xcccc
        );
    }
}
