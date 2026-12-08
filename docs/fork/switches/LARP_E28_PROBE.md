# `LARP_E28_PROBE`

- **Default:** 0 (off; `1` turns it on)
- **Task:** E28 (moesuito-dev/porto#713, ADR 0055 T1)
- **Owner:** @telleszin
- **PR:** #80
- **Expires:** 2026-12-15 (E28 deadline, 1 week from claim)
- **Menu:** no
- **Code:** `crates/larp-gpu/src/e28.rs`, `crates/larp-hle/src/e25_hook.rs`, `crates/larp-gpu/src/list.rs`

Counters and sampled timers only: measures how much of each top render phase's CPU runs inside the 16 `list-wrapper` functions (entry to return), and splits that time into what a takeover still pays vs what it removes. Changes nothing drawn.

- **Shared hooks (Rule 10):** reuses E25's existing 16 `list-wrapper` entry hooks (`crates/larp-hle/src/e25_hook.rs`) and larp's existing `phase_invoke` hook (`apps/larp/src/hooks.rs`), never placing a second patch on any entry.
- **Sampled entry-to-return timing (1 in 64) & thread-local batching:** counts 100 % of wrapper entries per `(phase, wrapper)` in a thread-local buffer (zero global lock on wrapper entry) and redirects 1 in 64 returns through `callhook::after_stub`, flushing batched counts on the sampled return (or every 64 outside-wrapper list calls).
- **Named buckets:**
  - **Still paid inside wrapper:** `Bucket::Barrier` (`barrier`, `barrier_groups`, `sync_wait`) + title code inside the wrapper (`total - barrier - state - list_call - other`).
  - **Removable inside wrapper:** `Bucket::StateSet` (`set_pipeline`, `allocate_upload`, root/table/constant/view/viewport/scissor/target/VB/IB sets) + `Bucket::ListCall` (the 7 draw/dispatch/mesh/`ExecuteIndirect` recording bodies, including `execute_indirect`'s `signature::layout` and buffer lookups, bind, and descriptor-table fill) + `Bucket::OtherList` (`copy_*`, `clear_*`, `resolve*`, `*_query`, logged separately as `other=`).
  - **Outside wrapper (4a):** `Bucket::Barrier` and `Bucket::OtherList` called while no wrapper is open on that thread.
- **Per-window report (30 s, closed in `host.rs::presented`):** logs one `E28 phase:` line per active phase and one `E28 summary:` line per window.
- **Switch off:** logs `E28 probe: off (LARP_E28_PROBE is not 1; nothing installed or allocated)` once at startup and installs/allocates nothing.
