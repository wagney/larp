//! E27's probe (`LARP_E27_PROBE=1`; moesuito-dev/porto#694): the memory the
//! title asks for, by size, so the sizes it chose on each console can be set
//! against the static read.
//!
//! Counters only: it changes no size and no answer. `larp_hle`'s `xmem`
//! module notes each request where the title makes it, before larp changes
//! anything about it:
//! - [`virtual_alloc`]: each `XMemVirtualAlloc` (reservations and commits);
//! - [`physical_pages`]: each `XMemAllocatePhysicalPages`;
//! - [`heap_alloc`]: each `XMemAllocDefault` served from the host heap.
//!
//! Each request of [`LINE_MIB`] MiB or more gets one line when it is made,
//! with the frame it was made at. Smaller ones are only counted. A summary
//! line is logged at the first Present (what was asked during boot) and at
//! the first Present from [`SUMMARY_FRAME`] on (inside M26's measured window on the street).
//!
//! Off, each entry point does one `OnceLock` read.

use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// The switch.
pub const SWITCH: &str = "LARP_E27_PROBE";
/// Requests this large or larger get a line of their own.
pub const LINE_MIB: u64 = 16;
/// The frame of the second summary (E26's `frame` record uses the same).
pub const SUMMARY_FRAME: u64 = 4_800;
/// At most this many request lines per run.
const MAX_LINES: u64 = 400;
const MIB: u64 = 1 << 20;

/// Whether `value` turns the probe on: only `1`.
fn is_on(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim() == "1")
}

/// Whether the probe is on (read once).
pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = is_on(std::env::var(SWITCH).ok().as_deref());
        if on {
            tracing::info!(
                "E27 probe: on; requests of {LINE_MIB} MiB or more are logged, summaries at the first Present and at frame {SUMMARY_FRAME}"
            );
        } else {
            tracing::info!("E27 probe: off ({SWITCH} not set); nothing is counted");
        }
        on
    })
}

/// The three kinds of request.
#[derive(Clone, Copy)]
enum Source {
    Virtual,
    Physical,
    Heap,
}

const SOURCES: usize = 3;
const NAMES: [&str; SOURCES] = ["virtual", "physical", "heap"];

/// Per source: requests, bytes, and of those the ones with a line.
static COUNT: [AtomicU64; SOURCES] = [const { AtomicU64::new(0) }; SOURCES];
static BYTES: [AtomicU64; SOURCES] = [const { AtomicU64::new(0) }; SOURCES];
static LARGE: [AtomicU64; SOURCES] = [const { AtomicU64::new(0) }; SOURCES];
static LARGE_BYTES: [AtomicU64; SOURCES] = [const { AtomicU64::new(0) }; SOURCES];
static LINES: AtomicU64 = AtomicU64::new(0);
/// The largest requests seen, by source and size, for the summary: at most
/// [`TOP`], largest first.
const TOP: usize = 10;
static SIZES: Mutex<Vec<(u8, u64)>> = Mutex::new(Vec::new());

/// Keeps `top` as the [`TOP`] largest entries, largest first.
fn keep_top(top: &mut Vec<(u8, u64)>, entry: (u8, u64)) {
    let at = top.partition_point(|e| e.1 >= entry.1);
    if at < TOP {
        top.insert(at, entry);
        top.truncate(TOP);
    }
}

fn note(source: Source, bytes: u64, detail: std::fmt::Arguments<'_>) {
    let s = source as usize;
    COUNT[s].fetch_add(1, Relaxed);
    BYTES[s].fetch_add(bytes, Relaxed);
    if bytes < LINE_MIB * MIB {
        return;
    }
    LARGE[s].fetch_add(1, Relaxed);
    LARGE_BYTES[s].fetch_add(bytes, Relaxed);
    keep_top(
        &mut SIZES.lock().unwrap_or_else(|e| e.into_inner()),
        (s as u8, bytes),
    );
    if LINES.fetch_add(1, Relaxed) < MAX_LINES {
        tracing::info!(
            "E27 request: {} {:.1} MiB at frame {} {}",
            NAMES[s],
            bytes as f64 / MIB as f64,
            crate::queue::presented(),
            detail
        );
    }
}

/// The title called `XMemVirtualAlloc` (as it asked, before larp's changes).
pub fn virtual_alloc(fixed_base: bool, size: usize, kind: u32, flags: u64, protect: u32) {
    if !on() {
        return;
    }
    note(
        Source::Virtual,
        size as u64,
        format_args!(
            "kind={kind:#x} flags={flags:#x} protect={protect:#x} fixed_base={fixed_base}"
        ),
    );
}

/// The title called `XMemAllocatePhysicalPages` for `pages` pages of `page` bytes.
pub fn physical_pages(pages: usize, page: usize, flags: u64) {
    if !on() {
        return;
    }
    note(
        Source::Physical,
        (pages as u64).saturating_mul(page as u64),
        format_args!("pages={pages} flags={flags:#x}"),
    );
}

