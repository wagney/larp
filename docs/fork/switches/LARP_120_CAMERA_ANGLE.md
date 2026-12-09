# `LARP_120_CAMERA_ANGLE`

- **Default:** unset (off)
- **Task:** bug fix/diagnostic, outside the task list (moesuito-dev/larp#120; upstream larpcity/larp#4729)
- **Owner:** @wagney
- **PR:** (this PR)
- **Menu:** no
- **Expires:** the #120 diagnosis (its A/B on machine J), or 2026-12-20 (M26 merged 2026-12-06, +14 days)

Counts only; changes nothing the player sees (the `Of::Fsr` path with it off is line-for-line the original, behind one cached env read in `View::probe`'s caller). With it on, each FSR-generated picture logs one `frame generation camera probe (FSR)` line: the largest axis turn in degrees and the position delta against the previous generated frame's camera, the projection slack `View::of_dispatch` passed (the largest relative near/far/fov difference it accepted; the dispatch carries no record index, so there is no index to compare — a record of another frame with the same projection passes with a slack like any other's), and whether `reset` fired.

That splits #120's hypotheses on the same fast-turn recording: bad pictures lining up with the largest turns support no-reset-on-a-large-turn; a large turn with no matching motion is the record-index path. Code: `View::probe` and `camera_angle_probe` in `crates/larp-gpu/src/dlssfg.rs`, called from `Of::Fsr` only. A probe run is never a timing run; `cargo test -p larp-gpu probe_reads_turn` covers the pure math.
