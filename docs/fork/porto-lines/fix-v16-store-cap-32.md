# fix-v16-store-cap-32: default size cap of the DirectStorage store, 256 GB to 32 GB

- **Task:** V16 (moesuito-dev/porto#609); the maintainer's decision, 2026-12-08
- **PR:** this PR
- **Switches:** none new; `LARP_DSTORAGE_CACHE_GB` still overrides the default

| Upstream file | Our lines | Expected conflict | Resolution |
|---|---|---|---|
| `crates/larp-hle/src/modules/dstorage/store.rs` | The value of `DEFAULT_CAP_GB` (32, with a `// porto:` comment on the same line), and the module doc's "(32 by default ...)". | The two lines, if upstream changes the constant or the doc. | Keep upstream's code; re-apply 32 on that line. |
