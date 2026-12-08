# `LARP_E26_DUMP`

- **Default:** unset (off; `0` or empty is off too)
- **Task:** E26 (moesuito-dev/porto#691)
- **Owner:** @LightzzN0C0DE
- **PR:** the E26 PR (branch `larp-e26-profiles`)
- **Expires:** 2026-12-20 (M26 merged 2026-12-06, +14 days)
- **Menu:** no

E26's dump, for measuring only: the title's settings block as the title applies it, so a Series S run can be diffed against a Series X run field by field. It is read-only: it changes no value and hooks nothing new. It is called from larp's own `frame_settings_mgr_apply` hook (`settings_applied` in `apps/larp/src/hooks.rs`), after the wrapped function returns, with the same block on the same thread.

- `1` appends to `e26-settings.txt` in the working directory; any other value is the file's path. The file is appended to.
- One record at each apply of the block, one at 4,800 render frames after the first apply (about 86 s; inside M26's measured window on the street on machine B), and one after each of the first 2 frame resets, 12 records at most. The frame and reset records read the block the last apply made current. In M26's runs on machine B the title applies its block 3 times, all at boot. The reset record needs larp's `frame_reset_cb_output_render_size` hook, which larp installs for an upscaler or the virtual HUD. Each record has:
  - a header with what it was taken at (`apply`, `frame`, `reset`), the console larp tells the title and the wall time;
  - every field of larp's settings table that lives in the block (key, offset, kind, value, and its `When`);
  - the whole block (0x6F8 bytes) as 32-bit words, eight per line.
- The words are for the diff. What an unnamed word is stays in porto-re, never in porto.
- Off, each of the three hooks does one `OnceLock` read. The log says once: `E26 dump: off (LARP_E26_DUMP not set); nothing is dumped`.

The code is `crates/larp-hle/src/e26.rs`. Its tests cover the switch's values and that a record names every block field and every word.

**Targets census** (same switch): every texture the title creates with a render-target, depth or unordered-access flag is counted by its description (`crates/larp-gpu/src/e26targets.rs`, noted at the four creation calls). The `frame` record ends with `## targets: N descriptions, M created; …`, then one line per description, the most created first. The counts are since the start of the run: a released texture is not subtracted, so a record after a frame reset still holds the targets from before it. Textures larp makes for itself (a view naming an address with no object) and calls that fail their checks are not counted. Read-only; off, each creation does one `OnceLock` read.
