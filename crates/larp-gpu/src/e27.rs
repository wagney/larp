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
/// `image` is the title's image base (0 if unknown), as for [`heap_alloc`].
pub fn virtual_alloc(
    fixed_base: bool,
    size: usize,
    kind: u32,
    flags: u64,
    protect: u32,
    image: usize,
) {
    if !on() {
        return;
    }
    if image != 0 {
        IMAGE.store(image, Relaxed);
    }
    note(
        Source::Virtual,
        size as u64,
        format_args!(
            "kind={kind:#x} flags={flags:#x} protect={protect:#x} fixed_base={fixed_base}{}",
            if size as u64 >= LINE_MIB * MIB {
                title_callers_n(IMAGE.load(Relaxed), 8)
            } else {
                String::new()
            }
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
    if image != 0 {
        IMAGE.store(image, Relaxed);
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
    title_callers_n(image, CALLERS)
}

/// [`title_callers`] with up to `max` title frames.
fn title_callers_n(image: usize, max: usize) -> String {
    use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;
    if image == 0 {
        return String::new();
    }
    let mut frames = [std::ptr::null_mut(); 40];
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
        .take(max)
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

/// The title's image base, from the first heap request that named it.
static IMAGE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// The GPU arena's tier block in the title's image (porto-re#12, build
/// 1.0.2.1): the tier-3 byte, the count, the arena's size in bytes, and two
/// more words the same function sets by tier. One function writes the whole
/// block, once, by tier, at the graphics init.
const ARENA_TIER3: usize = 0x0842_07d8;
const ARENA_COUNT: usize = 0x0842_07dc;
const ARENA_BYTES: usize = 0x0842_07e0;
const ARENA_WORDS: usize = 0x0842_07e8;
/// The end of the block: the image must reach this far.
const ARENA_END: usize = ARENA_WORDS + 8;

/// Whether (tier-3 byte, count, MiB) is one the tier function writes on
/// 1.0.2.1 (porto-re#12), or the block before it ran (all zero). Anything
/// else means the RVAs are not this build's.
fn known_arena(tier3: u8, count: u32, bytes: u64) -> bool {
    const MIB250: u64 = 250 * MIB;
    const MIB500: u64 = 500 * MIB;
    const MIB700: u64 = 700 * MIB;
    matches!(
        (tier3, count, bytes),
        (0, 0, 0)
            | (0, 1_048_576, MIB250)
            | (1, 6_291_456, MIB700)
            | (0, 3_145_728, MIB250)
            | (0, 3_145_728, MIB500)
    )
}

/// The mapped image's `SizeOfImage`, from its headers.
///
/// # Safety
/// `base` is a mapped PE image's base.
unsafe fn image_size(base: usize) -> usize {
    // SAFETY: a mapped image keeps its headers: `e_lfanew` at 0x3c, and the
    // 64-bit optional header's `SizeOfImage` at NT headers + 0x50.
    unsafe {
        let nt = base + ((base + 0x3c) as *const u32).read_unaligned() as usize;
        ((nt + 0x50) as *const u32).read_unaligned() as usize
    }
}

/// One line with the GPU arena's size and its tier fields as the title set
/// them, so the live tier per console is measured, not assumed.
fn arena_line(at: &str) -> String {
    let image = IMAGE.load(Relaxed);
    if image == 0 {
        return format!("E27 gpu arena: at {at}, image unknown");
    }
    // SAFETY: the title's mapped image, whose headers say it reaches past the
    // block (checked first).
    if unsafe { image_size(image) } < ARENA_END {
        return format!(
            "E27 gpu arena: at {at}, the RVAs are 1.0.2.1's and fall outside this image; not read"
        );
    }
    // SAFETY: inside the image (checked above), in the title's data section on
    // 1.0.2.1 (porto-re#12), read only. One function writes the block once, by
    // tier, at the graphics init, so a read sees it before or after, whole.
    let (tier3, count, bytes, words) = unsafe {
        (
            ((image + ARENA_TIER3) as *const u8).read_volatile(),
            ((image + ARENA_COUNT) as *const u32).read_unaligned(),
            ((image + ARENA_BYTES) as *const u64).read_unaligned(),
            ((image + ARENA_WORDS) as *const [u32; 2]).read_unaligned(),
        )
    };
    if !known_arena(tier3, count, bytes) {
        return format!("E27 gpu arena: at {at}, unrecognised values; not logged as measured");
    }
    format!(
        "E27 gpu arena: at {at}, console {}, {:.1} MiB, count {count}, tier-3 byte {tier3}, words {:#x} {:#x}",
        crate::console::current().name(),
        bytes as f64 / MIB as f64,
        words[0],
        words[1]
    )
}

/// Reservations this large or larger get their placed resources logged.
const PLACED_MIB: usize = 1024;
/// At most this many placed-resource lines per reservation.
const MAX_PLACED_LINES: u64 = 40;
/// At most this many display-or-4K target lines per run.
const MAX_COMMITTED_LINES: u64 = 100;
static COMMITTED_LINES: AtomicU64 = AtomicU64::new(0);
/// Kinds of placed resource the summary names per reservation, most bytes first.
const PLACED_KINDS: usize = 12;
/// One large reservation's placements: by description, count and bytes.
struct Placed {
    base: usize,
    len: usize,
    count: u64,
    bytes: u64,
    /// The highest end offset placed (`at - base + bytes`): with `bytes`,
    /// tells a set that fills the reservation from one that re-uses it.
    end: u64,
    kinds: std::collections::BTreeMap<String, (u64, u64)>,
}
static PLACED: Mutex<Vec<Placed>> = Mutex::new(Vec::new());
/// `D3D12_HEAP_FLAG_ALLOW_DISPLAY`: the console's display surfaces
/// (porto-re#13, the kit's presentation model).
const ALLOW_DISPLAY: u32 = 0x8;

/// The title placed a resource at `address` (the console's
/// `CreatePlacedResourceX`), of `bytes` by larp's footprint. Inside a
/// reservation of [`PLACED_MIB`] MiB or more it is counted for that
/// reservation, and logged with its offset in it, so the late reservation's
/// set is named by its members (porto-re#13, the kit's page-mapping recipe).
pub(crate) fn placed(address: u64, t: &crate::e26targets::Target, bytes: u64) {
    if !on() {
        return;
    }
    let at = address as usize;
    let Some((base, len)) = crate::regions::title_reservations()
        .into_iter()
        .filter(|&(b, l)| b <= at && at - b < l)
        .min_by_key(|&(_, l)| l)
    else {
        return;
    };
    if len < PLACED_MIB << 20 {
        return;
    }
    let kind = described(t);
    let line = {
        let mut placed = PLACED.lock().unwrap_or_else(|e| e.into_inner());
        let at_index = match placed.iter().position(|p| p.base == base) {
            Some(i) => i,
            None => {
                placed.push(Placed {
                    base,
                    len,
                    count: 0,
                    bytes: 0,
                    end: 0,
                    kinds: Default::default(),
                });
                placed.len() - 1
            }
        };
        let p = &mut placed[at_index];
        p.count += 1;
        p.bytes += bytes;
        p.end = p.end.max((at - base) as u64 + bytes);
        let k = p.kinds.entry(kind.clone()).or_default();
        k.0 += 1;
        k.1 += bytes;
        p.count <= MAX_PLACED_LINES
    };
    if line {
        tracing::info!(
            "E27 placed: in the {:.1} MiB reservation at +{:#x}: {}, {:.2} MiB at frame {}",
            len as f64 / MIB as f64,
            at - base,
            kind,
            bytes as f64 / MIB as f64,
            crate::queue::presented()
        );
    }
}

/// The title made a resource with `heap_flags`, of `bytes`, by `how`:
/// committed, or placed in one of its heaps (the heap's flags). A display
/// surface (`ALLOW_DISPLAY`) or a target of 3840x2160 or more gets a line,
/// so the display pool and E26's 4K targets are named (porto-re#13). Each
/// line is a creation; releases are not counted.
pub(crate) fn committed(heap_flags: u32, t: &crate::e26targets::Target, bytes: u64, how: &str) {
    if !on() {
        return;
    }
    let for_display = heap_flags & ALLOW_DISPLAY != 0;
    if !for_display && !(t.width >= 3840 && t.height >= 2160) {
        return;
    }
    if COMMITTED_LINES.fetch_add(1, Relaxed) < MAX_COMMITTED_LINES {
        tracing::info!(
            "E27 committed: {how}, heap flags {heap_flags:#x} (display {for_display}): {}, {:.2} MiB at frame {}, console {}",
            described(t),
            bytes as f64 / MIB as f64,
            crate::queue::presented(),
            crate::console::current().name()
        );
    }
}

/// A resource's description in words: dimension, size, levels, format, flags.
fn described(t: &crate::e26targets::Target) -> String {
    format!(
        "dimension {} {}x{}x{} mips {} format {} samples {} flags {:#x}",
        t.dimension, t.width, t.height, t.depth_or_array, t.mips, t.format, t.samples, t.flags
    )
}

/// At the second summary: every kind placed in a reservation its resources
/// fill, one line each, so the set's members can be set side by side on S
/// and X. Fill: the highest end is 90 % or more of the length, and the sum
/// is no more than that end (a reservation placed in more than once sums
/// past it, and is left out).
fn placed_kinds_lines() {
    let placed = PLACED.lock().unwrap_or_else(|e| e.into_inner());
    for p in placed.iter().filter(|p| p.end * 10 >= p.len as u64 * 9 && p.bytes <= p.end) {
        for (kind, &(n, bytes)) in &p.kinds {
            tracing::info!(
                "E27 placed kind: {:.1} MiB reservation, console {}: {n} x [{kind}] {:.2} MiB",
                p.len as f64 / MIB as f64,
                crate::console::current().name(),
                bytes as f64 / MIB as f64
            );
        }
    }
}

/// The placements per large reservation, for the summary.
fn placed_summary() -> String {
    let placed = PLACED.lock().unwrap_or_else(|e| e.into_inner());
    if placed.is_empty() {
        return String::new();
    }
    let parts: Vec<String> = placed
        .iter()
        .map(|p| {
            let mut kinds: Vec<(&String, &(u64, u64))> = p.kinds.iter().collect();
            kinds.sort_by_key(|k| std::cmp::Reverse(k.1.1));
            let top: Vec<String> = kinds
                .iter()
                .take(PLACED_KINDS)
                .map(|(k, (n, b))| format!("{n} x [{k}] {:.1} MiB", *b as f64 / MIB as f64))
                .collect();
            format!(
                "{:.1} MiB reservation: {} resources {:.1} MiB, highest end {:.1} MiB ({} kinds; most bytes: {})",
                p.len as f64 / MIB as f64,
                p.count,
                p.bytes as f64 / MIB as f64,
                p.end as f64 / MIB as f64,
                p.kinds.len(),
                top.join(" | ")
            )
        })
        .collect();
    format!("; placed in large reservations: {}", parts.join(", "))
}

/// A Present: the first, and the first from [`SUMMARY_FRAME`] on, log a summary.
pub(crate) fn presented() {
    if !on() {
        return;
    }
    static FIRST: std::sync::Once = std::sync::Once::new();
    FIRST.call_once(|| {
        tracing::info!("{}", summary("first Present"));
        tracing::info!("{}", arena_line("first Present"));
    });
    if crate::queue::presented() >= SUMMARY_FRAME {
        static SECOND: std::sync::Once = std::sync::Once::new();
        SECOND.call_once(|| {
            tracing::info!("{}", summary("frame"));
            tracing::info!("{}", arena_line("frame"));
            placed_kinds_lines();
        });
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
    out.push_str(&placed_summary());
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
    fn only_the_tier_functions_values_are_known() {
        assert!(known_arena(0, 0, 0));
        assert!(known_arena(0, 1_048_576, 250 * MIB));
        assert!(known_arena(1, 6_291_456, 700 * MIB));
        assert!(known_arena(0, 3_145_728, 500 * MIB));
        assert!(known_arena(0, 3_145_728, 250 * MIB));
        assert!(!known_arena(1, 1_048_576, 250 * MIB));
        assert!(!known_arena(0, 3_145_728, 700 * MIB));
        assert!(!known_arena(0, 12, 34));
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
