# `LARP_E22_PRIORITY`

- **Default:** unset (off); values `off`, `critical`, `aux`, `both`
- **Task:** E22 (moesuito-dev/porto#656)
- **Owner:** @julianu37
- **PR:** #42
- **Expires:** the E22 verdict, or 14 days after its A/B
- **Menu:** no

The three arms of E22's A/B, one step each (`STEP = 1`; MMCSS is not in the tree):

- **`critical`** raises larp's frame threads, at `placement.rs`'s `frame_thread` — the one callback `host::on_frame_thread` holds, so the arm extends it rather than registering a second. **It raises the layer's frame threads only:** the title's main, render and recording threads are the task file's wider critical set and take a separate arm-site, so an A/B's verdict is read for what this arm moved.
- **`aux`** lowers the pipeline compile workers and the blob writer, the two the source sets below normal.
- **`both`** does both.

Any other value is **off, with a warning**: a typo must not silently run a measurement as a different arm than the one it says. Off, every call is the identity and the paths are upstream's.

**Code:** `crates/porto-e22` (`critical_priority`/`aux_priority`), wired at `crates/larp-hle/src/modules/placement.rs` (`frame_thread`) and `crates/larp-gpu/src/pipeline/make.rs`, `blobs.rs`.
