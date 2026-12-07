//! V25's probe (`LARP_V25_PROBE=1`, off by default; moesuito-dev/porto#658):
//! whether, how often and with what values the title asks how much memory it
//! uses (`XMemGetWorkingSetStatistics`, `modules::xmem`). Counters only: what
//! the title is told does not change.
//!
//! At each call it records:
//! - the flags asked;
//! - the limit and "used" larp answers (min, max, last);
//! - which thread asks (its id and the name it was given, if any).
//!
//! Beside the answer, at most once a second, it computes a lower bound on
//! the title's own share (not yet the figure step 2 would answer):
//! - the private memory committed in the title's reservations (every
//!   `XMemVirtualAlloc` range, overlaps merged, mapped views left out);
//! - plus the title's physical pages (`XMemAllocatePhysicalPages`, less
//!   those freed), which are the sections the mapped views show.
//!
//! What it leaves out or may get wrong:
//! - the default heap's usual path (`XMemAllocDefault` without
//!   `ALLOC_32BIT` allocates from the host heap, not in a reservation), so
//!   the share can be well under the title's own;
//! - the reservation list keeps ranges the title has freed. A freed range
//!   reads as free and adds nothing, unless something else commits there
//!   again, which this probe does not tell apart.
//!
//! The log gets one line at the first call. After it, a line is written by
//! the first call that comes 30 s or more after the last line, with the
//! calls since that line. Nothing is written at exit, so calls after the
//! last line that no later call follows never show: a run with no line had
//! no call, but a stretch with no line after the first may have had some.
//! Which windows are play is read against the harness's scene time, not
//! decided here.

use std::ffi::c_void;
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_PRIVATE, MEMORY_BASIC_INFORMATION, VirtualQuery,
};

/// The switch (`docs/fork/switches/LARP_V25_PROBE.md`).
pub const SWITCH: &str = "LARP_V25_PROBE";

/// The least time between two lines: the first call this long after the
/// last line writes the next one (nothing is written at exit).
const WINDOW: Duration = Duration::from_secs(30);
/// How often the title's own share is measured (a walk of its ranges).
const SHARE_EVERY: Duration = Duration::from_secs(1);
/// How many distinct flag values and threads are kept; the rest are counted
/// as "other".
const KEPT: usize = 8;

/// Whether the probe runs: only `1` turns it on, as the fork's other
/// switches.
pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| switch_is_on(std::env::var(SWITCH).ok().as_deref()))
}

fn switch_is_on(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim() == "1")
}

/// A figure's least, largest and last value.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Span {
    least: u64,
    most: u64,
    last: u64,
    seen: bool,
}

impl Span {
    fn add(&mut self, v: u64) {
        if !self.seen {
            *self = Span {
                least: v,
                most: v,
                last: v,
                seen: true,
            };
        } else {
            self.least = self.least.min(v);
            self.most = self.most.max(v);
            self.last = v;
        }
    }
}

/// Counts by a key, the first `KEPT` keys kept and the rest pooled.
#[derive(Debug, Default)]
struct Tally<K> {
    kept: Vec<(K, u64)>,
    other: u64,
}

impl<K: PartialEq> Tally<K> {
    /// Counts `key`; true when it is a key not seen before and kept.
    fn add(&mut self, key: K) -> bool {
        if let Some(e) = self.kept.iter_mut().find(|e| e.0 == key) {
            e.1 += 1;
            false
        } else if self.kept.len() < KEPT {
            self.kept.push((key, 1));
            true
        } else {
            self.other += 1;
            false
        }
    }
}

#[derive(Debug)]
struct State {
    calls: u64,
    first: Option<Instant>,
    window_start: Option<Instant>,
    window_calls: u64,
    most_in_a_window: u64,
    flags: Tally<u32>,
    threads: Tally<u32>,
    names: Vec<(u32, String)>,
    limit: Span,
    used: Span,
    share: Span,
    share_at: Option<Instant>,
}

static STATE: Mutex<State> = Mutex::new(State {
    calls: 0,
    first: None,
    window_start: None,
    window_calls: 0,
    most_in_a_window: 0,
    flags: Tally {
        kept: Vec::new(),
        other: 0,
    },
    threads: Tally {
        kept: Vec::new(),
        other: 0,
    },
    names: Vec::new(),
    limit: Span {
        least: 0,
        most: 0,
        last: 0,
        seen: false,
    },
    used: Span {
        least: 0,
        most: 0,
        last: 0,
        seen: false,
    },
    share: Span {
        least: 0,
        most: 0,
        last: 0,
        seen: false,
    },
    share_at: None,
});

