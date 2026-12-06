//! The decoder of the blend factor, the stencil and the depth bounds (piece P04, part of N2; porto#473).
//!
//! What the game's state flush sends for the blend factor, the stencil reference and the depth
//! bounds. From porto `docs/re/E02e-remaining-graphics-state.md`: level A for the three calls and
//! their bits, B for the depth bounds' list slot name. Offsets are those of build 1.0.2.1, kept as
//! data in [`Layout`]. The three states the fallback ignores today are not here.

use porto_types::GameAddress;

use crate::input_assembly::{Fetch, Unfetched, Window, fetch};
use crate::reader::ShortRead;

/// The blend factor's dirty bit in the flush's low dirty word.
pub const BLEND_FACTOR_DIRTY: u64 = 1 << 26;
/// The stencil reference's dirty bit.
pub const STENCIL_REF_DIRTY: u64 = 1 << 25;
/// The depth bounds' own dirty bit.
pub const DEPTH_BOUNDS_DIRTY: u64 = 1 << 30;
/// The render targets' bit (E2a's): it also enters the depth bounds, and sends them even when
/// they equal their shadow.
pub const TARGETS_DIRTY: u64 = 1 << 22;
/// Bit 20 (E2b's): it also enters the depth bounds.
pub const DEPTH_STATE_DIRTY: u64 = 1 << 20;

/// Where the fields are: in the context, from the executable's base, and in a depth-stencil
/// entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    /// The context's bytes a decode needs, `[start, end)`: every field below that is in the
    /// context lies in it.
    pub window: (usize, usize),
    /// Four `f32`.
    pub blend_factor: usize,
    /// The active depth-stencil entry's index (`u16`).
    pub depth_stencil: usize,
    /// `u32`.
    pub stencil_ref: usize,
    /// `[min, max]`, two `f32`.
    pub depth_bounds: usize,
    /// The last depth bounds sent, two `f32`.
    pub depth_bounds_shadow: usize,
    /// From the executable's base: the depth-stencil table's entry pointers, 8 bytes each.
    pub depth_stencil_entries: u64,
    /// In an entry: a `u32`, non-zero when the entry tests depth bounds.
    pub depth_bounds_enable: usize,
}

/// Build 1.0.2.1 (E2e).
pub const BUILD_1_0_2_1: Layout = Layout {
    window: (0x12310, 0x123f8),
    blend_factor: 0x12310,
    depth_stencil: 0x1236e,
    stencil_ref: 0x12368,
    depth_bounds: 0x12370,
    depth_bounds_shadow: 0x123f0,
    depth_stencil_entries: 0x75a58c0 + 0x10,
    depth_bounds_enable: 0x44,
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DepthBounds {
    pub min: f32,
    pub max: f32,
}

/// The depth bounds the flush sends when the active entry does not test them.
pub const NO_DEPTH_BOUNDS: DepthBounds = DepthBounds { min: 0.0, max: 1.0 };

/// The calls the flush makes for these states. `None` is no call.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Flush {
    pub blend_factor: Option<[f32; 4]>,
    pub stencil_ref: Option<u32>,
    pub depth_bounds: Option<DepthBounds>,
}

/// Why a flush is left to the fallback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// A field past the window, or past the bytes fetched.
    Short(ShortRead),
    Unfetched(Unfetched),
}

impl From<ShortRead> for Error {
    fn from(e: ShortRead) -> Self {
        Error::Short(e)
    }
}

impl From<Unfetched> for Error {
    fn from(e: Unfetched) -> Self {
        Error::Unfetched(e)
    }
}

