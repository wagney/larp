//! V16 measurement (`LARP_V16_STATS=1`, off by default) and `zlib`
//! decoded-result cache (`LARP_V16_ZLIB_CACHE`, on by default; `0` turns off).
//!
//! With either switch disabled, `enabled()` / `zlib_cache::enabled()` return
//! `false` via cached `OnceLock`s and callers skip all timing, cache I/O, extra
//! locks, and per-window logging.

pub mod zlib_cache;

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;

/// DirectStorage CPU phases timed when `LARP_V16_STATS=1`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum DstoragePhase {
    Read = 0,
    Inflate = 1,
    Unpack = 2,
    Store = 3,
}

const PHASES: usize = 4;

/// Completed DirectStorage request kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum RequestKind {
    Plain = 0,
    ZlibOnly = 1,
    BcpackOnly = 2,
    ZlibBcpack = 3,
    Failed = 4,
}

const KINDS: usize = 5;

/// Events from the DirectStorage decoded-result store.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StoreEvent {
    Hit(u64),
    Miss,
    Stored(u64),
    BypassMemory,
    BypassUnready,
    BypassUnknownFile,
}

struct AtomicCounters {
    phase_ns: [AtomicU64; PHASES],
    phase_calls: [AtomicU64; PHASES],
    req_count: [AtomicU64; KINDS],
    req_bytes: [AtomicU64; KINDS],
    store_hits: AtomicU64,
    store_hit_bytes: AtomicU64,
    store_misses: AtomicU64,
    store_stored: AtomicU64,
    store_bypass_mem: AtomicU64,
    store_bypass_unready: AtomicU64,
    store_bypass_unknown_file: AtomicU64,
    picks_total: AtomicU64,
    picks_unarrived_first: AtomicU64,
    picks_refill_pending: AtomicU64,
    mip_views_unlanded: AtomicU64,
}

impl AtomicCounters {
    const fn new() -> Self {
        Self {
            phase_ns: [const { AtomicU64::new(0) }; PHASES],
            phase_calls: [const { AtomicU64::new(0) }; PHASES],
            req_count: [const { AtomicU64::new(0) }; KINDS],
            req_bytes: [const { AtomicU64::new(0) }; KINDS],
            store_hits: AtomicU64::new(0),
            store_hit_bytes: AtomicU64::new(0),
            store_misses: AtomicU64::new(0),
            store_stored: AtomicU64::new(0),
            store_bypass_mem: AtomicU64::new(0),
            store_bypass_unready: AtomicU64::new(0),
            store_bypass_unknown_file: AtomicU64::new(0),
            picks_total: AtomicU64::new(0),
            picks_unarrived_first: AtomicU64::new(0),
            picks_refill_pending: AtomicU64::new(0),
            mip_views_unlanded: AtomicU64::new(0),
        }
    }

