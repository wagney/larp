//! The decoder of the viewport and the scissor (piece P02, part of N2; porto#471).
//!
//! Decodes E2f's live context window `[ctx+0x12338, ctx+0x12360)` and clamps the scissor
//! rectangle in the flush's exact instruction order (`docs/re/E02f-viewport-and-scissor.md`,
//! verified against `v4_viewport_scissor.rs`). Pure Rust (`std` only), no `unsafe`, no graphics
//! API types.

use crate::reader::{Reader, ShortRead};
use crate::render_targets::{EvidenceLevel, FieldSpec, spec};

/// Dirty bit 27: viewport changed — emits clamped scissor first, then viewport (E02f §1, A).
pub const BIT_VIEWPORT: u64 = 1 << 27;
/// Dirty bit 28: scissor changed — emits clamped scissor only (E02f §1, A).
pub const BIT_SCISSOR: u64 = 1 << 28;
/// Combined scissor trigger mask (`0x1800_0000`; E02f §1, A).
pub const SCISSOR_MASK: u64 = BIT_VIEWPORT | BIT_SCISSOR;

/// Command-list slot for scissor rects, emitted before viewport (`0xb0`; E02f §1, A).
pub const SLOT_SCISSOR: u32 = 0xb0;
/// Command-list slot for viewports, emitted after scissor (`0xa8`; E02f §1, A).
pub const SLOT_VIEWPORT: u32 = 0xa8;

/// Base of the contiguous live window `[ctx+0x12338, ctx+0x12360)` (E02f §1, A).
pub const LIVE_WINDOW_BASE: usize = 0x12338;
/// Length of the contiguous live window: 24 B viewport + 16 B scissor = 40 B (E02f §1, A).
pub const LIVE_WINDOW_LEN: usize = 40;

const SRC_FLUSH: &str = "docs/re/E02f-viewport-and-scissor.md §1";
const SRC_SHADOW: &str = "docs/re/E02f-viewport-and-scissor.md §5";

/// Write-only viewport shadow written under bit 27 (`ctx+0x123b8`, 24 B; E02f §5, A).
pub const VIEWPORT_SHADOW: FieldSpec =
    spec("viewport_shadow", 0x123b8, 24, SRC_SHADOW, EvidenceLevel::A);
/// Write-only raw scissor shadow written under bits 27|28 (`ctx+0x123d0`, 16 B; E02f §5, A).
pub const SCISSOR_SHADOW: FieldSpec =
    spec("scissor_shadow", 0x123d0, 16, SRC_SHADOW, EvidenceLevel::A);

/// Engine default scissor rectangle loaded by reset paths (`0x3fff`; E02f §3–§4, A).
pub const DEFAULT_SCISSOR: RawScissor = RawScissor {
    x: 0,
    y: 0,
    width: 16383,
    height: 16383,
};

/// Offsets and provenance inside the 40-byte live window `[ctx+0x12338, ctx+0x12360)`
/// (E02f §1, A).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowLayout {
    pub viewport_x: FieldSpec,
    pub viewport_y: FieldSpec,
    pub viewport_width: FieldSpec,
    pub viewport_height: FieldSpec,
    pub viewport_min_depth: FieldSpec,
    pub viewport_max_depth: FieldSpec,
    pub scissor_x: FieldSpec,
    pub scissor_y: FieldSpec,
    pub scissor_width: FieldSpec,
    pub scissor_height: FieldSpec,
}

impl WindowLayout {
    /// Build `1.0.2.1` live-window offsets relative to `ctx+0x12338`.
    pub const BUILD_1_0_2_1: Self = Self {
        viewport_x: spec("viewport.top_left_x", 0x00, 4, SRC_FLUSH, EvidenceLevel::A),
        viewport_y: spec("viewport.top_left_y", 0x04, 4, SRC_FLUSH, EvidenceLevel::A),
        viewport_width: spec("viewport.width", 0x08, 4, SRC_FLUSH, EvidenceLevel::A),
        viewport_height: spec("viewport.height", 0x0c, 4, SRC_FLUSH, EvidenceLevel::A),
        viewport_min_depth: spec("viewport.min_depth", 0x10, 4, SRC_FLUSH, EvidenceLevel::A),
        viewport_max_depth: spec("viewport.max_depth", 0x14, 4, SRC_FLUSH, EvidenceLevel::A),
        scissor_x: spec("scissor.x", 0x18, 4, SRC_FLUSH, EvidenceLevel::A),
        scissor_y: spec("scissor.y", 0x1c, 4, SRC_FLUSH, EvidenceLevel::A),
        scissor_width: spec("scissor.width", 0x20, 4, SRC_FLUSH, EvidenceLevel::A),
        scissor_height: spec("scissor.height", 0x24, 4, SRC_FLUSH, EvidenceLevel::A),
    };

