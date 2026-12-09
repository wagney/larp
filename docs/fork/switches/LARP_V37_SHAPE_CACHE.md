# `LARP_V37_SHAPE_CACHE`

- **Default:** unset (off; `1`, `on` or `true` turns it on)
- **Task:** V37 (moesuito-dev/porto#726)
- **Owner:** @GabrielAndrade419
- **PR:** (this PR)
- **Expires:** 2026-12-20 (M26 merged 2026-12-06, +14 days)
- **Menu:** no

V21c's recorder (`LARP_V21C_PASS=direct`) and V21d's (`LARP_V21D_PASS=direct`) keep, per thread, what a call's shape resolves to and what each of its views resolves to, and check only what can change them (`crates/larp-gpu/src/v21c_direct.rs` and `v21d_direct.rs`, each in its "V37" section). Each recorder keeps its own shapes, views and counts; the shape, its look-up and the rules for a kept view are V21c's, shared.

- **The shape:** the title pipeline, its host pipeline (by object), the table's root index, the two heaps, the table's length, and the shader heaps' list as published (`descriptor::shader_heaps_epoch`: a new list at every heap made or dropped). A seen shape skips the two heaps' liveness look-ups under the `SHADER_HEAPS` lock and the linear search of the kept pipelines. A new shape checks liveness in the published list, with no lock.
- **The pipeline, by host object** (both sites): with the switch on, the kept pipelines are found by title pipeline, table index **and** host pipeline (`Pipe::find_by_host`), as larp's own bind is. A title pipeline released and another made at its address gets its own host pipeline, never the old one. With the switch off, the lookup is `Pipe::find`, which since moesuito-dev/larp#95 checks the host pipeline too. With it on, `Pipe::find_by_host` makes the same decision through the same `pick`, given the host pipeline the shape already looked up, and also drops the shapes that named a rebuilt entry. Entries are rebuilt in place and never removed, so the pipeline indices the shapes keep never move.
- **The views:** a view's record is kept by its record words (index and generation); in V21c, with its host copy. V21d looks up no host copy (its held and readable views are table work, V39's), so only the record is kept. V21d's target record is a plain read of its slot, with no lock, so it is not kept. A table entry's record stands while no table entry's generation moves (`descriptor::v37_moved`, counted where `forget` and `free_ownerless` advance a generation, with the switch on only: off, larp's free path does not count). A constant or placed view's record stands always: its words name it whole. A mip handle's view is not kept. V21c's host copy stands while no copy change has met the title memory that decides it (`descriptor::stage::seq` and `met_since`, the notice larp's own staged views use).
- **A host list reset or released** invalidates nothing V37 keeps: no shape or view memo names a list. What a call owes its list (the copies' refreshes, the binds, the table's hold) is done on every call, hit or not.
- **Bypassed** by the `new-tables` and `wrong-output` controls (`LARP_V21C_CONTROL`), and at V21d's site by `wrong-output` (`LARP_V21D_CONTROL`, which has no `new-tables`).
- **The report:** the periodic `V21c direct:` and `V21d direct:` lines each gain ` v37 shape(hit new heaps remade) pipe_remade views(hit new moved copy not_kept) bypassed`, that recorder's window counts (`copy` stays 0 at V21d's site).

Not measured yet: the cost per call before and after, and the hit rate in the game, at either site. The task's stop rule (porto, `docs/tasks/poc/V37-…`) decides whether the cache is kept.
