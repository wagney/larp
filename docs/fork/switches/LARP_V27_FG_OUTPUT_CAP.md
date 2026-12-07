# `LARP_V27_FG_OUTPUT_CAP`

- **Default:** off (`1` turns it on)
- **Task:** V27 (moesuito-dev/porto#671)
- **Owner:** @telleszin (building on `attempt/v27-fg-present` by orchestrator)
- **PR:** #47
- **Expires:** 2026-12-20
- **Menu:** no

Frame generation output cap: when frame generation is active, caps the title's base rate at `frame_rate / pictures_per_frame` so every generated picture is due before the next frame arrives, and when combined with `LARP_V22_FG_PACING=1` subtracts V22's hold from the pacer's anchor-wait budget (`shift_budget`). GPU-completion display spacing is separately gated behind `LARP_V27_DISPLAY_PACED=1` so the base cap + V22 schedule arm can be measured independently from the display-spacing hold. Code in `crates/porto-fgpace` and `crates/larp-gpu/src/{frame.rs,dlssfg.rs}`.

Its A/B is with frame generation on (FSR FG 2x) and a frame-rate cap (e.g. `frame_rate = 60` on a 120 Hz display): PresentMon's `MsBetweenDisplayChange` and `Dropped`, Series X 4K / 0.5.
