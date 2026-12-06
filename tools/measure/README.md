# Measurement Harness (`tools/measure/`)

Portable unattended measurement harness for `moesuito-dev/larp` (Porto task [M26](https://github.com/moesuito-dev/porto/blob/main/docs/tasks/bench/M26-the-measurement-harness-in-the-larp-fork.md), [ADR 0039](https://github.com/moesuito-dev/porto/blob/main/docs/adr/0039-build-turns-batches-and-warm-jobs.md), [ADR 0040](https://github.com/moesuito-dev/porto/blob/main/docs/adr/0040-driving-becomes-a-manual-window-dense-is-the-balcony.md), [ADR 0052](https://github.com/moesuito-dev/porto/blob/main/docs/adr/0052-the-engine-starts-on-larp-now.md)).

Adapted from `moesuito-dev/victory-native` (`tools/measure/` at commit `de82dc152f928e74360a0283e1c709933b9efcba`, GPL-3.0-or-later) with the four `larp` harness changes from `moesuito-dev/porto#604`:

1. Targets `larp.exe` while sharing the machine queue (`LockDir`) with `victory-native` and detecting both `larp` and `victory` processes so runs never overlap.
2. Reads `larp_gpu::host` 5-second frame lines and `"times between presents"` reports.
3. Sends `Shift` (`VK_LSHIFT` `0xA0`, scan `0x2A`, configurable via `-LoadKey`) as `larp`'s start-screen load key instead of `Enter` (`larp`'s `gameinput::host::keys` omits generic `0x10..=0x12` and polls `0xA0`/`0xA1`).
4. Launches `larp.exe` via `control.cmd` with `NO_COLOR=1`, Series X profile, full pinned measurement settings (`LARP_FRAME_GENERATION=off`, `LARP_UPSCALER=fsr`, `LARP_UPSCALER_SCALE=0.5`, `LARP_RESOLUTION=3840x2160`, `LARP_FRAME_RATE=60`, `LARP_LANGUAGE=en`), explicit `LARP_CACHE_DIR` / `LARP_DATA_DIR` (refusing unset or `%LOCALAPPDATA%` paths), pre-flight verification of `amd_fidelityfx_loader_dx12.dll` when `LARP_UPSCALER=fsr`, fail-fast Administrator refusal before taking any lock, a pinned `settings.ini` (backed up and restored in `finally`), and arm `LARP_*` switches.

## Local machine setup (`harness.psd1`)

Create an **untracked** `harness.psd1` above your worktrees (or point `$env:HARNESS_CONFIG` to it). Never commit `.psd1` files (forbidden by `cargo xtask policy`):

```powershell
@{
    LogsDir          = 'X:\larp-bench\logs'
    LockDir          = 'X:\porto-bench\bin'     # same lock folder used by victory-native
    CacheDir         = 'X:\larp-bench\cache'    # REQUIRED for control.cmd (LARP_CACHE_DIR; never under %LOCALAPPDATA%)
    DataDir          = 'X:\larp-bench\data\7952987A'  # REQUIRED for control.cmd (parent sets LARP_DATA_DIR; never under %LOCALAPPDATA%)
    RestoreSave      = 'X:\larp-bench\saves\street'
    ScenesDir        = 'X:\larp-bench\saves\scenes'
    Binary           = 'X:\larp-bench\bin\larp.exe'
    Game             = 'X:\games\title\game_scarlett_master.exe'
    FsrPath          = 'X:\larp-bench\bin\fsr'  # REQUIRED when LARP_UPSCALER=fsr (folder with amd_fidelityfx_loader_dx12.dll)
    # DlssPath       = 'X:\larp-bench\bin\dlss' # optional (LARP_DLSS_PATH)
    # WorkDir        = 'X:\larp-bench\runtime'  # optional; defaults to repo root
    # ShaderReplaceDir = 'X:\larp-bench\bin\shader-replace'  # compiled .dxil/.views/.interface folder (not shaders\replace\ .hlsl sources)
    # DefaultCondition = 'clean'                # only machine A sets stream-*
}
```

> **Never run the game or harness as Administrator:** GPU drivers keep a separate shader cache under elevation. Keep the executable name constant (`larp.exe`) across builds for the same reason.

## NVIDIA hardware runners (`upstream-nvidia` route)

`main` in `moesuito-dev/larp` tracks upstream's AMD line and is not meant to run on an NVIDIA GPU today (see [`AGENTS.md`](../../AGENTS.md) and [`docs/fork/SYNC.md`](../../docs/fork/SYNC.md)). Until the unified build lands (`docs/fork/v19-plan.md`):

- An NVIDIA hardware runner taking a task's measurement rows builds the fork's `upstream-nvidia` branch (the mirror of the last upstream NVIDIA release taken by the sync), not `main`.
- Apply the PR's commits on the test arm only, keeping `upstream-nvidia` without the PR as the control arm so both arms on that machine differ only by the PR.
- Record the pinned `upstream-nvidia` SHA (not `main`'s) and declare the NVIDIA route in the runner row per Porto ADR 0044. Cross-vendor pairs do not share the same upstream release base.

## Common commands

### One-command interleaved A/B (3x300 s per arm)

```powershell
pwsh -NoProfile -File tools/measure/ab-run.ps1 -Task v16 -Switch "LARP_V16_OPT=1" -Scene street
```

Queues as a declared batch (`ab-v16`) through `machine-turn.ps1`, alternates `off`/`on` (`ABBA`), captures every 15 s, generates contact sheets, checks warm cache status (retrying `not-warm` runs up to 2 times per arm), and writes a Markdown report via `summarize_run.py --ab --markdown`. A run whose upscaler or output size is not the one asked for (larp's `upscaler: the title made its FidelityFX context` line, or none when larp fell back to the title's own TAA2) is marked `upscaler-mismatch` and left out of its arm's numbers and warm count, like a `not-warm` run.

### Single-arm `main` baseline battery (3x300 s)

```powershell
pwsh -NoProfile -File tools/measure/ab-run.ps1 -Task m26-street -BaselineOnly -Scene street
pwsh -NoProfile -File tools/measure/ab-run.ps1 -Task m26-balcony -BaselineOnly -Scene balcony
```

### Reviewer smoke for a Class B PR (ADR 0032)

```powershell
# Pass-through / counters / probe (120 s, 6-8 captures):
pwsh -NoProfile -File tools/measure/smoke-pr.ps1 -Task m25 -Switches "LARP_M25_TIMINGS=1" -SmokeKind pass-through -CheckInert

# Commands / memory / descriptors / textures / presentation (300 s, shots every 15 s):
pwsh -NoProfile -File tools/measure/smoke-pr.ps1 -Task v21c -Switches "LARP_V21C_COMPUTE=1" -SmokeKind gpu-state -CheckInert -MetricPattern "v21c:"
```

### Single run, log summary, and contact sheets

```powershell
pwsh -NoProfile -File tools/measure/auto-run.ps1 -Scene street -MeasureSec 300 -ShotEverySec 15
py -3 -B -I -X utf8 tools/measure/summarize_run.py "<logs>\log01.txt" --markdown
pwsh -NoProfile -File tools/measure/contact-sheet.ps1 -Prefix "<logs>\shots\run" -Out "<logs>\shots\run-sheet.jpg"
```

### Queueing builds and warm jobs (ADR 0039)

```powershell
pwsh -NoProfile -File tools/measure/machine-turn.ps1 -Task m26 -- cargo build --release -p larp
$env:LARP_PRELOAD = '1'; pwsh -NoProfile -File tools/measure/machine-turn.ps1 -Kind warm -Task warm -- larp.exe run "<game>\game_scarlett_master.exe" --execute --console series-x; Remove-Item env:LARP_PRELOAD
pwsh -NoProfile -File tools/measure/machine-turn.ps1 -Status
```

## Automated scenes (ADR 0040)

`tools/measure/scenes.ps1` defines all five automated scenes of ADR 0040 (`street`, `interior`, `balcony` / alias `dense`, `cutscene`, `menus`), plus `saveload` and `driving-manual`, all defaulting to `series-x`:

- `street`, `balcony` (`dense`), and `interior` mirror the saves already exercised on `larp`.
- `cutscene` uses `BootSteps = 'expect title 240; Shift; expect cinema 120'` (updated from `Enter` to `Shift` for `larp`).
- `menus`, `cutscene`, and `saveload` screen-check region thresholds are ported from `victory-native` and should be visually verified on machine A on their first `larp` runs.

## Warm check and the E21 blind spot

Both `auto-run.ps1` and `summarize_run.py` mark a run `warm` **only when 0 pipelines are made inside the measured window**, checking:

1. `larp_gpu::host`: `"without a host pipeline (N being made)"` (instantaneous queue-depth gauge: reported as peak and non-zero 5 s line count)
2. `larp_gpu::pipeline::blobs`: cumulative `made_without=N` delta across the window (`#[cfg(feature = "diagnostics")]` builds only; `crates/larp-gpu/src/pipeline/blobs.rs:712-742`)
3. Porto E21 mid-game pipeline/translation probe (`LARP_E21_PROBE=1`, `porto-e21probe`, PR #15): detected across the full log because quiet 5 s windows emit no lines; any `"e21: a pipeline made in play"`, `"e21: a translation outside a pipeline make"`, or non-zero `"e21: the last 5 s:"` make/translation inside the window marks the run `not-warm`.

Until E21's probe (`LARP_E21_PROBE=1`) is active, every run prints that `larp`'s `"being made"` counter does **not** see the mid-game shader translation path (`moesuito-dev/porto` E21).

Runs where `larp.exe` exits during the measurement window emit `exited-early=yes`, fail with a non-zero exit code, are recorded as `crashed` (`phase=run`) in `load-ledger.csv`, are rejected (and replaced up to `-MaxWarmRetries`) by `ab-run.ps1`, and fail `smoke-pr.ps1`.

## Offline tests (no game required)

```powershell
pwsh -NoProfile -File tools/measure/test-queue.ps1
pwsh -NoProfile -File tools/measure/test-harness.ps1
py -3 -B -m unittest discover -s tools/measure -p "test_*.py" -v
```
