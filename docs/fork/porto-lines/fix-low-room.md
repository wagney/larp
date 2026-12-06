# Low room: the AMD boot stop

- **Task:** bug fix, outside the task list (the AMD `DxcCache` boot stop)
- **PR:** #3
- **Switch:** `LARP_LOW_ROOM_MB`

Every line is marked `// porto: low room` (`git grep "porto: low room"`).

| Upstream file | Our lines | Expected conflict | Resolution |
|---|---|---|---|
| `apps/larp/src/run.rs` | The `hold()` call after `wait_for_previous()`. | The lines around it. | Keep upstream's code; re-apply the line. |
| `crates/larp-hle/src/modules/mod.rs` | The `pub mod low_room;` module declaration. | The lines around it, if upstream edits its module list. | Keep upstream's list; re-apply the line. |
| `crates/larp-hle/src/modules/xmem.rs` | In `XMemVirtualAlloc`, the `VirtualAlloc2` call made a `place` closure, with `recover` after it. | The lines around them. | Keep upstream's code; re-apply each `// porto: low room` line. |
