# `LARP_V25_PROBE`

- **Default:** unset (off; only `1` turns it on)
- **Task:** V25 (moesuito-dev/porto#658)
- **Owner:** @LightzzN0C0DE
- **PR:** #36
- **Expires:** 2026-12-20 (M26 merged 2026-12-06, +14 days)
- **Menu:** no

V25's step 1. It counts only, and what the title is told does not change. It counts whether, how often and with what values the title asks how much memory it uses (`XMemGetWorkingSetStatistics`). At each call it records:
- the flags asked;
- the limit and "used" larp answers (min, max, last);
- which thread asks (its id and its name, if it has one).

At most once a second it also measures a lower bound on the title's own share (not yet the figure step 2 would answer). That bound is:
- the private memory committed in the title's `XMemVirtualAlloc` reservations, with overlaps merged and mapped views left out;
- plus the title's physical pages.

It leaves out the default heap's usual path (`XMemAllocDefault` without `ALLOC_32BIT` allocates from the host heap). The reservation list also keeps ranges the title has freed: such a range adds nothing unless something else commits there again.

It writes one log line at the first call. After it, a line is written by the first call that comes 30 s or more after the last line, with the calls since that line. Nothing is written at exit, so calls after the last line that no later call follows never show: a run with no line had no call, but a stretch with no line after the first may have had some. Which windows are play is read against the harness's scene time.

The code is in `crates/larp-hle/src/v25.rs`, with one `// porto:` line in `xmem.rs` and an accessor in `larp-gpu`'s `regions.rs`. A probe run is not a performance run, so the switch has no A/B.
