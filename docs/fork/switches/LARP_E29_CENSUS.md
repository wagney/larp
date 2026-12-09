# `LARP_E29_CENSUS`

- **Default:** 0 (off; `1` turns it on)
- **Task:** E29 (moesuito-dev/porto#717, ADR 0055 T3)
- **Owner:** @telleszin
- **PR:** #83
- **Expires:** 2026-12-15 (E29 deadline, 1 week from claim)
- **Menu:** no
- **Code:** `crates/larp-gpu/src/e29.rs`, `crates/larp-hle/src/e25_hook.rs`

Plain-load context reader (zero OS/kernel calls) and per-`(phase, wrapper_kind)` call-shape census at the 16 `list-wrapper` entries. Counters and sampled timers only; changes nothing drawn.

- **Zero syscalls on the read path:** reads only verified Level-A fields (from E2a, E2b, E2d, `v21c_reader.rs`) directly from the live recording context on the calling thread via plain pointer loads (`read_entry`). Never calls `ReadProcessMemory`, `VirtualQuery`, or any OS API. Null or non-canonical pointers are rejected before any load and mark the affected group(s) as `unknown`.
- **Shared hooks (Rule 10):** reuses E25's 16 `list-wrapper` entry hooks (`crates/larp-hle/src/e25_hook.rs`), never placing a second patch on any entry. Uses E28's tag-only phase hook (`LARP_E28_PHASE_TAG=1`) for the innermost active phase on the calling thread. (When V35's seam dispatcher merges, E29 will also register as a consumer in `seam::install`.)
- **Coexistence with E28:** E29 samples `rdtsc` on 1 call in 64 at offset phase 32 (`seq % 64 == 32`), whereas E28 times entry-to-return at phase 0 (`seq % 64 == 0`), so both can run in the same session without timing the same call.
- **Per-window report (30 s, closed on Present via `e28::end_frame`):** logs one `E29 summary` line (including `rdtsc` empty-pair calibration and `resolved` flag) and one `E29 pair` line per `(phase, wrapper_kind)` with calls/frame, full-key shapes (`distinct`, `cover90`, `cover99`), state-only shapes without `arg_shape` (`state_distinct`, `state_c90`, `state_c99`, separating state variety from direct-draw vertex/group counts), dirty shares (`pipe_dirty` = effective cached-entry staleness including graphics PSO override check and compute `[program+0x120] != cache`, `pipe_group` = raw pre-registered pipeline dirty-group bit share `merged_lo & 0x80fd_0000` / `merged_hi & bit 17`, `root_dirty`, `rt_dirty`, `barrier`), unknown counts per group, and median/p95 ns for both the context read and the shape-key check. For indirect wrappers, `arg_shape` encodes wrapper/signature identity, non-zero `r8` (offset/secondary arg), and `r9` bucket (transient buffer pointer addresses are intentionally not hashed). No raw pointer or address is ever logged.
- **Switch off:** logs `E29 census: off (LARP_E29_CENSUS is not 1; nothing installed or allocated)` once at startup and installs/allocates nothing.
