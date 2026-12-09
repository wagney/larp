# `LARP_V36_PLAIN_READ`

- **Default:** 0 (off; `1` turns it on)
- **Task:** V36 (moesuito-dev/porto#725)
- **Owner:** @LightzzN0C0DE
- **PR:** #89 (V21c); V21d's PR from `larp-v36-v21d`
- **Expires:** 2026-12-20 (M26 merged 2026-12-06 + 14 days, the `SWITCHES.md` form), or when V36's stop rule removes it
- **Menu:** no
- **Code:** `crates/larp-gpu/src/v36.rs`, `crates/larp-gpu/src/v21c_reader.rs`, `crates/larp-gpu/src/v21d_reader.rs`, `crates/larp-hle/src/v21d.rs`

V21c's context reader reads the context with plain loads at the call site, in place of one `ReadProcessMemory` per field. Nothing else changes: the same fields, the same checks on every pointer the reader follows, the same refusals.

- **The plain ranges, and the premise for each** (porto-re, `notes/V36-plain-read-fields.md`):
  - **The context, from its start through its table cache.** `ctx` is the live context object the title passes at that call site, used on that thread before the call returns, and the object is at least that long: the title's own dispatch path reads it up to its last table-cache word. The premise is the object's size, not a read that follows; on a recorded call the title's dispatch function does not run.
  - **The image's two descriptor-heap globals,** in the image's data, mapped while the image is.
- **Still checked:** the program block (its pointer has no such guarantee here, so a stale pointer stays a refusal), the table layout, the slot objects' handles and the descriptor records.
- **Also:** the queued-barrier count, read in the hook before the flush, is inside the context range.
- **Off:** unset, empty or anything but `1`. The readers are unchanged.
- **Risk:** a plain load that faults is a crash, not a refusal. The ranges are listed in `crate::v36` and tested against the checked reader (`v36_plain_ranges_read_the_same_direct`).
- **Measured as:** V21c's `direct_us` per call, and the read stage from E30's stage timers, off against on (V36's stop rule). With the switch on, the per-call difference against off is the gain, not an overhead.

## V21d (V6's draw)

V21d's reader (the draw at V6's call site) reads its context the same way, with the same ranges.

- **Same object, same span.** The function around V21d's call site loads the thread's current context from the same thread-local slot V21c's call site loads it from, and passes it unchanged to the draw (porto-re, the note's V21d section). So the context span's premise holds here too. V21d's highest context field is its table cache's last word, well inside the span. The queued-barrier count it reads before the flush (V21c's function) is the same field as on V21c.
- **The head is read once.** With the switch on, nothing is read before the engine's callback but what `Site::callback` loads already (the pending and dirty words, the callback, its guard). The list, program, pipeline, target, geometry, topology and root checks, the root indices and the table are read once, after the callback (`read_direct_once`). Off, the head is read twice, before and after the callback, as before.
- **One window per object on the checked path.** The pipeline entry (its built byte to its pipeline word), the target view (its resource word to its handle word) and the program block (the table layouts to the root signature) are each one checked read. Each window lies between two fields the reader already reads from that object.
- **What changes in the counters:** a draw the head refuses is now refused after the callback, not before it. The callback then ran in larp's path, and the original finds it with nothing to do (V6 note §5.4). `V21d direct` counts it as refused after the callback.
- **Still checked:** the three windows above, the table layout, the slot objects' handles, the null descriptors' words, the descriptor records and the constant bytes.
- **Tests:** `v36_reads_the_same_draw_once_by_plain_loads`, `v36_refuses_as_the_switch_off_does`, `v36_a_pointer_outside_the_span_stays_checked_and_is_refused` (`crates/larp-gpu/src/v21d_reader.rs`).
- **Measured as:** V21d's per-call time, off against on (V36's stop rule).
