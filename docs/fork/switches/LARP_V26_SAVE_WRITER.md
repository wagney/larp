# `LARP_V26_SAVE_WRITER`

- **Default:** unset (off)
- **Task:** V26 (moesuito-dev/porto#659)
- **Owner:** @julianu37
- **PR:** (this PR)
- **Expires:** the V26 outcome, or 14 days after its A/B
- **Menu:** no

Step 2 of V26: the title's "async" game-save submit runs on **one writer thread and one queue**, in submission order, instead of on whatever thread called `submit_async`. Step 1 measured that thread blocking 14–37 ms on every autosave (uncontended, once a minute, machine L on an SSD); this moves the call, not the write.

- **The write is unchanged.** The writer runs today's `Update::submit` — the saves lock, the quota, the disk check, `commit`'s write → `sync_all` → rename, and the old version's removal. Only the thread differs, so the crash-safety order is the module's existing one.
- **The title's handle may go at once.** `close_update` frees the `Update` the moment `submit_async` returns, so the queued job owns a copy of the name, folder, display name and changes.
- **Read after write holds through a drain, not the lock alone.** `saves_lock()` is not enough: a caller can queue a save and read before the writer has entered `Update::submit`, so the reader wins the lock and sees the old version. Each read-like call on a provider — `quota_async`, `delete_async`, `container_info`, `enumerate_containers`, `enumerate_blobs`, `read_blobs`, `read_async` (seven) — calls `porto_v26::writer::drain()` first, which waits until the jobs queued before it are written. The wait has **no timeout**: a read that sometimes returns the old bytes is worse than one that waits for a save.
- **On close** the writer drains inside the suspend path, before the title's one-second deadline ends the process. A save cut by that deadline leaves the previous version, as today.
- **A writer thread that will not start** marks the queue broken; every submit after it runs inline rather than being lost.
- **A job counts as written before its call is completed.** The writer raises `finished` when `Update::submit` returns and only then runs the title's `XAsyncComplete`, which may run the title's completion routine on the writer's thread; a routine that reads a save then drains without waiting on itself.
- **Open risk, before the A/B:** a block the title cancels and then reuses for a later call could be completed by the writer for the earlier, cancelled job. Not handled or tested yet.

Off, `submit_async` is byte for byte the path step 1 measured. Code in `crates/porto-v26/src/writer.rs`, wired at `xgamesave.rs`'s `submit_async` and `lifecycle.rs`'s suspend path.

**Why `Menu: no` for now:** it is a save-correctness switch a player may need, which is the line between `yes` and `no`, but it is not proven yet. Registering it on V29's page means a row in `crates/porto-menu` as well, and that PR is open: flip this line and add the row together, after its A/B.
