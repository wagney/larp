# `LARP_V35_DISPATCHER`

- **Default:** 0 (off; `1` turns it on)
- **Task:** V35 (moesuito-dev/porto#716, ADR 0055 T2)
- **Owner:** @telleszin
- **PR:** #82
- **Expires:** 2026-12-20 (carries E25's probe expiry forward; replaced or promoted once T3+ consumers depend on the dispatcher)
- **Menu:** no
- **Code:** `crates/larp-loader/src/callhook.rs`, `crates/larp-gpu/src/v35.rs`, `crates/larp-hle/src/seam.rs`, `crates/larp-hle/src/e25_hook.rs`, `apps/larp/src/v21c_hook.rs`, `crates/larp-hle/src/v21d.rs`

Shared seam dispatcher across the title's 16 `list-wrapper` entry points (ADR 0055 T2). Changes nothing drawn when only observation consumers (E25, E28) are active.

- **One patch per wrapper, armed only when consumed:** `seam::install` registers active consumers (E25 when `LARP_E25_PROBE=1`, E28 when `LARP_E28_PROBE=1`, E29 when `LARP_E29_CENSUS=1`, and future T3+ recorders) and patches only wrappers returned by `wrappers_to_patch` (those with at least one registered consumer), after verifying each wrapper's 32-byte BLAKE3 window against the reference build. Wrappers with no consumer are left unpatched. When `LARP_V35_DISPATCHER=1`, `e25_hook::install` stands down (Rule 10) so no wrapper is ever patched twice.
- **Skip-capable entry trampoline (`callhook::hook_entry_dispatch`):** each consumer returns `Action::Continue` (run the relocated prologue and original wrapper body) or `Action::Skip(u64)` (return immediately to the caller with the chosen `rax` without executing the wrapper body).
- **Real nesting detection (`callhook::after_stub`):** when a call continues into the wrapper body, V35 redirects `r.ret` through `v35_after` (composing LIFO with E28's return stub) so `WRAPPER_DEPTH` stays elevated for the full wrapper body and decrements on actual return. Any nested wrapper call inside a wrapper body is counted in `nested=`.
- **Thread-local owner token (`v35::acquire_owner`):** `!Send` RAII `OwnerGuard` held by call-site hooks (`v21c_hook.rs`, `v21d.rs`) via `v35::on().then(v35::acquire_owner)` (zero TLS RMW when off). While held on the calling thread, the dispatcher passes straight through to the original wrapper without running seam consumers, and releases the token automatically on return or unwind. Note: for the E25/E28 agreement check (`LARP_V35_DISPATCHER=1` vs `0`), run with V21c and V21d off (or add `owner_bypass` back to E25's totals), since site-owned calls bypass seam consumers by design.
- **Cost measurement — what each figure covers:**
  - **In-game `V35 cost:` / `V35 summary:` lines (30 s window in `host.rs::presented`):** 1-in-64 `rdtsc` samples stored in lock-free per-wrapper atomic rings (`RING_LEN = 4096`, zero mutex/allocation on recording threads) with thread-local counter batching. Reports `dispatch_med_ns` / `dispatch_p95_ns` (bookkeeping inside `dispatch` excluding consumer callbacks) and `consumer_med_ns` / `consumer_p95_ns` (time inside registered consumers) separately, each minus the calibrated 1,000-pair empty `rdtsc` median (`resolved = empty_spread_ns <= 10.0`). The fixed register-save/restore cost of the assembly thunk sits outside `dispatch` and is captured by the synthetic micro-benchmark and the fps A/B.
  - **Synthetic micro-benchmark (`cargo test -p larp-hle v35_microbench --release -- --ignored --nocapture`):** detours a synthetic wrapper with the real `DISPATCH[14]` and one no-op consumer, measuring the full end-to-end call cost (thunk register saves + `dispatch` + return stub + relocated prologue) warm, cold (`clflush`), with owner token held, and across 4 parallel threads.
- **Switch off:** logs `V35 seam dispatcher: off (LARP_V35_DISPATCHER is not 1; nothing hooked)` once at startup and leaves the legacy `e25_hook` path unchanged.
