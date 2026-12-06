# Contributing to `moesuito-dev/larp`

What this fork is and where our code goes: [`AGENTS.md`](AGENTS.md). Following upstream: [`docs/fork/SYNC.md`](docs/fork/SYNC.md).

## How to deliver

Decided by the maintainer on 2026-12-06: the same route as `moesuito-dev/porto` (its `CONTRIBUTING.md`, section 0).

1. **Claim the task first,** on its Porto issue, and wait to be assigned.
2. **Fork `moesuito-dev/larp` into your own account.** Members of the `moesuito-dev` organization can read this repository, and the organization allows private forks: `gh repo fork moesuito-dev/larp --clone`.
3. **Branch** from `main`, named by the rules below (for example `fix/lut-budget`).
4. **Run `cargo xtask gates`** (section "The local gates") on the head you will push. In a clone made by `gh repo fork --clone`, `origin` is your own fork and `upstream` is `moesuito-dev/larp`: pass `--base upstream/main`.
5. **Open a pull request to `main`:** `gh pr create --repo moesuito-dev/larp --base main`. Name the Porto issue (`Relates to moesuito-dev/porto#<n>`), state the PR class (Porto's `CONTRIBUTING.md`, section 5), say what the change proves and what it does not, and paste the gates summary.
6. **Never merge it,** not even your own. Push review fixes as new commits to the same branch.

## Branches and pull requests

- `main` changes only by PR, and only the maintainer merges.
- One change per PR. Branch names: `feat/`, `fix/`, `chore/`, `docs/` + a short topic. Upstream syncs: `sync/vX.Y.Z-amd`. Early-brought upstream PRs: `upstream-pr/<n>-<slug>`.
- Never push to `main`, `upstream-amd` or `upstream-nvidia` by hand. Never force-push a branch someone else uses.
- **The PR body:**
  - what changes and why;
  - the switch that holds the change (`LARP_<ID>_<NAME>`, off by default; [`AGENTS.md`](AGENTS.md), rule 8), or why there is none;
  - the registry files it adds, never a row in a shared table: `docs/fork/switches/<SWITCH_NAME>.md` for a new switch ([`docs/fork/SWITCHES.md`](docs/fork/SWITCHES.md)) and `docs/fork/porto-lines/<ID>.md` for the upstream files it touches with `// porto:` lines ([`docs/fork/SYNC.md`](docs/fork/SYNC.md));
  - what was measured, and how (Series X, no frame generation);
  - the summary of `cargo xtask gates`.
- **Commits:**
  - your own GitHub identity (noreply email);
  - English messages;
  - AI agents add the model's `Co-Authored-By` line.

## The local gates

```sh
cargo xtask gates [--base origin/main] [--build-timeout-min 60] [--test-timeout-min 20] [--only <text>]
```

Run it from the repository's root. Each gate runs in order with a timeout; when one runs out of time, its whole process tree is killed and the gate fails.

| Gate | Timeout | Checks |
|---|---|---|
| `cargo fmt --manifest-path xtask/Cargo.toml -- --check` | 5 min | Our tooling is formatted. |
| `cargo fmt -p porto-… -- --check` | 5 min | Our crates are formatted. Only when `crates/porto-*` or `apps/porto-*` exist. Upstream's code is not format-checked: it is not rustfmt-clean. |
| `cargo check --locked --workspace` | build (60 min) | larp's workspace builds. |
| `cargo test --locked --workspace --no-run` | build (60 min) | larp's tests build. |
| `cargo test --locked --workspace` | test (20 min) | larp's tests pass, every crate. |
| `cargo test --locked --manifest-path xtask/Cargo.toml --target-dir target` | build (60 min) | The policy's own tests pass. |
| `cargo xtask policy` | 5 min | The asset policy, over the working tree. |
| `cargo xtask policy --commits <base>..HEAD` | 5 min | The asset policy, over every file version the branch's commits add. |

- It prints a Markdown summary: head, toolchain, one row per gate, and the last lines of each failed gate. Paste the summary in the PR.
- The same summary is written to `target/xtask-gates/summary.md`; each gate's full output goes to `target/xtask-gates/<n>-<gate>.log`.
- The exit code is 0 only when every gate passes.
- **On the maintainer's machine,** run it inside a build turn of Porto's machine queue:

  ```sh
  pwsh -NoProfile -File <native>/tools/measure/machine-turn.ps1 -Task <task> -Kind build -- cargo xtask gates
  ```

## Asset policy

Porto's asset policy (Porto's `docs/asset-policy.md`, ADR 0051) applies here, with one difference:

