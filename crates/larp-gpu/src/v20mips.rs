//! V20's mip-cap switch: when the kept textures have to give up room, drop a
//! block-compressed one before the least recently kept one (ADR 0050, the
//! 8 GB baseline).
//!
//! Behind `LARP_V20_MIPS_BC=1`, off by default. Off, [`on`] is `false` and
//! the store's trim is exactly as it was: the least recently kept
//! texture leaves, block-compressed or not.
//!
//! Why block-compressed first, and why this order and not a flat cap: the
//! 8 GB study (V20's options note, `docs/plan/V20-options.md`, row 10 of the
//! prior read) found that cutting the two largest mips of *all* formats gave
//! light bursts on camera cuts, while cutting block-compressed ones did not.
//! Block-compressed textures are also the cheapest to bring back — a decoded
//! one is a full-size image of the same data — so the room they free costs
//! the least work to replace. This module only decides *which* kept texture
//! the trim gives up; [`crate::mips`]'s `Store` does the dropping and the
//! counting, unchanged.
//!
//! It only acts when the trim fires, which is when the card's use is over
//! [`crate::cardmem`]'s target — the budget less a margin that
//! `v20margin` can shrink (larp#29, its own PR). With a near-budget target the
//! trim rarely fires and this switch does nothing; the two are not
//! independent levers of one measurement.
//!
//! What it does **not** do: it does not cap mips by level, and it does not
//! touch a texture in use (`Kept`, `users > 0` are not in the store's
//! `kept` list to begin with). It is a re-ordering of the eviction, nothing
//! more, so it changes no image a frame shows — the contact sheet for it is
//! V20's A/B, not this switch's own.

use std::ffi::OsStr;
use std::sync::OnceLock;

/// The switch that makes the trim drop a block-compressed texture first.
pub const SWITCH: &str = "LARP_V20_MIPS_BC";

/// Whether the trim prefers a block-compressed texture when it has to drop
/// one. Off by default; reads the switch once.
#[inline]
pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| switch_is_on(std::env::var_os(SWITCH).as_deref()))
}

fn switch_is_on(value: Option<&OsStr>) -> bool {
    value.and_then(|v| v.to_str()) == Some("1")
}

/// Whether a kept texture of the DXGI `format` is block-compressed, so the
/// trim prefers it when [`on`]. `false` for a format this build does not
/// know, which keeps it in the oldest-first order it would have had.
///
/// The block size is the classifier's own test: `larp_formats::texture::format`
/// reports 4 texels per element side for BC1–BC7 and the ASTC-like ones, 1
/// for the rest. Reading it from there keeps one list of DXGI formats in the
/// tree rather than a second one here that could drift from it.
pub fn block_compressed(format: u32) -> bool {
    larp_formats::texture::format(format).is_some_and(|f| f.block == 4)
}

/// The DXGI format of a texture description as words, for a caller that has
/// the key and not the struct.
///
/// The key is `crate::resource::ResourceDesc`'s layout, `#[repr(C)]`, so
/// `alignment: u64` is 8-aligned and puts **4 padding bytes after `dimension`**:
/// `dimension` 0, padding 4, `alignment` 8, `width` 16, `height` 24,
/// `depth_or_array_size` 28, `mip_levels` 30, **`format` 32**. That is word 8,
/// not word 7 (word 7 is depth and levels). A BC1 2D texture of 10 levels has
/// word 7 = `0x000A_0001` and word 8 = 71.
///
/// Reading `key[8]` and not an offset keeps this in step with how the rest of
/// the fork reads the key (`texture.rs` logs `desc[8]` as the format, `mips.rs`
/// `shifted_layout` reads the level count from the high half of `k[7]`).
pub fn format_of(key: &[u32; 14]) -> u32 {
    key[8]
}

