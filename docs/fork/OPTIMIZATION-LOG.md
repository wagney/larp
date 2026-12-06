# Optimization Log — `moesuito-dev/larp`

Every measured baseline, diagnostic ranking, and A/B result on Porto's private larp fork is recorded here ([M26](https://github.com/moesuito-dev/porto/blob/main/docs/tasks/bench/M26-the-measurement-harness-in-the-larp-fork.md), [ADR 0051](https://github.com/moesuito-dev/porto/blob/main/docs/adr/0051-portos-base-moves-to-larp.md), [ADR 0052](https://github.com/moesuito-dev/porto/blob/main/docs/adr/0052-the-engine-starts-on-larp-now.md)).

## Measurement rules

1. **Main build:** Xbox Series X profile, 4K output (`LARP_RESOLUTION=3840x2160`), render scale 0.5 (`LARP_UPSCALER=fsr`, `LARP_UPSCALER_SCALE=0.5`, internal 1920x1088), 60 fps cap (`LARP_FRAME_RATE=60`), English UI (`LARP_LANGUAGE=en`), hardware ray tracing **on** (enforced via pinned `settings.ini` leaving Series X RT keys at `default`). Any Series S row is explicitly labelled as Series S and never mixed with Series X numbers.
2. **No frame generation:** every reported result has frame generation **off** (`LARP_FRAME_GENERATION=off`; [ADR 0004](https://github.com/moesuito-dev/porto/blob/main/docs/adr/0004-real-locked-30-fps.md)).
3. **Noise floor & VRAM budget:** a delta under **5%** is noise. Local VRAM must stay within **+-5%** of the control unless an ADR explicitly budgets more.
4. **Interleaved A/B on one machine:** control is the fork's `main` at the same SHA with the switch off, interleaved against the test arm (`off` vs `on`) in the same session, **>= 3 runs of 300 s per arm** (`tools/measure/ab-run.ps1`). Numbers from different machines are never pooled ([ADR 0044](https://github.com/moesuito-dev/porto/blob/main/docs/adr/0044-hardware-runners.md)). Any run that exits early inside the measured window (`exited-early=yes`) is rejected and never pooled into arm medians.
5. **Warm cache rule:** a run counts only with **0 pipelines made** inside its measured window, checked by `larp_gpu::host`'s `"without a host pipeline (N being made)"` peak gauge, `larp_gpu::pipeline::blobs`'s cumulative `made_without=` delta (diagnostics builds), and E21's probe (`LARP_E21_PROBE=1`) when active. Any run with `> 0` is marked `not-warm` and replaced.
   - **E21 blind spot:** larp's `"being made"` counter does **not** see the mid-game shader translation path ([E21](https://github.com/moesuito-dev/porto/blob/main/docs/tasks/studies/E21-mid-game-shader-translation-on-larp.md)). Until E21's probe (`LARP_E21_PROBE=1`) is active, every run records this blind spot; when active, its make and translation counts inside the window must also be 0.
6. **Visual verification:** every measured run saves periodic captures every 10-15 s and a JPEG contact sheet (`tools/measure/contact-sheet.ps1`). Never commit screenshots or captures to any repository.

## Summary index

| Date (UTC) | Task | Switch | Machine | SHA | Scene | Arms (warm/total) | fps (off -> on, delta) | ft50 / ft95 / ft99 (ms) | >100 ms | Local VRAM (MiB) | Private / WS (GiB) | Verdict |
|---|---|---|---|---|---|---|---:|---|---|---:|---|---|
| _pending_ | M26 | _(main baseline)_ | A | _pending_ | `street` | _0/3_ | _pending_ | _pending_ | _pending_ | _pending_ | _pending_ | Initial 3x300 s fork `main` baseline (run on machine A) |
| _pending_ | M26 | _(main baseline)_ | A | _pending_ | `balcony` | _0/3_ | _pending_ | _pending_ | _pending_ | _pending_ | _pending_ | Initial 3x300 s fork `main` baseline (run on machine A) |
| _pending_ | M25 | `LARP_M25_*` | A | _pending_ | `street`, `balcony` | - | - | - | - | - | - | Per-shader / per-pipeline GPU timing & RT cost rankings |

---

## Entry template

Copy the section below for each new baseline or interleaved A/B entry (newest entry at the top of the log below this template):

```markdown
## YYYY-MM-DD — <Task ID>: <Short title>

- **Task / PR:** `moesuito-dev/porto#<N>`, `moesuito-dev/larp#<M>`
- **Machine:** `<letter>` (condition: `<clean | stream-ndi-parsec | ...>`)
- **Build:** `main@<sha>` (`release`), `series-x`, 4K / scale 0.5, hardware RT on, frame generation off
- **Switch:** `<LARP_ID_NAME=1>` (control: off)
- **Scene:** `<street | balcony | interior | cutscene | menus>` (`3x300 s` interleaved, `ABBA`)
- **Warm check:** `0` pipelines made in window (`larp_gpu::host` `"being made"` peak; diagnostics `made_without=` delta when built with `--features diagnostics`). E21 probe (`LARP_E21_PROBE=1`): `<absent (mid-game shader translation blind spot) | 0>`.
- **Contact sheets:** verified locally, no visual regressions (captures not committed).

| Metric | Control (`off`) | Test (`on`) | Delta | Assessment |
|---|---:|---:|---:|---|
| Warm runs / total | 3/3 | 3/3 | - | ok |
| fps (median) | | | | |
| ft50 (ms) | | | | |
| ft95 (ms) | | | | |
| ft99 (ms) | | | | |
| Worst frame (ms) | | | | |
| Frames / intervals > 100 ms | | | | |
| Local VRAM median (MiB) | | | | |
| Private commit median (GiB) | | | | |
| Working set median (GiB) | | | | |

**Verdict:** `<accepted gain | noise (< 5%) | regression | baseline recorded>`.
```
