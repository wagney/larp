# `LARP_702_SKIP_ZERO_SLEEP`

- **Default:** unset (off; only `1` is on)
- **Task:** evaluation of porto#702 idea 2 (moesuito-dev/porto#702)
- **Owner:** @wagney
- **PR:** (this PR)
- **Expires:** 2026-12-20 (M26 merged 2026-12-06, +14 days), or its own A/B verdict
- **Menu:** no

Evaluation switch for porto#702 idea 2: in `wait()` (`crates/larp-gpu/src/frame.rs`), when a frame is already due (`wait == Duration::ZERO`), the default path still calls `std::thread::sleep(ZERO)`, which becomes `Sleep(0)` on Windows and yields the title thread's quantum to the scheduler on every late frame. With the switch on, that zero wait returns at once instead of sleeping; every non-zero wait sleeps exactly as before, and off the original path runs unchanged.

Measured as: an A/B on Series X without frame generation — frame-wait times and the `PaceWaits`/`PaceUs` diagnostics counters, off against on. The code is `sleep_for` in `frame.rs`; its tests (`skip_zero_sleep_keeps_everything_when_off`, `skip_zero_sleep_only_shortens_a_zero_wait`) cover that off changes nothing and on only shortens a zero wait.
