# `LARP_V23_ANTILAG2`

- **Default:** unset (off; only `1` turns it on)
- **Task:** V23 (moesuito-dev/porto#631)
- **Owner:** @LightzzN0C0DE
- **PR:** #12
- **Expires:** 2026-12-20 (M26 merged 2026-12-06, +14 days)
- **Menu:** yes (next start)

`1`: AMD Anti-Lag 2 through the AMD driver (`crates/larp-gpu/src/antilag2.rs`): the driver's delay just before the title's game tick, where Reflex sleeps, and the end-of-frame mark at the title's present. Without an AMD driver it logs one warning and does nothing. Unset or `0`: nothing is called.

- **Frame generation:** while frames are generated (larp's own generation, or Streamline's DLSS-G), the driver is told off once and neither the delay nor the end-of-frame mark is given; when generation stops, it is told on again. This is upstream's choice for its own Anti-Lag 2. Generated frames are not marked to the driver. With `LARP_V28_ANTILAG2_FG=1` too, it stays on under larp's own frame generation instead ([`LARP_V28_ANTILAG2_FG.md`](LARP_V28_ANTILAG2_FG.md)).
- **Upstream's Anti-Lag 2:** with `LARP_ANTILAG2` on too (`1` or `on`), V23 stays off and logs why, so one device never gets two Anti-Lag 2 contexts. Since V28 upstream's live option is read too, at every call (its `settings.ini` value, its variable and the F10 menu, through `larp_gpu::antilag`): while it is on V23 calls nothing and logs why; when it goes off, V23 tells the driver on again at the next game tick.
- **Late driver:** on an AMD card the interface is looked for again at later calls (up to 600) when `amdxc64.dll` is not loaded yet, instead of keeping "no Anti-Lag 2" from the first call.

A latency change, not a frame-rate one: its A/B reads the latency and the frame times both.