/// The calls the state flush makes for the output state of a context, entered with the low dirty
/// word `dirty`, in an executable loaded at `image`. `context` holds [`Layout::window`] of the
/// context; `game` gives the depth-stencil table's entry pointer and the entry.
///
/// The blend factor and the stencil reference are sent whenever their bit is set. The depth
/// bounds are looked at when bit 30, 20 or 22 is set: the context's when the active entry tests
/// them, else [`NO_DEPTH_BOUNDS`]. They are sent when they differ from the shadow, a NaN on either
/// side counting as a difference, or always with bit 22.
pub fn flush(
    context: &Window,
    game: &dyn Fetch,
    layout: &Layout,
    image: GameAddress,
    dirty: u64,
) -> Result<Flush, Error> {
    let blend_factor = if dirty & BLEND_FACTOR_DIRTY != 0 {
        let mut factor = [0.0; 4];
        for (i, f) in factor.iter_mut().enumerate() {
            *f = context.f32(layout.blend_factor + 4 * i)?;
        }
        Some(factor)
    } else {
        None
    };
    let stencil_ref = if dirty & STENCIL_REF_DIRTY != 0 {
        Some(context.u32(layout.stencil_ref)?)
    } else {
        None
    };
    let depth_bounds = if dirty & (DEPTH_BOUNDS_DIRTY | DEPTH_STATE_DIRTY | TARGETS_DIRTY) != 0 {
        let wanted = depth_bounds(context, game, layout, image)?;
        let shadow = DepthBounds {
            min: context.f32(layout.depth_bounds_shadow)?,
            max: context.f32(layout.depth_bounds_shadow + 4)?,
        };
        let differs = wanted.min != shadow.min || wanted.max != shadow.max;
        (dirty & TARGETS_DIRTY != 0 || differs).then_some(wanted)
    } else {
        None
    };
    Ok(Flush {
        blend_factor,
        stencil_ref,
        depth_bounds,
    })
}

