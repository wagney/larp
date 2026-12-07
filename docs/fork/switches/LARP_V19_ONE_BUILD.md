# `LARP_V19_ONE_BUILD`

- **Default:** unset (off)
- **Task:** V19 (moesuito-dev/porto#612)
- **Owner:** @lucassoarescode
- **PR:** #18
- **Expires:** 2026-12-20 (M26 merged 2026-12-06, +14 days)
- **Menu:** no

One build for NVIDIA and AMD: with it on, the differences between upstream's two builds that are not chosen at start-up today (the translator's loop-exit and join-edge defaults, the integer-view mark in the table of strides, the host view heap's size and so the replacement set) follow the adapter's vendor, read once where larp already reads it (`host.rs`, `set_host_amd`). Off: this fork's `main`, upstream's AMD build, unchanged.

Plan and the table of differences: [`v19-plan.md`](../v19-plan.md). No code yet (#18 is the plan).
