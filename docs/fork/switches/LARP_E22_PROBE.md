# `LARP_E22_PROBE`

- **Default:** unset (off)
- **Task:** E22 (moesuito-dev/porto#656)
- **Owner:** @julianu37
- **PR:** #42
- **Expires:** the E22 verdict, or 14 days after its A/B
- **Menu:** no

Counters only: which threads larp starts, the priority each actually ran at, and the CPU time each took over a 30 s window, one line per window. The map in `docs/re/larp-thread-priorities.md` says what the code gives each thread; this says what a run gave it. It changes nothing larp does.

**Code:** `crates/porto-e22` (the probe and its counters), wired at `crates/larp-hle/src/modules/placement.rs` and `crates/larp-gpu/src/pipeline/make.rs`, `blobs.rs`.