/// One call of `XMemGetWorkingSetStatistics`: the flags it was asked with,
/// and the limit and "used" larp answered. `physical` gives the bytes of the
/// title's physical pages; it is called at most once a second.
pub fn asked(which: u32, limit: usize, used: usize, physical: impl FnOnce() -> usize) {
    let now = Instant::now();
    // SAFETY: the calling thread's own id.
    let thread = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
    let mut s = STATE.lock().unwrap_or_else(PoisonError::into_inner);
    s.calls += 1;
    s.flags.add(which);
    if s.threads.add(thread) {
        let name = name_of(thread);
        s.names.push((thread, name));
    }
    s.limit.add(limit as u64);
    s.used.add(used as u64);
    if s.share_at
        .is_none_or(|at| now.duration_since(at) >= SHARE_EVERY)
    {
        let share = private_committed(&title_ranges()) + physical() as u64;
        s.share.add(share);
        s.share_at = Some(now);
    }
    let first = s.first.is_none();
    if first {
        s.first = Some(now);
        s.window_start = Some(now);
    }
    s.window_calls += 1;
    let window_start = s.window_start.unwrap_or(now);
    if first || now.duration_since(window_start) >= WINDOW {
        s.most_in_a_window = s.most_in_a_window.max(s.window_calls);
        report(&s, first, now.duration_since(window_start));
        s.window_start = Some(now);
        s.window_calls = 0;
    }
}

fn report(s: &State, first: bool, window: Duration) {
    const MB: u64 = 1 << 20;
    let flags: Vec<String> = s
        .flags
        .kept
        .iter()
        .map(|(f, n)| format!("{f:#x}×{n}"))
        .collect();
    let threads: Vec<String> = s
        .threads
        .kept
        .iter()
        .map(|(t, n)| {
            let name = s
                .names
                .iter()
                .find(|e| e.0 == *t)
                .map_or("", |e| e.1.as_str());
            if name.is_empty() {
                format!("{t}×{n}")
            } else {
                format!("{t} '{name}'×{n}")
            }
        })
        .collect();
    tracing::info!(
        "V25 probe ({SWITCH}): {} the title asked how much memory it uses: {} calls, {} in the last {:.0} s; flags {} (other {}); threads {} (other {}); answered limit {}–{} MB (last {}), used {}–{} MB (last {}); the title's own share {}–{} MB (last {})",
        if first { "first call:" } else { "window:" },
        s.calls,
        s.window_calls,
        window.as_secs_f64(),
        flags.join(" "),
        s.flags.other,
        threads.join(" "),
        s.threads.other,
        s.limit.least / MB,
        s.limit.most / MB,
        s.limit.last / MB,
        s.used.least / MB,
        s.used.most / MB,
        s.used.last / MB,
        s.share.least / MB,
        s.share.most / MB,
        s.share.last / MB,
    );
}

/// The title's reservations, overlaps merged, in address order.
fn title_ranges() -> Vec<(usize, usize)> {
    merge(larp_gpu::regions::title_reservations())
}

/// Merges `(base, len)` ranges that overlap or touch, in address order.
fn merge(mut ranges: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    ranges.retain(|r| r.1 > 0);
    ranges.sort_unstable();
    let mut out: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for (base, len) in ranges {
        let end = base.saturating_add(len);
        if let Some(last) = out.last_mut() {
            let last_end = last.0 + last.1;
            if base <= last_end {
                last.1 = last_end.max(end) - last.0;
                continue;
            }
        }
        out.push((base, len));
    }
    out
}

/// The private bytes committed inside `ranges`: mapped views (the physical
/// pages' sections) and reserved pages are left out.
fn private_committed(ranges: &[(usize, usize)]) -> u64 {
    let mut total = 0u64;
    for &(base, len) in ranges {
        let end = base + len;
        let mut at = base;
        while at < end {
            let mut info = MEMORY_BASIC_INFORMATION::default();
            // SAFETY: a query of our own address space into `info`.
            let n = unsafe {
                VirtualQuery(
                    at as *const c_void,
                    &mut info,
                    size_of::<MEMORY_BASIC_INFORMATION>(),
                )
            };
            if n == 0 || info.RegionSize == 0 {
                break;
            }
            let region_end = (info.BaseAddress as usize).saturating_add(info.RegionSize);
            let upto = region_end.min(end);
            if info.State == MEM_COMMIT && info.Type == MEM_PRIVATE {
                total += (upto - at) as u64;
            }
            at = upto.max(at + 1);
        }
    }
    total
}

