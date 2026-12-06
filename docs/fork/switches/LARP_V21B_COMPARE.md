# `LARP_V21B_COMPARE`

- **Default:** unset (off)
- **Task:** V21b (moesuito-dev/porto#620)
- **Owner:** @julianu37
- **PR:** #13 (per-control counters: #26)
- **Expires:** M26 + 14 days

Image comparator: a pass at each site (V5's compute dispatch, V6's graphics draw) is run twice by larp's path and the two outputs compared byte for byte, with the deliberate-error controls (output, texel, constant). Counters and a `v21b compare` line (our own shape; teaching `compare_acceptance.py` to read it is a follow-up).

Does not arm until the sites' RVAs are known (`crates/larp-gpu/src/v21b.rs`, `V5_SITE`/`V6_SITE` are `None`).
