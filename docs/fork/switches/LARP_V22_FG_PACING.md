# `LARP_V22_FG_PACING`

- **Default:** on (`0`, `off` or `false` turns it off; F10 -> Porto)
- **Task:** V22 (moesuito-dev/porto#629)
- **Owner:** @moesuito (the orchestrator's account)
- **PR:** #9, (this PR: default on)
- **Expires:** 2027-01-08 (promoted to on by default on 2026-12-08; the date its off path is reviewed for removal)
- **Menu:** yes (next start)

Frame generation pacing: the first generated frame is shown by larp's pacer a step after the last rendered one (held a quarter step at most), not at the title's present; the interval is the mean of the last nine arrivals without hitches; the pacer spins the last 2 ms. Code in `crates/porto-fgpace`.

Its A/B is with frame generation on (FG is the subject): PresentMon's time between displayed frames, Series X 4K / 0.5.

On by default it does **not** take the Streamline backend from whoever asked for it (`LARP_FG_BACKEND=streamline`, MFG Unlocker): only an explicit `LARP_V22_FG_PACING=1` (or the Porto row set to on) keeps V22's pacer over Streamline (`porto_fgpace::keeps_own_pacer`).

## Default on (class C, 2026-12-08)

Turned on by default with the maintainer's approval, together with `LARP_V22_FG_PACING`, `LARP_V27_FG_OUTPUT_CAP` and `LARP_V27_DISPLAY_PACED`, after machine A's A/B (**frame generation on**, FSR FG 2x: it is the subject; fork `main` `8e21a1d`, Series X, 4K / FSR 0.5, RT on, a 60 cap on a 2560x1440 120 Hz display, interleaved 120 s arms, PresentMon `MsBetweenDisplayChange`; Porto's `docs/AB-DEFAULTS-0812.md` on machine A):

| Arm | base fps (3 runs) | shown/s | pairs < 12 ms | 15–18.5 ms | gaps > 50 ms |
|---|---|---|---|---|---|
| off | 27.3 / 27.7 / 27.8 | 55.4–56.2 | 46.8 / 46.9 / 47.4 % | 9.5 / 8.9 / 9.0 % | 5 / 6 / 2 |
| cap (V22 + V27 cap) | 28.3 / 28.1 / 28.0 | 55.9–56.5 | 46.0 / 45.8 / 45.4 % | 8.2 / 8.3 / 8.6 % | 3 / 8 / 4 |
| cap + display paced | 27.7 / 27.5 / 28.2 | 55.3–56.2 | 42.0 / 42.0 / 42.9 % | 14.0 / 14.3 / 13.6 % | 11 / 2 / 4 |

No fps cost; the display-paced arm moves about 5 points of pairs out of < 12 ms and into the target window (15–18.5 ms) in all three runs. With frame generation off, none of the three acts: their calls in `dlssfg.rs` run only on larp's frame generation path, and the frame clock's (`frame.rs`) leaves larp's interval alone and never sets the clock again while no generated picture is counted (`porto_fgpace::UNCAPPED`). Not measured: VRR displays, other rates and caps, NVIDIA, 3x/4x.