    /// All live-window fields with their provenance metadata.
    pub const fn fields(&self) -> [FieldSpec; 10] {
        [
            self.viewport_x,
            self.viewport_y,
            self.viewport_width,
            self.viewport_height,
            self.viewport_min_depth,
            self.viewport_max_depth,
            self.scissor_x,
            self.scissor_y,
            self.scissor_width,
            self.scissor_height,
        ]
    }
}

/// Offsets relative to the start of the graphics context (`ctx`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContextLayout {
    pub live_base: usize,
    pub window: WindowLayout,
}

impl ContextLayout {
    /// Build `1.0.2.1` context layout (`docs/re/E02f-viewport-and-scissor.md`).
    pub const BUILD_1_0_2_1: Self = Self {
        live_base: LIVE_WINDOW_BASE,
        window: WindowLayout::BUILD_1_0_2_1,
    };
}

/// What `gfx_flush_state` emits for E2f given `dirty_lo` (`ctx+0x12520`; E02f §1, level A).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DirtyAction {
    /// Neither bit 27 nor bit 28 is set: nothing emitted.
    None,
    /// Bit 28 set without bit 27: emit clamped scissor (`0xb0`) only and update scissor shadow.
    ScissorOnly,
    /// Bit 27 set (with or without bit 28): emit clamped scissor (`0xb0`) first, then viewport
    /// (`0xa8`), updating both shadows. A viewport-only change re-clips and re-emits scissor.
    ScissorThenViewport,
}

impl DirtyAction {
    /// List slots emitted by this action, in the flush's exact order (`0xb0` before `0xa8`).
    pub fn emitted_slots(self) -> &'static [u32] {
        match self {
            Self::None => &[],
            Self::ScissorOnly => &[SLOT_SCISSOR],
            Self::ScissorThenViewport => &[SLOT_SCISSOR, SLOT_VIEWPORT],
        }
    }
}

/// Decodes E2f's dirty bits from `dirty_lo` (E02f §1, level A).
pub fn decode_dirty(dirty_lo: u64) -> DirtyAction {
    if dirty_lo & SCISSOR_MASK == 0 {
        DirtyAction::None
    } else if dirty_lo & BIT_VIEWPORT != 0 {
        DirtyAction::ScissorThenViewport
    } else {
        DirtyAction::ScissorOnly
    }
}

/// Decoded viewport from `ctx+0x12338..0x1234f` (`6 × f32`; E02f §1, level A).
/// Equality is bitwise (matching E02f §3's 24-byte setter/shadow comparison), so `-0.0` differs
/// from `+0.0` and identical `NaN` bit patterns compare equal.
#[derive(Clone, Copy, Debug)]
pub struct Viewport {
    /// `ctx+0x12338` (`f32`; E02f §1, level A).
    pub top_left_x: f32,
    /// `ctx+0x1233c` (`f32`; E02f §1, level A).
    pub top_left_y: f32,
    /// `ctx+0x12340` (`f32`; E02f §1, level A).
    pub width: f32,
    /// `ctx+0x12344` (`f32`; E02f §1, level A).
    pub height: f32,
    /// `ctx+0x12348` (`f32`; E02f §1, level A).
    pub min_depth: f32,
    /// `ctx+0x1234c` (`f32`; E02f §1, level A).
    pub max_depth: f32,
}

impl Viewport {
    fn bits(self) -> [u32; 6] {
        [
            self.top_left_x.to_bits(),
            self.top_left_y.to_bits(),
            self.width.to_bits(),
            self.height.to_bits(),
            self.min_depth.to_bits(),
            self.max_depth.to_bits(),
        ]
    }
}

impl PartialEq for Viewport {
    fn eq(&self, other: &Self) -> bool {
        self.bits() == other.bits()
    }
}

impl Eq for Viewport {}

/// Raw engine scissor state at `ctx+0x12350..0x1235f` (`4 × i32`; E02f §1, level A).
/// Stored as `(x, y, width, height)`, NOT `(left, top, right, bottom)`, and copied raw
/// (unclipped) into shadow `ctx+0x123d0..0x123df`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RawScissor {
    /// `ctx+0x12350` (`i32`; E02f §1, level A).
    pub x: i32,
    /// `ctx+0x12354` (`i32`; E02f §1, level A).
    pub y: i32,
    /// `ctx+0x12358` (`i32`; E02f §1, level A).
    pub width: i32,
    /// `ctx+0x1235c` (`i32`; E02f §1, level A).
    pub height: i32,
}

/// Clamped scissor rectangle emitted to slot `0xb0` (`[left, top, right, bottom]`; E02f §1, A).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClampedScissor {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl ClampedScissor {
    /// True when the rectangle has zero or inverted width or height.
    pub fn is_empty(self) -> bool {
        self.left >= self.right || self.top >= self.bottom
    }
}

