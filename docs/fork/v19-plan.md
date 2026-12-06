# V19 — one build for NVIDIA and AMD: the plan

Task: Porto V19 (moesuito-dev/porto#612). Switch: `LARP_V19_ONE_BUILD`, off by default (registered in [`SWITCHES.md`](SWITCHES.md)).

## What the task asks

One larp binary that detects the card at start-up and takes the AMD or the NVIDIA path, instead of upstream's two builds. With the switch off, this fork's `main` behaves as it does today: upstream's AMD build.

## The difference between upstream's two builds

Read in the repository (level A) between `upstream-nvidia` (`84241f6`) and `upstream-amd` (`84bf995`): 26 files, +779 / −134. Grouped by how each difference can be chosen at start-up:

| # | Difference | Files | Chosen by vendor today? | Plan |
|---|---|---|---|---|
| 1 | Host vendor detection | `larp-gpu/src/host.rs` (`set_host_amd`), `larp-shader/src/emit/lower.rs` (`HOST_IS_AMD`) | Yes: the AMD build already reads the adapter's vendor id at device creation | Reuse it: this is the one place the switch reads the vendor. |
| 2 | BVH atomic fences in ray-tracing shaders | `emit/lower.rs` (`bvh_fences_enabled`), `shader_cache.rs` | Yes: on for AMD, off for NVIDIA, `LARP_BVH_FENCES` overrides | Nothing to do; checked by the byte-for-byte translation test below. |
| 3 | Loop exit at the iteration limit; empty edge blocks left out | `emit/mod.rs` (`LARP_LOOP_EXIT`, `LARP_JOIN_EDGES`), `emit/bitcode.rs`, `emit/shader.rs`, `lib.rs` | No: on by default on Windows for every vendor (measured on an RX 7900 XT only) | With the switch on, their default follows the vendor (AMD on, NVIDIA off); an explicit `0`/`1` still wins. Both are already part of the shader cache key, so the two vendors never share a stale translation. |
| 4 | Typed integer buffer views marked in the table of strides (`view_kind`) | `descriptor/host.rs` | No: present in the NVIDIA build, removed in the AMD build | Keep the AMD path; with the switch on and an NVIDIA host, OR the mark in again. Needs the translator's reader of the mark (`VIEW_INTEGER`, `VIEW_SIGNED`) on the NVIDIA path only. |
| 5 | Size of the host view heap | `descriptor/host.rs` (`probe_view_limit`), `shader_replace.rs` | No: AMD always uses the portable 1M-slot heap (`LARP_VIEW_HEAP=uncapped` opts out); NVIDIA uses the uncapped heap when every replacement has a wide variant | With the switch on: AMD keeps the portable heap; NVIDIA takes upstream NVIDIA's rule. The heap size is part of the cache key already. |
| 6 | Replacement shaders per heap layout | `shader_replace.rs`, `shaders/replace/` (4 files) | Partly: seven lighting replacements fall back to the translation on a wide heap; `LARP_NATIVE_SHADERS` keeps chosen translations | Follows #5: the layout picks the replacement set. The replacement files stay in this private fork only. |
| 7 | FSR: version override, auto-exposure, pre-exposure | `fsr.rs`, `ffx.rs` | Switch-driven (`LARP_FSR_VERSION`, `LARP_FSR_AUTO_EXPOSURE`, `LARP_FSR_PRE_EXPOSURE`), off unless set | Vendor-neutral already: keep as is. |
| 8 | Host wave override | `host.rs` (`LARP_HOST_MAX_WAVE`) | Switch-driven, off unless set | Keep as is. |
| 9 | Frame rates above 60 | `larp-game/src/settings.rs`, `frame.rs` | Switch-driven (`LARP_FRAME_RATE`) | Keep as is (Porto measures at 30, ADR 0004). |
| 10 | Pipeline warm-up: cached compute pipelines deferred | `pipeline/make.rs`, `pipeline/blobs.rs`, `pipeline/created*.rs`, `pipeline/host.rs`, `pipeline.rs`, `shader_cache.rs` | `LARP_DEFER_CACHED_COMPUTE=1` only; the container type change (`Arc<[u8]>`) is vendor-neutral | Keep as is. |

So the work is #3, #4 and #5 (with #6 following #5). The rest is already chosen at start-up or is off unless asked.

## How it is checked

- **Switch off:** the binary is today's `main`. The PR's smoke shows the switch read as off and no vendor path taken.
- **Translator output, without the game:** for each shader key in a recorded set, the translation with the switch on and an NVIDIA host must equal upstream NVIDIA's byte for byte, and with an AMD host equal upstream AMD's (`larp-shader`'s own tests, run twice with the vendor forced). This covers #2 and #3.
- **What that test cannot cover (#4, #5, #6):** captures of the same scene points in both builds, side by side, once M26's harness is in. The PR lists which differences were judged that way.
- **Speed:** on each machine (A: AMD, C: NVIDIA), interleaved A/B against that vendor's own upstream build at the matching SHA, ≥ 3 × 300 s per arm, Series X 4K output, render scale 0.5, RT on, no frame generation; under 5 % is noise. Machine C first takes an A/A pair at those settings (the 8 GB card is full there).

## Rules this work follows

- Translator files (`crates/larp-shader/src/`) and `descriptor/host.rs` are large files with one writer at a time (`AGENTS.md`, rule 9). They are declared on porto#612 before they are edited, and translator edits merge in an announced window followed by a re-warm of machine A.
- larp's code changes stay a few `// porto:` lines that call into our own crate, listed in [`SYNC.md`](SYNC.md).
- The sync procedure gets a section on how upstream's two branches merge into the one build.

## Order of the pull requests

1. **This one (class A):** the plan, and the switch's row. No code.
2. **Class B:** `crates/porto-v19` with the switch and the vendor choice for #3, the byte-for-byte translation test for both vendors.
3. **Class B:** #4 and #5 (#6 follows), behind the same switch; captures through M26.
4. **The A/B** on machines A and C, then the result in the fork's optimization log.

If a difference cannot be chosen at start-up (the translator would need a different shader per heap layout), the two builds stay, from one source tree with a build flag, and porto#612 says which difference forced it.
