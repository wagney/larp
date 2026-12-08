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
- **Heap and virtual callers:** a heap request of 16 MiB or more also names up to four title return addresses (a virtual request, up to eight) on the stack, as RVAs (` callers=+0x…`), so the static read can find who sized it. Both kinds learn the image base at the call, so the callers do not depend on which kind of request comes first. The RVAs are for porto-re only, never for porto.
- **GPU arena:** `E27 gpu arena: at <first Present|frame>, console <name>, M MiB, count C, tier-3 byte B, words W1 W2`, with each summary: the size of a GPU arena the title picks by its settings tier (and, at the middle tier, by the console), its count and the tier-3 byte, read from the title's data (read only), and the two words the same function sets beside them by tier. The addresses are 1.0.2.1's: the line is logged only when the image reaches past them (else `… fall outside this image; not read`) and the values are ones the tier function writes, or all zero before it ran (else `… unrecognised values`). On S the size alone does not tell tier 0 from the middle tier (both 250 MiB); the count does. Before the image base is known the line says so.
- **Stream budgets:** `E27 stream budgets: console <name>, pool P MiB, categories c0, …, c9 MiB (sum S)`, once, at the pager's init: the budgets the title's graphics init set, before larp's pager lowers any.
- **Switch off:** each entry point does one `OnceLock` read. The log says once: `E27 probe: off (LARP_E27_PROBE not set); nothing is counted`.
- **Placed resources:** each resource the title places at an address (`CreatePlacedResourceX`) inside a reservation of 1 GiB or more is counted for that reservation and described; the first 40 per reservation get an `E27 placed:` line with their offset in it. The summary names each such reservation's count, bytes, highest end offset and its twelve kinds with the most bytes, and at frame 4,800 every kind placed in a reservation its resources fill (highest end at 90 % or more of it, and no more bytes than that end, so a reservation placed in twice is left out) gets an `E27 placed kind:` line, so S and X can be set side by side (porto-re#13, the kit's page-mapping recipe).
- **Display surfaces:** a committed resource, or one placed in a title heap (the heap's flags), with `ALLOW_DISPLAY` (heap flag 0x8) or of 3840x2160 or more gets an `E27 committed:` line (at most 100), with the path, heap flags, description and frame. Lines count creations, not live surfaces (porto-re#13, the kit's presentation model).