/// Decoded flush emission and shadow updates for E2f (E02f §1 & §5, level A).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ViewportScissorFlush {
    /// Dirty-bit action determining emission order (`0xb0` before `0xa8`).
    pub action: DirtyAction,
    /// Clamped scissor emitted to slot `0xb0` when bit 27 or bit 28 is set.
    pub clamped_scissor: Option<ClampedScissor>,
    /// Raw unclipped scissor written to shadow `ctx+0x123d0` when bit 27 or bit 28 is set.
    pub scissor_shadow_write: Option<RawScissor>,
    /// Viewport emitted to slot `0xa8` and written to shadow `ctx+0x123b8` when bit 27 is set.
    pub viewport: Option<Viewport>,
}

/// `vcvttps2dq` on one `f32` lane: truncates toward zero, returning the x86 integer indefinite
/// value `i32::MIN` (`0x8000_0000`) for NaN or values outside `[-2^31, 2^31)`
/// (`v4_viewport_scissor.rs`, E02f §1, level A). Unlike Rust's saturating `as i32`, this
/// matches the flush's SIMD instructions.
pub fn cvtt_f32_to_i32(f: f32) -> i32 {
    if f.is_nan() || f >= 2_147_483_648.0 || f < -2_147_483_648.0 {
        i32::MIN
    } else {
        f as i32
    }
}

/// Clamps one scissor edge in the flush's exact instruction order (`vpcmpgtd`, `vpminsd`,
/// `vblendvps`, signed; E02f §1, level A): if `low > edge`, picks `low`; otherwise
/// `min(edge, high)`.
///
/// Equivalent to `edge.clamp(low, high)` whenever `low <= high`. When a viewport has negative
/// extent (`low > high`), edges `< low` pick `low` and edges `>= low` pick `high`.
pub fn clamp_edge(edge: i32, low: i32, high: i32) -> i32 {
    if low > edge { low } else { edge.min(high) }
}

/// Converts raw `(x, y, width, height)` to `[left, top, right, bottom]` using 32-bit wrapping
/// addition (`vpaddd`) and clamps all four edges against the viewport's truncated integer bounds
/// `[trunc(vx), trunc(vy)] .. [trunc(vx + vw), trunc(vy + vh)]` (E02f §1, level A).
pub fn clamp_scissor(raw: RawScissor, viewport: Viewport) -> ClampedScissor {
    let min_x = cvtt_f32_to_i32(viewport.top_left_x);
    let min_y = cvtt_f32_to_i32(viewport.top_left_y);
    let max_x = cvtt_f32_to_i32(viewport.top_left_x + viewport.width);
    let max_y = cvtt_f32_to_i32(viewport.top_left_y + viewport.height);

    ClampedScissor {
        left: clamp_edge(raw.x, min_x, max_x),
        top: clamp_edge(raw.y, min_y, max_y),
        right: clamp_edge(raw.x.wrapping_add(raw.width), min_x, max_x),
        bottom: clamp_edge(raw.y.wrapping_add(raw.height), min_y, max_y),
    }
}

fn read_i32(reader: &Reader<'_>, offset: usize) -> Result<i32, ShortRead> {
    reader.bytes(offset).map(i32::from_le_bytes)
}

/// Decodes the 40-byte live window `[ctx+0x12338, ctx+0x12360)` using build `1.0.2.1`'s layout.
pub fn decode_window(window_bytes: &[u8]) -> Result<(Viewport, RawScissor), ShortRead> {
    decode_window_with(window_bytes, &WindowLayout::BUILD_1_0_2_1)
}

/// Decodes the live viewport+scissor window with an explicit [`WindowLayout`].
pub fn decode_window_with(
    window_bytes: &[u8],
    layout: &WindowLayout,
) -> Result<(Viewport, RawScissor), ShortRead> {
    let reader = Reader::new(window_bytes);
    let viewport = Viewport {
        top_left_x: reader.f32(layout.viewport_x.offset)?,
        top_left_y: reader.f32(layout.viewport_y.offset)?,
        width: reader.f32(layout.viewport_width.offset)?,
        height: reader.f32(layout.viewport_height.offset)?,
        min_depth: reader.f32(layout.viewport_min_depth.offset)?,
        max_depth: reader.f32(layout.viewport_max_depth.offset)?,
    };
    let scissor = RawScissor {
        x: read_i32(&reader, layout.scissor_x.offset)?,
        y: read_i32(&reader, layout.scissor_y.offset)?,
        width: read_i32(&reader, layout.scissor_width.offset)?,
        height: read_i32(&reader, layout.scissor_height.offset)?,
    };
    Ok((viewport, scissor))
}

/// Decodes E2f's flush emissions from the 40-byte live window `[ctx+0x12338, ctx+0x12360)`.
pub fn decode_flush_from_window(
    window_bytes: &[u8],
    dirty_lo: u64,
) -> Result<ViewportScissorFlush, ShortRead> {
    decode_flush_from_window_with(window_bytes, dirty_lo, &WindowLayout::BUILD_1_0_2_1)
}