    fn snapshot_and_reset(&self, reset: bool) -> Snapshot {
        let take = |a: &AtomicU64| {
            if reset {
                a.swap(0, Relaxed)
            } else {
                a.load(Relaxed)
            }
        };
        Snapshot {
            phase_ns: std::array::from_fn(|i| take(&self.phase_ns[i])),
            phase_calls: std::array::from_fn(|i| take(&self.phase_calls[i])),
            req_count: std::array::from_fn(|i| take(&self.req_count[i])),
            req_bytes: std::array::from_fn(|i| take(&self.req_bytes[i])),
            store_hits: take(&self.store_hits),
            store_hit_bytes: take(&self.store_hit_bytes),
            store_misses: take(&self.store_misses),
            store_stored: take(&self.store_stored),
            store_bypass_mem: take(&self.store_bypass_mem),
            store_bypass_unready: take(&self.store_bypass_unready),
            store_bypass_unknown_file: take(&self.store_bypass_unknown_file),
            picks_total: take(&self.picks_total),
            picks_unarrived_first: take(&self.picks_unarrived_first),
            picks_refill_pending: take(&self.picks_refill_pending),
            mip_views_unlanded: take(&self.mip_views_unlanded),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Snapshot {
    phase_ns: [u64; PHASES],
    phase_calls: [u64; PHASES],
    req_count: [u64; KINDS],
    req_bytes: [u64; KINDS],
    store_hits: u64,
    store_hit_bytes: u64,
    store_misses: u64,
    store_stored: u64,
    store_bypass_mem: u64,
    store_bypass_unready: u64,
    store_bypass_unknown_file: u64,
    picks_total: u64,
    picks_unarrived_first: u64,
    picks_refill_pending: u64,
    mip_views_unlanded: u64,
}

static WIN: AtomicCounters = AtomicCounters::new();
static TOT: AtomicCounters = AtomicCounters::new();
static STORE_ENTRIES: AtomicU64 = AtomicU64::new(0);
static STORE_DATA_BYTES: AtomicU64 = AtomicU64::new(0);
static START: OnceLock<Instant> = OnceLock::new();
static WORLD_REACHED_MS: AtomicU64 = AtomicU64::new(u64::MAX);

/// Parses `LARP_V16_STATS` (truthy unless unset, empty, or `"0"`).
pub fn parse_flag(val: Option<&str>) -> bool {
    val.is_some_and(|v| !v.is_empty() && v != "0")
}

/// Parses a default-on switch (`LARP_V16_ZLIB_CACHE`): active unless explicitly
/// set to `"0"`, `"false"`, or `"off"` (trimmed, ASCII case-insensitive).
pub fn parse_default_on_flag(val: Option<&str>) -> bool {
    match val.map(str::trim) {
        None | Some("") => true,
        Some(v) => {
            !v.eq_ignore_ascii_case("0")
                && !v.eq_ignore_ascii_case("false")
                && !v.eq_ignore_ascii_case("off")
        }
    }
}

/// Whether `LARP_V16_STATS` is active. Initializes and logs the state once.
#[inline]
pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let raw = std::env::var("LARP_V16_STATS").ok();
        let on = parse_flag(raw.as_deref());
        let _ = START.get_or_init(Instant::now);
        tracing::info!(
            "v16 stats (LARP_V16_STATS): {}",
            if on { "on" } else { "off (inert)" }
        );
        on
    })
}

/// Ensures the startup state and timer anchor are initialized (safe to call at boot).
pub fn init() {
    let _ = START.get_or_init(Instant::now);
    let _ = enabled();
    zlib_cache::init();
}

/// Times `f` under `phase` when `LARP_V16_STATS` is on; otherwise runs `f` directly.
#[inline]
pub fn time<T>(phase: DstoragePhase, f: impl FnOnce() -> T) -> T {
    if !enabled() {
        return f();
    }
    let started = Instant::now();
    let result = f();
    let ns = started.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64;
    let idx = phase as usize;
    WIN.phase_ns[idx].fetch_add(ns, Relaxed);
    WIN.phase_calls[idx].fetch_add(1, Relaxed);
    TOT.phase_ns[idx].fetch_add(ns, Relaxed);
    TOT.phase_calls[idx].fetch_add(1, Relaxed);
    result
}

/// Records a completed DirectStorage request and its destination byte count.
#[inline]
pub fn record_request(kind: RequestKind, dst_bytes: u64) {
    if !enabled() {
        return;
    }
    let idx = kind as usize;
    for target in [&WIN, &TOT] {
        target.req_count[idx].fetch_add(1, Relaxed);
        target.req_bytes[idx].fetch_add(dst_bytes, Relaxed);
    }
}

/// Records a decoded-store lookup, write, or bypass reason.
#[inline]
pub fn record_store(event: StoreEvent) {
    if !enabled() {
        return;
    }
    for target in [&WIN, &TOT] {
        match event {
            StoreEvent::Hit(bytes) => {
                target.store_hits.fetch_add(1, Relaxed);
                target.store_hit_bytes.fetch_add(bytes, Relaxed);
            }
            StoreEvent::Miss => {
                target.store_misses.fetch_add(1, Relaxed);
            }
            StoreEvent::Stored(_) => {
                target.store_stored.fetch_add(1, Relaxed);
            }
            StoreEvent::BypassMemory => {
                target.store_bypass_mem.fetch_add(1, Relaxed);
            }
            StoreEvent::BypassUnready => {
                target.store_bypass_unready.fetch_add(1, Relaxed);
            }
            StoreEvent::BypassUnknownFile => {
                target.store_bypass_unknown_file.fetch_add(1, Relaxed);
            }
        }
    }
}

