# The meter test's seconds: flaky under load

- **Task:** bug fix, outside the task list (moesuito-dev/larp#51)
- **PR:** the PR closing #51 (branch `larp-51-meter-test`)
- **Switch:** none (test code only)

Every line is marked `// porto: larp#51` (`git grep "porto: larp#51"`).

| Upstream file | Our lines | Expected conflict | Resolution |
|---|---|---|---|
| `crates/larp-gpu/src/host.rs` | In `meter_tests::second()`, the first line of its loop: `meter.since` set to now before each frame but the last. | If upstream changes `second()` or `Meter::frame`'s once-a-second test. | Keep upstream's code; re-apply the line first in the loop. |
