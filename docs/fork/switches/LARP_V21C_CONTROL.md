# `LARP_V21C_CONTROL`

- **Default:** unset (off)
- **Task:** V21c (moesuito-dev/porto#616)
- **Owner:** @NiceFeatures
- **PR:** #49
- **Expires:** 2026-12-20 (M26 merged 2026-12-06, +14 days)
- **Menu:** no

Comma-separated test/measurement controls for `LARP_V21C_PASS=direct` (`crates/larp-gpu/src/v21c_direct.rs`):

- **`wrong-output`:** writes a null view into every UAV slot of the direct table (the pass writes none of its outputs) and bypasses the table cache, a deliberate-error control for V21b's image comparator: with `LARP_V21B_COMPARE=1`, the outputs are poisoned before the recorded run, so the comparator must report them as differing.
- **`new-tables`:** bypasses the descriptor table cache (`TABLES`) and allocates fresh dynamic host descriptor slots on every call, for forced-miss CPU cost measurement.
