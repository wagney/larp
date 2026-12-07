# `LARP_E21_PROBE`

- **Default:** off (`1` turns it on)
- **Task:** E21 (moesuito-dev/porto#608)
- **Owner:** @wagney, @moesuito
- **PR:** #15
- **Expires:** 2026-12-20 (M26 merged 2026-12-06, +14 days)
- **Menu:** no

Counters only: a line per host pipeline made after the title's hold at its menu (who made it: a drawing thread or a worker; its time translating, in the driver with a blob or compiling, reading the blob; the translation cache's found/missed/written), a line per translation outside a make and per draw that waited for a worker, the draws skipped for a pipeline being made under `LARP_OPT_ASYNC_WORLD_PSOS`, the boot's counts, and every 5 s the counts. Changes nothing larp does; no file written. Code in `crates/porto-e21probe`.

A probe run is never a performance run, so it has no A/B of its own: it is removed with the E21 study, or kept for M26's warm check.
