# `LARP_V22_FG_PACING`

- **Default:** off (`1` turns it on)
- **Task:** V22 (moesuito-dev/porto#629)
- **Owner:** @moesuito (the orchestrator's account)
- **PR:** #9
- **Expires:** 2026-12-20 (M26 merged 2026-12-06, +14 days)
- **Menu:** yes (next start)

Frame generation pacing: the first generated frame is shown by larp's pacer a step after the last rendered one (held a quarter step at most), not at the title's present; the interval is the mean of the last nine arrivals without hitches; the pacer spins the last 2 ms. Code in `crates/porto-fgpace`.

Its A/B is with frame generation on (FG is the subject): PresentMon's time between displayed frames, Series X 4K / 0.5.
