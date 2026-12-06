# Syncing the fork with upstream larp

How `moesuito-dev/larp` follows [gamingwithhomie/larp](https://github.com/gamingwithhomie/larp) (GPL-3.0). Why the fork exists and what lives in it: [`AGENTS.md`](../../AGENTS.md); the decision: Porto's ADR 0051.

## The branches

| Branch | What it is | Who writes to it |
|---|---|---|
| `main` | Upstream's AMD release plus our work. Every change arrives by PR. | PR merges only (the maintainer) |
| `upstream-amd` | Mirror of upstream's last official AMD release (tag `vX.Y.Z-amd`, on upstream's `amd-test`). | The sync, fast-forward only |
| `upstream-nvidia` | Mirror of upstream's last official release (tag `vX.Y.Z`, on upstream's `main`). | The sync, fast-forward only |
| `upstream-pr/<n>-<slug>` | An upstream PR brought in before upstream merges it (below). | Its PR |

- The mirrors are **never** committed to, rebased or force-pushed. They only move forward, to the next release tag.
- `main` started at `v1.1.6-amd` (`b7ab1fd`).

## Remotes

```sh
git remote add upstream https://github.com/gamingwithhomie/larp
git fetch upstream --tags
```

`origin` is `moesuito-dev/larp`.

## At each official release

We sync at release tags only, not at every push to `amd-test`: a tag is what upstream ships and tests. Upstream merges a release batch into `amd-test` before it tags it (on 2026-12-06, `amd-test` had "Merge main (v1.1.7 batch)" and no `v1.1.7-amd` tag yet): wait for the tag. Below, `X.Y.Z` is the new release.

### 1. Check the tags

```sh
git fetch upstream --tags
git merge-base --is-ancestor vX.Y.Z-amd upstream/amd-test   # the AMD tag is on amd-test
git merge-base --is-ancestor vX.Y.Z upstream/main           # the main tag is on main
git merge-base --is-ancestor origin/upstream-amd vX.Y.Z-amd # the mirror moves forward
git merge-base --is-ancestor origin/upstream-nvidia vX.Y.Z
```

**If one of these fails, stop and tell the maintainer.** Upstream rewrote its history, or the tag is not where it should be.

### 2. Move the mirrors

```sh
git push origin vX.Y.Z-amd^{commit}:refs/heads/upstream-amd
git push origin vX.Y.Z^{commit}:refs/heads/upstream-nvidia
git push origin vX.Y.Z-amd vX.Y.Z                           # keep the tags in the fork too
```

These are plain pushes, so git refuses anything but a fast-forward. Never add `--force`.

### 3. Merge the release into `main`, by PR

```sh
git switch -c sync/vX.Y.Z-amd origin/main
git merge --no-ff vX.Y.Z-amd -m "Merge upstream larp vX.Y.Z-amd"
# resolve the conflicts (below), then:
cargo xtask gates
```

- **Merge, never rebase or squash,** both here and when the PR lands on `main` (the maintainer uses "Create a merge commit"). Upstream's commits must stay in `main` with their own ids. Otherwise every later sync conflicts on everything again.
- The gates check the policy over `origin/main..HEAD`, which is every upstream commit of the release. **If upstream ships something the policy refuses, stop and tell the maintainer.** Either it gets an exception with its reason (`xtask/src/policy.rs`, `EXCEPTIONS`) or we keep it out.
- **The PR body:**
  - the release and its tag's commit;
  - the conflicts and how each was resolved;
  - which early-brought upstream PRs this release now contains;
  - the gate summary.

### 4. After the merge

- Re-check that the image globals Porto's context reader loads (the view, sampler and null-descriptor globals of V5's `v5_context`) are still outside every table larp moves out of the image (the `TABLES` list of `crates/larp-game/src/subrender_table.rs`, `rva` and `len` of each row). If a moved table now covers one, the reader silently reads a stale copy: stop and tell the maintainer before any measured run.
- For each `upstream-pr/*` branch whose PR this release contains: check that `main` has upstream's version of its files, then delete the branch.
- Rebuild and re-measure if the release touches the renderer: the numbers of the previous base no longer describe `main`.

## The conflicts to expect

### Where `amd-test` differs from upstream `main`

Upstream's AMD branch is its `main` plus its own commits. At `v1.1.6` / `v1.1.6-amd`, `upstream-nvidia..upstream-amd` is 24 commits in 26 files; at `v1.1.7` / `v1.1.7-amd`, 27 commits in the same 26 files; at `v1.1.8` / `v1.1.8-amd`, 41 commits in 38 files (the table's, plus the rows marked v1.1.8). In all three, `upstream-nvidia` is an ancestor of `upstream-amd`:

