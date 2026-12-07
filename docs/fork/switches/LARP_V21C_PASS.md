# `LARP_V21C_PASS`

- **Default:** unset (off; `direct` turns on direct compute-pass recording, `time` times larp's original path at the same call site)
- **Task:** V21c (moesuito-dev/porto#616)
- **Owner:** @NiceFeatures
- **PR:** #49
- **Expires:** M26 + 14 days
- **Menu:** no

Records the admitted V21c compute pass (`title+0x1469811`, `gfx_dispatch` with groups `[1, 1, 1]`) directly onto larp's `HostList` and `draw::State` (`crates/larp-gpu/src/v21c_direct.rs`, context reader in `crates/larp-gpu/src/v21c_reader.rs`, call-site hook in `apps/larp/src/v21c_hook.rs`).

- **Off (default):** `LARP_V21C_PASS` unset, empty, or `0`. Logs one off line at install and installs no hook when `LARP_V21C_PROBE` is also off.
- **`direct`:** reads the full compute context head and descriptor table before `gfx_dispatch`, flushes pending barriers when queued, validates the single-table `SLOT_TABLES` pipeline shape (`PipeSpec::check`), caches or allocates dynamic host descriptor slots and builds the `SLOT_TABLES` list, refreshes/marks UAV writes on host `Shadow` copies, and records `Dispatch(x, y, z)` directly onto `HostList`. Every fallible check completes before mutating `HostList`'s D3D12 command list, so any refusal falls back cleanly to `original`. Do not combine `LARP_V21C_PASS=direct` with `LARP_V21C_PROBE=1` (when `direct` records and skips `original`, `at_dispatch` does not run for the probe).
- **`time`:** runs `original(ctx, x, y, z)` unchanged while timing CPU nanoseconds at the call site, reporting `mean`, `median`, and `p95` µs per call in the periodic `V21c direct:` log line.
- **With `LARP_V21B_COMPARE=1`:** the V5 call runs twice, as V21b's comparator expects: first by larp's path (the reference), then by the recorder, both outputs captured and compared byte for byte. The context is read before the first run, which consumes it. Before the recorded run, its UAV outputs are overwritten with a poison byte (`0xA5`, up to V21b's 4 MiB readback cap), so a recorded run that does not write them cannot match. A call the recorder refuses (or loses, below) runs larp's path after the second run has closed, so V21b never compares larp's path with itself: the unmatched first run counts as `failed` in V21b's line, and the call as `fallback` (or `lost`) in V21c's. Only the V5 call is compared while the recorder is on. The `direct_us` it reports leaves the comparator's own work (poison, capture) out. Not a performance mode.
- **`lost`** in the `V21c direct:` line counts the calls the recorder answered `Ok` for although no `Dispatch` reached a host list (`direct::checked`, refusal `Lost`): without the guard, those calls would be lost with larp's path skipped. The hook runs larp's path for them, so the frame keeps them. It does not see a host list that was closed before the call, which larp's `HostList` does not expose. On this head the guard cannot fire: `dispatch` is the only path that returns `Ok`, and it sets `LANDED` on the same thread after the `Dispatch`, so `checked` always gets `landed = true`. `Lost` is kept as a guard for later changes, and a `lost` of `0` is not evidence of anything here.
- **A/B:** with V21b merged, image verification uses V21b's comparator (`0` differing bytes, deliberate-error controls caught, `>= 95%` recorded), and CPU cost uses M26 interleaved A/B on Series X without frame generation.
