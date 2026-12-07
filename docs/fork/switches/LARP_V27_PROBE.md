# `LARP_V27_PROBE`

- **Default:** off (`1` turns it on)
- **Task:** V27 (moesuito-dev/porto#671)
- **Owner:** @telleszin (building on `attempt/v27-fg-present` by orchestrator)
- **PR:** #47
- **Expires:** 2026-12-20
- **Menu:** no

Diagnostic probe for V27 frame generation output pacing: logs periodic `frame generation probe (V27)` counts at info level (title frames/s, output/s, generated pictures made/presented/let go split by `catch_up` vs `take_due`, rendered pictures presented/late, base cap state) so drops and pacing behavior can be inspected without recompiling. Code in `crates/porto-fgpace` and `crates/larp-gpu/src/dlssfg.rs`.

Not a performance mode; off by default with early return before any counter work or formatting.
