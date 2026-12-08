# `LARP_V31_PROBE`

- **Default:** 0 (off; `1` turns it on)
- **Task:** V31 (moesuito-dev/porto#681)
- **Owner:** @telleszin
- **PR:** (this PR)
- **Expires:** 2026-12-20 (M26 merged 2026-12-06, +14 days)
- **Menu:** no
- **Code:** `crates/larp-gpu/src/v31.rs`, `apps/larp/src/v31_hook.rs`

Counters-only probe for V31 (`phase-78`, render phase 78, compute); changes nothing drawn.

- **Phase & dispatch hooks:** arms `render_phases` (`phase_invoke` for `id == 78`) and detours the `gfx_dispatch` entry (`v21c::DISPATCH_RVA`) via `larp_loader::detour_found` bounded to the single function from `larp_loader::function_ends`, only after verifying the 32-byte entry BLAKE3 hash against reference build 1.0.2.1 (matching E25's hash). Mutually exclusive with `LARP_E25_PROBE=1`: if `LARP_E25_PROBE=1` is set, V31 does not arm its `gfx_dispatch` detour and logs `V31 probe: not armed, E25's hook holds gfx_dispatch`. Outside phase 78, the detour forwards all four `u64` arguments immediately after one thread-local check.
- **Per-window report (30 s, closed in `host.rs::presented`):** logs `calls`, `calls_per_frame`, `phase_invocations`, `phase_ms_per_frame`, `dispatch_ms_per_frame`, `non_dispatch_ms_per_frame`, `dispatch_share_pct`, `us_per_call`, distinct `call_sites` and `top_site`, distinct `contexts` and `threads`, distinct `pipelines` and `replaced_pipelines`, `accepted` / `refused` counts (via `v21c::refusal_of`), read-only context head reader counts (`v21c::reader::read`), and the V31 stop-rule `verdict` (`Continue`, `ChooseAnother(...)`, or `Incomplete`).
- **Switch off:** logs `v31 probe: off (LARP_V31_PROBE is not 1; nothing installed or allocated)` once at startup and installs/allocates nothing.