```sh
git diff --name-status origin/upstream-nvidia origin/upstream-amd
```

| Area | Files |
|---|---|
| Shader translator | `crates/larp-shader/src/emit/bitcode.rs`, `emit/lower.rs`, `emit/mod.rs`, `emit/shader.rs`, `crates/larp-shader/src/lib.rs` |
| Descriptor heap layout | `crates/larp-gpu/src/descriptor/host.rs` |
| FSR | `crates/larp-gpu/src/fsr.rs`, `crates/larp-gpu/src/ffx.rs` |
| Pipelines and caches | `crates/larp-gpu/src/pipeline.rs`, `pipeline/blobs.rs`, `pipeline/created.rs`, `pipeline/created/retry_tests.rs`, `pipeline/created/tests.rs`, `pipeline/host.rs`, `pipeline/make.rs`, `crates/larp-gpu/src/shader_cache.rs` |
| Replacement shaders | `crates/larp-gpu/src/shader_replace.rs`, `shaders/replace/README.md`, `shaders/replace/6d7fe7745ab9c6d8.compute.hlsl`; added: `0aa7934094794dbf.compute.hlsl`, `6871d6e4b3ac9a10.compute.interface`, `926c46bab3b86bd6.compute.interface` |
| Frame and host | `crates/larp-gpu/src/frame.rs`, `crates/larp-gpu/src/host.rs` |
| Buffer views (v1.1.8) | `crates/larp-gpu/src/byteviews.rs` |
| Tools (v1.1.8) | `apps/larp/src/mips.rs` |
| Settings and docs | `crates/larp-game/src/settings.rs`, `docs/environment-variables.md`, `docs/troubleshooting-and-crashes.md` (v1.1.8) |
| Repository (v1.1.8) | `CONTRIBUTING.md`, `.github/CODEOWNERS`, `.github/ISSUE_TEMPLATE/` (3 files), `.github/PULL_REQUEST_TEMPLATE.md`, `.github/workflows/` (`ci.yml`, `stale-needs-logs.yml`, `triage-and-guardrails.yml`) |

- **Upstream resolves main-vs-AMD conflicts itself.** It merges `main` into `amd-test` before each AMD release, and we merge the `-amd` tag, so we inherit its resolution.
- **Our conflicts come from our own edits to these files,** or from an upstream PR we brought early that touches them. Example: larp#424, which touched `descriptor/host.rs` and `docs/environment-variables.md`.
- The goal of one build that detects the card (ADR 0051 §3) will change exactly these files. Keep that work in our own modules and call into it from the fewest lines possible.
- Re-run the `git diff` above at every sync and update this table when the list changes.

### Files of ours that touch upstream's

