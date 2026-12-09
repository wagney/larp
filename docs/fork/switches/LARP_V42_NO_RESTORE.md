# `LARP_V42_NO_RESTORE`

- **Default:** unset (off; `1` turns it on)
- **Task:** V42 (moesuito-dev/porto#745)
- **Owner:** @moesuito
- **PR:** (this PR)
- **Expires:** 2026-12-20 (M26 merged 2026-12-06, +14 days)
- **Menu:** no
- **Code:** `crates/larp-gpu/src/v21b.rs` (`no_restore`), `crates/larp-gpu/src/v21b_readback.rs` (`before_call`)

The cross-check of V42's comparator: with `LARP_V21B_COMPARE=1` and this switch on, a compared call's targets are **not** saved before its first run nor restored before its second, and no second-run control is applied (they need the save). It is **not a negative control** for depth-only calls: phase 25's calls write depth under a monotone test, and writing the same depth twice is idempotent, so with no restore the two runs still match (machine A, 2026-12-09: p25 compared 3,949, differing 0; depth_func and skipped_draw 0/0 because they need the save). What the restore fixes is shown with the restore on, by `skipped_draw` being caught (459/459 on machine A): without the restored target, a skipped call would read as same. Kept as a diagnostic for colour or blending sites, where a carried-over target does change the result.

Read only under `LARP_V21B_COMPARE=1`; without the comparator it changes nothing. Not a performance mode, like the comparator itself.
