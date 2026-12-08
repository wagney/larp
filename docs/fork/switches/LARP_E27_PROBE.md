# `LARP_E27_PROBE`

- **Default:** unset (off; only `1` turns it on)
- **Task:** E27 (moesuito-dev/porto#694)
- **Owner:** @LightzzN0C0DE
- **PR:** the E27 PR (branch `larp-e27-probe`)
- **Expires:** 2026-12-22 (E27's stop date, two weeks from the claim)
- **Menu:** no

E27's probe, counters only: the memory the title asks for, by size, so the sizes it chooses on each console can be set against the static read (`crates/larp-gpu/src/e27.rs`). It changes no size and no answer.

- **What it counts:** each `XMemVirtualAlloc` (as the title asked, before larp changes the request), each `XMemAllocatePhysicalPages` (pages × 64 KiB), and each `XMemAllocDefault` served from the host heap. These are noted in `crates/larp-hle/src/modules/xmem.rs`. An `XMemAllocDefault` with the 32-bit attribute goes through `XMemVirtualAlloc`, so it is counted as `virtual`, not `heap`.
- **Lines:** each request of 16 MiB or more gets one line when it is made: `E27 request: <virtual|physical|heap> <MiB> at frame <F> <the request's own arguments>`. There are at most 400 such lines per run. Smaller requests are only counted.
- **Summaries:** `E27 summary: at <first Present|frame> F, console <name>; <source> N requests MiB, M of 16+ MiB MiB; …; largest: …`. One is logged at the first Present (what the title asked for during boot) and one at the first Present at or after frame 4,800 (inside M26's measured window on the street, the frame of E26's `frame` record).
- **Heap callers:** a heap request of 16 MiB or more also names up to four title return addresses on the stack, as RVAs (` callers=+0x…`), so the static read can find who sized it. The RVAs are for porto-re only, never for porto.
- **Stream budgets:** `E27 stream budgets: console <name>, pool P MiB, categories c0, …, c9 MiB (sum S)`, once, at the pager's init: the budgets the title's graphics init set, before larp's pager lowers any.
- **Switch off:** each entry point does one `OnceLock` read. The log says once: `E27 probe: off (LARP_E27_PROBE not set); nothing is counted`.
