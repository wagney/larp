# `LARP_V21D_CONTROL`

- **Default:** unset (off)
- **Task:** V21d (moesuito-dev/porto#621)
- **Owner:** @LightzzN0C0DE
- **PR:** this PR (V21d recorder, porto#621)
- **Expires:** 2026-12-20 (M26 merged 2026-12-06, +14 days)
- **Menu:** no

Comma-separated controls for `LARP_V21D_PASS=direct` (`crates/larp-gpu/src/v21d_direct.rs`):

- **`wrong-output`:** writes a null view into every shader resource view slot of the recorded table, so the draw's output is wrong: a deliberate-error control for V21b's comparator (with `LARP_V21B_COMPARE=1` the target is poisoned before the recorded draw, so the comparator must report it as differing). Visible on screen without the comparator.
