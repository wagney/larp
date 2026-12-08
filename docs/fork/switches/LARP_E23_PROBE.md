# `LARP_E23_PROBE`

- **Default:** unset (off)
- **Task:** E23 ([moesuito-dev/porto#657](https://github.com/moesuito-dev/porto/issues/657))
- **Owner:** @rerison00
- **PR:** #39
- **Menu:** no
- **Expires:** 2026-12-20 (M26 merged 2026-12-06, +14 days)

Set `LARP_E23_PROBE=1` on a diagnostics build. A build without diagnostics emits one startup warning if the switch is `1`. Each `e23: frame` line marks a present with `end_us` on the probe's monotonic clock. `calls` counts pending polls and the first done sample for an observed wait, with subtotals for the main, presenting and other threads. The main thread is the loader's `title-main`.

Each `e23: poll` line describes a wait that reached a done sample on the same thread. `first_us` and `done_us` share the frame clock, and `calls` includes the final sample. For each frame, sum the overlap of these intervals with the range from the previous `end_us` to this `end_us`, grouped by `role`. A wait can span several frames, and concurrent waits can add up to more than the frame's wall time. An observation with no done sample contributes to call counts only. A frame with `dropped_polls` above zero has missing intervals and cannot support a complete wait total.

`e23: hold` records the last read for a status write, its logical source (`store`, `game`, or `memory`), destination bytes, queue delay and read time. `read_us` covers the exclusive `Read` phase for plain and decoded reads. Decode and destination writes are separate phases. For store hits it covers the `Store` phase, including the lookup. A normal batch's gap is between its last two completions, or zero when it has only one read. A cross-batch gap starts when the later batch finishes its own reads, or when an empty batch is submitted, and ends when the earlier blocking read completes. Time is sampled as each read leaves the scheduler. When `dropped_holds` is positive, the detailed hold list for that frame is incomplete.

Use the M26 measurement window. Pair each frame's log timestamp with `frame_us` to find its interval and use `before_present_us` to position a hold inside it. Exclude the first present, which has no preceding boundary. The recorded waits describe the probe-on path, including its mutex and clock reads. Compare the interleaved off/on M26 frame timings to assess the probe's overhead before attributing a stall to DirectStorage. The deciding rows use machine A with its HDD cache, followed by the NVMe and empty-store comparisons in the task file.

[The PC DirectStorage documentation](https://learn.microsoft.com/en-us/windows/win32/dstorage/dstorage/nf-dstorage-idstoragequeue-enqueuestatus) requires all prior requests in the queue to finish before a status write. Completing later requests first is compatible with that rule; publishing their status early is not. E23 leaves the scheduler and status order intact.
