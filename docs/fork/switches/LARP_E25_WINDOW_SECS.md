# `LARP_E25_WINDOW_SECS`

- **Default:** unset (30 s; any value that is not a positive integer is 30 too)
- **Task:** E25 (moesuito-dev/porto#679)
- **Owner:** @LightzzN0C0DE
- **PR:** #66
- **Expires:** 2026-12-20 (M26 merged 2026-12-06, +14 days)
- **Menu:** no

The length, in seconds, of `LARP_E25_PROBE`'s counting window (`crates/larp-gpu/src/e25.rs`). It does nothing unless `LARP_E25_PROBE=1`. A window opens on the first Present after the probe is read and closes on the first Present after this many seconds; each window logs the probe's lines (see [`LARP_E25_PROBE`](LARP_E25_PROBE.md)). It changes no drawn output.
