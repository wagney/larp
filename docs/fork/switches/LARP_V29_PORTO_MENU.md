# `LARP_V29_PORTO_MENU`

- **Default:** unset (off)
- **Task:** V29 (moesuito-dev/porto#673)
- **Owner:** @julianu37
- **PR:** #46
- **Expires:** the maintainer's usability decision, or 14 days after the smoke
- **Menu:** no (it is the page itself; the page cannot list itself)

Off, larp's F10 menu is upstream's and a `[porto]` section in `settings.ini` is ignored. On, a **Porto** page appears in both looks — the classic panel's tabs and the new look's — with one row per user-facing Porto switch (`crates/porto-menu`).

A row shows the switch's choices and whether it takes effect *agora* or at the next start, keeps its value in `settings.ini`'s `[porto]` section, and shows **ambiente** and refuses an edit when the variable is set before the start. A value the menu itself wrote at start (`set_by_menu`) is the menu's to change, not "ambiente".

**Pinning it in a run.** The rows are ordinary `LARP_*` variables, so the harness's existing `-Switches` pins them per arm with no code of ours: `machine-turn.ps1 ... -Switches "LARP_V29_PORTO_MENU=1;LARP_V22_FG_PACING=1"`, and every boot logs `porto: a row's value for this run` with its value and source (`Source::Environment`, `File`, `Menu` or `Default`), which is what a reader checks a row's settings against.

**A measured run replaces `settings.ini`, so pin the rows rather than setting them in the menu.** The harness writes its pinned text over `settings.ini` before every boot, and that text has no `[porto]` section — so a row a person chose in the menu is not there for the run. It restores the file afterwards (`Enter-PinnedSettingsIni` → `Exit-PinnedSettingsIni`), but a run cut short leaves the rows only in the backup. The measurement is unaffected either way, because the environment wins over the file (`effective`): a row given through `-Switches` is the one the run uses, which is also why its source is `Environment` and not `File` in the boot line.

The rule for which switches appear is in [`SWITCHES.md`](../SWITCHES.md).
