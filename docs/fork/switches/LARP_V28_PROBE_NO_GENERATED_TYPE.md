# `LARP_V28_PROBE_NO_GENERATED_TYPE`

- **Default:** unset (off; only `1` turns it on)
- **Task:** V28 (moesuito-dev/porto#672)
- **Owner:** @LightzzN0C0DE
- **PR:** the V28 PR (branch `larp-v28-antilag2-fg`)
- **Expires:** with `LARP_V28_ANTILAG2_FG`
- **Menu:** no

A probe, not a fix. Needs `LARP_V23_ANTILAG2=1` and `LARP_V28_ANTILAG2_FG=1`; alone it does nothing. Code in `crates/larp-gpu/src/antilag2.rs`.

`1`: the frame type of generated pictures (`SetFrameGenFrameType` with an interpolated picture) is not given; the title's own pictures are still typed. It finds which of V28's calls the driver holds frame generation on: with all of them, marked frames run at about 5 frames a second (the delay about 187 ms, generated presents about 100 ms each) until the safety net gives up. A run with the probe that keeps the delay and the presents short names the call.
