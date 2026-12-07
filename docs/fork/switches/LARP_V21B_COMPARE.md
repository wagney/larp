# `LARP_V21B_COMPARE`

- **Default:** unset (off)
- **Task:** V21b (moesuito-dev/porto#620)
- **Owner:** @telleszin (building on #13 and #26 by @julianu37)
- **PR:** #13, #26, #43, #55
- **Expires:** 2026-12-20 (M26 merged 2026-12-06, +14 days)
- **Menu:** no

Image comparator: a pass at each site (V5's compute dispatch `0x1469811`, V6's graphics draw `0x0110_9bff`) is run twice by larp's path and the two outputs compared byte for byte, with the deliberate-error controls (output, texel, constant).

`V5_SITE` (`0x1469811`) is wired through V21c's shared call-site hook (`apps/larp/src/v21c_hook.rs`) and `V6_SITE` (`0x0110_9bff`) through V21d's shared call-site hook (`crates/larp-hle/src/v21d.rs`), each using a single patch per `AGENTS.md` rule 10 with per-thread `(Site, PassRun, seq)` scoping (tagged at command-record time on the calling thread and drained on fence completion by `crates/larp-gpu/src/v21b_readback.rs`, compiled in both release and diagnostics builds) and periodic `v21b compare` reporting (including `hook_calls` and per-reason `skips`). On Machine B (`moesuito-dev/porto#620`, one observation at one host/SHA), V5's site (`0x1469811`) was observed as write-only (1 stage, 2 UAV table entries, 0 SRVs, 0 CBVs); this premise should be re-checked if a different driver or build diverges.

**Triage rule for a first-compare mismatch:** a first-compare mismatch on a fresh armed boot is investigated as a capture/readback plumbing fault first, and only attributed to pass non-idempotency once the self-compare control (`self_compare_ok`, two independent readback copies of the same run compared against each other) is clean.

**Not a performance mode:** running a pass twice doubles its work while armed, so no row taken with `LARP_V21B_COMPARE=1` is ever read as a performance row. Off by default: zero hooks installed and zero allocations when unset.

**Every output is compared:** a capture reads back every UAV buffer, then every UAV texture or render target the pass writes (at most 8 per capture, each with its own 4 MiB cap), and compares them pair by pair. A capture counts as `same` only when both runs have the same number of outputs and every pair is identical; the line's `outputs N, outputs differing M` counts the pairs. An output that is not read back is counted, per run, in `outputs skipped (unsupported, size_cap, over_cap, no_copy)`: a multisampled or buffer-shaped texture, a zero footprint or one over 4 MiB, an output past the eighth, or a UAV buffer outside its host copy; the comparison never covers such an output, so a nonzero count says what it did not see. Every staging buffer is made before the first copy is recorded, so an allocation failure skips the whole capture without leaving a copy into a freed buffer. Until larp#49's review this read only the first UAV buffer, so V5's second output was compared by neither run.
