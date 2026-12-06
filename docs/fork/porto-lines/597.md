# #597: the AMD-only forms decoded from a copy

- **Task:** bug fix, outside the task list (moesuito-dev/porto#597)
- **PR:** #21
- **Switch:** `LARP_AMD_ONLY_COPY`; code in `crates/porto-codecopy`

Every line is marked `porto: #597` (`git grep "porto: #597"`).

| Upstream file | Our lines | Expected conflict | Resolution |
|---|---|---|---|
| `Cargo.lock` | The `porto-codecopy` package, and the dependency on it from `larp-loader`. | Upstream changes `Cargo.lock` in most releases. | Take upstream's file, then `cargo check --workspace` (without `--locked`) to re-add our packages, and commit the result. |
| `crates/larp-loader/Cargo.toml` | One `porto-codecopy` path dependency, under a `# porto:` comment. | The lines around it, if upstream edits its dependencies. | Keep upstream's file; re-add the dependency line. |
| `crates/larp-loader/src/crash.rs` | `// porto:` lines in `emulate_amd_only`: the copy after `let code = context.Rip as *const u8;` (`let copy`, and `code` pointed at it), and the cut-short check before `sse4a`'s call. | The lines around them. | Keep upstream's code; re-apply the lines. If upstream changes how `emulate_amd_only` reads `Rip`, check that every read still goes through the copy when the switch is on. |
