# `LARP_V21C_PROBE`

- **Default:** 0 (off; `1` turns it on)
- **Task:** V21c (moesuito-dev/porto#616)
- **Owner:** @NiceFeatures
- **PR:** #5
- **Expires:** 2026-12-20 (M26 merged 2026-12-06, +14 days)
- **Menu:** no

Counters only: the shape of the title's compute passes and the calls per frame (`crates/larp-gpu/src/v21c.rs`, the reader in `crates/larp-gpu/src/v21c_reader.rs`); it changes no drawn output.

**Set `LARP_V21C_PASS=0` when probing.** `LARP_V21C_PASS` is `direct` by default (#78): with the pass on, the recorder takes the V5 call and skips the title's `gfx_dispatch`, so `at_dispatch` never sees the dispatch the probe observes and the shape stays unmeasured.

- **Call site:** it arms the call site at title+0x1469811 (the `call` to `gfx_dispatch`, where the compute dispatch V5 is recorded), only when the bytes around that call match. The hook counts every call through that site in `site_calls`, and the calls with dispatch groups [1,1,1] in `calls` (all groups go into `site_calls`); then it calls the title's `gfx_dispatch` unchanged. The two counters are swapped under separate locks, so they can differ by a few per window; this is accepted.
- **Shape:** comes from `at_dispatch` (called from `State::dispatch` in `draw.rs`, observing the dispatch). The `constants` and `uav_texture` fields of the shape are not read yet and stay 0 / false.
- **Head reader:** the context head is read before the original runs. The window records `reader_measured` on a successful read and counts named reader failures (`reader_failures=`, by check name, including `ProgramKind` for the program kind word at `+0x50`).
- **Verdict:** `Continue` only when the shape, the head reader and the refusals are all measured, with no refusal and no reader failure, and the rate is at least one call per frame. Refusals are checked on every observed dispatch against the checks of victory's `Pipe::new` that larp can read (`Refusal`, `refusal_of_parts`): more than one stage, not compute, a constant word that is not one in a table, root SRVs other than the strides table, root CBVs or UAVs, a table with indexed views or a CBV entry, and the structure builder's pipeline (counted where the dispatch drops it). Two of `Pipe::new`'s reasons have no larp counterpart (ambient and probe: larp's stage has neither), and the table slot check compares against the candidate table, which the dispatch does not carry; both are not measured live and are listed as caveats. Every window line shows this as `refusals=unmeasured` (or `refusals=measured`), just before `verdict=`. Stop reasons (`LowRate`, any refusal, any reader failure after shape is measured) give `ChooseAnother`; no shape evidence gives `Incomplete`.
- **Armed line:** logs the adapter name and UMD version at device creation, and on the armed line the subrender workers field: the raw `LARP_SUBRENDER_WORKERS` value in quotes (or `"default"` when unset), not the effective worker count, which the game's own `recording threads` warn line in the same log shows. The armed line ends with `frame_generation=` and the raw `LARP_FRAME_GENERATION` value in quotes (or `unset`).
- **Switch off:** the probe logs one line saying so, and nothing else.
