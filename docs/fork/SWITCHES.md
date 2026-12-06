# Our switches

Every behaviour change of ours is behind one of these environment switches, off by default ([`AGENTS.md`](../../AGENTS.md), rule 8). larp's own switches are in [`docs/environment-variables.md`](../environment-variables.md); ours stay here so upstream syncs do not conflict.

**The registry is the folder [`switches/`](switches/): one file per switch, `switches/<SWITCH_NAME>.md`.** There is no shared table, so two open PRs never conflict on the registry.

**Expiry:** 14 days after the harness task M26 merges. A switch with no A/B (Series X, no frame generation) by then is removed, with its code. Until M26 merges, write "M26 + 14 days".

- The PR that adds a switch adds its file. The PR that turns it on by default updates the file; the PR that removes the switch deletes it.
- Until the PR has a number, write "(this PR)" and fix it in a later commit of the same PR, or leave it for the next PR that touches the file.

## The file

```md
# `LARP_<ID>_<NAME>`

- **Default:** unset (off)
- **Task:** <ID> (moesuito-dev/porto#<n>), or "bug fix, outside the task list (<what>)"
- **Owner:** @<github-login>
- **PR:** #<n>
- **Expires:** M26 + 14 days

What it does, where its code is, and how its A/B is taken.
```
