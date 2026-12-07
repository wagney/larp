# Overlay scale: a legible F9 panel, sized by `panel_scale`

- **Task:** outside the task list
- **PR:** #8
- **Switch:** none. Upstream's own `panel_scale` (F10, `LARP_PANEL_SCALE`), set away from 100 %, now also sizes the glyph corner panels, at a whole scale. At 100 % (the default) the output is `main`'s.

| Upstream file | Our lines | Expected conflict | Resolution |
|---|---|---|---|
| `crates/larp-gpu/src/lib.rs` | One line: the `mod legible;` module declaration. | The lines around it, if upstream edits its module list. | Keep upstream's list. Re-apply the `// porto: larp#8` module line. |
| `crates/larp-gpu/src/overlay.rs` | Two lines, both added; no upstream line is changed.<br>• In `corner_scale`, before its last line: `if let Some(s) = legible::whole(…, panels::scale()) { return s; }`.<br>• In the corner panel's drawing, the line after `size(panel, &look)`: `legible::fit(…).map_or(look, Look::corner)`. | If upstream changes how the corner panel picks its scale or its size. | Keep upstream's code. Re-apply each `// porto: larp#8` line at the same place. If upstream makes the glyph panels read `panel_scale` itself, compare and drop ours. |
