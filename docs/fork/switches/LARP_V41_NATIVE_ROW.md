# `LARP_V41_NATIVE_ROW`

- **Default:** unset (off)
- **Task:** V41 (moesuito-dev/porto#744)
- **Owner:** @moesuito
- **PR:** #113
- **Expires:** 2026-12-20 (M26 merged 2026-12-06, +14 days)
- **Menu:** no (a counter shown on the F9 panel; it changes nothing drawn)

Porto's native share on the F9 performance panel (medium size only): one row, `Porto  N / M (x%)`, then a dim line per recorder (`V21c`, `V21d`, and each later recorder that registers) with its N. N is the calls Porto's recorders put on a host list themselves; M is every draw and dispatch larp runs on the host (`draw::drawn() + draw::dispatched()`). Both are per title frame over the panel's last second. Code: `crates/larp-gpu/src/native_share.rs`; the row in `crates/larp-gpu/src/overlay/perf.rs`.

- **Off (default):** unset, or anything but `1`. No row, nothing counted: each entry point is one cached load of the switch and a branch; the panel is larp's.
- **`1`:** each recorder's per-list accounting (`v21c_direct::Dispatches::record`, `v21d_direct::Draws::record`) adds one to its slot (`native_share::count!`, one relaxed add); the medium panel counts title frames and, at each refresh (every 250 ms), samples N, M and the frames, and shows the difference between the oldest sample of the last second and the newest.
- **M already holds the recorded calls:** `v21c_hold_table` counts a dispatch and `v21d_hold_table` a draw (`draw.rs`), once per recorded call, so N is not added to M again. A later recorder whose calls bypass `count_drawn`/`count_dispatched` adds them to M in `native_share`, never in `draw.rs`.
- **The unit is one API call,** as larp's: an `ExecuteIndirect` counts once whatever its command count; a `DispatchMesh` counts as a draw.
- **Share:** two decimals; a share that rounds to zero but is not reads `<0.01%`, so V5's one dispatch a frame never reads `0`. With no frame in the window the row reads `-`.
- **With `LARP_V21B_COMPARE=1`:** a compared call runs twice (larp's path, then the recorder) and both count in M, so the row says `compare` instead of a share.
- **A/B:** the cost run of the task (switch off and on, V21c's recorder on in both, `LARP_PERF_OVERLAY=medium` in both, 3 × 120 s per arm, street, Series X, no frame generation). The share is a count of calls, not of CPU or card time.
