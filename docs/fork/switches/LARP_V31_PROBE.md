# `LARP_V31_PROBE`

- **Default:** 0 (off; `1` turns it on)
- **Task:** V31 (moesuito-dev/porto#681)
- **Owner:** @telleszin
- **PR:** #69 (phase 78, stop-rule `ChooseAnother`), #73 (phase 25: `cascade shadows 2`)
- **Expires:** 2026-12-20 (M26 merged 2026-12-06, +14 days)
- **Menu:** no
- **Code:** `crates/larp-gpu/src/v31.rs`

Counters-only probe for V31 (`phase 25: cascade shadows 2`, selected per V21e's fallback order after `phase-78` tripped V31's stop rule on Machine A); changes nothing drawn and installs no title-function detours (so it has zero conflict with `LARP_E25_PROBE=1`).

- **Phase & list-call timing:** arms `render_phases` (`phase_invoke` for `id == 25`) and places a one-line RAII guard (`v31::call_guard`) before each of larp's 7 command-list draw / mesh / dispatch / `ExecuteIndirect` `with_state` calls (`crates/larp-gpu/src/list.rs`, leaving upstream lines untouched). Probe bookkeeping overhead (`at_pipeline` + map updates) is subtracted from both `call_ms_per_frame` and `phase_ms_per_frame`, and reported separately as `probe_overhead_ms_per_frame`.
- **Per-window report (30 s, closed in `host.rs::presented`):** logs `calls`, `calls_per_frame`, `phase_invocations`, `phase_ms_per_frame`, `call_ms_per_frame`, `non_call_ms_per_frame`, `probe_overhead_ms_per_frame`, `call_share_pct`, `us_per_call`, distinct `lists` and `threads`, distinct `pipelines`, `mesh_pipelines`, and `replaced_pipelines`, per-kind `by_kind` breakdown, `ExecuteIndirect` `indirect_sigs` `(kind, stride, has_count)`, `top_pipelines`, and the V31 stop-rule `verdict` (`Continue(rate+cpu; shape/reader pending V21d)`, `ChooseAnother(LowRate | LowCpuShare)`, or `Incomplete`). Stop-rule condition 2 (shape refusals / reader failures) waits on V21d's graphics filter and reader.
- **Switch off:** logs `v31 probe: off (LARP_V31_PROBE is not 1; nothing installed or allocated)` once at startup and installs/allocates nothing.
