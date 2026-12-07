# `LARP_V26_PROBE`

- **Default:** unset (off)
- **Task:** V26 (moesuito-dev/porto#659)
- **Owner:** @julianu37
- **PR:** (this PR)
- **Expires:** 2026-12-20 (M26 merged 2026-12-06, +14 days)
- **Menu:** no

Step 1 of V26: times the title's "async" game-save submit **on the thread that called it** (`submit_async` → `Update::submit`, which writes every changed blob, `sync_all`s each and renames the new version before returning). Counts the submits, their median and max, the thread that ran them and any error; logs one line per submit that took at least 5 ms, and every 5 s a line of the counts. Changes nothing larp does, waits for nothing, writes no file.

Counters only, so a probe run is never a performance run: it has no A/B of its own. Its numbers decide V26's step 2 (whether a background writer is worth building) and the task file says so — *"If no submit takes more than 5 ms on a title thread, the Outcome says so, and the writer is built only if the maintainer wants it anyway."* Code in `crates/porto-v26/`.