| File | Expected conflict | Resolution |
|---|---|---|
| `.cargo/config.toml` | Upstream owns this file (its `[env]` table); we only append an `[alias]` table at its end. A conflict comes if upstream edits the end of the file or adds its own `[alias]`. | Keep upstream's lines and our `xtask` alias; merge two `[alias]` tables into one. |
| `AGENTS.md`, `CONTRIBUTING.md` | Only if upstream adds files with these names. Upstream ships a `CONTRIBUTING.md` since `v1.1.8-amd`. | Keep ours. Move upstream's text to a section or to `docs/fork/upstream-<name>.md` (`docs/fork/upstream-CONTRIBUTING.md`; take upstream's new text there at each sync that changes it). |
| `Cargo.lock` | Only once our own crates (`crates/porto-*`) join the workspace. | Take upstream's file, then `cargo check --workspace` (without `--locked`) to re-add our packages, and commit the result. |
| `crates/larp-gpu/src/lib.rs` | One line, the `pub mod v21b;` module declaration (V21b, `LARP_V21B_COMPARE`). | Keep upstream's list; re-apply the `// porto: V21b` module line. |
| `crates/larp-gpu/src/hostmem.rs`, `crates/larp-gpu/src/lib.rs` | V20's `second()` gate (`DEBUG || v20::on()`), the `debug!`→`format!` + INFO emit in `line()`, and the `pub mod v20;` declaration. | Keep upstream; re-apply the `// porto: V20` lines and the module line. |
| Any upstream file with a hook into our code | The lines around the hook. | Keep upstream's code; re-apply the hook call. |
| `apps/larp/src/run.rs`, `crates/larp-hle/src/modules/mod.rs`, `crates/larp-hle/src/modules/xmem.rs` (`LARP_LOW_ROOM_MB`) | The lines around the `// porto: low room` lines: the `hold()` call after `wait_for_previous()`, the module declaration, and in `XMemVirtualAlloc` the `VirtualAlloc2` call made a `place` closure with `recover` after it. Since `v1.1.8-amd`, upstream's own retry after `release_low4g_cushion()` (#385's cushion) calls `place()` too, and `recover` comes after that retry. | Keep upstream's code; re-apply each `// porto: low room` line (`git grep "porto: low room"`). |
| `crates/larp-gpu/Cargo.toml` | The `porto-fgpace` (V22) and `porto-e21probe` (E21) path dependencies, each under a `# porto:` comment. | Keep upstream's file; re-add the dependency lines. |
| `crates/larp-pipeline/Cargo.toml` | One `porto-e21probe` path dependency, under a `# porto:` comment (E21). | Keep upstream's file; re-add the dependency line. |
| `crates/larp-pipeline/src/cache.rs` | E21's two `// porto:` lines in `Cache::get_or_convert`: after `let found = path.is_file();` and after `published?;`. | Keep upstream's code; re-apply the two calls (`porto_e21probe::cache_lookup`, `cache_written`). |
| `crates/larp-gpu/src/pipeline/make.rs` | E21's `// porto:` lines: the make's scope at the top of `Pending::make` (after its first `return`), one in `wait_for` after `let waited`, one in `make_here` before `p.make()`, one where the menu's `HOLD` is set false, one in `ready()`'s `LARP_OPT_ASYNC_WORLD_PSOS` branch. | Keep upstream's code; re-apply the lines (they call `porto_e21probe`). If upstream moves these functions (the v1.1.7 sync touches this file), put each call at the same event. |
| `crates/larp-gpu/src/pipeline/blobs.rs` | E21's `// porto:` lines: after `COUNTS.read.add` in `read`, after `COUNTS.with_blob[..].add` and `COUNTS.without[..].add` in `pipeline`, and in `keep` (upstream's #376, v1.1.7, replaced `queue`) right after `let Some(dir) = &store.entries else { return };`, so it counts the blobs handed to the writer, as `queue`'s first line did. | As above. |
| `crates/larp-gpu/src/pipeline.rs` | E21's `// porto:` line in `timed()` after `TRANSLATION_NS`. | As above. |
| `crates/larp-gpu/src/dlssfg.rs` | V22's `// porto:` lines: one in `present()` after the interval's update, one block before the first generated frame is shown, one in `Presenting::show()` after the present, two in `pacer()`'s timed wait. | Keep upstream's code; re-apply the `// porto:` lines (they call `porto_fgpace`). |

`xtask/`, `docs/fork/` and `.githooks/` are ours alone and never conflict.

`Cargo.lock` changes in most releases (from `v1.1.5-amd` to `v1.1.6-amd`, one line); while we add no crate of our own, it merges cleanly.

## Sync log

