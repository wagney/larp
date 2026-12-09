# `LARP_E25_PROBE`

- **Default:** 0 (off; `1` turns it on)
- **Task:** E25 (moesuito-dev/porto#679)
- **Owner:** @LightzzN0C0DE
- **PR:** #66
- **Expires:** 2026-12-20 (handed off to `LARP_V35_DISPATCHER` under V35 / moesuito-dev/porto#716; standalone `e25_hook` path stands down when `LARP_V35_DISPATCHER=1`)
- **Menu:** no

Counters only (`crates/larp-gpu/src/e25.rs`, `crates/larp-hle/src/e25_hook.rs`); it changes no drawn output.

- **What it counts:** the title's calls to the command list's draw and dispatch methods, by kind, where they reach larp (`list.rs`), before larp drops or runs any of them: `draw`, `draw_indexed`, `mesh` (both mesh dispatch methods), `dispatch` (both dispatch methods), and indirect executions by their signature's single argument: `indirect_draw`, `indirect_indexed`, `indirect_mesh`, `indirect_dispatch` (the title's single-pass dispatch, 105, included), `indirect_other` (a signature larp cannot read, or another kind). An indirect execution counts once, whatever its count buffer holds.
- **Window:** `LARP_E25_WINDOW_SECS` seconds (30 when unset or not a positive integer), opened on the first Present after the switch is read and closed on the first Present after the time is up. One line per window: `E25 probe: window N frames=F0..F1 secs= <kind>=… draws_per_frame= dispatches_per_frame=`, the frames being larp's presented-frame ordinal. The first window starts every counter (the totals, the wrapper entries and the phase samples) from zero. The counters are swapped one by one; a call recorded on another thread while the window closes can land in either window.
- **Wrapper entry hooks (candidate `list-wrapper`):** one entry hook on each of the title's 16 wrappers around the list's draw and dispatch calls (`larp_gpu::e25::WRAPPERS`, places and 32-byte window hashes copied from `porto-hooks`' table into `e25_hook.rs`, since `larp-hle` may not depend on that unwired crate). A wrapper is armed only when its window hashes to the reference build's; its prologue, whole register pushes in that build, is read from the image and moved into the hook's thunk, so no byte of the title is in the code. The hook counts the entry and runs the wrapper unchanged. A second line per window: `E25 wrappers: window N armed=A/16 <name>=… draws_covered=% dispatches_covered=%`, the wrappers' entries by the kind of list call each makes, against the totals of the first line. An unarmed wrapper shows `unarmed`.
- **The phase at the call:** at each wrapper entry, the probe reads the render phase larp names on the calling thread (`cardzones`' scope, set by larp's hook around the title's call of a render phase; that hook is installed with `LARP_M25_SPANS` or a Tracy build). A third line per window: `E25 phases: window N known=% <name>=% … sampled= distinct= [phase]=…`, the share of entries made inside a known phase, per wrapper entered, and the phases of one entry in 1,024, most seen first. Without the phase hook, `known` is 0 %.
- **The kinds per phase:** each sampled entry also keeps which wrapper it came from. A fourth line per window, `E25 phase kinds: window N [phase]=samples wrapper:count ...`, lists every sampled phase (not only the top 12), so a phase's draws, dispatches and indirect calls can be told apart. Times 1024 over the window's frames, a count is that phase's calls per frame.
- **What it is for:** E25's coverage of the `list-wrapper` candidate, in the same window as its denominator.
- **Switch off:** one line says so, and nothing is counted.
