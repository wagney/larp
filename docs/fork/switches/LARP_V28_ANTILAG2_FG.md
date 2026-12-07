# `LARP_V28_ANTILAG2_FG`

- **Default:** unset (off; only `1` turns it on)
- **Task:** V28 (moesuito-dev/porto#672)
- **Owner:** @LightzzN0C0DE (first attempt: @moesuito)
- **PR:** the V28 PR (branch `larp-v28-antilag2-fg`, from the maintainer's first attempt `attempt/v28-antilag-fg`)
- **Expires:** 2026-12-20
- **Menu:** no

Needs `LARP_V23_ANTILAG2=1`; alone it does nothing. Code in `crates/larp-gpu/src/antilag2.rs`.

`1`: Anti-Lag 2 stays on under larp's own frame generation (FSR's, and the other generators `crate::dlssfg` presents for), as AMD's Anti-Lag 2 SDK specifies for FSR 3's frame generation (`ffx_antilag2_dx12.h`, README "FSR 3 Frame Generation Support", <https://github.com/GPUOpen-LibrariesAndSDKs/AntiLag2-SDK>):

- the driver's delay stays at every game tick, one per real frame, before the tick reads its input (`Update`);
- the end-of-frame mark stays at the title's present, before any picture of the frame is shown (`MarkEndOfFrameRendering`);
- just before each of `crate::dlssfg`'s swap chain presents, the driver is told whether the picture is generated or the title's own (`SetFrameGenFrameType`). AMD's runtime gives this call itself only from its own replacement swap chain (FSR 3.1.1 on), which larp does not make (`crate::fsrfg`), so it is given here.

**Measured so far (machine B, 2026-12-07):** with this switch alone, the full set of calls, the driver holds the presents of the pictures typed as generated (about 100 ms each), the frame rate falls to about 5 fps, and the safety net gives up for the run. The configuration under the A/B on machine A is this switch **with** `LARP_V28_PROBE_NO_GENERATED_TYPE=1`: the title's pictures are typed, the generated ones are left untyped. That does not prove the driver counts the generated frames right. The PR that closes V28 makes that configuration what `1` alone gives, and the full typing of generated pictures a probe switch (the orchestrator, larp#48).

- **The pacing thread presents without `crate::dlssfg`'s presenting lock.** The driver can hold a generated picture's present: the first build of V28 had about 100 ms in about half the presents, PresentMon's time in Present, against 0.2 ms on average without V28. The pacing thread presented under the lock that the title's present takes at every frame, so the title waited on the driver too, and ran at 5 frames a second. AMD's own frame generation swap chain presents on a thread the game never waits on. Now, with the switch, the pacing thread records the picture under the lock, lets go of it, gives the type and presents, and then takes the lock again. A gate keeps the presents in order: any other show, and the remaking of the buffers, waits for that present first, for 250 ms at most. The title's own path, larp's pacing without V22, still presents under the lock.

- **Safety net.** If the driver still holds 8 generated pictures' presents in a row over 50 ms, or 8 delays in a row over 90 ms, V28 gives up for the run and logs one warning. After a give-up the window line says "no longer marked (given up)". Frame generation is then no longer marked, and Anti-Lag 2 is told off while frames are generated, as without the switch.

- **Times in the log, per window:** the delay, and the presents made without the lock (generated pictures and the title's own), on average and the longest.

Under Streamline's DLSS-G, whose swap chain presents where no picture's type can be given, the driver is still told off while it generates, as without the switch.

One log line per window, after the frame line: real frames delayed, generated and real frames marked, frame generation on or off.

Unset or `0`: V23 as it was, told off while frames are generated (the control arm).

A latency change, measured with frame generation on: its numbers say so in their first line (AGENTS.md rule 4), and are read beside the control arm's (V23 alone, same generation). The driver's own monitor (Alt+Shift+L) shows the latency in GPU frames; the SDK's README expects 1.0 to about 2.0 with Anti-Lag 2 working.
