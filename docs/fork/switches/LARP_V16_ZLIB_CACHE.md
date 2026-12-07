# `LARP_V16_ZLIB_CACHE`

- **Default:** off (`0`)
- **Task:** V16 (moesuito-dev/porto#609)
- **Owner:** @Xurimga
- **PR:** #30
- **Expires:** M26 + 14 days
- **Menu:** yes (next start)

Part 2 decoded-`zlib` store (~6.45 GB on disk after a street pass, bounded only by `LARP_DSTORAGE_CACHE_GB`, 256 GB default): caches `zlib`-only DirectStorage file request outputs across runs in `<cache>/dstorage/v16-zlib/` (`data.bin` + `index.bin`), isolated from `larp`'s `BCPack` store so the switch-off arm remains untouched during interleaved A/B runs. Reports disk footprint (`data + index` MB) and one-time population cost (`stored`, bytes, writer time, drops, startup index load ms). Code in `crates/porto-v16/src/zlib_cache.rs`.
