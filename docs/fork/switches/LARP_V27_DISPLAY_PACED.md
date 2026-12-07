# `LARP_V27_DISPLAY_PACED`

- **Default:** off (`1` turns it on)
- **Task:** V27 (moesuito-dev/porto#671)
- **Owner:** @telleszin
- **PR:** #47
- **Expires:** 2026-12-20
- **Menu:** no

GPU-completion display spacing for V27 (takes effect only when `LARP_V22_FG_PACING=1` and `LARP_V27_FG_OUTPUT_CAP=1` are also set): presents the first generated picture immediately behind its generation list (no V22 hold, no anchor wait) and paces `Shown::Kept` using a closed-loop offset driven by graphics-queue fence completions (`crates/larp-gpu/src/v27_watch.rs`, `porto_fgpace::display_paced()`). Keeping this separate from `LARP_V27_FG_OUTPUT_CAP` lets the base-cap + V22 `shift_budget` arm be measured independently from the display-spacing hold.

Its A/B is with frame generation on (FSR FG 2x), `LARP_V22_FG_PACING=1`, `LARP_V27_FG_OUTPUT_CAP=1`, and a 60 fps cap on a 120 Hz display: PresentMon's `MsBetweenDisplayChange` and `MsUntilDisplayed`, Series X 4K / 0.5.