/// Updates the current DirectStorage store size gauges.
#[inline]
pub fn update_store_size(entries: u64, data_bytes: u64) {
    if !enabled() {
        return;
    }
    STORE_ENTRIES.store(entries, Relaxed);
    STORE_DATA_BYTES.store(data_bytes, Relaxed);
}

/// Records a draw stage bind of a tracked registry texture and whether it still
/// had a copy queued and not drained (`copy_queued`, before `first_ready` vs refill).
#[inline]
pub fn record_texture_pick(first_ready: bool, copy_queued: bool) {
    if !enabled() {
        return;
    }
    for target in [&WIN, &TOT] {
        target.picks_total.fetch_add(1, Relaxed);
        if copy_queued {
            if first_ready {
                target.picks_refill_pending.fetch_add(1, Relaxed);
            } else {
                target.picks_unarrived_first.fetch_add(1, Relaxed);
            }
        }
    }
}

/// Records a mip-handle view swapped to a level whose DirectStorage reads had not landed yet.
#[inline]
pub fn record_mip_view_unlanded() {
    if !enabled() {
        return;
    }
    WIN.mip_views_unlanded.fetch_add(1, Relaxed);
    TOT.mip_views_unlanded.fetch_add(1, Relaxed);
}

/// Marks the first rendered world frame (`>= 500` draws) and logs cumulative
/// DirectStorage/streaming totals over the boot-to-world load interval.
pub fn on_world_frame(frame: u64) {
    let stats_on = enabled();
    let cache_on = zlib_cache::enabled();
    if !stats_on && !cache_on {
        return;
    }
    let elapsed_ms = START
        .get_or_init(Instant::now)
        .elapsed()
        .as_millis()
        .min(u128::from(u64::MAX)) as u64;
    if WORLD_REACHED_MS
        .compare_exchange(u64::MAX, elapsed_ms, Relaxed, Relaxed)
        .is_err()
    {
        return;
    }
    let load_s = elapsed_ms as f64 / 1000.0;
    if stats_on {
        let tot = TOT.snapshot_and_reset(false);
        tracing::info!(
            "{}",
            format_load_summary(
                frame,
                load_s,
                &tot,
                STORE_ENTRIES.load(Relaxed),
                STORE_DATA_BYTES.load(Relaxed),
            )
        );
    }
    if cache_on {
        zlib_cache::log_world_load(frame, load_s);
    }
}

/// Logs the 5-second per-frame telemetry line for V16 (`LARP_V16_STATS=1`) and
/// the `v16-zlib` cache window/disk summary (`LARP_V16_ZLIB_CACHE=1`).
pub fn report_window(frames: f64, draws_per_frame: f64) {
    if frames <= 0.0 {
        return;
    }
    if enabled() {
        let win = WIN.snapshot_and_reset(true);
        let tot = TOT.snapshot_and_reset(false);
        let entries = STORE_ENTRIES.load(Relaxed);
        let data_bytes = STORE_DATA_BYTES.load(Relaxed);
        let load_s = match WORLD_REACHED_MS.load(Relaxed) {
            u64::MAX => None,
            ms => Some(ms as f64 / 1000.0),
        };
        tracing::info!(
            "{}",
            format_window_report(
                frames,
                draws_per_frame,
                load_s,
                &win,
                &tot,
                entries,
                data_bytes,
            )
        );
    }
    if zlib_cache::enabled() {
        zlib_cache::report_window(frames);
    }
}

fn hit_rate_pct(hits: u64, misses: u64) -> f64 {
    let total = hits + misses;
    if total == 0 {
        0.0
    } else {
        100.0 * hits as f64 / total as f64
    }
}

