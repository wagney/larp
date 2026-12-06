# The Porto engine crates

This page is for someone who has never built the project. It says what each `porto-*` crate is, how to build and test one on its own, and how to take a piece.

## What they are

[Porto](https://github.com/moesuito-dev/porto) replaces VIctory's emulation with a native backend. The game's engine talks to the PC through hooks on its own functions, without translating each draw.

The `porto-*` crates are that engine. They are built in pieces before anything calls them ([ADR 0048](https://github.com/moesuito-dev/porto/blob/main/docs/adr/0048-engine-starts-on-the-image-cost-judged-before-n6.md)), so for now no other crate of this workspace uses them. Each one is tested on its own, with bytes and values made up by its tests. Nothing from the game is in them.

The plan has four layers. Layer 0 is VIctory's code, which stays as the fallback. Layer 1 is the hooks, layer 2 the engine model, and layer 3 the native backend.

| Crate | Layer | Plan step | What it does |
|---|---|---|---|
| `porto-types` | all | N2 to N9 | The types every crate shares: game addresses and ranges, ids of resources, lists, contexts and queues, and fence values. |
| `porto-hooks` | 1 | N2 | The list of hooked functions, as data, and what a hook does when it fails. |
| `porto-model` | 2 | N2 | The game's render state, decoded from the bytes of its contexts into our own types: one module per group of dirty bits. |
| `porto-hybrid` | 2 | N3 | Who owns each command list (the native backend or the fallback, never both), and the handover between them. |
| `porto-replay` | tool | N3b, N6 | Frames to test the engine with, without the game: the frame file, and a made-up street frame. |
| `porto-resources` | 3 | N4 | Which resource owns a game address, when a resource is born and released, and when it may be freed. |
| `porto-descriptors` | 3 | N5 | Descriptors made once per record, in slots not reused while the card may read them. Also a sampler table and a binding layout that come out the same in every process. |
| `porto-recorder` | 3 | N6 | Our own commands for what the engine draws, the interface a recorder implements, and the ledger that counts what was recorded natively. |
| `porto-sync` | 3 | N7 | Barriers the PC accepts, and the order of the title's timelines over the card's queues. |
| `porto-memory` | 3 | N9 | Each texture page kept once on the card, inside a budget: the tiles and the ring that uploads them. |
| `porto-engine` | 3 | N4 to N9 | The joins: the other crates working together. It depends on all of them, and none depends on it. |

Each crate's `lib.rs` says the same in a few lines, and each of its modules is one piece with one owner. The plan steps are in [`PLAN.md`](https://github.com/moesuito-dev/porto/blob/main/PLAN.md), section 8.

## The rules every crate keeps

- **Pure Rust, std only.** A crate depends only on other `porto-*` crates, never on a Windows or D3D12 crate.
- **No `unsafe`.**
- **No graphics API names in the upper layers.** `porto-types`, `porto-hooks`, `porto-model` and `porto-hybrid` have no D3D, Direct3D or DXGI name ([ADR 0037](https://github.com/moesuito-dev/porto/blob/main/docs/adr/0037-backend-boundary-and-translator-changes.md)).
- **Unwired.** No crate outside `porto-*` depends on one until the plan step that wires it in.
- **Nothing from the game** ([`docs/asset-policy.md`](../../docs/asset-policy.md)): no bytes, strings, tables or code from the executable. Offsets are kept with our own names and the evidence level of the study they come from.
- **Every file is declared.** Each `lib.rs` declares every file of its `src/`, and a test checks it: a file that is not declared is never compiled.

`cargo test -p xtask --test porto_boundary` checks the first four rules. `cargo xtask policy` checks the fifth.

## Build and test one crate

You need [rustup](https://rustup.rs) and git. The toolchain is pinned in `rust-toolchain.toml`, and rustup installs it the first time you build. The `porto-*` crates build on Windows and Linux. The rest of the workspace is written for Windows, with the MSVC Build Tools.

`victory-native` is private, so `git clone` answers "not found" until you have read access to it. Ask the maintainer (`moesuito` on GitHub) for it, in a comment on the [porto issue](https://github.com/moesuito-dev/porto/issues) of the piece you want to take, or on the project's [Discord](https://discord.gg/moesuito).

```
git clone https://github.com/moesuito-dev/victory-native
cd victory-native
cargo test --locked -p porto-model                              # one crate's tests
cargo clippy --locked -p porto-model --all-targets -- -D warnings
rustfmt --check --edition 2024 crates/porto-model/src/*.rs      # the files you changed
cargo test --locked -p xtask --test porto_boundary              # the rules above
cargo test --locked -p porto-engine --test broken_bytes         # no reader panics on broken bytes
```

`broken_bytes` feeds cut and random bytes to every public function of these crates that reads bytes, from the test's `READERS` list. A failing case prints its reader and seed, and the test's first lines say how to rerun it alone. If your piece adds a function that reads bytes, say so in your PR, and leave `broken_bytes.rs` alone: it is not one of your piece's files. Reviewers run the check that the list is whole, which is ignored in the gates:

```
cargo test --locked -p porto-engine --test broken_bytes every_reader_is_in_the_list -- --ignored
```

A reader it finds missing gets its line through a PR of its own.

**Before a PR:** run `cargo xtask gates` and paste the summary it prints. It runs the workspace's gates plus the tests of every crate your branch changed. On the maintainer's machine, builds wait their turn in a queue, as [`AGENTS.md`](../../AGENTS.md) section 4 explains.

## Take a piece

Each piece has an issue in [moesuito-dev/porto](https://github.com/moesuito-dev/porto/issues) titled `P<nn> — <name>`. The issue gives its goal, its files, what "done" means, and when it can start.

1. **Comment on the issue** to take a piece that is free: it has the `ready` label and no assignee. Give your plan: the files, what you will build, and how you will test it.
2. **Wait to be assigned.** The maintainer's orchestrator assigns you. You hold **one open piece at a time**, and a piece is released after 7 days without a push.
3. **Write only your piece's files.** Never edit another piece's files, a `lib.rs` or a `Cargo.toml`. If you need something changed there, say so on that piece's issue. A type you need that does not exist yet stays in your file, and the PR says so.
4. **Write the tests first.** Test from the study's numbers, written out in the test: a test that reads the same constant as the code cannot catch a wrong constant.
5. **Open a draft PR early** in `victory-native`, from a branch of your own (pieces have used `n/<piece>-<name>`, for example `n/p04-input-assembly`). It is a class A PR: nothing calls the code yet, so it changes no behaviour.
6. **The PR has:**
   - the `cargo xtask gates` summary;
   - what each "done when" item is tested by;
   - a section on what the work does not prove.

   Only the maintainer merges. After the merge, the orchestrator closes the issue and you can take the next piece.

The process in full is in Porto's [`AGENTS.md`](https://github.com/moesuito-dev/porto/blob/main/AGENTS.md) and [`CONTRIBUTING.md`](https://github.com/moesuito-dev/porto/blob/main/CONTRIBUTING.md). The words the project uses are in its [`GLOSSARY.md`](https://github.com/moesuito-dev/porto/blob/main/GLOSSARY.md).
