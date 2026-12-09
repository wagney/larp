# `LARP_V36_PLAIN_READ`

- **Default:** 0 (off; `1` turns it on)
- **Task:** V36 (moesuito-dev/porto#725)
- **Owner:** @LightzzN0C0DE
- **PR:** #89
- **Expires:** 2026-12-20 (M26 merged 2026-12-06 + 14 days, the `SWITCHES.md` form), or when V36's stop rule removes it
- **Menu:** no
- **Code:** `crates/larp-gpu/src/v36.rs`, `crates/larp-gpu/src/v21c_reader.rs`

V21c's context reader reads the context with plain loads at the call site, in place of one `ReadProcessMemory` per field. Nothing else changes: the same fields, the same checks on every pointer the reader follows, the same refusals.

- **The plain ranges, and the premise for each** (porto-re, `notes/V36-plain-read-fields.md`):
  - **The context, from its start through its table cache.** `ctx` is the live context object the title passes at that call site, used on that thread before the call returns, and the object is at least that long: the title's own dispatch path reads it up to its last table-cache word. The premise is the object's size, not a read that follows; on a recorded call the title's dispatch function does not run.
  - **The image's two descriptor-heap globals,** in the image's data, mapped while the image is.
- **Still checked:** the program block (its pointer has no such guarantee here, so a stale pointer stays a refusal), the table layout, the slot objects' handles and the descriptor records.
- **Also:** the queued-barrier count, read in the hook before the flush, is inside the context range.
- **Off:** unset, empty or anything but `1`. The readers are unchanged.
- **Risk:** a plain load that faults is a crash, not a refusal. The ranges are listed in `crate::v36` and tested against the checked reader (`v36_plain_ranges_read_the_same_direct`).
- **Measured as:** V21c's `direct_us` per call, and the read stage from E30's stage timers, off against on (V36's stop rule). With the switch on, the per-call difference against off is the gain, not an overhead.
- V21d's reader is not covered yet: it follows once larp#75 merges.