fn format_load_summary(
    frame: u64,
    load_s: f64,
    tot: &Snapshot,
    entries: u64,
    data_bytes: u64,
) -> String {
    let ms = |i: usize| tot.phase_ns[i] as f64 / 1e6;
    let total_reqs: u64 = tot.req_count.iter().sum();
    let total_mb: f64 = tot.req_bytes.iter().sum::<u64>() as f64 / 1e6;
    let lookups = tot.store_hits + tot.store_misses;
    let hit_pct = hit_rate_pct(tot.store_hits, tot.store_misses);
    format!(
        "v16 load summary: boot_to_world {load_s:.2} s (frame {frame}); dstorage CPU thread-ms: \
         zlib {:.1} ({} calls), bcpack {:.1} ({} calls), read {:.1}, store {:.1}; reqs {total_reqs} \
         ({total_mb:.1} MB: plain {}, zlib {}, bcpack {}, zlib+bcpack {}, failed {}); store hits \
         {}/{lookups} ({hit_pct:.1}%, {:.1} MB; stored {}, bypass mem {}/unready {}/unk {}; \
         store {entries} entries {:.2} GB); tex binds before arrival: first {}, refill {} (total {}), \
         mip views unlanded {}",
        ms(DstoragePhase::Inflate as usize),
        tot.phase_calls[DstoragePhase::Inflate as usize],
        ms(DstoragePhase::Unpack as usize),
        tot.phase_calls[DstoragePhase::Unpack as usize],
        ms(DstoragePhase::Read as usize),
        ms(DstoragePhase::Store as usize),
        tot.req_count[RequestKind::Plain as usize],
        tot.req_count[RequestKind::ZlibOnly as usize],
        tot.req_count[RequestKind::BcpackOnly as usize],
        tot.req_count[RequestKind::ZlibBcpack as usize],
        tot.req_count[RequestKind::Failed as usize],
        tot.store_hits,
        tot.store_hit_bytes as f64 / 1e6,
        tot.store_stored,
        tot.store_bypass_mem,
        tot.store_bypass_unready,
        tot.store_bypass_unknown_file,
        data_bytes as f64 / 1e9,
        tot.picks_unarrived_first,
        tot.picks_refill_pending,
        tot.picks_total,
        tot.mip_views_unlanded,
    )
}