| Date | From → to | Kind | Conflicts | Gates |
|---|---|---|---|---|
| 2026-12-06 | `v1.1.5-amd` (`1992ff7`) → `v1.1.6-amd` (`b7ab1fd`) | Rehearsal on a throwaway local branch: `v1.1.5-amd` plus the fork's own files, then step 1 (the four ancestry checks, with the `v1.1.5` tags standing in for the mirrors) and step 3 (`git merge --no-ff v1.1.6-amd`). Step 2 was not pushed. | None, as the table above expected: none of our files is touched by the release except `Cargo.lock`, which merged cleanly. | `cargo check --locked --workspace` and the policy (tree, and every commit of the release) on the merge result; see moesuito-dev/larp#2. |
| 2026-12-06 | `main` + `upstream-pr/424-perf-wave-2` → upstream `amd-test` `c8bffe4` (untagged, the v1.1.7 batch) | Preview only, not a release: checks that the early-brought #424 and our files merge with what comes next. | None. | Not run. |
| 2026-12-06 | `main` (`9440290`, on `v1.1.6-amd` + #424 + our PRs) → `v1.1.7-amd` (`84bf995`; `v1.1.7` is `84241f6`) | First real sync. Step 1: the four ancestry checks pass. Step 2: `upstream-amd` `b7ab1fd..84bf995` and `upstream-nvidia` `c048b3a..84241f6` (fast-forward pushes), tags `v1.1.7-amd` and `v1.1.7` pushed. Step 3: `git merge --no-ff v1.1.7-amd` on `sync/v1.1.7-amd`. Step 4: `subrender_table.rs` is untouched by the release; V5's view, sampler, heap-delta and null-descriptor globals (`+0x75e7390..+0x75e75a0`) are outside every `TABLES` row (the nearest, `slot_staging_srvs`, starts at `+0x75e75a0`). The release does not contain upstream #424, so `upstream-pr/424-perf-wave-2` stays. | None. `dlssfg.rs` (V22) and `xmem.rs` are untouched by the release; `crates/larp-gpu/Cargo.toml` gained one `windows` feature line beside our `porto-fgpace` line; `Cargo.lock` unchanged. | `cargo xtask gates --base fork/main`, all 8 pass, in a machine-turn; see the sync PR. |
| 2026-12-06 | `sync/v1.1.7-amd` (`ac12c51`, larp#16: `main` + `v1.1.7-amd`) → `v1.1.8-amd` (`0e95de6`; `v1.1.8` is `33974a0`) | Second real sync, stacked on larp#16. Step 1: the four ancestry checks pass. Step 2 not done here: the mirrors and tags move when this lands. Step 3: `git merge --no-ff v1.1.8-amd` on `sync/v1.1.8-amd`. Step 4: `subrender_table.rs` is untouched by the release, so V5's globals stay outside every `TABLES` row as at v1.1.7. The release does not contain upstream #424 (`592fe49`), so `upstream-pr/424-perf-wave-2` stays. | Six files. `descriptor.rs` (`Views::entry`): upstream's ownerless cap (`entry_kept`, `free_ownerless`, `entry_made`) kept whole, on #424's `&View` signature (no clone on a hit), so `words_for`'s caller is unchanged. `descriptor/host.rs` (null kinds): both, `NULL_KIND_BUF_UAV_RAW` (#761) beside our `FLAG_EVENT_SHOWN`; every kind is still read through `null_kind_of`, which masks the flag. `descriptor/host.rs` (stride table): upstream's `stride \| view_kind` word (the face fix) with #424's `fast` local; only the translated shaders read the table, and they mask `VIEW_STRIDE_BITS`. `draw.rs` (list reset): #424's reset fields kept, upstream's `input_copies.reuse()` in place of `clear()`. `byteviews.rs` (no conflict, needed to build): our `srv()` returns whether the view was made; upstream's new null view past 4 GiB returns `false`, so callers fall back as for a refused view. `draw.rs` (no conflict, needed to build and to keep #795 whole): `built_get` reads the persistent lists by key, as they are a map since #795, and `Built::reuse` also forgets #424's fast-stand image (`layout_valid`, `layout_words`, `next_words`) so a reused list never claims a layout it no longer holds. `xmem.rs`: upstream's retry after `release_low4g_cushion()` (#385) calls larp#3's `place` closure (the same `VirtualAlloc2` arguments), and `recover` runs after that retry. `docs/environment-variables.md`: both sides' rows. `CONTRIBUTING.md`: ours; upstream's new file is kept as `docs/fork/upstream-CONTRIBUTING.md`. Upstream `.github/CODEOWNERS` and workflows dropped: private fork, no hosted CI per ADR 0028; pending the maintainer's confirmation (the asset policy also refuses `CODEOWNERS`, a file with no extension). Upstream's issue and PR templates are kept. | See the sync PR. |

The next sync adds its row here.

## Bringing an upstream PR in early

When an upstream PR that is not merged yet is worth having now. This is how larp#1 brought [upstream #424](https://github.com/gamingwithhomie/larp/pull/424).

```sh
git fetch upstream pull/<n>/head
git rev-parse FETCH_HEAD                                    # the PR's head: write it in the PR body
git switch -c upstream-pr/<n>-<slug> origin/main
git merge --no-ff FETCH_HEAD -m "Merge upstream larp PR #<n> (<title>) into the AMD base"
# resolve the conflicts (keep AMD values where amd-test differs), then:
cargo xtask gates
git push -u origin upstream-pr/<n>-<slug>
```

- **A merge, not a cherry-pick or squash:** the PR's commits keep their author and their ids. When upstream merges the same commits, the next sync recognises them and does not conflict.
- **If upstream squashes or changes the PR before merging it,** the next sync may conflict in the PR's files. Take upstream's version, unless our resolution was deliberate and the PR body says so (larp#1: the AMD stride line in `descriptor/host.rs`).
- **The PR body:**
  - a link to the upstream PR, its author, and the head commit merged;
  - each conflict and its resolution;
  - its switches and defaults;
  - what was and was not measured. Measurements follow [`AGENTS.md`](../../AGENTS.md): Series X, no frame generation.
- The branch stays until the sync that contains the PR (step 4 above).
