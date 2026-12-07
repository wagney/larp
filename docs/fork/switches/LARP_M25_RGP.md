# `LARP_M25_RGP`

- **Default:** unset (off; only `1` turns it on)
- **Task:** M25 (moesuito-dev/porto#607)
- **Owner:** @LightzzN0C0DE
- **PR:** #6
- **Expires:** 2026-12-20 (M26 merged 2026-12-06, +14 days)
- **Menu:** no

Measurement only, with `LARP_M25_SPANS` on. `1`: each render phase is an RGP user event (push/pop) on the host list and each spans mark's name a marker inside it, through the AMD driver's marker extension (`amdxc64.dll`, `AmdExtD3DCreateInterface`); no AMD driver, nothing is done. For checking the spans' card time per phase against a Radeon GPU Profiler capture (`crates/larp-gpu/src/m25.rs`, wired in `cardzones::marked` and `close_on`).
