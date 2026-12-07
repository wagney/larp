# `LARP_M25_RT_OFF`

- **Default:** unset (off; only `1` turns it on)
- **Task:** M25 (moesuito-dev/porto#607)
- **Owner:** @LightzzN0C0DE
- **PR:** #6
- **Expires:** 2026-12-20 (M26 merged 2026-12-06, +14 days)
- **Menu:** no

Measurement only; the image is wrong with it on. `1`: every dispatch of a program with ray queries is dropped (counted as dropped, as before the host side of ray tracing is ready; with `LARP_M25_SPANS` on, a `dropped` row with `queue` `rt` counts only the ones this switch dropped, so a run can tell them from a failure); the structure builds still run. For the RT-off arm of M25's cost table (`crates/larp-gpu/src/m25.rs`, wired in `rt.rs`).