- **Content derived from the game is allowed in `shaders/replace/` only,** and only because this fork is private.
- **Nowhere else, here or in any other repository:** no game files, no executables or parts of them, no decompiled or disassembled code, no dumps, no captures or screenshots, no extracted strings or tables.

### What `cargo xtask policy` scans

It is an allowlist, in `xtask/src/policy.rs`.

**Which files** depend on how it is run:
- default: every tracked file, plus untracked files that are not ignored, in the working tree;
- `--staged`: every file added, copied, modified or renamed in the index (the pre-commit hook runs this);
- `--commits <a>..<b>`: every file version that any commit of the range adds or changes, merges included (each against each parent). A file that was added and later deleted is still checked: it stays in the history.

**Each file passes only if:**

0. **It can be read.** A file the policy cannot read fails; it is never skipped.

1. **Its type is allowed.**
   - Anywhere: `.rs .toml .lock .md .txt .json .ini .yml .yaml .bat .cmd .ps1 .sh .py .hlsl .hlsli .c .cpp .h`, and the names `.gitignore`, `.gitattributes`, `.larp-root`, `LICENSE`, `pre-commit`.
   - Under `shaders/replace/`: only `.hlsl .hlsli .interface .views .md`.
   - A refused type is named: executable or library, game package (`.rpf`, `.xvd`, …), archive, dump, capture or trace, image/audio/video, reverse-engineering database, compiled shader, raw data.
2. **It is not too big:** 1 MiB anywhere, 4 MiB under `shaders/replace/`.
3. **It does not start with the signature of a binary format.** The signatures checked:
   - executables and symbols: PE (`MZ`), ELF, PDB, library archive;
   - shaders: DXBC/DXIL, LLVM bitcode;
   - images and media: DDS, RIFF, PNG, JPEG;
   - dumps and databases: minidump, IDA database;
   - archives: zip, 7-zip, rar, cabinet, MSI/OLE;
   - game packages: RPF archive, XVD package.
4. **It is text:** no NUL byte.
5. **It does not hide data in text:**
   - no run of more than 512 hex/base64 characters;
   - no run of `0x…`/`\x…` literals with more than 1024 hex digits. Upstream's longest is 528: a table of per-build offsets, which the policy allows.
6. **It is not a decompiled or disassembled listing:**
   - at most 8 Hex-Rays/Ghidra type names as whole identifiers (`__fastcall`, `_QWORD`, `LODWORD`, `undefined8`, …);
   - at most 40 IDA/Ghidra automatic names (`sub_1412345A0`, `qword_…`, `FUN_…`).

   Citing a few addresses in a comment is fine. Upstream does it, and the policy allows per-build offsets. `xtask/src/policy.rs` skips this one check, because it names the tokens it looks for.

**Exceptions** are listed in `EXCEPTIONS`, each pinned to one git blob id, with its reason: only that exact content is exempt, and anything else at the same path is checked like any other file. Today there is one: `crates/larp-formats/src/bcpack-tables.bin` (blob `1e548501`), the BCPack format's constant tables, shipped by upstream since its first import and read with `include_bytes!`. Adding an exception is the maintainer's decision.

```sh
cargo xtask policy                               # working tree
cargo xtask policy --staged                      # index
cargo xtask policy --commits origin/main..HEAD   # a branch's commits
git config core.hooksPath .githooks              # once per clone: the pre-commit hook
```

**If something slips through:** a follow-up commit is not enough, because the material stays in the history. Tell the maintainer at once. The fix is a history rewrite, and only the maintainer does it.

## Credit

larp is GPL-3.0-or-later, by gamingwithhomie and its contributors, on top of VIctory.
- Keep their notices and authorship in every file here.
- When code from this fork is copied elsewhere, the copied file gets a header naming larp, its authors, the upstream path and commit.
- The destination's README credits larp and links it.