fn depth_bounds(
    context: &Window,
    game: &dyn Fetch,
    layout: &Layout,
    image: GameAddress,
) -> Result<DepthBounds, Error> {
    let index = u64::from(context.u16(layout.depth_stencil)?);
    let pointer = image
        .0
        .wrapping_add(layout.depth_stencil_entries)
        .wrapping_add(8 * index);
    let entry = GameAddress(fetch(game, GameAddress(pointer), 8)?.u64(0)?);
    let enable = fetch(game, entry, layout.depth_bounds_enable + 4)?;
    if enable.u32(layout.depth_bounds_enable)? == 0 {
        return Ok(NO_DEPTH_BOUNDS);
    }
    Ok(DepthBounds {
        min: context.f32(layout.depth_bounds)?,
        max: context.f32(layout.depth_bounds + 4)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input_assembly::tests::{Context, Fake};

    const IMAGE: u64 = 0x1_4000_0000;
    const ENTRIES: u64 = 0x90_0000;
    const L: Layout = BUILD_1_0_2_1;
    const ALL_DEPTH_BOUNDS: u64 = DEPTH_BOUNDS_DIRTY | DEPTH_STATE_DIRTY | TARGETS_DIRTY;

    /// Depth-stencil entries 0 (no depth bounds) and 3 (depth bounds), entry 3 active, bounds
    /// `[0.25, 0.75]`, and a shadow that holds them already.
    fn context() -> (Context, Fake) {
        let mut f = Fake::default();
        f.region(IMAGE + L.depth_stencil_entries, 0x100);
        f.region(ENTRIES, 0x400);
        for (index, enable) in [(0u64, 0u32), (3, 1)] {
            let entry = ENTRIES + 0x100 * index;
            let at = IMAGE + L.depth_stencil_entries + 8 * index;
            f.put(at, &entry.to_le_bytes());
            f.put(entry + L.depth_bounds_enable as u64, &enable.to_le_bytes());
        }
        let mut c = Context::new();
        c.put(L.depth_stencil, &3u16.to_le_bytes());
        bounds(&mut c, L.depth_bounds, 0.25, 0.75);
        bounds(&mut c, L.depth_bounds_shadow, 0.25, 0.75);
        (c, f)
    }

    fn bounds(c: &mut Context, at: usize, min: f32, max: f32) {
        c.put(at, &min.to_le_bytes());
        c.put(at + 4, &max.to_le_bytes());
    }

    fn try_run(c: &Context, f: &Fake, dirty: u64) -> Result<Flush, Error> {
        flush(&c.window(L.window), f, &L, GameAddress(IMAGE), dirty)
    }

    fn run(c: &Context, f: &Fake, dirty: u64) -> Flush {
        try_run(c, f, dirty).unwrap()
    }

    #[test]
    fn every_field_is_in_the_window() {
        let (start, end) = L.window;
        for (at, size) in [
            (L.blend_factor, 16),
            (L.depth_stencil, 2),
            (L.stencil_ref, 4),
            (L.depth_bounds, 8),
            (L.depth_bounds_shadow, 8),
        ] {
            assert!(start <= at && at + size <= end, "{at:#x}");
        }
    }

    #[test]
    fn the_blend_factor_is_sent_with_its_bit() {
        let (mut c, f) = context();
        for (i, v) in [0.5f32, 0.25, 1.0, 0.0].iter().enumerate() {
            c.put(L.blend_factor + 4 * i, &v.to_le_bytes());
        }
        let factor = run(&c, &f, BLEND_FACTOR_DIRTY).blend_factor;
        assert_eq!(factor, Some([0.5, 0.25, 1.0, 0.0]));
        let without = !BLEND_FACTOR_DIRTY & !ALL_DEPTH_BOUNDS;
        assert_eq!(run(&c, &f, without).blend_factor, None);
    }

    #[test]
    fn the_stencil_reference_is_sent_with_its_bit() {
        let (mut c, f) = context();
        c.put(L.stencil_ref, &0xa5u32.to_le_bytes());
        assert_eq!(run(&c, &f, STENCIL_REF_DIRTY).stencil_ref, Some(0xa5));
        let without = !STENCIL_REF_DIRTY & !ALL_DEPTH_BOUNDS;
        assert_eq!(run(&c, &f, without).stencil_ref, None);
    }

    #[test]
    fn depth_bounds_equal_to_the_shadow_are_not_sent() {
        let (c, f) = context();
        for bit in [DEPTH_BOUNDS_DIRTY, DEPTH_STATE_DIRTY] {
            assert_eq!(run(&c, &f, bit).depth_bounds, None);
        }
        assert_eq!(run(&c, &f, !ALL_DEPTH_BOUNDS).depth_bounds, None);
    }

    #[test]
    fn changed_depth_bounds_are_sent_on_any_of_the_three_bits() {
        let (mut c, f) = context();
        bounds(&mut c, L.depth_bounds, 0.1, 0.9);
        for bit in [DEPTH_BOUNDS_DIRTY, DEPTH_STATE_DIRTY, TARGETS_DIRTY] {
            let sent = Some(DepthBounds { min: 0.1, max: 0.9 });
            assert_eq!(run(&c, &f, bit).depth_bounds, sent);
        }
        assert_eq!(run(&c, &f, !ALL_DEPTH_BOUNDS).depth_bounds, None);
    }

    #[test]
    fn the_targets_bit_sends_them_even_when_equal() {
        let (c, f) = context();
        let sent = Some(DepthBounds {
            min: 0.25,
            max: 0.75,
        });
        assert_eq!(run(&c, &f, TARGETS_DIRTY).depth_bounds, sent);
    }

    #[test]
    fn an_entry_without_depth_bounds_sends_0_to_1() {
        let (mut c, f) = context();
        c.put(L.depth_stencil, &0u16.to_le_bytes());
        let sent = run(&c, &f, DEPTH_BOUNDS_DIRTY).depth_bounds;
        assert_eq!(sent, Some(NO_DEPTH_BOUNDS));
        bounds(&mut c, L.depth_bounds_shadow, 0.0, 1.0);
        assert_eq!(run(&c, &f, DEPTH_BOUNDS_DIRTY).depth_bounds, None);
    }

    #[test]
    fn a_nan_on_either_side_is_a_difference() {
        let (mut c, f) = context();
        bounds(&mut c, L.depth_bounds_shadow, f32::NAN, 0.75);
        assert!(run(&c, &f, DEPTH_BOUNDS_DIRTY).depth_bounds.is_some());
        bounds(&mut c, L.depth_bounds_shadow, 0.25, 0.75);
        bounds(&mut c, L.depth_bounds, 0.25, f32::NAN);
        assert!(run(&c, &f, DEPTH_BOUNDS_DIRTY).depth_bounds.is_some());
    }

    #[test]
    fn an_entry_that_was_not_fetched_is_an_error() {
        let (mut c, mut f) = context();
        c.put(L.depth_stencil, &9u16.to_le_bytes());
        let at = IMAGE + L.depth_stencil_entries + 8 * 9;
        f.put(at, &0xdead_0000u64.to_le_bytes());
        let at = GameAddress(0xdead_0000);
        let len = L.depth_bounds_enable + 4;
        assert_eq!(
            try_run(&c, &f, DEPTH_BOUNDS_DIRTY),
            Err(Error::Unfetched(Unfetched { at, len }))
        );
    }

    #[test]
    fn a_window_too_short_is_an_error() {
        let (c, f) = context();
        let (start, end) = L.window;
        let short = c.window((start, end - 1));
        let image = GameAddress(IMAGE);
        let result = flush(&short, &f, &L, image, DEPTH_BOUNDS_DIRTY);
        assert!(matches!(result, Err(Error::Short(_))));
    }
}