/// Decodes E2f's flush emissions from the live window with an explicit [`WindowLayout`].
pub fn decode_flush_from_window_with(
    window_bytes: &[u8],
    dirty_lo: u64,
    layout: &WindowLayout,
) -> Result<ViewportScissorFlush, ShortRead> {
    let action = decode_dirty(dirty_lo);
    let (viewport, raw_scissor) = decode_window_with(window_bytes, layout)?;
    // Bits 27 | 28 emit the scissor; bit 27 alone adds the viewport after it.
    let scissor = action != DirtyAction::None;
    Ok(ViewportScissorFlush {
        action,
        clamped_scissor: scissor.then(|| clamp_scissor(raw_scissor, viewport)),
        scissor_shadow_write: scissor.then_some(raw_scissor),
        viewport: (action == DirtyAction::ScissorThenViewport).then_some(viewport),
    })
}

/// Decodes E2f's flush emissions from a full graphics context image with build `1.0.2.1`'s
/// layout.
///
/// **Precondition: a command list is already bound** (`ctx+0x127c8 != 0`). A flush entered
/// with none acquires one first, and the acquisition rewrites both shadows and sets bits 27
/// and 28 in the middle of the flush (E2f §4, as the V4 oracle notes). That field is not in
/// this image, so the caller must check it; without a list the result does not describe the
/// flush.
pub fn decode_context(ctx_bytes: &[u8], dirty_lo: u64) -> Result<ViewportScissorFlush, ShortRead> {
    decode_context_with(ctx_bytes, dirty_lo, &ContextLayout::BUILD_1_0_2_1)
}

