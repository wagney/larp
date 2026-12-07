# `LARP_V20_MARGIN_MB`

- **Default:** unset (off)
- **Task:** V20 (moesuito-dev/porto#613)
- **Owner:** @julianu37
- **PR:** #29
- **Expires:** 2026-12-20 (M26 merged 2026-12-06, +14 days)
- **Menu:** no

The margin the layer keeps back from the card's budget, so the memory larp does not count (the runtime's, the driver's, DLSS's, the swap chain, the descriptor heaps) has room. The target the layer aims to stay under is the budget less this margin (`crates/larp-gpu/src/cardmem.rs`, `Figures::target`).

- **Unset (default) or `0`:** the fixed margin — a sixteenth of the budget, at least 256 MiB — exactly as before. A typo cannot remove the margin.
- **A size in MiB:** that many MiB are kept back instead, clamped to at most half the budget (so a mistyped huge value cannot stop the layer asking for any room).

**No lower clamp, on purpose.** A value below the fixed rule's 256 MiB floor (say `1`) is taken as asked: the target becomes almost the whole budget, leaving the uncounted memory no room — the failure `MARGIN_LEAST` prevents, and a thing an 8 GB A/B may want to measure on the way to a value that fits. Only unset, `0`, or a non-number falls back to the fixed rule. The chosen value is logged (INFO) at start, so each run's numbers carry the margin it used.

Why it is a lever toward 8 GB: the fixed margin is one rule for every card, but the runtime's and driver's own memory does not scale with the budget the same way, so the 8 GB card may need a smaller or larger margin than `budget/16`. V20's options note names it ("What larp does not yet bound"); which value fits is V20's to measure. A margin is a profile knob, not a gain: its A/B is interleaved, against the switch off, on machine A with the per-pool numbers (ADR 0043). Code in `crates/larp-gpu/src/v20margin.rs` (the value) and one `// porto:` place in `cardmem.rs`'s `target`.
