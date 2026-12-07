# `LARP_V20_STATS`

- **Default:** unset (off)
- **Task:** V20 (moesuito-dev/porto#613)
- **Owner:** @julianu37
- **PR:** #14
- **Expires:** 2026-12-20 (M26 merged 2026-12-06, +14 days)
- **Menu:** no

Memory probe: lets `hostmem::second`'s per-pool line print on a measured run **without** needing `DEBUG` in the log level (a release build caps the subscriber at INFO, so the switch prints the line at INFO instead of building a `debug!` that is dropped). The per-pool figures are `hostmem`'s and the class split (cache, placeable, the title's streaming, required — as `cardmem::line` names them) is `cardmem`'s — this switch only opens the gate (`crates/larp-gpu/src/v20.rs`), it counts nothing. Reuses `LARP_V16_STATS`'s texture figures where they overlap.
