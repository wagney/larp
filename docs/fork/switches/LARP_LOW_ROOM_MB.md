# `LARP_LOW_ROOM_MB`

- **Default:** unset (nothing held)
- **Task:** bug fix, outside the task list (the AMD boot stop)
- **Owner:** @LightzzN0C0DE
- **PR:** #3
- **Expires:** 2026-12-20 (M26 merged 2026-12-06, +14 days)
- **Menu:** yes (next start)

A size in MiB (1024 is what the AMD box needed): the largest run under 4 GiB up to it is reserved before the host device, and given to a 32-bit `XMemVirtualAlloc` that does not fit, then what is left is held again (`crates/larp-hle/src/modules/low_room.rs`). For hosts that stop at boot with an `int3` at `+0x19f4f58` once AMD's `DxcCache` has grown to about 2 GiB.

Unset or `0`: nothing is held and a failed 32-bit request is only logged (with the largest free run), so there is nothing to give back.

A bug fix, not a gain: no A/B applies; at the expiry it is turned on by default only if the rule for fixes is met, else kept off or removed.