/// How many **frames** a block-compressed texture must have been kept before
/// the trim prefers it over the oldest plain one. A texture kept in the current
/// frame is the one most likely to be asked for again next frame (a camera cut
/// back, a LOD flip); dropping it first would re-make and re-upload it while
/// stale plain textures stay, which is the burst this switch exists to avoid.
///
/// Frames, not kept-list ticks: `Store::tick` advances once per texture that
/// enters the kept list, so a streaming-heavy frame can run sixty of them and
/// a tick-based floor would not protect the texture kept in the frame the trim
/// runs in. `MIN_AGE` is a frame count so the rule says what it means.
pub const MIN_AGE_FRAMES: u64 = 2;

/// The aged block-compressed ticks of a kept list, oldest first: the trim's
/// one pass. Called **once per trim**; the drops then take from the front.
///
/// `entries` is `(tick, kept_frame, format)` in `kept` order, which the store
/// keeps by tick, and `Store::release` stamps `kept_frame` with the tick, so
/// `kept_frame` never decreases here: the first entry newer than the floor
/// ends the scan.
pub fn aged_block_ticks(
    entries: impl Iterator<Item = (u64, u64, u32)>,
    now_frame: u64,
) -> Vec<u64> {
    let floor = now_frame.saturating_sub(MIN_AGE_FRAMES);
    let mut out = Vec::new();
    for (tick, frame, format) in entries {
        if frame > floor {
            break;
        }
        if block_compressed(format) {
            out.push(tick);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switch_is_on_only_for_one() {
        assert!(!switch_is_on(None));
        assert!(!switch_is_on(Some(OsStr::new("0"))));
        assert!(!switch_is_on(Some(OsStr::new("on"))));
        assert!(!switch_is_on(Some(OsStr::new(""))));
        assert!(switch_is_on(Some(OsStr::new("1"))));
    }

    #[test]
    fn the_format_is_word_eight_and_not_word_seven() {
        // The 4 padding bytes `alignment: u64`'s 8-alignment puts after
        // `dimension` are the whole point of the offset: a BC1 2D texture of 10
        // levels has word 7 = `(depth_or_array_size, mip_levels)` and word 8 =
        // the DXGI format. Reading word 7 would read levels, not the format.
        let mut key = [0u32; 14];
        key[7] = (1 << 16) | 10; // depth_or_array_size 1, mip_levels 10
        key[8] = 71; // DXGI_FORMAT_BC1_UNORM
        assert_eq!(format_of(&key), 71);
        assert_ne!(format_of(&key), key[7]);
    }

    #[test]
    fn the_aged_block_ones_come_out_in_kept_order() {
        // The trim takes them from the front, so the order is the drop order.
        assert_eq!(
            aged_block_ticks(
                [(1u64, 1u64, 28u32), (2, 2, 71), (3, 3, 98)].into_iter(),
                100
            ),
            vec![2, 3]
        );
    }

    #[test]
    fn no_aged_block_one_is_an_empty_list_not_a_stop() {
        // The case the trim's fallback exists for: plain textures going once
        // the block ones are gone. An empty list means "pop_first from here on",
        // never "stop trimming".
        assert_eq!(
            aged_block_ticks(
                [(1u64, 1u64, 28u32), (2, 2, 10), (3, 3, 87)].into_iter(),
                100
            ),
            Vec::<u64>::new()
        );
        assert_eq!(aged_block_ticks(std::iter::empty(), 100), Vec::<u64>::new());
    }

    #[test]
    fn a_block_texture_kept_this_frame_is_not_aged() {
        // One BC texture kept in THIS frame (frame 100, now 100) beside plain
        // ones kept frames ago: it is the most likely to be wanted again, so it
        // stays out of the list.
        assert_eq!(
            aged_block_ticks([(1u64, 1u64, 28u32), (999, 100, 71)].into_iter(), 100),
            Vec::<u64>::new()
        );
        // Once it is old enough in FRAMES it is in.
        let aged = 100u64 - MIN_AGE_FRAMES;
        assert_eq!(
            aged_block_ticks([(1u64, 1u64, 28u32), (999, aged, 71)].into_iter(), 100),
            vec![999]
        );
    }

    #[test]
    fn the_pass_stops_at_the_first_entry_newer_than_the_floor() {
        // `kept_frame` never decreases along the list, so nothing past the
        // first too-new entry can qualify. A trailing old block entry must not
        // be reached; if the pass walks past the boundary it appears here.
        let too_new = 100u64;
        let floor = 100u64 - MIN_AGE_FRAMES;
        assert_eq!(
            aged_block_ticks(
                [
                    (1u64, 1u64, 28u32), // old, plain
                    (3, too_new, 71),    // too new: the pass stops here
                    (5, floor - 10, 71), // old AND block: must not be seen
                ]
                .into_iter(),
                too_new
            ),
            Vec::<u64>::new(),
            "an unwalked tail must not enter the list"
        );
    }

    #[test]
    fn a_list_where_every_entry_is_too_new_gives_an_empty_list() {
        assert_eq!(
            aged_block_ticks([(7u64, 100u64, 71u32)].into_iter(), 100),
            Vec::<u64>::new()
        );
    }

    #[test]
    fn a_streaming_frame_of_ticks_does_not_age_a_texture() {
        // The units bug the review found: 60 ticks can pass inside ONE frame.
        // A texture kept this frame has tick 999 but frame 100 -- it must still
        // be protected, which a tick-based floor would not do.
        let many_plain: Vec<(u64, u64, u32)> = (1..=200).map(|t| (t, 1u64, 28u32)).collect();
        let mut kept = many_plain;
        kept.push((999, 100, 71)); // BC, kept this frame, after 60+ ticks
        // The 200 plain entries are in frame 1 (aged); the BC one is kept in
        // frame 100 = now, so it is NOT aged: the pass never lists it. That is
        // the units fix -- a tick-based floor would have seen 200 ticks pass
        // and picked it anyway.
        assert_eq!(
            aged_block_ticks(kept.into_iter(), 100),
            Vec::<u64>::new(),
            "the BC entry is too new to be preferred, whatever its tick"
        );
    }

    #[test]
    fn the_drop_order_is_the_block_one_then_the_plain_ones_oldest_first() {
        // The order the review asked to pin: one aged block entry followed by
        // several aged plain ones, and a trim of four. The block entry goes
        // first, then the plain ones oldest first -- the same order as before
        // the one-pass change, which shows the change is only in cost.
        let entries: Vec<(u64, u64, u32)> = vec![
            (1, 1, 28), // plain, oldest
            (2, 1, 28), // plain
            (3, 1, 71), // BLOCK
            (4, 1, 28), // plain
            (5, 1, 28), // plain
        ];
        let bc = aged_block_ticks(entries.iter().copied(), 100);
        assert_eq!(bc, vec![3], "only the block one is preferred");
        // The trim takes from `bc` first, then `pop_first`: 3, then 1, 2, 4.
        let mut rest: Vec<u64> = entries.iter().map(|e| e.0).filter(|t| *t != 3).collect();
        rest.sort_unstable();
        let order: Vec<u64> = bc.into_iter().chain(rest).take(4).collect();
        assert_eq!(order, vec![3, 1, 2, 4]);
    }

    #[test]
    fn the_block_formats_are_the_block_ones() {
        // Every range the classifier marks with `block == 4`, one number from
        // each arm: BC1-BC3 (70-72, 8 bytes), BC4/BC5 (79-81, 8), BC1-BC3 sRGB
        // and BC4/BC5 SNORM (73-78, 82-84, 16), BC6H/BC7 (94-99, 16). A later
        // edit to `70..=72 | 79..=81` or to `73..=78 | 82..=84 | 94..=99` is
        // caught here.
        for bc in [70u32, 71, 72, 73, 78, 79, 80, 81, 82, 84, 94, 95, 98, 99] {
            assert!(block_compressed(bc), "DXGI {bc} is block-compressed");
        }
        // Formats the classifier marks block == 1, and one it refuses.
        for plain in [28u32, 10, 87, 91, 60, 115] {
            assert!(!block_compressed(plain), "DXGI {plain} is not");
        }
        assert!(!block_compressed(0xFFFF_FFFF));
    }
}
