//! V20's margin switch: how much of the card's budget larp keeps back from
//! itself, so the driver's and the runtime's own memory has room (ADR 0050,
//! the 8 GB baseline).
//!
//! The target the layer aims to stay under is the card's budget less a
//! margin (`cardmem::Figures::target`), and that margin is what bounds the
//! memory larp does not count: what no pool names — the runtime's, the
//! driver's, DLSS's, the swap chain, the descriptor heaps — grows with the
//! budget, so the target is the budget less a margin and not the budget
//! itself (V20's options note, "What larp does not yet bound"). Today the
//! margin is fixed: a sixteenth of the budget, at least 256 MiB.
//!
//! Behind `LARP_V20_MARGIN_MB`, unset by default. Unset (or `0`), the margin
//! is exactly the fixed one: [`margin`] returns `None` and `cardmem` keeps
//! `(budget / 16).max(MARGIN_LEAST)`, byte for byte as before. Set to a size
//! in MiB, that many MiB are kept back instead — clamped to at most half the
//! budget, so a mistyped value cannot make the target smaller than the budget
//! by more than it is, which would stop the layer asking for any room at all.
//!
//! **There is no lower clamp, on purpose.** `LARP_V20_MARGIN_MB=1` really asks
//! for a 1 MiB margin, below the fixed rule's 256 MiB floor: the target is then
//! almost the whole budget, and the memory the layer does not count has no room
//! — which is the failure `MARGIN_LEAST` exists to prevent, and which an 8 GB
//! A/B may want to measure on the way to a value that fits. A value under the
//! floor is allowed because that is a thing to try, not a typo; a value that is
//! **unset, `0`, or not a number** is the one that falls back to the fixed rule
//! (never to a zero margin).
//!
//! What it is for: the 8 GB card. The fixed margin on a 16 GB card (1 GiB)
//! and on an 8 GB one (512 MiB) are the same rule, but the runtime's and
//! driver's own memory does not scale with the budget the same way, so V20
//! measures whether a smaller (or larger) margin is what fits 8 GB. A margin
//! is a profile knob, not a gain: its A/B is V20's, with the per-pool numbers.

use std::ffi::OsStr;
use std::sync::OnceLock;

/// The switch: a margin in MiB, or unset for the fixed one.
pub const SWITCH: &str = "LARP_V20_MARGIN_MB";

/// The margin in bytes this run keeps back from the card's budget, or `None`
/// for the fixed one (`cardmem`'s `(budget / 16).max(MARGIN_LEAST)`).
///
/// `budget` is the card's budget in bytes; the result is clamped to at most
/// half of it (see the module comment). Reads the switch once.
pub fn margin(budget: u64) -> Option<u64> {
    let mib = (*MIB.get_or_init(|| parse(std::env::var_os(SWITCH).as_deref())))?;
    let bytes = clamp(mib.saturating_mul(1 << 20), budget);
    // The **effective** margin, not the one asked for: above half the budget the
    // clamp decides, and a log that printed the request would disagree with the
    // target the run actually used. Once per process, as the switch is read once.
    static LOGGED: OnceLock<()> = OnceLock::new();
    LOGGED.get_or_init(|| {
        let effective = bytes >> 20;
        if effective == mib {
            tracing::info!("pool: V20 margin {effective} MiB ({SWITCH})");
        } else {
            tracing::warn!(
                "pool: V20 margin {effective} MiB ({SWITCH}; {mib} MiB asked, clamped to half the budget)"
            );
        }
    });
    Some(bytes)
}

/// A margin in bytes, held to at most half `budget` (see the module comment).
fn clamp(bytes: u64, budget: u64) -> u64 {
    bytes.min(budget / 2)
}

static MIB: OnceLock<Option<u64>> = OnceLock::new();

/// The MiB the switch names, or `None` for unset/`0`/unparsable — a bad
/// value is the fixed margin, never a zero one, so a typo cannot remove the
/// margin entirely.
fn parse(value: Option<&OsStr>) -> Option<u64> {
    value?
        .to_str()?
        .trim()
        .parse::<u64>()
        .ok()
        .filter(|&n| n != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1 << 30;
    const MIB: u64 = 1 << 20;

    #[test]
    fn unset_and_zero_are_the_fixed_margin() {
        assert_eq!(parse(None), None);
        assert_eq!(parse(Some(OsStr::new("0"))), None);
        assert_eq!(parse(Some(OsStr::new(""))), None);
        assert_eq!(parse(Some(OsStr::new("nope"))), None);
    }

    #[test]
    fn a_size_is_read_in_mib() {
        assert_eq!(parse(Some(OsStr::new("512"))), Some(512));
        assert_eq!(parse(Some(OsStr::new(" 1024 "))), Some(1024));
    }

    #[test]
    fn a_small_margin_is_taken_as_asked_no_floor() {
        // 1 MiB is below the fixed rule's 256 MiB floor, and is accepted: an
        // A/B may measure a small margin on purpose. Only unset/0/bad fall
        // back. This is the reviewer's point made a test of, not just a note.
        assert_eq!(parse(Some(OsStr::new("1"))), Some(1));
        assert_eq!(
            clamp(1 * MIB, 8 * GIB),
            MIB,
            "a 1 MiB margin on an 8 GiB card is 1 MiB"
        );
        // Unset/0/bad are still the fixed rule (parse -> None -> caller's fixed).
        assert_eq!(parse(Some(OsStr::new("0"))), None);
    }

    #[test]
    fn the_effective_margin_is_what_the_clamp_leaves() {
        // The log and the target must agree: above half the budget the clamp
        // decides, so the reported MiB is the clamped one, not the request.
        // 9000 MiB asked on an 8 GiB card -> 4 GiB effective = 4096 MiB.
        let asked = 9000u64;
        let budget = 8u64 << 30;
        let effective_mib = clamp(asked * (1 << 20), budget) >> 20;
        assert_eq!(
            effective_mib, 4096,
            "the log must report the effective margin"
        );
        assert_ne!(effective_mib, asked, "and not the one asked for");
        // Under the clamp they agree, which is the common case.
        assert_eq!(clamp(512 * (1 << 20), budget) >> 20, 512);
    }

    #[test]
    fn the_margin_is_clamped_to_half_the_budget() {
        // Through `clamp`, the function `margin` really uses: a margin larger
        // than half the budget comes back at half, so the target never drops
        // below half the budget. Removing the clamp (`bytes` alone) fails this.
        let g8 = 8 * GIB;
        assert_eq!(clamp(9000 * MIB, g8), 4 * GIB); // over half: clamped
        assert_eq!(clamp(512 * MIB, g8), 512 * MIB); // under half: unchanged
        assert_eq!(clamp(0, g8), 0);
    }
}
