# Blob tests: wait for the writer, not the disk (larp#56)

- **Task:** outside the task list (larp#56, a flaky test)
- **PR:** larp#56's PR
- **Switch:** none (test code only)

| Upstream file | Our lines | Expected conflict | Resolution |
|---|---|---|---|
| `crates/larp-gpu/src/pipeline/blobs/tests.rs` | In `await_persistence`, the loop is replaced by a wait on `store.pending` (the writer's `forget` takes the entry out once written or failed), then one check of the file. In `Scratch::new`, the directory is under `std::env::temp_dir()`. | If upstream changes `await_persistence`, `Scratch` or how the writer reports a finished entry. | Keep upstream's code; re-apply the wait on the writer's signal and the temporary directory. |
| `crates/larp-gpu/src/pipeline/blobs/hardware_test.rs` | The test directory is under `std::env::temp_dir()`. The `use std::path::Path;` line is removed because nothing else uses it (a removed line, so it has no marker). | If upstream changes where the test puts its store. | Keep upstream's code; re-apply the temporary directory, and drop the import if it is unused again. |
| `crates/larp-gpu/src/pipeline/created/tests.rs` | `TestDir::new` is under `std::env::temp_dir()`. | Same. | Same. |
