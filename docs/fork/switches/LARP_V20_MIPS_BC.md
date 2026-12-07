# `LARP_V20_MIPS_BC`

- **Default:** unset (off)
- **Task:** V20 (moesuito-dev/porto#613)
- **Owner:** @julianu37
- **PR:** #28
- **Expires:** 2026-12-20 (M26 merged 2026-12-06, +14 days)
- **Menu:** no

Mip cap, block-compressed first: when the kept textures must give up room (the trim on a card over budget, `crates/larp-gpu/src/mips.rs`), drop a **block-compressed** one (BC1–BC7) before the least recently kept one. Off, the trim takes the least recently kept texture, block-compressed or not — exactly as before.

Why block-compressed first: the 8 GB study (V20's options note, `docs/plan/V20-options.md`, row 10) found that cutting the two largest mips of *all* formats gave light bursts on camera cuts, while cutting block-compressed ones did not; and a block-compressed texture is the cheapest to bring back (a decoded one is a full-size image of the same data), so the room it frees costs the least work to replace.

**It only acts when the trim fires.** The trim runs when the card's use is over `cardmem::Figures::target()`, which is the budget less a margin — and `LARP_V20_MARGIN_MB` (larp#29) moves that margin. With a very small margin the target is near the budget, the trim almost never fires, and **this switch then does nothing**; with a large margin it fires more and this switch matters more. So the two are not independent levers of the same measurement: pick the margin first, then whether to run this one, and say both in any A/B that uses them together.

What it does **not** do: it does not cap mips by level, and it touches no texture in use (a texture with a user is not in the kept list to begin with). It is a re-ordering of the eviction, so it changes no image a frame shows; the contact sheet and the per-pool numbers for it are V20's A/B, not this switch's own.

**The rationale is a hypothesis, not this switch's claim.** Row 10 is about cutting the *mips* of a texture; this switch evicts *whole kept textures* in a different order, which is not the same lever. And a block-compressed texture is 4–8× smaller than a plain one of the same side, so each drop frees less room and the trim needs **more drops** to reach what it owes. So the expected gain, if any, is fewer light bursts when the textures come back, at the cost of more evictions per frame. V20's A/B should therefore count **drops per frame** as well as bytes, not only compare bytes freed.

**Cost.** With the switch on, each drop scans `kept` from its oldest entry with one `by_name` lookup each, and a trim can drop several textures in one frame — O(kept) per drop, O(kept × drops) per frame. Fine at today's counts; the figure for how many textures are kept at 8 GB is not written down yet, so treat this as an open question for the A/B rather than a settled cost. Code in `crates/larp-gpu/src/v20mips.rs` (the choice) and one `// porto:` place in `mips.rs`'s trim (`Store::drop_name`).
