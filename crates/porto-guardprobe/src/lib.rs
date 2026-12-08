//! Porto #576 (moesuito-dev/porto#576): a counters-only probe of the
//! protection larp's guards find on title view memory before they make it
//! read-only, behind `LARP_576_GUARD_PROBE` (off unless `1`).
//!
//! `larp-gpu`'s `watch.rs` guards a run of blocks with `protect` and an
//! alias of a guarded block with `set_block`. Both call
//! `VirtualProtect(PAGE_READONLY)` and never read the protection it
//! returns: a call that succeeds is taken as larp's own. Opening a block
//! later makes it `PAGE_READWRITE`. So a page the title left read-only,
//! no-access or a guard page would be read-write after the open, and
//! `read_only_why` in the same file writes down the assumption that the
//! title never does that.
//!
//! On, one call line at each site ([`before`]) asks `VirtualQuery`, before
//! the protection changes, what every page of the run or block is, and
//! counts the calls that find a page not `PAGE_READWRITE`, by kind
//! ([`Kind`]). Pages larp itself made read-only already (a block guarded
//! as an alias of another) are counted apart. Every 10 s, when the counts
//! changed, it writes one line of them, and at once on the first call that
//! finds a page of the title's. At boot ([`armed`]) it says it is on, so a
//! run where no guard is ever set still shows the probe was armed. It
//! changes nothing larp does and writes no file. Off, every call is one load
//! of a flag.
//!
//! The alias site ([`Site::Alias`]) does not tell larp's own read-only
//! blocks apart: a read-only page there counts as the title's. That errs
//! towards a false alarm, never a miss.
//!
//! What it counts is "not read-write in every page", a superset of "a
//! protection that differs from larp's": a page that is read-write is the
//! only state the guards may change without losing something.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_GUARD, PAGE_NOACCESS, PAGE_READONLY, PAGE_READWRITE,
    VirtualQuery,
};

/// The switch.
pub const SWITCH: &str = "LARP_576_GUARD_PROBE";

/// How often the counts' line is written, at most.
const LINE_EVERY: Duration = Duration::from_secs(10);

/// Whether `value` turns the switch on.
fn switched_on(value: Option<&str>) -> bool {
    value.map(str::trim) == Some("1")
}

/// 0: not read yet; 1: off; 2: on.
static STATE: AtomicU8 = AtomicU8::new(0);

/// Whether the probe runs (read once from the environment).
#[inline]
pub fn on() -> bool {
    match STATE.load(Relaxed) {
        1 => false,
        2 => true,
        _ => read_switch(),
    }
}

#[cold]
fn read_switch() -> bool {
    let on = switched_on(std::env::var(SWITCH).ok().as_deref());
    if STATE
        .compare_exchange(0, if on { 2 } else { 1 }, Relaxed, Relaxed)
        .is_ok()
        && on
    {
        tracing::info!(
            "576 guard probe ({SWITCH}=1): armed; counts the guards made over pages that are not \
             read-write (a line when a count changes, at most every 10 s, and at once on the first \
             page of the title's found)"
        );
    }
    on
}

/// At boot (one `// porto:` line in `apps/larp/src/run.rs`): reads the
/// switch, so that a run with it on always says so in its log, even if no
/// guard is ever set. Without it, the first line would come with the first
/// guard, and a run where none is set would read like one with the switch
/// off.
pub fn armed() {
    on();
}

/// Which guard is about to be set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Site {
    /// `protect`: a run of blocks.
    Run,
    /// `set_block` to read-only: one alias block of a guarded block.
    Alias,
}

/// What a page that is not read-write is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    ReadOnly = 0,
    NoAccess = 1,
    /// Any protection with `PAGE_GUARD`.
    Guard = 2,
    /// Committed, any other protection (write-copy, executable, ...).
    Other = 3,
    /// Not committed (reserved or free): `VirtualProtect` fails on it.
    NotCommitted = 4,
    /// Read-only because larp guards it already (as an alias of another
    /// block): not the title's.
    Ours = 5,
}

const KINDS: usize = 6;
const NAMES: [&str; KINDS] = [
    "read-only",
    "no-access",
    "guard page",
    "other",
    "not committed",
    "read-only by larp",
];

/// What a page of `state` and `protect` (as `VirtualQuery` gives them) is;
/// `None` for a committed read-write page.
pub fn kind(state: u32, protect: u32) -> Option<Kind> {
    if state != MEM_COMMIT {
        return Some(Kind::NotCommitted);
    }
    if protect & PAGE_GUARD != 0 {
        return Some(Kind::Guard);
    }
    match protect & 0xFF {
        PAGE_READWRITE => None,
        PAGE_READONLY => Some(Kind::ReadOnly),
        PAGE_NOACCESS => Some(Kind::NoAccess),
        _ => Some(Kind::Other),
    }
}

