# `LARP_AMD_ONLY_COPY`

- **Default:** off (`1` turns it on)
- **Task:** bug fix, outside the task list (moesuito-dev/porto#597)
- **Owner:** @GabrielAndrade419
- **PR:** #21
- **Expires:** 2026-12-20 (M26 merged 2026-12-06, +14 days)
- **Menu:** yes (next start)

The crash handler's `emulate_amd_only` (`crates/larp-loader/src/crash.rs`) decodes a copy of up to 32 bytes at `Rip` instead of reading `Rip` itself: the bytes in `Rip`'s page directly, any past it only through `ReadProcessMemory`, which reports an unmapped page instead of faulting. An `extrq`/`insertq` the copy cuts short is not emulated. Code in `crates/porto-codecopy`.

Off, larp reads 3 bytes at `Rip` (and `sse4a` up to 7) before it knows the instruction, which faults inside the handler for a short instruction at a page end before an unmapped page.

A bug fix, not a gain: no A/B applies; at the expiry it is turned on by default only if the rule for fixes is met, else kept off or removed.
