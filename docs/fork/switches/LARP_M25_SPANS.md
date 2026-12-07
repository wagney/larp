# `LARP_M25_SPANS`

- **Default:** unset (off)
- **Task:** M25 (moesuito-dev/porto#607)
- **Owner:** @LightzzN0C0DE
- **PR:** #6
- **Expires:** 2026-12-20 (M26 merged 2026-12-06, +14 days)
- **Menu:** no

Measurement only, never a gain. `1` or a file path: card time per render phase and per pipeline, and CPU time per render phase on its recording thread, appended to a CSV (`crates/larp-gpu/src/m25.rs`). On, it also turns on larp's `LARP_CARD_TIMES` sums and the render-phase hook. So a run with it is a run under that instrumentation (the larger query ring, timestamps on every list): its card times compare with another `LARP_CARD_TIMES` run, not with a run with neither. Its CPU column is also taken with the spans' own locks present: a mutex on every ray-query dispatch (`ray_queries`), one per stretch (`card_stretch`) and one per phase (`phase_end`).