/// The title's heap allocation of `size` bytes went to the host heap.
/// `image` is the title's image base (0 if unknown): a request with a line
/// of its own also names the first title frames on the stack, as RVAs, so
/// the static read can find who sized it.
pub fn heap_alloc(size: usize, attributes: u64, image: usize) {
    if !on() {
        return;
    }
    let callers = if (size as u64) >= LINE_MIB * MIB {
        title_callers(image)
    } else {
        String::new()
    };
    note(
        Source::Heap,
        size as u64,
        format_args!("attributes={attributes:#x}{callers}"),
    );
}

/// Up to [`CALLERS`] return addresses on this thread's stack that lie in the
/// title's image, as ` callers=+0x…,+0x…`; empty if none or `image` is 0.
fn title_callers(image: usize) -> String {
    use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;
    if image == 0 {
        return String::new();
    }
    let mut frames = [std::ptr::null_mut(); 24];
    // SAFETY: room for `frames.len()` frames.
    let n = unsafe {
        RtlCaptureStackBackTrace(
            1,
            frames.len() as u32,
            frames.as_mut_ptr(),
            std::ptr::null_mut(),
        )
    } as usize;
    let rvas: Vec<String> = frames[..n.min(frames.len())]
        .iter()
        .map(|&f| f as usize)
        .filter(|&a| a >= image && a - image < IMAGE_SPAN)
        .take(CALLERS)
        .map(|a| format!("+{:#x}", a - image))
        .collect();
    if rvas.is_empty() {
        String::new()
    } else {
        format!(" callers={}", rvas.join(","))
    }
}

/// How many title frames a heap line names.
const CALLERS: usize = 4;
/// The span above the image base taken as the title's image.
const IMAGE_SPAN: usize = 0x1000_0000;

/// The title's streaming budgets as its graphics init set them, read at the
/// pager's init before larp changes any: the pool's and the ten categories'.
pub(crate) fn stream_budgets(pool: u64, categories: &[u64]) {
    if !on() {
        return;
    }
    let mb = |b: u64| b as f64 / MIB as f64;
    let cats: Vec<String> = categories
        .iter()
        .map(|&c| format!("{:.1}", mb(c)))
        .collect();
    tracing::info!(
        "E27 stream budgets: console {}, pool {:.1} MiB, categories {} MiB (sum {:.1})",
        crate::console::current().name(),
        mb(pool),
        cats.join(", "),
        mb(categories.iter().sum())
    );
}

/// A Present: the first, and the first from [`SUMMARY_FRAME`] on, log a summary.
pub(crate) fn presented() {
    if !on() {
        return;
    }
    static FIRST: std::sync::Once = std::sync::Once::new();
    FIRST.call_once(|| tracing::info!("{}", summary("first Present")));
    if crate::queue::presented() >= SUMMARY_FRAME {
        static SECOND: std::sync::Once = std::sync::Once::new();
        SECOND.call_once(|| tracing::info!("{}", summary("frame")));
    }
}

/// One summary line: per source, all requests and the large ones, then the
/// ten largest requests in MiB, largest first.
fn summary(at: &str) -> String {
    let mut out = format!(
        "E27 summary: at {at} {}, console {}",
        crate::queue::presented(),
        crate::console::current().name()
    );
    for (s, name) in NAMES.iter().enumerate() {
        out.push_str(&format!(
            "; {name} {} requests {:.1} MiB, {} of {LINE_MIB}+ MiB {:.1} MiB",
            COUNT[s].load(Relaxed),
            BYTES[s].load(Relaxed) as f64 / MIB as f64,
            LARGE[s].load(Relaxed),
            LARGE_BYTES[s].load(Relaxed) as f64 / MIB as f64,
        ));
    }
    let sizes = SIZES.lock().unwrap_or_else(|e| e.into_inner()).clone();
    out.push_str("; largest:");
    for (s, bytes) in sizes.iter().take(10) {
        out.push_str(&format!(
            " {}={:.1}",
            NAMES[*s as usize],
            *bytes as f64 / MIB as f64
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_one_turns_it_on() {
        assert!(is_on(Some("1")));
        assert!(is_on(Some(" 1 ")));
        for v in [None, Some(""), Some("0"), Some("yes"), Some("2")] {
            assert!(!is_on(v), "{v:?}");
        }
    }

    #[test]
    fn the_top_keeps_the_largest_first() {
        let mut top = Vec::new();
        for bytes in 1..=25u64 {
            keep_top(&mut top, (0, bytes * 7 % 26));
        }
        assert_eq!(top.len(), TOP);
        assert!(top.windows(2).all(|w| w[0].1 >= w[1].1), "{top:?}");
        assert_eq!(top[0].1, 25);
    }

    #[test]
    fn the_summary_names_every_source() {
        let line = summary("test");
        for name in NAMES {
            assert!(line.contains(&format!("; {name} ")), "{line}");
        }
        assert!(line.contains("largest:"), "{line}");
    }
}