/// The kinds `[at, at + len)` holds, one bit per [`Kind`]. `ours(block)`
/// says whether larp made the block at `block` (a multiple of `block_len`)
/// read-only already: its read-only pages are [`Kind::Ours`].
pub fn scan(at: usize, len: usize, block_len: usize, ours: impl Fn(usize) -> bool) -> u8 {
    let end = at.saturating_add(len);
    let mut mask = 0u8;
    let mut here = at;
    while here < end {
        // SAFETY: plain data, all zero is a valid value.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a query only; `info` is a writable block of its size.
        let got = unsafe {
            VirtualQuery(
                here as *const _,
                &mut info,
                size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        if got == 0 {
            mask |= 1 << Kind::NotCommitted as u8;
            break;
        }
        let region_end = (info.BaseAddress as usize)
            .saturating_add(info.RegionSize)
            .min(end);
        if region_end <= here {
            break;
        }
        match kind(info.State, info.Protect) {
            None => {}
            Some(Kind::ReadOnly) if block_len > 0 => {
                // Block by block: a region can span blocks larp guards and blocks it does not.
                let mut block = here - here % block_len;
                while block < region_end {
                    let k = if ours(block) {
                        Kind::Ours
                    } else {
                        Kind::ReadOnly
                    };
                    mask |= 1 << k as u8;
                    block += block_len;
                }
            }
            Some(k) => mask |= 1 << k as u8,
        }
        here = region_end;
    }
    mask
}

/// Per site: calls checked, calls with a page of the title's not
/// read-write, and per kind the calls that held it.
struct Counts {
    checked: AtomicU64,
    found: AtomicU64,
    kinds: [AtomicU64; KINDS],
}

impl Counts {
    const fn new() -> Self {
        Counts {
            checked: AtomicU64::new(0),
            found: AtomicU64::new(0),
            kinds: [const { AtomicU64::new(0) }; KINDS],
        }
    }

    fn add(&self, mask: u8) {
        self.checked.fetch_add(1, Relaxed);
        if mask & !(1 << Kind::Ours as u8 | 1 << Kind::NotCommitted as u8) != 0 {
            self.found.fetch_add(1, Relaxed);
        }
        for (i, k) in self.kinds.iter().enumerate() {
            if mask & (1 << i) != 0 {
                k.fetch_add(1, Relaxed);
            }
        }
    }

    fn line(&self) -> String {
        let kinds: Vec<String> = NAMES
            .iter()
            .zip(&self.kinds)
            .map(|(n, k)| format!("{n} {}", k.load(Relaxed)))
            .collect();
        format!(
            "{} checked, {} over a page of the title's not read-write ({})",
            self.checked.load(Relaxed),
            self.found.load(Relaxed),
            kinds.join(", ")
        )
    }
}

static RUNS: Counts = Counts::new();
static ALIASES: Counts = Counts::new();

/// When the last line was written, the calls counted then, and whether a
/// page of the title's had been found by then.
static LAST: Mutex<Option<(Instant, u64, bool)>> = Mutex::new(None);

/// Before a guard makes `[at, at + len)` read-only (switch on): counts
/// what its pages are. `block_len` and `ours` as in [`scan`].
pub fn before(site: Site, at: usize, len: usize, block_len: usize, ours: impl Fn(usize) -> bool) {
    if !on() {
        return;
    }
    let mask = scan(at, len, block_len, ours);
    match site {
        Site::Run => RUNS.add(mask),
        Site::Alias => ALIASES.add(mask),
    }
    maybe_line();
}

/// Whether a line is due: the first count, a count that changed after
/// [`LINE_EVERY`], or (at once) the first call that found a page of the
/// title's, so a single hit is never lost at the end of a run.
fn line_due(last: Option<(Instant, u64, bool)>, now: Instant, total: u64, found: bool) -> bool {
    match last {
        None => total > 0,
        Some((_, _, false)) if found => true,
        Some((at, seen, _)) => now.duration_since(at) >= LINE_EVERY && seen != total,
    }
}

fn maybe_line() {
    let Ok(mut last) = LAST.try_lock() else {
        return;
    };
    let now = Instant::now();
    let total = RUNS.checked.load(Relaxed) + ALIASES.checked.load(Relaxed);
    let found = RUNS.found.load(Relaxed) + ALIASES.found.load(Relaxed) > 0;
    if !line_due(*last, now, total, found) {
        return;
    }
    *last = Some((now, total, found));
    tracing::info!(
        "576 guard probe: runs {}; aliases {}",
        RUNS.line(),
        ALIASES.line()
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READ, VirtualAlloc, VirtualFree,
        VirtualProtect,
    };

    const KERNEL_PAGE: usize = 4096;
    const BLOCK: usize = 64 << 10;

    /// Two blocks of read-write memory, freed on drop.
    struct Pages(usize);

    impl Pages {
        fn new() -> Self {
            // SAFETY: a fresh allocation.
            let at = unsafe {
                VirtualAlloc(
                    std::ptr::null(),
                    2 * BLOCK,
                    MEM_RESERVE | MEM_COMMIT,
                    PAGE_READWRITE,
                )
            };
            assert!(!at.is_null());
            Pages(at as usize)
        }

        fn set(&self, offset: usize, len: usize, protection: u32) {
            let mut old = 0;
            // SAFETY: inside our allocation.
            let ok =
                unsafe { VirtualProtect((self.0 + offset) as *const _, len, protection, &mut old) };
            assert_ne!(ok, 0);
        }
    }

    impl Drop for Pages {
        fn drop(&mut self) {
            // SAFETY: our allocation, released whole.
            unsafe { VirtualFree(self.0 as *mut _, 0, MEM_RELEASE) };
        }
    }

    fn bit(k: Kind) -> u8 {
        1 << k as u8
    }

    #[test]
    fn the_switch_is_on_only_for_1() {
        assert!(switched_on(Some("1")));
        assert!(switched_on(Some(" 1 ")));
        for v in [None, Some("0"), Some(""), Some("on"), Some("2")] {
            assert!(!switched_on(v), "{v:?}");
        }
    }

    #[test]
    fn kinds_of_protections() {
        assert_eq!(kind(MEM_COMMIT, PAGE_READWRITE), None);
        assert_eq!(kind(MEM_COMMIT, PAGE_READONLY), Some(Kind::ReadOnly));
        assert_eq!(kind(MEM_COMMIT, PAGE_NOACCESS), Some(Kind::NoAccess));
        assert_eq!(
            kind(MEM_COMMIT, PAGE_READWRITE | PAGE_GUARD),
            Some(Kind::Guard)
        );
        assert_eq!(kind(MEM_COMMIT, PAGE_EXECUTE_READ), Some(Kind::Other));
        assert_eq!(kind(MEM_RESERVE, 0), Some(Kind::NotCommitted));
    }

    #[test]
    fn read_write_memory_holds_nothing() {
        let p = Pages::new();
        assert_eq!(scan(p.0, 2 * BLOCK, BLOCK, |_| false), 0);
    }

    #[test]
    fn one_page_anywhere_in_a_block_is_found() {
        let p = Pages::new();
        // The last kernel page of the second block, the first page too.
        p.set(2 * BLOCK - KERNEL_PAGE, KERNEL_PAGE, PAGE_NOACCESS);
        assert_eq!(scan(p.0, 2 * BLOCK, BLOCK, |_| false), bit(Kind::NoAccess));
        assert_eq!(
            scan(p.0, BLOCK, BLOCK, |_| false),
            0,
            "the first block alone is read-write"
        );
        p.set(0, KERNEL_PAGE, PAGE_READWRITE | PAGE_GUARD);
        assert_eq!(
            scan(p.0, 2 * BLOCK, BLOCK, |_| false),
            bit(Kind::NoAccess) | bit(Kind::Guard)
        );
    }

    #[test]
    fn read_only_blocks_larp_guards_are_its_own() {
        let p = Pages::new();
        p.set(0, 2 * BLOCK, PAGE_READONLY);
        let first = p.0;
        // larp guards the first block, not the second: one region, both kinds.
        assert_eq!(
            scan(p.0, 2 * BLOCK, BLOCK, |b| b == first),
            bit(Kind::Ours) | bit(Kind::ReadOnly)
        );
        assert_eq!(scan(p.0, 2 * BLOCK, BLOCK, |_| true), bit(Kind::Ours));
    }

    #[test]
    fn freed_memory_is_not_committed() {
        let at = Pages::new().0; // freed at once
        assert_eq!(scan(at, BLOCK, BLOCK, |_| false), bit(Kind::NotCommitted));
    }

    #[test]
    fn the_first_page_found_is_written_at_once() {
        let t0 = Instant::now();
        let soon = t0 + Duration::from_secs(1);
        let later = t0 + LINE_EVERY;
        assert!(!line_due(None, t0, 0, false), "nothing counted yet");
        assert!(line_due(None, t0, 1, false), "the first count");
        assert!(
            !line_due(Some((t0, 1, false)), soon, 2, false),
            "within 10 s"
        );
        assert!(
            line_due(Some((t0, 1, false)), soon, 2, true),
            "the first page found: at once"
        );
        assert!(
            !line_due(Some((t0, 2, true)), soon, 3, true),
            "found again: back to every 10 s"
        );
        assert!(line_due(Some((t0, 2, true)), later, 3, true));
        assert!(
            !line_due(Some((t0, 2, true)), later, 2, true),
            "no change, no line"
        );
    }

    #[test]
    fn counts_a_call_once_per_kind() {
        let c = Counts::new();
        c.add(0);
        c.add(bit(Kind::NoAccess) | bit(Kind::Guard));
        c.add(bit(Kind::Ours));
        c.add(bit(Kind::NotCommitted));
        assert_eq!(c.checked.load(Relaxed), 4);
        assert_eq!(
            c.found.load(Relaxed),
            1,
            "larp's own and uncommitted pages are not the title's"
        );
        assert_eq!(c.kinds[Kind::NoAccess as usize].load(Relaxed), 1);
        assert_eq!(c.kinds[Kind::Ours as usize].load(Relaxed), 1);
        assert!(
            c.line().starts_with("4 checked, 1 over a page"),
            "{}",
            c.line()
        );
    }
}
