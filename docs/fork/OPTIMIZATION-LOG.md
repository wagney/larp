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
| 2026-12-07 | M25 | `LARP_M25_SPANS=1` (+ `LARP_M25_RT_OFF=1`) | A | `1441893` | `street`, `balcony` | 3+1 / 3+1 per scene | - | - | street 7, 7, 5 (RT off 5); balcony 7, 4, 5 (RT off 7) | - | - | Diagnostic ranking recorded: card ms per phase and pipeline, CPU ms per phase, RT ≈ 2.5 ms/frame of card time on both scenes ([porto#607](https://github.com/moesuito-dev/porto/issues/607)) |
| 2026-12-06 | E15 | 16 GiB locked (`ram-hog.py`, `VirtualLock`) vs none | J (contributor; `docs/plan/measurement.md`'s machine card) | `48cc11f` | `street`, `balcony` | 3/3 per arm per scene | street 35.0 -> 35.6; balcony 29.8 -> 29.0 (noise) | ft95 / ft99: street 33.8 / 37.8 -> 33.7 / 38.8; balcony 40.6 / 44.0 -> 42.9 / 47.2 | street 6.3 -> 5; balcony 8 -> 9 (frames, mean of 3) | 9.7–10.3 GB in every run, both arms (the study's GB) | private 20.8 / 20.6 (street), 21.4 / 21.5 (balcony); WS 9.6 -> 7.0, 9.8 -> 7.6 (the study's GB, not GiB) | Runs in 16 GB with a stated cost (paging) |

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

## 2026-12-07 — M25: card time per pipeline, CPU time per phase, RT's cost

- **Task / PR:** `moesuito-dev/porto#607`, `moesuito-dev/larp#6` (the switches); the porto PR that closes M25 carries the same numbers.
- **Machine:** `A` (orchestrator's runner)
- **Build:** `main@1441893` (`release`), `series-x`, 4K / scale 0.5, hardware RT on, frame generation off, frame limit 60
- **Switch:** `LARP_M25_SPANS=1`, 3 runs per scene; `LARP_M25_SPANS=1` + `LARP_M25_RT_OFF=1`, 1 run per scene (measuring only, the image is wrong by design). A diagnostic ranking, not an A/B: no arm decides a gain.
- **Scene:** `street`, `balcony`, 300 s each.
- **Warm check:** warm per the orchestrator's report on porto#607; no crash, images right on the spans runs.
- **Method:** per run, the mean of the 5 s windows in the measured 300 s; across 3 runs, the median and the spread (max − min) / median. The spans CSVs name pipelines by shader hash and stay in porto-re (release `m25-machine-a-2026-12-07`).

| Metric | street | balcony |
|---|---:|---:|
| Card time, sum of card rows (ms/frame, median, spread) | 28.50 (0.8 %) | 34.58 (3.1 %) |
| Card time with RT's dispatches dropped (ms/frame) | 26.44 | 32.85 |
| RT's structure builds, own row (ms/frame; they run in both arms) | 0.44 | 0.77 |
| RT's card cost, passes + builds (ms/frame) | ≈ 2.5 | ≈ 2.5 |
| Heaviest card phase | lighting 10.05 | lighting 10.88 |
| Second card phase | post effects 6.33 | post effects 6.78 |
| Heaviest single pipeline (one post-effects draw, 1 call/frame) | 3.24 | 3.20 |
| Top-15 pipelines within 5 % across runs | 13/15 | 6/15 |
| CPU time on the recording threads (thread-ms/frame) | 141 | 179 |
| CPU time with RT's dispatches dropped | 137 (−3 %) | 184 (+3 %, noise) |

**Verdict:** `baseline recorded`. The street's per-pipeline ranking is stable; the balcony's is stable only for the passes that run once per frame (the view-dependent ones vary 20–60 % between runs). V18 orders its work by the card ranking, V21e its pass plan by the CPU per phase.

## 2026-12-06 — E15: does larp run in 16 GB of RAM

- **Task / PR:** `moesuito-dev/porto#31`, the runs in `moesuito-dev/porto#661` (`docs/plan/memory-study-larp-16gb.md`, which holds every run's row)
- **Machine:** `J`, a contributor machine (RX 9070 XT, 32 GB); condition clean. A contributor-level verdict, not machine A's.
- **Build:** `main@48cc11f` (`release`), the fork's v1.2.x base, `series-x`, 4K / scale 0.5, hardware RT on, frame generation off, frame limit 60, windowed; `LARP_V20_STATS=1` for larp's pool line.
- **Switch:** none. The arms are the machine itself: `32` as it is, and `16` with `ram-hog.py` locking 16 GiB (`VirtualLock`) before the run and holding it to the end.
- **Scene:** `street`, `balcony` (`3x300 s` per arm, interleaved 32, 16, 16, 32, 32, 16; one warm-up run per scene not counted).
- **Warm check:** `0` pipelines made in every window; every boot loaded, with no crash and no held stall in the load ledger.
- **Hard faults:** `typeperf` at 1 s beside each run (`Pages Input/sec`, `Page Reads/sec`); the harness does not record them. On balcony runs 2, 4 and 5 it stopped early, after 135, 236 and 247 of the 300 s, so their paging means cover only that part of the window.
- **Contact sheets:** verified locally (captures not committed).

| Metric (mean of 3) | street 32 | street 16 | balcony 32 | balcony 16 | Assessment |
|---|---:|---:|---:|---:|---|
| fps | 35.0 | 35.6 | 29.8 | 29.0 | noise |
| ft95 (ms) | 33.8 | 33.7 | 40.6 | 42.9 | balcony +5.7 % |
| ft99 (ms) | 37.8 | 38.8 | 44.0 | 47.2 | balcony +7.3 % |
| Frames over 100 ms | 6.3 | 5 | 8 | 9 | |
| Worst frame (ms) | 234.9 | 219.3 | 174.9 | 451.2 | one balcony run at 833.7 |
| larp private median (GB) | 20.8 | 20.6 | 21.4 | 21.5 | unchanged |
| larp working set median (GB) | 9.6 | 7.0 | 9.8 | 7.6 | trimmed |
| Available memory, minimum (MB) | 13,171 | 235 | 13,463 | 358 | |
| Pages input/s, mean | 928 | 3,598 | 257 | 3,013 | 4x / 12x (balcony: partial windows, above) |
| larp on the card, median (MB) | 7,305 | 7,431 | 7,755 | 7,737 | unchanged |
| Local VRAM, median (harness sampler) | 9.7–10.3 GB in every run | | | | same in both arms |

**Verdict:** `baseline recorded`. larp runs in 16 GB with a stated cost: the street is unchanged; on the balcony, the tail frames are 6–7 % longer and one run stalled for 0.83 s; in both scenes the cost is paging. 32 GB stays the comfortable target. **What this does not prove:**
- machine A's rows;
- the v1.3.0 base: a rerun is a follow-up only if a 16 GB user reports trouble (the orchestrator, porto#31);
- per-pool retired and resident bytes (ADR 0043), which have no counterpart on larp yet.
