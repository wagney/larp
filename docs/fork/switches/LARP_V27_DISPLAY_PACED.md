# `LARP_V27_DISPLAY_PACED`

- **Default:** off (`1` turns it on)
- **Task:** V27 (moesuito-dev/porto#671)
- **Owner:** @telleszin
- **PR:** #47
- **Expires:** 2026-12-20
- **Menu:** no

GPU-completion display spacing for V27 (takes effect only when `LARP_V22_FG_PACING=1` and `LARP_V27_FG_OUTPUT_CAP=1` are also set): presents the first generated picture immediately behind its generation list (no V22 hold, no anchor wait) and paces `Shown::Kept` using a closed-loop offset driven by graphics-queue fence completions aligned to a fixed-refresh display's hardware vblank grid from `IDXGISwapChain::GetFrameStatistics` (`crates/larp-gpu/src/v27_watch.rs`, `porto_fgpace::done_vblank`), centering `Kept`'s completion in the middle of the target refresh window. The vblank path assumes vblank-held presents (composed flip, or `LARP_NO_TEARING=1`); with immediate tearing (`DXGI_PRESENT_ALLOW_TEARING` in independent flip), flips do not wait for a vblank even though `GetFrameStatistics` still reports a steady grid. Under VRR (G-SYNC/FreeSync, where `SyncQPCTime` jitter exceeds `0.5 ms`), or whenever `GetFrameStatistics` fails or its anchor goes stale (`> 16` refreshes), it automatically falls back to raw GPU-completion gap feedback. Keeping this separate from `LARP_V27_FG_OUTPUT_CAP` lets the base-cap + V22 `shift_budget` arm be measured independently from the display-spacing hold.

Its A/B is with frame generation on (FSR FG 2x), `LARP_V22_FG_PACING=1`, `LARP_V27_FG_OUTPUT_CAP=1`, and a 60 fps cap on a 120 Hz fixed-refresh display (recording PresentMon's `PresentMode`, `AllowsTearing`, and VRR state on every smoke): PresentMon's `MsBetweenDisplayChange` and `MsUntilDisplayed`, Series X 4K / 0.5.
