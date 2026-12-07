# `LARP_E22_INPUT_PROBE`

- **Default:** unset (off)
- **Task:** E22 (moesuito-dev/porto#656), for [porto#667](https://github.com/moesuito-dev/porto/issues/667)
- **Owner:** @julianu37
- **PR:** #42
- **Expires:** when porto#667's lesson is in the harness, or 14 days
- **Menu:** no

Prints one line each time the reason the title's input is blocked changes: `menu` (larp's settings menu owns it) or `holding_input` (the startup pipeline hold, which zeroes every pad before the title sees it). Nothing else, and nothing when off.

**Why it exists:** five boots were spent sending `A`, `ENTER` and `F` at different seconds, all silently swallowed. One line — `blocked=true (menu=false holding_input=true) pad_buttons=0x0` — named the cause in the first run. A silent zero and a wrong keypress look identical from outside; this tells them apart.

**Code:** `crates/larp-hle/src/modules/gameinput.rs` (`poll()`), beside the `blocked` expression it explains.
