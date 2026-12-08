# larp-shader GPU tests on an Agility SDK runtime

- **Task:** test fix, outside the task list
- **PR:** this PR
- **Switch:** `LARP_TEST_AGILITY` (test code only)

| Upstream file | Our lines | Expected conflict | Resolution |
|---|---|---|---|
| `crates/larp-shader/src/emit/host.rs` | One marked block (`// porto: begin/end fix-test-agility`): `create_device` and `agility_version`. In `Host::new`, the two `D3D12CreateDevice` calls go through `create_device`. | If upstream changes how `Host::new` makes its device. | Keep upstream's code; route its device creation through `create_device` again. |
| `crates/larp-shader/src/emit/buffer_tests.rs` | In `device`, the two `D3D12CreateDevice` calls go through `create_device`; the now unused `D3D_FEATURE_LEVEL_12_0` import is removed (a removed line, so it has no marker). | If upstream changes the test device. | Same. |
| `crates/larp-shader/src/emit/lower/perm.rs` | The same in its test `device`. | Same. | Same. |
