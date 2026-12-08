# Our switches

Every behaviour change of ours is behind one of these environment switches, off by default ([`AGENTS.md`](../../AGENTS.md), rule 8). larp's own switches are in [`docs/environment-variables.md`](../environment-variables.md); ours stay here so upstream syncs do not conflict.

**The registry is the folder [`switches/`](switches/): one file per switch, `switches/<SWITCH_NAME>.md`.** There is no shared table, so two open PRs never conflict on the registry.

**Expiry:** 14 days after the harness task M26 merges -- **2026-12-20**, since M26 merged 2026-12-06. A switch with no A/B (Series X, no frame generation) by then is removed, with its code. **Write the date, not the formula:** before M26 the files said "M26 + 14 days", and once it merged fourteen of them still said it, which is the same line for every switch and tells a reader nothing about how long is left. A file that needs a deadline tied to its own event writes both ("the E22 verdict, or 14 days after its A/B").

- The PR that adds a switch adds its file. The PR that turns it on by default updates the file; the PR that removes the switch deletes it.
- A switch promoted to on by default keeps a dated `Expires:`: the date its off path is reviewed for removal (for the switches promoted on 2026-12-08, 2027-01-08).
- Until the PR has a number, write "(this PR)" and fix it in a later commit of the same PR, or leave it for the next PR that touches the file.

## The `Menu:` line, and which switches are user-facing

V29 puts our user-facing switches in larp's F10 menu, on a **Porto** page. The `Menu:` line is the registry's answer to "does this switch appear there", and the page's table (`crates/porto-menu`) is checked against it.

**A switch is user-facing if it changes what the player sees or feels:** picture, pacing, latency, loading, or a crash or boot fix a player may need. It is **not** user-facing if it only counts, compares or probes, or has no code yet.

- **`yes`, with `now`** only where the crate reads the switch again while the title runs. A switch read once (`OnceLock`) is `next start` unless its own PR adds a setter larp calls when the row changes.
- **`no`** for every probe, comparator and counter, and for a switch with no code yet.
- **A switch that merges later** says its own answer in its own PR and adds its file's line; V29 does not guess for it.

## The file

```md
# `LARP_<ID>_<NAME>`

- **Default:** unset (off)
- **Task:** <ID> (moesuito-dev/porto#<n>), or "bug fix, outside the task list (<what>)"
- **Owner:** @<github-login>
- **PR:** #<n>
- **Expires:** 2026-12-20 (M26 merged 2026-12-06, +14 days), or its own event and a deadline
- **Menu:** yes | no — and for `yes`, `next start` or `now`

What it does, where its code is, and how its A/B is taken.
```
