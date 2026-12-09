# `LARP_V31_MESH`

- **Default:** unset (off); `direct` records, `time` times the original
- **Task:** V31 (moesuito-dev/porto#681)
- **Owner:** @telleszin (the module written for him, at his agreement on porto#681)
- **PR:** #112
- **Expires:** 2026-12-20 (M26 merged 2026-12-06, +14 days)
- **Menu:** no
- **Code:** `crates/larp-gpu/src/v31_mesh.rs`

The recorder of phase 25's mesh calls (`cascade shadows 2`): `DispatchMesh` and `ExecuteIndirect` with the title's mesh signature (kind 10, 12-byte records, no count buffer), recorded on larp's host list with V21d's state model (`v21d_direct.rs`) in place of the title's flush and larp's translated path. Depth-only draws (the cascades: a depth target, no colour, no or a trivial pixel stage) are recordable: the depth target goes through larp's `set_targets`, and the depth-stencil, depth-bias (constant, clamp, slope) and rasterizer state are the host pipeline's own, the same object the translated path binds. Every call it cannot reproduce exactly falls back to the translated path and is counted under its reason (`take_report_line`).

**Not wired yet.** Nothing in larp reads this switch's recorder: V31's dispatcher (moesuito-dev/larp#82's seam) calls `v31_mesh::record` when `v31_mesh::is_direct()`, and `note_recorded` / `note_refused` / `note_original` around it. Until that wiring lands, setting the switch changes nothing.

Its A/B is V31's: Series X, no frame generation, `direct` against unset, on Machine A; byte-identical checks need V21b's comparator to keep depth targets (V42).
