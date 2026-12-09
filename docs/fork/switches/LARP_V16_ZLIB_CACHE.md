# `LARP_V16_ZLIB_CACHE`

- **Default:** on (`1`; `0` turns it off)
- **Task:** V16 (moesuito-dev/porto#609)
- **Owner:** @Xurimga
- **PR:** #30 (Part 2), (this PR: default on)
- **Expires:** 2026-12-20 (M26 merged 2026-12-06, +14 days)
- **Menu:** yes (next start)

Part 2 decoded-`zlib` store (~9.4–11 GB on disk across street + balcony, bounded by `LARP_DSTORAGE_CACHE_GB`, 32 GB default since 2026-12-08, was 256; the same default as larp's own store): caches `zlib`-only DirectStorage file request outputs across runs in `<cache>/dstorage/v16-zlib/` (`data.bin` + `index.bin`), isolated from `larp`'s `BCPack` store. Turned on by default after Machine A (`street` & `balcony`) and Machine D A/Bs; set `LARP_V16_ZLIB_CACHE=0` or use F10 -> Porto to disable. Code in `crates/porto-v16/src/zlib_cache.rs`.
