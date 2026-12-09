# Syncing the fork with upstream larp

How `moesuito-dev/larp` follows [gamingwithhomie/larp](https://github.com/gamingwithhomie/larp) (GPL-3.0). Why the fork exists and what lives in it: [`AGENTS.md`](../../AGENTS.md); the decision: Porto's ADR 0051.

## The branches

| Branch | What it is | Who writes to it |
|---|---|---|
| `main` | Upstream's AMD release plus our work. Every change arrives by PR. | PR merges only (the maintainer) |
| `upstream-amd` | Mirror of the last upstream AMD release the sync has taken (tag `vX.Y.Z-amd`, on upstream's `amd-test`). | The sync, fast-forward only |
| `upstream-nvidia` | Mirror of the last upstream release the sync has taken (tag `vX.Y.Z`, on upstream's `main`). | The sync, fast-forward only |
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

We sync at release tags only, not at every push to `amd-test`: a tag is what upstream ships and tests. Upstream merges a release batch into `amd-test` before it tags it, so between releases `amd-test` normally leads the newest `-amd` tag and a sync taken then would land commits upstream has not released yet: wait for the tag. Below, `X.Y.Z` is the new release.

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

**Read the folder [`porto-lines/`](porto-lines/) at every sync.** It has one file per task or PR (`porto-lines/<ID>.md`, for example `V22.md`, or `fix-<topic>.md` for a fix outside the task list): each lists the upstream files that task touches with `// porto:` lines, what those lines are for, the conflict to expect and how to resolve it. There is no shared table, so two open PRs never conflict on it.

- The PR that first touches an upstream file adds its task's file, or a row to it; the PR that removes the lines removes the row, and the file when it is empty.
- `git grep -n "porto:"` lists every marked line; each one should belong to a file in `porto-lines/`. A mismatch is fixed in the sync PR.
- **The general rule, for any upstream file with a hook into our code:** keep upstream's code, then re-apply the `// porto:` lines.
- **`Cargo.lock`:** our crates (`crates/porto-*`) are in the workspace, so a conflict there is expected in most releases. Take upstream's file, then `cargo check --workspace` (without `--locked`) to re-add our packages, and commit the result.

The file:

```md
# <ID>: <what>

- **Task:** <ID> (moesuito-dev/porto#<n>)
- **PR:** #<n>
- **Switch:** `LARP_<ID>_<NAME>`

| Upstream file | Our lines | Expected conflict | Resolution |
|---|---|---|---|
| `crates/...` | What each `// porto:` line does and where it sits. | The lines around it. | Keep upstream's code; re-apply the `// porto:` lines. |
```

`xtask/`, `docs/fork/` and `.githooks/` are ours alone and never conflict.

## Sync log

| Date | From → to | Kind | Conflicts | Gates |
|---|---|---|---|---|
| 2026-12-06 | `v1.1.5-amd` (`1992ff7`) → `v1.1.6-amd` (`b7ab1fd`) | Rehearsal on a throwaway local branch: `v1.1.5-amd` plus the fork's own files, then step 1 (the four ancestry checks, with the `v1.1.5` tags standing in for the mirrors) and step 3 (`git merge --no-ff v1.1.6-amd`). Step 2 was not pushed. | None, as the table above expected: none of our files is touched by the release except `Cargo.lock`, which merged cleanly. | `cargo check --locked --workspace` and the policy (tree, and every commit of the release) on the merge result; see moesuito-dev/larp#2. |
| 2026-12-06 | `main` + `upstream-pr/424-perf-wave-2` → upstream `amd-test` `c8bffe4` (untagged, the v1.1.7 batch) | Preview only, not a release: checks that the early-brought #424 and our files merge with what comes next. | None. | Not run. |
| 2026-12-06 | `main` (`9440290`, on `v1.1.6-amd` + #424 + our PRs) → `v1.1.7-amd` (`84bf995`; `v1.1.7` is `84241f6`) | First real sync. Step 1: the four ancestry checks pass. Step 2: `upstream-amd` `b7ab1fd..84bf995` and `upstream-nvidia` `c048b3a..84241f6` (fast-forward pushes), tags `v1.1.7-amd` and `v1.1.7` pushed. Step 3: `git merge --no-ff v1.1.7-amd` on `sync/v1.1.7-amd`. Step 4: `subrender_table.rs` is untouched by the release; V5's view, sampler, heap-delta and null-descriptor globals (`+0x75e7390..+0x75e75a0`) are outside every `TABLES` row (the nearest, `slot_staging_srvs`, starts at `+0x75e75a0`). The release does not contain upstream #424, so `upstream-pr/424-perf-wave-2` stays. | None. `dlssfg.rs` (V22) and `xmem.rs` are untouched by the release; `crates/larp-gpu/Cargo.toml` gained one `windows` feature line beside our `porto-fgpace` line; `Cargo.lock` unchanged. | `cargo xtask gates --base fork/main`, all 8 pass, in a machine-turn; see the sync PR. |
| 2026-12-06 | `sync/v1.1.7-amd` (`ac12c51`, larp#16: `main` + `v1.1.7-amd`) → `v1.1.8-amd` (`0e95de6`; `v1.1.8` is `33974a0`) | Second real sync, stacked on larp#16. Step 1: the four ancestry checks pass. Step 2 not done here: the mirrors and tags move when this lands. Step 3: `git merge --no-ff v1.1.8-amd` on `sync/v1.1.8-amd`. Step 4: `subrender_table.rs` is untouched by the release, so V5's globals stay outside every `TABLES` row as at v1.1.7. The release does not contain upstream #424 (`592fe49`), so `upstream-pr/424-perf-wave-2` stays. | Six files. `descriptor.rs` (`Views::entry`): upstream's ownerless cap (`entry_kept`, `free_ownerless`, `entry_made`) kept whole, on #424's `&View` signature (no clone on a hit), so `words_for`'s caller is unchanged. `descriptor/host.rs` (null kinds): both, `NULL_KIND_BUF_UAV_RAW` (#761) beside our `FLAG_EVENT_SHOWN`; every kind is still read through `null_kind_of`, which masks the flag. `descriptor/host.rs` (stride table): upstream's `stride \| view_kind` word (the face fix) with #424's `fast` local; only the translated shaders read the table, and they mask `VIEW_STRIDE_BITS`. `draw.rs` (list reset): #424's reset fields kept, upstream's `input_copies.reuse()` in place of `clear()`. `byteviews.rs` (no conflict, needed to build): our `srv()` returns whether the view was made; upstream's new null view past 4 GiB returns `false`, so callers fall back as for a refused view. `draw.rs` (no conflict, needed to build and to keep #795 whole): `built_get` reads the persistent lists by key, as they are a map since #795, and `Built::reuse` also forgets #424's fast-stand image (`layout_valid`, `layout_words`, `next_words`) so a reused list never claims a layout it no longer holds. `xmem.rs`: upstream's retry after `release_low4g_cushion()` (#385) calls larp#3's `place` closure (the same `VirtualAlloc2` arguments), and `recover` runs after that retry. `docs/environment-variables.md`: both sides' rows. `CONTRIBUTING.md`: ours; upstream's new file is kept as `docs/fork/upstream-CONTRIBUTING.md`. Upstream `.github/CODEOWNERS` and workflows dropped: private fork, no hosted CI per ADR 0028; pending the maintainer's confirmation (the asset policy also refuses `CODEOWNERS`, a file with no extension). Upstream's issue and PR templates are kept. | See the sync PR. |
| 2026-12-08 | `main` (`ac63e94`, on `v1.2.0` amd-test `e23da0a` + #424 + our PRs) → `v1.2.4-amd` (`15c6efc`; `v1.2.4` is `00af3db`) | **Trial merge for a measured decision, draft PR, not for landing as is.** Upstream moved to `larpcity/larp`; the old URL redirects. Step 1: the mirrors still fast-forward (`upstream-amd` `ce34809` and `upstream-nvidia` `0890fd3` are ancestors of the new tags), but **`v1.2.4-amd` is not on `amd-test`**: upstream now cuts AMD releases on `release/amd-v1.2.4` (`amd-test` stopped at the v1.2.1 batch, `0b5e87d`). Step 1's `amd-test` check needs the maintainer's call before a real sync. Step 2 not done. Step 3: `git merge --no-ff v1.2.4-amd` on `sync/v1.2.4-amd`. Step 4: `subrender_table.rs` untouched by the release. Upstream #424 was parked upstream (closed, not merged, 2026-12-07), so its fork copy stays and conflicts with upstream's own versions of the same paths. | 20 files, 41 content hunks, plus 4 modify/delete and 1 add/add: see the sync PR for each. #424 against upstream (`heapfeed.rs`, `queue.rs`, `fence.rs`, `host.rs`, `draw.rs`, `descriptor/host.rs`): upstream's code kept and #424's behaviour carried onto it (VecDeque `held`, the fence's wait latches beside upstream's condvar, `signal_copies` drains `larp-copy` first, the root rebind drops cached roots, `HEAP_PICKS` stays keyed by heap id and upstream's #1836 `forget_heap` points at it); #424's tracy sub-zones in `copy_send` dropped. Ours: E21 (`blobs.rs`, `make.rs`, `cache.rs`), E22 (`make.rs`, re-applied on upstream's new priority functions), E23 (`dstorage.rs`, re-applied on #1549's scheduler), V22/V27/V28 (`dlssfg.rs`, beside upstream's new pacing meter), V26/V29/E22 (`modules/mod.rs`), the Polish Porto strings, larp#56 (`blobs/tests.rs`). larp#51 dropped: upstream's meter test now runs on a simulated clock. `Cargo.lock`: both `mimalloc` and `porto-guardprobe`, checked with `cargo metadata --locked`. Upstream's new `AGENTS.md` kept as `docs/fork/upstream-AGENTS.md`; its CI workflows (and the new `radicle-mirror.yml`, `anti-malware-comments.yml`, `pr-group-related.yml`) dropped as before. | Not run: machine A was measuring (no cargo build). |
| 2026-12-08 | `sync/v1.2.4-amd` (`296eafb`, larp#97) → `v1.3.0-amd-rc.1` (`90cbf68`, upstream `release/amd-v1.3.0`; the NVIDIA `v1.3.0-rc.1` is `a6a5cf9`) | **Trial merge of an upstream pre-release for a measured decision, draft PR stacked on larp#97, not for landing as is.** Upstream calls it a test build, not played on an AMD card by upstream. Step 1: `v1.2.4-amd` is an ancestor of `90cbf68`; the tag is on `release/amd-v1.3.0`, not `amd-test` (as at v1.2.4); `v1.3.0-rc.1` is not on upstream `main` either (`release/v1.3.0-integration`). Step 2 not done. Step 3: `git merge --no-ff 90cbf68` on `sync/v1.3.0-amd-rc.1`. Step 4: `subrender_table.rs` untouched by the release. | 7 files, 12 content hunks, plus 2 modify/delete. Workflows `pr-guardrails.yml` and `radicle-mirror.yml` dropped as before. `AGENTS.md`: ours, upstream's refreshed in `docs/fork/upstream-AGENTS.md`. `perf_flags.rs`: both (#424's flags, upstream's `opt_skip_untouched_lists`, #1230). `pipeline/blobs/tests.rs`: larp#56's wait kept, plus the `bytes` line upstream moved (upstream's #2532 is the same fix). `resource.rs`: upstream's DESC1 read in `create_committed3`, E26/E27 lines re-applied on it. `dlssfg.rs`: upstream's `frames_generated()` (#2445) before V22/V27's block. `queue.rs` (4): #424's latch on upstream's `FenceRef` (#3033). `host.rs`: upstream's `retire_release` (#1448); #424's `retire_release_at` beside it, now counting into upstream's `RETIRED_QUEUED`; V16's report line beside upstream's `fill_line()` (#3901). Registry: V21c's line numbers refreshed; `slfg.rs` (V22) and `settings/share.rs` (V29), marked since before this sync, now registered. No `Cargo.toml`/`Cargo.lock` change upstream. | Not run: machine A was measuring (no cargo build). |
| 2026-12-08 | `sync/v1.3.0-amd-rc.1` (`a992a45`, larp#105: larp#97 + `v1.3.0-amd-rc.1`) → official `v1.3.0` AMD: `release/amd-v1.3.0` @ `5abf5e3` (the NVIDIA tag `v1.3.0` is `f2d29fe`); then `fork/main` (`e3f1897`) | **First sync to an official release since upstream moved to `larpcity/larp`, for landing.** The AMD build has no tag of its own: `5abf5e3` is the **official release commit, named in the v1.3.0 release notes** ("Built from … `release/amd-v1.3.0` @ `5abf5e3…` (AMD)"); this row records it in place of a `vX.Y.Z-amd` tag. Step 1: `upstream-amd` (`ce34809`) is an ancestor of `5abf5e3` and `upstream-nvidia` (`0890fd3`) of `f2d29fe`, so the mirrors still fast-forward; as at v1.2.4, `5abf5e3` is not on `amd-test` and `v1.3.0` is not on upstream `main` (it is `release/v1.3.0`): the maintainer's call on step 1's branch checks still stands. `5abf5e3` is 18 commits on `v1.3.0-amd-rc.1` (`90cbf68`) and contains `v1.3.0-amd-rc.2` (`551cf8e`). Step 2 not done: the mirrors and tags move when this lands (there is no `-amd` tag to push; the mirror moves to the commit). Step 3: `sync/v1.3.0-amd` from `sync/v1.3.0-amd-rc.1`, `git merge --no-ff 5abf5e3`, then `git merge --no-ff fork/main` (larp#75, #83, #84, #93, #96, #99, #101, #106 had merged since the sync branches were cut). Step 4: `subrender_table.rs` untouched by the release. Upstream #424 is still not upstream's, so its fork copy stays. | Release: 1 file, 1 hunk. `draw.rs` `State::stand`: upstream's #3844 fix (#4031: `names_the_same`, `sized_for`, the once-said log) replaces the shape check in the rebuild branch; #424's in-place branch kept, with the same invariant (a record per entry, words and places sized for the count) added to `in_place`'s precondition so a list that breaks it is built whole there too. `fork/main`: 2 files. `settings/file.rs`: both new tests kept (upstream's old-key test, larp#100/#106's `[porto]` test). `porto-lines/V29.md`: every row of both sides; the `settings.rs` row takes larp#100's wording plus the sync's test note. The test-only fixes of `a992a45` still hold (every `settings::State` literal sets `porto`; `write_record(handle, &view).is_some()`). No `Cargo.toml`/`Cargo.lock` change upstream. | Not run: machine A was measuring (no cargo build). |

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
