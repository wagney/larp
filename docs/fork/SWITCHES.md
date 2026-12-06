# Our switches

Every behaviour change of ours is behind one of these environment switches, off by default ([`AGENTS.md`](../../AGENTS.md), rule 8). larp's own switches are in [`docs/environment-variables.md`](../environment-variables.md); ours stay here so upstream syncs do not conflict.

**Expiry:** 14 days after the harness task M26 merges. A switch with no A/B (Series X, no frame generation) by then is removed, with its code. Until M26 merges, write "M26 + 14 days".

The PR that adds a switch adds its row; the PR that turns it on by default or removes it updates the row.

| Switch | Default | Task | Owner | PR | Expires | Notes |
|---|---|---|---|---|---|---|
| `LARP_V22_FG_PACING` | off (`1` turns it on) | V22 (moesuito-dev/porto#629) | orchestrator | (this PR) | M26 + 14 days | Frame generation pacing: the first generated frame is shown by larp's pacer a step after the last rendered one (held a quarter step at most), not at the title's present; the interval is the mean of the last nine arrivals without hitches; the pacer spins the last 2 ms. Code in `crates/porto-fgpace`. Its A/B is with frame generation on (FG is the subject): PresentMon's time between displayed frames, Series X 4K / 0.5. |
