# `LARP_576_GUARD_PROBE`

- **Default:** off (`1` turns it on)
- **Task:** bug fix, outside the task list (moesuito-dev/porto#576: whether the guards ever make a page read-only that was not read-write)
- **Owner:** @GabrielAndrade419
- **PR:** #58
- **Menu:** no
- **Expires:** 2026-12-20 (M26 merged 2026-12-06, +14 days)

Counters only: before `protect` (a run of blocks) and `set_block` to read-only (an alias block) in `crates/larp-gpu/src/watch.rs` change a protection, one `VirtualQuery` pass over every page of it, counting the calls that find a page not `PAGE_READWRITE`, by kind (read-only, no-access, guard page, other, not committed, and read-only by larp already, which is not the title's). At boot, one "armed" line, so a run where no guard is ever set still shows the probe was on. Every 10 s, when the counts changed, one log line of them, and at once on the first call that finds a page of the title's. The alias site does not tell larp's own read-only blocks apart: a read-only page there counts as the title's, a false alarm rather than a miss. Changes nothing larp does; no file written. Code in `crates/porto-guardprobe`, called from the two `// porto:` call lines in `watch.rs` and one in `apps/larp/src/run.rs` (the armed line). On, its cost is one `VirtualQuery` per page of each guarded run or alias block: it adds time inside the guards, which is why a probe run is never a timing run. Every page is read, not a sample, because one page left read-only by the title is the case it counts.

A probe run is never a performance run, so it has no A/B of its own. Machine K counted 0 in the street on `v1.1.7` (NVIDIA line): no guard was set at all, because the graphics heap was fed (moesuito-dev/porto#576). The measured reason is written at `protect`, and the probe stays, off, so a build that does reach the guards (the fork's `main` on AMD, another scene, a boot where the heap is not fed) can be counted with the same switch. It is removed at its expiry if no such count is asked for; a count above 0 means a second PR makes the guards leave such blocks alone, behind its own switch.