/// Decodes E2f's flush emissions with an explicit [`ContextLayout`]. Same precondition as
/// [`decode_context`]: a command list is already bound.
pub fn decode_context_with(
    ctx_bytes: &[u8],
    dirty_lo: u64,
    layout: &ContextLayout,
) -> Result<ViewportScissorFlush, ShortRead> {
    let window: [u8; LIVE_WINDOW_LEN] = Reader::new(ctx_bytes).bytes(layout.live_base)?;
    decode_flush_from_window_with(&window, dirty_lo, &layout.window)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put_f32(buf: &mut [u8], off: usize, v: f32) {
        buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
    }

    fn put_i32(buf: &mut [u8], off: usize, v: i32) {
        buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
    }

    fn encode_window(vp: Viewport, sc: RawScissor) -> [u8; 40] {
        let mut buf = [0u8; 40];
        put_f32(&mut buf, 0x00, vp.top_left_x);
        put_f32(&mut buf, 0x04, vp.top_left_y);
        put_f32(&mut buf, 0x08, vp.width);
        put_f32(&mut buf, 0x0c, vp.height);
        put_f32(&mut buf, 0x10, vp.min_depth);
        put_f32(&mut buf, 0x14, vp.max_depth);
        put_i32(&mut buf, 0x18, sc.x);
        put_i32(&mut buf, 0x1c, sc.y);
        put_i32(&mut buf, 0x20, sc.width);
        put_i32(&mut buf, 0x24, sc.height);
        buf
    }

    /// Hand-placed window where every byte is distinct and non-zero, so any 1-byte shift fails.
    fn distinct_window() -> (Viewport, RawScissor, [u8; 40]) {
        let vp = Viewport {
            top_left_x: f32::from_bits(0x4134_1122),
            top_left_y: f32::from_bits(0x41bc_3344),
            width: f32::from_bits(0x449f_5566),
            height: f32::from_bits(0x4433_7788),
            min_depth: f32::from_bits(0x3e01_99aa),
            max_depth: f32::from_bits(0x3f61_bbcc),
        };
        let sc = RawScissor {
            x: 0x0102_0304,
            y: 0x0506_0708,
            width: 0x090a_0b0c,
            height: 0x0d0e_0f10,
        };
        (vp, sc, encode_window(vp, sc))
    }

    #[test]
    fn every_field_spec_pins_source_offset_and_level() {
        assert_eq!(LIVE_WINDOW_BASE, 0x12338);
        assert_eq!(LIVE_WINDOW_LEN, 40);
        assert_eq!(VIEWPORT_SHADOW.offset, 0x123b8);
        assert_eq!(SCISSOR_SHADOW.offset, 0x123d0);
        assert_eq!(VIEWPORT_SHADOW.size, 24);
        assert_eq!(SCISSOR_SHADOW.size, 16);
        assert_eq!(
            DEFAULT_SCISSOR,
            RawScissor {
                x: 0,
                y: 0,
                width: 0x3fff,
                height: 0x3fff
            }
        );

        // Every live-window field is one 4-byte f32 or i32 (E02f §1).
        let window = WindowLayout::BUILD_1_0_2_1.fields();
        for f in window {
            assert_eq!(f.size, 4, "size of {}", f.name);
        }
        for f in window.into_iter().chain([VIEWPORT_SHADOW, SCISSOR_SHADOW]) {
            assert!(!f.name.is_empty());
            assert!(f.source.contains("E02f-viewport-and-scissor.md"));
            assert_eq!(f.level, EvidenceLevel::A);
        }
    }

    #[test]
    fn dirty_bits_enforce_scissor_before_viewport_order() {
        // Literal bits and slots from E02f §1, never the constants under test.
        assert_eq!(decode_dirty(0), DirtyAction::None);
        assert_eq!(
            decode_dirty((1 << 22) | (1 << 26) | (1 << 29)),
            DirtyAction::None
        );
        assert_eq!(decode_dirty(1 << 28), DirtyAction::ScissorOnly);
        assert_eq!(decode_dirty(1 << 27), DirtyAction::ScissorThenViewport);
        assert_eq!(decode_dirty(0x1800_0000), DirtyAction::ScissorThenViewport);

        assert_eq!(DirtyAction::None.emitted_slots(), &[]);
        assert_eq!(DirtyAction::ScissorOnly.emitted_slots(), &[0xb0]);
        assert_eq!(
            DirtyAction::ScissorThenViewport.emitted_slots(),
            &[0xb0, 0xa8]
        );
    }

    #[test]
    fn viewport_equality_is_bitwise() {
        let base = Viewport {
            top_left_x: 0.0,
            top_left_y: 0.0,
            width: 1920.0,
            height: 1080.0,
            min_depth: 0.0,
            max_depth: 1.0,
        };
        let neg_zero = Viewport {
            top_left_x: -0.0,
            ..base
        };
        assert_ne!(base, neg_zero);

        let nan_a = Viewport {
            top_left_x: f32::NAN,
            ..base
        };
        let nan_b = Viewport {
            top_left_x: f32::NAN,
            ..base
        };
        assert_eq!(nan_a, nan_b);
    }

    #[test]
    fn decodes_window_and_context_at_hand_written_offsets() {
        let (vp, sc, buf) = distinct_window();
        assert_eq!(decode_window(&buf).unwrap(), (vp, sc));

        // Place at literal offset 0x12338 (never using LIVE_WINDOW_BASE).
        let mut ctx = vec![0x7fu8; 0x12360];
        ctx[0x12338..0x12360].copy_from_slice(&buf);
        let flush = decode_context(&ctx, BIT_VIEWPORT).unwrap();
        assert_eq!(flush.action, DirtyAction::ScissorThenViewport);
        assert_eq!(flush.viewport, Some(vp));
        assert_eq!(flush.scissor_shadow_write, Some(sc));
        assert_eq!(flush.clamped_scissor, Some(clamp_scissor(sc, vp)));
    }

    #[test]
    fn default_scissor_clamps_to_viewport_and_shadow_stays_raw() {
        let vp = Viewport {
            top_left_x: 0.0,
            top_left_y: 0.0,
            width: 1920.0,
            height: 1080.0,
            min_depth: 0.0,
            max_depth: 1.0,
        };
        let buf = encode_window(vp, DEFAULT_SCISSOR);

        // Bit 27 alone emits clamped scissor then viewport, keeping raw scissor for shadow.
        let flush = decode_flush_from_window(&buf, BIT_VIEWPORT).unwrap();
        assert_eq!(flush.action, DirtyAction::ScissorThenViewport);
        assert_eq!(
            flush.clamped_scissor,
            Some(ClampedScissor {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            })
        );
        assert_eq!(flush.scissor_shadow_write, Some(DEFAULT_SCISSOR));
        assert_eq!(flush.viewport, Some(vp));

        // Bit 28 alone emits only scissor and leaves viewport shadow untouched.
        let flush_sc = decode_flush_from_window(&buf, BIT_SCISSOR).unwrap();
        assert_eq!(flush_sc.action, DirtyAction::ScissorOnly);
        assert_eq!(flush_sc.viewport, None);
        assert_eq!(flush_sc.scissor_shadow_write, Some(DEFAULT_SCISSOR));
        // Bit 28 alone still clamps against the live viewport.
        assert_eq!(flush_sc.clamped_scissor, flush.clamped_scissor);

        // Neither bit set emits nothing.
        let flush_none = decode_flush_from_window(&buf, 0).unwrap();
        assert_eq!(flush_none.action, DirtyAction::None);
        assert_eq!(flush_none.clamped_scissor, None);
        assert_eq!(flush_none.scissor_shadow_write, None);
        assert_eq!(flush_none.viewport, None);
    }

    #[test]
    fn hand_computed_clamp_fractional_and_inside_cases() {
        // Truncation toward zero (matching v4_viewport_scissor::tests::truncation_is_cvttss2si).
        assert_eq!(cvtt_f32_to_i32(1919.9), 1919);
        assert_eq!(cvtt_f32_to_i32(-0.5), 0);
        assert_eq!(cvtt_f32_to_i32(-1.5), -1);

        // Fractional viewport: trunc(10.7) = 10, trunc(10.7 + 99.6) = 110;
        // trunc(20.2) = 20, trunc(20.2 + 49.9) = 70.
        let vp = Viewport {
            top_left_x: 10.7,
            top_left_y: 20.2,
            width: 99.6,
            height: 49.9,
            min_depth: 0.0,
            max_depth: 1.0,
        };
        assert_eq!(
            clamp_scissor(
                RawScissor {
                    x: 0,
                    y: 0,
                    width: 500,
                    height: 500
                },
                vp
            ),
            ClampedScissor {
                left: 10,
                top: 20,
                right: 110,
                bottom: 70
            }
        );

        // Strictly inside viewport: unchanged.
        let vp2 = Viewport {
            top_left_x: 10.0,
            top_left_y: 20.0,
            width: 100.0,
            height: 50.0,
            min_depth: 0.0,
            max_depth: 1.0,
        };
        assert_eq!(
            clamp_scissor(
                RawScissor {
                    x: 30,
                    y: 30,
                    width: 10,
                    height: 10
                },
                vp2
            ),
            ClampedScissor {
                left: 30,
                top: 30,
                right: 40,
                bottom: 40
            }
        );
    }

    #[test]
    fn hand_computed_clamp_overflow_cases() {
        let vp = Viewport {
            top_left_x: 0.0,
            top_left_y: 0.0,
            width: 1920.0,
            height: 1080.0,
            min_depth: 0.0,
            max_depth: 1.0,
        };

        // x + w wraps past i32::MAX to -2147483640 -> clamps to 0; left clamps to 1920.
        assert_eq!(
            clamp_scissor(
                RawScissor {
                    x: i32::MAX - 1,
                    y: 0,
                    width: 10,
                    height: 0
                },
                vp
            ),
            ClampedScissor {
                left: 1920,
                top: 0,
                right: 0,
                bottom: 0
            }
        );

        // y + h wraps past i32::MAX to i32::MIN -> clamps to 0; top clamps to 1080.
        assert_eq!(
            clamp_scissor(
                RawScissor {
                    x: 0,
                    y: i32::MAX,
                    width: 0,
                    height: 1
                },
                vp
            ),
            ClampedScissor {
                left: 0,
                top: 1080,
                right: 0,
                bottom: 0
            }
        );

        // Underflow wrap: i32::MIN + (-1) wraps to i32::MAX -> clamps to 1920; left clamps to 0.
        assert_eq!(
            clamp_scissor(
                RawScissor {
                    x: i32::MIN,
                    y: 0,
                    width: -1,
                    height: 100
                },
                vp
            ),
            ClampedScissor {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 100
            }
        );

        // Boundary and out-of-range floats: -2^31 is in range (gives i32::MIN);
        // >= 2^31 and < -2^31 are out of range (give integer indefinite i32::MIN).
        assert_eq!(cvtt_f32_to_i32(-2_147_483_648.0), i32::MIN);
        assert_eq!(cvtt_f32_to_i32(2_147_483_648.0), i32::MIN);
        assert_eq!(cvtt_f32_to_i32(3.0e9), i32::MIN);
        assert_eq!(cvtt_f32_to_i32(-3.0e9), i32::MIN);
    }

    #[test]
    fn hand_computed_clamp_negative_cases() {
        let vp = Viewport {
            top_left_x: 10.0,
            top_left_y: 20.0,
            width: 100.0,
            height: 50.0,
            min_depth: 0.0,
            max_depth: 1.0,
        };

        // Wholly left of viewport: both x edges clamp to low bound 10 (empty rect).
        let left_of = clamp_scissor(
            RawScissor {
                x: -50,
                y: 25,
                width: 20,
                height: 10,
            },
            vp,
        );
        assert_eq!(
            left_of,
            ClampedScissor {
                left: 10,
                top: 25,
                right: 10,
                bottom: 35
            }
        );
        assert!(left_of.is_empty());

        // Negative scissor height: y=100 clamps to 70, y+h=-200 clamps to 20.
        let neg_h = clamp_scissor(
            RawScissor {
                x: 30,
                y: 100,
                width: 10,
                height: -300,
            },
            vp,
        );
        assert_eq!(
            neg_h,
            ClampedScissor {
                left: 30,
                top: 70,
                right: 40,
                bottom: 20
            }
        );
        assert!(neg_h.is_empty());

        // Negative viewport origin: trunc(-10.9) = -10, trunc(-10.9 + 50.5) = 39;
        // trunc(-20.1) = -20, trunc(-20.1 + 40.5) = 20.
        let neg_vp = Viewport {
            top_left_x: -10.9,
            top_left_y: -20.1,
            width: 50.5,
            height: 40.5,
            min_depth: 0.0,
            max_depth: 1.0,
        };
        assert_eq!(
            clamp_scissor(
                RawScissor {
                    x: -100,
                    y: -100,
                    width: 300,
                    height: 300
                },
                neg_vp
            ),
            ClampedScissor {
                left: -10,
                top: -20,
                right: 39,
                bottom: 20
            }
        );

        // Negative viewport extent (vp_min = 100 > vp_max = 50): flush order gives
        // edge < 100 => 100, edge >= 100 => min(edge, 50) = 50.
        let inv_vp = Viewport {
            top_left_x: 100.0,
            top_left_y: 0.0,
            width: -50.0,
            height: 0.0,
            min_depth: 0.0,
            max_depth: 1.0,
        };
        assert_eq!(clamp_edge(20, 100, 50), 100);
        assert_eq!(clamp_edge(100, 100, 50), 50);
        assert_eq!(clamp_edge(150, 100, 50), 50);
        assert_eq!(
            clamp_scissor(
                RawScissor {
                    x: 20,
                    y: 0,
                    width: 130,
                    height: 0
                },
                inv_vp
            ),
            ClampedScissor {
                left: 100,
                top: 0,
                right: 50,
                bottom: 0
            }
        );
    }

    #[test]
    fn hand_computed_clamp_nan_cases() {
        assert_eq!(cvtt_f32_to_i32(f32::NAN), i32::MIN);
        assert_eq!(cvtt_f32_to_i32(f32::INFINITY), i32::MIN);
        assert_eq!(cvtt_f32_to_i32(f32::NEG_INFINITY), i32::MIN);

        // NaN viewport origin: both min and max bounds are i32::MIN => every edge becomes i32::MIN.
        let nan_origin = Viewport {
            top_left_x: f32::NAN,
            top_left_y: f32::NAN,
            width: 1920.0,
            height: 1080.0,
            min_depth: 0.0,
            max_depth: 1.0,
        };
        assert_eq!(
            clamp_scissor(
                RawScissor {
                    x: 0,
                    y: 0,
                    width: 1920,
                    height: 1080
                },
                nan_origin
            ),
            ClampedScissor {
                left: i32::MIN,
                top: i32::MIN,
                right: i32::MIN,
                bottom: i32::MIN
            }
        );

        // NaN only in width: min_x = 10, max_x = i32::MIN.
        // left = 5 < 10 => 10; right = 25 >= 10 => min(25, i32::MIN) = i32::MIN.
        let nan_width = Viewport {
            top_left_x: 10.0,
            top_left_y: 20.0,
            width: f32::NAN,
            height: 50.0,
            min_depth: 0.0,
            max_depth: 1.0,
        };
        assert_eq!(
            clamp_scissor(
                RawScissor {
                    x: 5,
                    y: 25,
                    width: 20,
                    height: 10
                },
                nan_width
            ),
            ClampedScissor {
                left: 10,
                top: 25,
                right: i32::MIN,
                bottom: 35
            }
        );
    }

    #[test]
    fn hand_computed_clamp_empty_rectangle_cases() {
        let vp = Viewport {
            top_left_x: 0.0,
            top_left_y: 0.0,
            width: 1920.0,
            height: 1080.0,
            min_depth: 0.0,
            max_depth: 1.0,
        };

        let zero_sc = clamp_scissor(
            RawScissor {
                x: 50,
                y: 60,
                width: 0,
                height: 0,
            },
            vp,
        );
        assert_eq!(
            zero_sc,
            ClampedScissor {
                left: 50,
                top: 60,
                right: 50,
                bottom: 60
            }
        );
        assert!(zero_sc.is_empty());

        let right_of = clamp_scissor(
            RawScissor {
                x: 2000,
                y: 100,
                width: 100,
                height: 50,
            },
            vp,
        );
        assert_eq!(
            right_of,
            ClampedScissor {
                left: 1920,
                top: 100,
                right: 1920,
                bottom: 150
            }
        );
        assert!(right_of.is_empty());

        let zero_vp = Viewport {
            top_left_x: 100.0,
            top_left_y: 200.0,
            width: 0.0,
            height: 0.0,
            min_depth: 0.0,
            max_depth: 1.0,
        };
        let collapsed = clamp_scissor(DEFAULT_SCISSOR, zero_vp);
        assert_eq!(
            collapsed,
            ClampedScissor {
                left: 100,
                top: 200,
                right: 100,
                bottom: 200
            }
        );
        assert!(collapsed.is_empty());
    }

    #[test]
    fn short_buffers_return_short_read() {
        let (_, _, buf) = distinct_window();
        for len in [0, 3, 23, 24, 39] {
            assert!(decode_window(&buf[..len]).is_err());
            assert!(decode_flush_from_window(&buf[..len], BIT_VIEWPORT).is_err());
        }

        let mut ctx = vec![0u8; 0x12360];
        ctx[0x12338..0x12360].copy_from_slice(&buf);
        assert!(decode_context(&ctx, BIT_VIEWPORT).is_ok());
        assert!(decode_context(&ctx[..0x1235f], BIT_VIEWPORT).is_err());
    }

    fn shift(mut f: FieldSpec, delta: isize) -> FieldSpec {
        f.offset = f.offset.checked_add_signed(delta).unwrap();
        f
    }

    #[test]
    fn changing_any_single_offset_breaks_hand_written_expectations() {
        let (expected_vp, expected_sc, buf) = distinct_window();
        let expected = (expected_vp, expected_sc);
        assert_eq!(decode_window(&buf).unwrap(), expected);
        let b = WindowLayout::BUILD_1_0_2_1;

        let mutations = [
            (
                "viewport_x+1",
                WindowLayout {
                    viewport_x: shift(b.viewport_x, 1),
                    ..b
                },
            ),
            (
                "viewport_y-1",
                WindowLayout {
                    viewport_y: shift(b.viewport_y, -1),
                    ..b
                },
            ),
            (
                "viewport_y+1",
                WindowLayout {
                    viewport_y: shift(b.viewport_y, 1),
                    ..b
                },
            ),
            (
                "viewport_width-1",
                WindowLayout {
                    viewport_width: shift(b.viewport_width, -1),
                    ..b
                },
            ),
            (
                "viewport_width+1",
                WindowLayout {
                    viewport_width: shift(b.viewport_width, 1),
                    ..b
                },
            ),
            (
                "viewport_height-1",
                WindowLayout {
                    viewport_height: shift(b.viewport_height, -1),
                    ..b
                },
            ),
            (
                "viewport_height+1",
                WindowLayout {
                    viewport_height: shift(b.viewport_height, 1),
                    ..b
                },
            ),
            (
                "viewport_min_depth-1",
                WindowLayout {
                    viewport_min_depth: shift(b.viewport_min_depth, -1),
                    ..b
                },
            ),
            (
                "viewport_min_depth+1",
                WindowLayout {
                    viewport_min_depth: shift(b.viewport_min_depth, 1),
                    ..b
                },
            ),
            (
                "viewport_max_depth-1",
                WindowLayout {
                    viewport_max_depth: shift(b.viewport_max_depth, -1),
                    ..b
                },
            ),
            (
                "viewport_max_depth+1",
                WindowLayout {
                    viewport_max_depth: shift(b.viewport_max_depth, 1),
                    ..b
                },
            ),
            (
                "scissor_x-1",
                WindowLayout {
                    scissor_x: shift(b.scissor_x, -1),
                    ..b
                },
            ),
            (
                "scissor_x+1",
                WindowLayout {
                    scissor_x: shift(b.scissor_x, 1),
                    ..b
                },
            ),
            (
                "scissor_y-1",
                WindowLayout {
                    scissor_y: shift(b.scissor_y, -1),
                    ..b
                },
            ),
            (
                "scissor_y+1",
                WindowLayout {
                    scissor_y: shift(b.scissor_y, 1),
                    ..b
                },
            ),
            (
                "scissor_width-1",
                WindowLayout {
                    scissor_width: shift(b.scissor_width, -1),
                    ..b
                },
            ),
            (
                "scissor_width+1",
                WindowLayout {
                    scissor_width: shift(b.scissor_width, 1),
                    ..b
                },
            ),
            (
                "scissor_height-1",
                WindowLayout {
                    scissor_height: shift(b.scissor_height, -1),
                    ..b
                },
            ),
            (
                "scissor_height+1",
                WindowLayout {
                    scissor_height: shift(b.scissor_height, 1),
                    ..b
                },
            ),
        ];

        for (label, mutated) in mutations {
            assert_ne!(
                decode_window_with(&buf, &mutated).ok(),
                Some(expected),
                "mutation {label} went undetected"
            );
        }

        // Context live_base placed at literal 0x12338, mutated by -1 and +1.
        let mut ctx = vec![0x7fu8; 0x12360];
        ctx[0x12338..0x12360].copy_from_slice(&buf);
        let expected_flush = ViewportScissorFlush {
            action: DirtyAction::ScissorThenViewport,
            clamped_scissor: Some(clamp_scissor(expected_sc, expected_vp)),
            scissor_shadow_write: Some(expected_sc),
            viewport: Some(expected_vp),
        };
        assert_eq!(decode_context(&ctx, BIT_VIEWPORT).unwrap(), expected_flush);

        let bc = ContextLayout::BUILD_1_0_2_1;
        for (label, live_base) in [
            ("live_base-1", bc.live_base - 1),
            ("live_base+1", bc.live_base + 1),
        ] {
            let mutated = ContextLayout { live_base, ..bc };
            assert_ne!(
                decode_context_with(&ctx, BIT_VIEWPORT, &mutated).ok(),
                Some(expected_flush),
                "mutation {label} went undetected"
            );
        }
    }
}