fn format_window_report(
    frames: f64,
    draws_per_frame: f64,
    load_s: Option<f64>,
    win: &Snapshot,
    tot: &Snapshot,
    entries: u64,
    data_bytes: u64,
) -> String {
    let phase_ms_f = |i: usize| win.phase_ns[i] as f64 / 1e6 / frames;
    let phase_calls_f = |i: usize| win.phase_calls[i] as f64 / frames;
    let req_f = |k: RequestKind| win.req_count[k as usize] as f64 / frames;
    let total_reqs_f: f64 = win.req_count.iter().sum::<u64>() as f64 / frames;
    let total_mb_f: f64 = win.req_bytes.iter().sum::<u64>() as f64 / 1e6 / frames;
    let win_lookups = win.store_hits + win.store_misses;
    let win_hit_pct = hit_rate_pct(win.store_hits, win.store_misses);
    let tot_lookups = tot.store_hits + tot.store_misses;
    let tot_hit_pct = hit_rate_pct(tot.store_hits, tot.store_misses);
    let load_tag = match load_s {
        Some(s) => format!("{s:.2}s"),
        None => "loading".to_owned(),
    };
    format!(
        "v16 stats/frame ({frames:.0} frames, {draws_per_frame:.0} draws/f, load {load_tag}): \
         dstorage CPU thread-ms/f: zlib {:.3} ({:.1}/f), bcpack {:.3} ({:.1}/f), read {:.3}, \
         store {:.3}; reqs/f {total_reqs_f:.1} ({total_mb_f:.2} MB/f: plain {:.1}, zlib {:.1}, \
         bcpack {:.1}, zlib+bcpack {:.1}, fail {:.1}); store hit {win_hit_pct:.1}% \
         ({}/{win_lookups}, {:.1} MB; cum {tot_hit_pct:.1}% {}/{tot_lookups}, {entries} entries \
         {:.2} GB); tex draws before arrival/f: first {:.2}, refill {:.2} (of {:.0} picks/f), \
         unlanded mip views/f {:.2}",
        phase_ms_f(DstoragePhase::Inflate as usize),
        phase_calls_f(DstoragePhase::Inflate as usize),
        phase_ms_f(DstoragePhase::Unpack as usize),
        phase_calls_f(DstoragePhase::Unpack as usize),
        phase_ms_f(DstoragePhase::Read as usize),
        phase_ms_f(DstoragePhase::Store as usize),
        req_f(RequestKind::Plain),
        req_f(RequestKind::ZlibOnly),
        req_f(RequestKind::BcpackOnly),
        req_f(RequestKind::ZlibBcpack),
        req_f(RequestKind::Failed),
        win.store_hits,
        win.store_hit_bytes as f64 / 1e6,
        tot.store_hits,
        data_bytes as f64 / 1e9,
        win.picks_unarrived_first as f64 / frames,
        win.picks_refill_pending as f64 / frames,
        win.picks_total as f64 / frames,
        win.mip_views_unlanded as f64 / frames,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flag_is_off_by_default_and_truthy_for_one() {
        assert!(!parse_flag(None));
        assert!(!parse_flag(Some("")));
        assert!(!parse_flag(Some("0")));
        assert!(parse_flag(Some("1")));
        assert!(parse_flag(Some("true")));
    }

    #[test]
    fn default_on_flag_turns_off_only_when_explicitly_disabled() {
        assert!(parse_default_on_flag(None));
        assert!(parse_default_on_flag(Some("")));
        assert!(parse_default_on_flag(Some("1")));
        assert!(parse_default_on_flag(Some("true")));
        assert!(!parse_default_on_flag(Some("0")));
        assert!(!parse_default_on_flag(Some(" 0 ")));
        assert!(!parse_default_on_flag(Some("false")));
        assert!(!parse_default_on_flag(Some("OFF")));
    }

    #[test]
    fn hit_rate_handles_zero_and_mixed_lookups() {
        assert_eq!(hit_rate_pct(0, 0), 0.0);
        assert_eq!(hit_rate_pct(3, 1), 75.0);
        assert_eq!(hit_rate_pct(0, 5), 0.0);
    }

    #[test]
    fn formatters_emit_expected_fields() {
        let mut win = Snapshot::default();
        win.phase_ns[DstoragePhase::Inflate as usize] = 15_000_000;
        win.phase_calls[DstoragePhase::Inflate as usize] = 10;
        win.phase_ns[DstoragePhase::Unpack as usize] = 30_000_000;
        win.phase_calls[DstoragePhase::Unpack as usize] = 20;
        win.req_count[RequestKind::ZlibBcpack as usize] = 20;
        win.req_bytes[RequestKind::ZlibBcpack as usize] = 40_000_000;
        win.store_hits = 15;
        win.store_misses = 5;
        win.store_hit_bytes = 12_000_000;
        win.picks_total = 1000;
        win.picks_unarrived_first = 4;
        win.picks_refill_pending = 6;
        win.mip_views_unlanded = 2;

        let line = format_window_report(100.0, 5600.0, Some(42.5), &win, &win, 1234, 2_500_000_000);
        assert!(line.contains("zlib 0.150 (0.1/f)"));
        assert!(line.contains("bcpack 0.300 (0.2/f)"));
        assert!(line.contains("store hit 75.0% (15/20, 12.0 MB"));
        assert!(
            line.contains("first 0.04, refill 0.06 (of 10 picks/f), unlanded mip views/f 0.02")
        );

        let load_line = format_load_summary(120, 42.5, &win, 1234, 2_500_000_000);
        assert!(load_line.contains("boot_to_world 42.50 s (frame 120)"));
        assert!(load_line.contains("zlib 15.0 (10 calls), bcpack 30.0 (20 calls)"));
    }
}
