# #576: the counters-only probe of the guards' protections

- **Task:** bug fix, outside the task list (moesuito-dev/porto#576)
- **PR:** #58
- **Switch:** `LARP_576_GUARD_PROBE`; code in `crates/porto-guardprobe`

| Upstream file | Our lines | Expected conflict | Resolution |
|---|---|---|---|
| `Cargo.lock` | The `porto-guardprobe` package, and the dependencies on it from `larp-gpu` and `larp`. | Upstream changes `Cargo.lock` in most releases. | Take upstream's file, then `cargo check --workspace` (without `--locked`) to re-add our packages, and commit the result. |
| `crates/larp-gpu/Cargo.toml` | One `porto-guardprobe` path dependency, under a `# porto:` comment (beside E21's). | The lines around it, if upstream edits its dependencies. | Keep upstream's file; re-add the dependency line. |
| `apps/larp/Cargo.toml` | One `porto-guardprobe` path dependency, under a `# porto:` comment, after `tracing`. | The lines around it, if upstream edits its dependencies. | Keep upstream's file; re-add the dependency line. |
| `apps/larp/src/run.rs` | One `// porto:` line, `porto_guardprobe::armed()`, after the low room's `hold()` at the start of `run`. | The lines around it. | Keep upstream's code; re-add the call early in `run`, after logging is set up and before the title starts. |
| `crates/larp-gpu/src/watch.rs` | In `protect`, before `if set(from, to)`: three `// porto:` comment lines (#576's measured reason) and one `// porto:` call; in `set_block`, before `let mut old`, one `// porto:` call, for `PAGE_READONLY` only. | The lines around them. | Keep upstream's code; re-apply the comment and the two calls (`porto_guardprobe::before`). If upstream moves these functions, put each call just before the `VirtualProtect` to read-only of a run or an alias block. |
