# AGENTS.md: `moesuito-dev/larp`

Porto's private fork of [larp](https://github.com/gamingwithhomie/larp), gamingwithhomie's fork of [VIctory](https://github.com/Marvisak/VIctory). It runs the Xbox Series build of the title natively on Windows. Since Porto's ADR 0051 (2026-12-05), this fork is Porto's base: Porto's own work lands here, on top of larp's official AMD releases.

How to contribute (branches, PRs, the gates, the asset policy): [`CONTRIBUTING.md`](CONTRIBUTING.md). How we follow upstream: [`docs/fork/SYNC.md`](docs/fork/SYNC.md).

## What lives here

- **`main`:** the last upstream AMD release the sync has taken (`vX.Y.Z-amd`, upstream branch `amd-test`) plus our work. It started at `v1.1.6-amd` (`b7ab1fd`).
- **`upstream-amd`, `upstream-nvidia`:** mirrors of the last upstream releases the sync has taken. Never commit to them.
- **`shaders/replace/`:** larp's replacement shaders, HLSL derived from the game's shaders. Allowed **only** in this private fork, and kept so that upstream merges stay clean. Nothing derived from the game goes anywhere else, here or in any other repository, issue, site, stream or chat.
- **License:** GPL-3.0-or-later, like larp and Porto. Keep larp's notices and authorship.

## Where our code goes

Upstream merges must stay cheap, so our changes live apart from larp's code:

| What | Where |
|---|---|
| Our crates | `crates/porto-<name>` or `apps/porto-<name>`; the folder is named as the package. The workspace's `crates/*` and `apps/*` globs pick them up, so larp's `Cargo.toml` is not edited. |
| Our tooling | `xtask/`: its own Cargo workspace (std only), so larp's `Cargo.toml` and `Cargo.lock` stay as upstream ships them. |
| Our docs | `docs/fork/` |
| Our git hooks | `.githooks/` |

- When larp's own code has to change, keep it to a few lines that call into our crate.
- Mark each such line with a `// porto:` comment, and list the upstream files your task touches in its own file, `docs/fork/porto-lines/<ID>.md` ([`docs/fork/SYNC.md`](docs/fork/SYNC.md), "Files of ours that touch upstream's"). One file per task, no shared table: open PRs do not conflict on it.
- Never reformat, reorder or rename larp's code: every changed line is a future merge conflict. Upstream is not rustfmt-clean, and the gates format-check only our own code.

## Rules

1. **Nothing from the game in a commit,** outside `shaders/replace/`:
   - no executables, libraries, archives, packages (`.rpf`, `.xvd`), dumps, captures or traces;
   - no decompiled or disassembled listings, extracted strings or tables;
   - no screenshots.

   The policy gate (`cargo xtask policy`) enforces it. Install the hook once per clone: `git config core.hooksPath .githooks`. If something slips through, tell the maintainer at once: the fix is a history rewrite, and only the maintainer does it.
2. **`main` changes only by PR, merged by the maintainer.**
   - Never push to `main`; never force-push a shared branch.
   - Upstream syncs and early-brought upstream PRs are merged with a merge commit, never squashed or rebased ([`docs/fork/SYNC.md`](docs/fork/SYNC.md)).
3. **Run the local gates before asking for review:** `cargo xtask gates`. Paste its summary in the PR. There is no hosted CI: the repository is private.
4. **Everything measured is Series X, without frame generation.** Porto's target is a real 30 fps (ADR 0004). A number taken otherwise (frame generation on, Series S) says so in its first line, and is never reported as a result.
5. **Credit larp's authors when code leaves this repository.**
   - When code from here is copied elsewhere (Porto, a tool, a note), the copied file keeps a header naming larp and the original authors, with the upstream path and commit.
   - The destination's README credits larp (GPL-3.0) and links it.
6. **Commits:**
   - Use your own GitHub identity, preferably the noreply email. The maintainer's: `João Alano <57041838+moesuito@users.noreply.github.com>`.
   - Messages in English: the first line says what changes, the body says why and what was measured.
   - AI agents add the model's `Co-Authored-By` line.
7. **English everywhere** in the repository: code, docs, commits, PRs.
8. **Every behaviour change goes behind an environment switch, off by default.**
   - Name it `LARP_<ID>_<NAME>`, where `<ID>` is the Porto task ID (for example `LARP_M25_TIMINGS`).
   - With the switch off, larp's original path runs unchanged; keep it intact beside the new one.
   - It stays off by default until an A/B on Series X without frame generation proves it. Turning it on by default is a separate PR (Porto's PR class C).
   - Register it with its own file, `docs/fork/switches/<SWITCH_NAME>.md` (name, default, task, owner, PR, expiry, notes; the template is in [`docs/fork/SWITCHES.md`](docs/fork/SWITCHES.md)), not in upstream's `docs/environment-variables.md`, so syncs stay clean and open PRs do not conflict on a shared table. It expires 14 days after M26 (the harness) merges and is removed if it has no A/B by then.
9. **One writer per large file, per PR.** Declare the files in the claim on the task's Porto issue (`-Files`); a file held by an open PR is not edited by another.
   - `larp-gpu`, the files over ~2,000 lines: `host.rs`, `draw.rs`, `rt.rs`, `texevents.rs`, `shadow.rs`, `descriptor/host.rs`, `resource.rs`, `list.rs`, `mips.rs`, `descriptor/stage.rs`, `passrec.rs`, `dlssfg.rs` (all under `crates/larp-gpu/src/`).
   - The shader translator: every file under `crates/larp-shader/src/`.
   - A PR that only adds `// porto:` wiring lines to an upstream file still declares the file, and says in its body that its change there is wiring lines only.
   - Translator edits merge in a window announced on the Porto issue, and machine A is re-warmed (`shaders` + `warm --used`) before any measured run after them.
10. **Hooks go through larp's.** When an entry point larp already detours needs our code, call it from larp's hook with one `// porto:` line. Never install a second patch on the same entry.

## Build, run, test

- **Build, run and the switches:** larp's own docs, from [`README.md`](README.md) to [`docs/environment-variables.md`](docs/environment-variables.md).
- **On the maintainer's machine,** builds and game runs go through Porto's machine queue (`machine-turn.ps1`), never directly. The machine is shared with measured runs.

```sh
cargo xtask gates                  # every gate, Markdown summary at the end
cargo xtask policy                 # the asset policy over the working tree
cargo xtask policy --staged        # over the index (what the hook runs)
cargo xtask policy --commits origin/main..HEAD   # over every file version of a branch
```

**What an NVIDIA machine runs, until the one build lands.** `main` is upstream's AMD line: it is not meant to run on an NVIDIA card today. An NVIDIA runner taking a task's rows builds our fork's `upstream-nvidia`, the mirror of the last upstream release the sync has taken (the two mirrors are in [`docs/fork/SYNC.md`](docs/fork/SYNC.md)) — not `main`. The row declares this NVIDIA route per Porto's ADR 0044, with the PR's commits on the test arm only. The mirror and `main` are not on the same upstream release, so a pair read across both vendors does not share a base; the row gives the pinned SHA, the mirror's and not `main`'s. Within one vendor the control is that same base without the PR, so the two arms differ only by the PR. The mirror moves when the syncs land, and this line moves with it. This goes away when the one build lands ([`docs/fork/v19-plan.md`](docs/fork/v19-plan.md)).
