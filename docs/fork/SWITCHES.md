# Our switches

Every behaviour change of ours is behind one of these environment switches, off by default ([`AGENTS.md`](../../AGENTS.md), rule 8). larp's own switches are in [`docs/environment-variables.md`](../environment-variables.md); ours stay here so upstream syncs do not conflict.

**Expiry:** 14 days after the harness task M26 merges. A switch with no A/B (Series X, no frame generation) by then is removed, with its code. Until M26 merges, write "M26 + 14 days".

The PR that adds a switch adds its row; the PR that turns it on by default or removes it updates the row.

| Switch | Default | Task | Owner | PR | Expires | Notes |
|---|---|---|---|---|---|---|
| `LARP_LOW_ROOM_MB` | unset (nothing held) | bug fix, outside the task list (the AMD boot stop) | @LightzzN0C0DE | #3 | M26 + 14 days | A size in MiB (1024 is what the AMD box needed): the largest run under 4 GiB up to it is reserved before the host device, and given to a 32-bit `XMemVirtualAlloc` that does not fit, then what is left is held again (`crates/larp-hle/src/modules/low_room.rs`). For hosts that stop at boot with an `int3` at `+0x19f4f58` once AMD's `DxcCache` has grown to about 2 GiB. Unset or `0`: nothing is held and a failed 32-bit request is only logged (with the largest free run), so there is nothing to give back. A bug fix, not a gain: no A/B applies; at the expiry it is turned on by default only if the rule for fixes is met, else kept off or removed. |
| `LARP_V21B_COMPARE` | unset (off) | V21b (moesuito-dev/porto#620) | @julianu37 | (this PR) | M26 + 14 days | Image comparator: a pass at each site (V5's compute dispatch, V6's graphics draw) is run twice by larp's path and the two outputs compared byte for byte, with the deliberate-error controls (output, texel, constant). Counters and a `v21b compare` line (our own shape; teaching `compare_acceptance.py` to read it is a follow-up). Does not arm until the sites' RVAs are known (`crates/larp-gpu/src/v21b.rs`, `V5_SITE`/`V6_SITE` are `None`). |
| `LARP_V22_FG_PACING` | off (`1` turns it on) | V22 (moesuito-dev/porto#629) | orchestrator | (this PR) | M26 + 14 days | Frame generation pacing: the first generated frame is shown by larp's pacer a step after the last rendered one (held a quarter step at most), not at the title's present; the interval is the mean of the last nine arrivals without hitches; the pacer spins the last 2 ms. Code in `crates/porto-fgpace`. Its A/B is with frame generation on (FG is the subject): PresentMon's time between displayed frames, Series X 4K / 0.5. |
