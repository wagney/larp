# `LARP_V21D_PROBE`

- **Default:** unset (off; only `1` turns it on)
- **Task:** V21d (moesuito-dev/porto#621)
- **Owner:** @LightzzN0C0DE
- **PR:** #22
- **Expires:** 2026-12-20 (M26 merged 2026-12-06, +14 days)
- **Menu:** no

Counters only, for the probe's stop rule at V6's draw call site (`+0x1109bff`, the full-screen draw of 3 vertices):
- the site's bytes, checked against V6's window hash;
- its calls per frame, counted from the site's first call and judged on the last 30 s window;
- the calls by recording thread and by context;
- the pipeline's shape, and whether its shader is replaced (not read yet, counted false);
- the reader's failures by kind;
- the verdict.

Changes nothing larp draws. With the switch on, and only when the bytes match, the one `call` at the site is redirected through `larp_loader::callhook` to a routine that reads the context and counts. The context is read through `ReadProcessMemory`, so a bad page fails the read. The title's call then runs as before. A log line is written every 30 s. The code is in `crates/larp-gpu/src/v21d.rs` and `crates/larp-hle/src/v21d.rs`.

A probe run is not a performance run, so the switch has no A/B. Its counts are on porto#621.