/// The name a thread was given (`SetThreadDescription`), if any.
fn name_of(thread: u32) -> String {
    use windows_sys::Win32::Foundation::{CloseHandle, LocalFree};
    use windows_sys::Win32::System::Threading::{
        GetThreadDescription, OpenThread, THREAD_QUERY_LIMITED_INFORMATION,
    };
    // SAFETY: a handle opened and closed here; the description is the
    // system's string, freed with `LocalFree`.
    unsafe {
        let handle = OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, thread);
        if handle.is_null() {
            return String::new();
        }
        let mut text: *mut u16 = std::ptr::null_mut();
        let ok = GetThreadDescription(handle, &mut text) >= 0 && !text.is_null();
        let mut name = String::new();
        if ok {
            let mut n = 0;
            while *text.add(n) != 0 && n < 256 {
                n += 1;
            }
            name = String::from_utf16_lossy(std::slice::from_raw_parts(text, n));
            LocalFree(text.cast());
        }
        CloseHandle(handle);
        name
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_1_turns_it_on() {
        assert!(switch_is_on(Some("1")));
        assert!(switch_is_on(Some(" 1 ")));
        for off in [
            None,
            Some(""),
            Some("0"),
            Some("on"),
            Some("true"),
            Some("2"),
        ] {
            assert!(!switch_is_on(off), "{off:?}");
        }
    }

    #[test]
    fn a_span_keeps_least_most_and_last() {
        let mut s = Span::default();
        s.add(5);
        assert_eq!(
            s,
            Span {
                least: 5,
                most: 5,
                last: 5,
                seen: true
            }
        );
        s.add(9);
        s.add(2);
        s.add(4);
        assert_eq!(
            s,
            Span {
                least: 2,
                most: 9,
                last: 4,
                seen: true
            }
        );
    }

    #[test]
    fn a_tally_keeps_the_first_keys_and_pools_the_rest() {
        let mut t = Tally::default();
        assert!(t.add(1u32));
        assert!(!t.add(1));
        for k in 2..=KEPT as u32 {
            assert!(t.add(k));
        }
        assert!(!t.add(99));
        assert!(!t.add(100));
        assert_eq!(t.kept.len(), KEPT);
        assert_eq!(t.kept[0], (1, 2));
        assert_eq!(t.other, 2);
    }

    #[test]
    fn overlapping_and_touching_ranges_are_merged_once() {
        // Nested (a placeholder replaced inside its reservation), touching,
        // apart, and empty.
        let got = merge(vec![
            (0x3000, 0x1000),
            (0x1000, 0x4000),
            (0x5000, 0x1000),
            (0x9000, 0x1000),
            (0x20000, 0),
        ]);
        assert_eq!(got, vec![(0x1000, 0x5000), (0x9000, 0x1000)]);
        assert_eq!(merge(Vec::new()), Vec::new());
    }

    #[test]
    fn committed_private_memory_is_counted_and_reserved_is_not() {
        use windows_sys::Win32::System::Memory::{
            MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };
        const PAGE: usize = 64 << 10;
        // SAFETY: a range of our own, reserved, half committed, then freed.
        unsafe {
            let at = VirtualAlloc(std::ptr::null(), 4 * PAGE, MEM_RESERVE, PAGE_READWRITE);
            assert!(!at.is_null());
            assert_eq!(private_committed(&[(at as usize, 4 * PAGE)]), 0);
            assert!(!VirtualAlloc(at, 2 * PAGE, MEM_COMMIT, PAGE_READWRITE).is_null());
            assert_eq!(
                private_committed(&[(at as usize, 4 * PAGE)]),
                2 * PAGE as u64
            );
            // Only the part inside the range asked about.
            assert_eq!(
                private_committed(&[(at as usize + PAGE, PAGE)]),
                PAGE as u64
            );
            VirtualFree(at, 0, MEM_RELEASE);
        }
    }
}
