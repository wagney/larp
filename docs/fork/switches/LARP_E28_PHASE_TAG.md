# `LARP_E28_PHASE_TAG`

- **Default:** 0 (off; `1` turns it on)
- **Task:** E28 (moesuito-dev/porto#713, ADR 0055 decision 5)
- **Owner:** @telleszin
- **PR:** #80
- **Expires:** 2026-12-15 (E28 deadline, 1 week from claim; kept permanently if promoted by ADR 0055 takeovers)
- **Menu:** no
- **Code:** `crates/larp-gpu/src/e28.rs`, `apps/larp/src/hooks.rs`

Tag-only mode of larp's render-phase hook (`apps/larp/src/hooks.rs::render_phases`), separate from `LARP_M25_SPANS`.

- **What it does:** arms larp's existing `phase_invoke` hook (never a second patch) and stores the innermost active render phase name in a thread-local (`e28::current_phase()`), restoring the outer tag on return. Performs no M25 CPU or card timing when `LARP_M25_SPANS` is off, so later seam takeovers can filter by phase cheaply and tag-only overhead can be measured on against off.
- **Switch off:** logs `E28 phase tag: off (LARP_E28_PHASE_TAG is not 1; nothing installed by it)` once at startup and installs nothing.
