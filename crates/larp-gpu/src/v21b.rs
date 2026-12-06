//! V21b image comparator on larp (porto#620, V6's part 1 for both sites).
//!
//! Runs a pass twice by larp's own path and compares the two outputs byte for
//! byte, with the deliberate-error controls V6 names (output, textures,
//! constants), so a difference at either of V5's and V6's sites is caught
//! before a recorder trusts them ([ADR 0052], the G5 image rule on larp).
//!
//! Behind `LARP_V21B_COMPARE=1`, off by default. With the switch off every
//! entry point returns before it does anything. With it on, nothing arms
//! until the pass call sites are known: [`V5_SITE`] and [`V6_SITE`] are
//! `None`, so [`arm`] refuses and the module only counts and reports.
//!
//! The comparison is a pure function ([`compare`]) so it is unit-tested
//! without a device; the wiring that captures the two outputs through
//! `passrec` is the part the machine-A smoke exercises. The `report()` line
//! is **our own** `v21b compare` shape (`issued`/`compared`/`same`/
//! `differing`/`failed`/`controls`/`caught`/`frames`), with the controls also
//! broken out per kind (`output a/b, texel c/d, constant e/f`, caught over
//! issued) because V6's rule is "each control caught" and a bare total cannot
//! say which one failed. It is not yet a line `tools/measure/compare_acceptance.py`
//! reads: that reader keys on V5's `exact same-list … native=` summary and
//! V6's `v6 Compare: … issued …` regex, which track fields (`native_refused`,
//! `untouched_texels`) this module does not have. Teaching the reader this
//! line, or reshaping ours to one of the two, is a follow-up when the wiring
//! lands and there is a real run to parse.

use std::ffi::OsStr;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// The switch that turns the comparator on.
pub const SWITCH: &str = "LARP_V21B_COMPARE";

/// The title's V5 site (one compute dispatch) as an RVA of the build. Not
/// known yet, so [`arm`] refuses and nothing is captured here.
pub const V5_SITE: Option<u32> = None;

/// The title's V6 site (one graphics draw) as an RVA of the build. Not known
/// yet, so [`arm`] refuses and nothing is captured here.
pub const V6_SITE: Option<u32> = None;

/// Whether the comparator is on. Off, nothing below is reached past this.
#[inline]
pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| switch_is_on(std::env::var_os(SWITCH).as_deref()))
}

fn switch_is_on(value: Option<&OsStr>) -> bool {
    value.and_then(|v| v.to_str()) == Some("1")
}

/// Which site a comparison is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Site {
    /// One compute dispatch (V5's site).
    V5,
    /// One graphics draw (V6's site).
    V6,
}

impl Site {
    /// The site word in a log line: `v5` or `v6`.
    fn word(self) -> &'static str {
        match self {
            Site::V5 => "v5",
            Site::V6 => "v6",
        }
    }

    /// This site's slot in the per-site counter arrays.
    fn index(self) -> usize {
        match self {
            Site::V5 => 0,
            Site::V6 => 1,
        }
    }

    /// The call site's RVA, if known.
    fn rva(self) -> Option<u32> {
        match self {
            Site::V5 => V5_SITE,
            Site::V6 => V6_SITE,
        }
    }
}

/// What a deliberate-error control is meant to corrupt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    /// The whole output changed: the comparator must report a mismatch.
    WrongOutput,
    /// One texel of the output changed.
    WrongTexel,
    /// One constant the pass reads changed.
    WrongConstant,
}

impl Control {
    /// The control's word in the log.
    fn word(self) -> &'static str {
        match self {
            Control::WrongOutput => "output",
            Control::WrongTexel => "texel",
            Control::WrongConstant => "constant",
        }
    }

    /// This control's slot in a per-control counter array.
    fn index(self) -> usize {
        match self {
            Control::WrongOutput => 0,
            Control::WrongTexel => 1,
            Control::WrongConstant => 2,
        }
    }
}

/// The verdict of one comparison.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Compared {
    /// Both runs produced identical bytes.
    Same,
    /// The two runs differ, at the first differing byte.
    Mismatch { at: usize, left: u8, right: u8 },
    /// The two outputs are different lengths, so they cannot be identical.
    Length { left: usize, right: usize },
}

/// Compares two outputs byte for byte. Pure, so it is tested without a device.
///
/// `Same` only when the lengths match and every byte matches; the first
/// difference is reported so a `warn!` line names it, which is what makes a
/// mismatch reconstructible from the log.
pub fn compare(left: &[u8], right: &[u8]) -> Compared {
    if left.len() != right.len() {
        return Compared::Length {
            left: left.len(),
            right: right.len(),
        };
    }
    for (at, (&l, &r)) in left.iter().zip(right.iter()).enumerate() {
        if l != r {
            return Compared::Mismatch {
                at,
                left: l,
                right: r,
            };
        }
    }
    Compared::Same
}

/// Whether a corrupted pair was caught: a deliberate corruption must always be
/// seen (`Mismatch` or `Length`), never read as `Same`. The same for every
/// control (output, texel, constant) — each corrupts the output, so each
/// expects a difference.
pub fn control_caught(outcome: Compared) -> bool {
    !matches!(outcome, Compared::Same)
}

/// This site's counters, as atomics so `counted` takes no lock on the frame
/// path (switch on only).
struct Counters {
    /// Every comparison attempted, including a failed capture (an attempt with
    /// no bytes). [`report`] prints `compared = issued - failed`, so a failure
    /// is an attempt but not a comparison: the floor N is checked against the
    /// pairs whose bytes were actually compared.
    issued: AtomicU64,
    /// Comparisons whose capture failed (no bytes), a subset of `issued`.
    failed: AtomicU64,
    /// Comparisons that ended `Same`.
    same: AtomicU64,
    /// Comparisons that ended `Mismatch` or `Length`.
    differing: AtomicU64,
    /// Deliberate-error controls, one slot per `Control` (`Control::index`):
    /// how many were issued and how many were caught, so the acceptance line
    /// can report each kind rather than one sum. V6's rule is "each control
    /// caught": a sum would let a run that caught one of the three read like
    /// one that caught all three.
    controls: [AtomicU64; 3],
    controls_caught: [AtomicU64; 3],
}

/// One set of counters per site (`Site::index`), so a V6 result never prints
/// under `site=v5`.
static COUNTERS: [Counters; 2] = [Counters::new(), Counters::new()];

impl Counters {
    const fn new() -> Self {
        Counters {
            issued: AtomicU64::new(0),
            failed: AtomicU64::new(0),
            same: AtomicU64::new(0),
            differing: AtomicU64::new(0),
            controls: [const { AtomicU64::new(0) }; 3],
            controls_caught: [const { AtomicU64::new(0) }; 3],
        }
    }
}

static FRAMES: AtomicU64 = AtomicU64::new(0);

/// Records one comparison of a site's two outputs. Off, returns at once.
pub fn counted(site: Site, left: Option<&[u8]>, right: Option<&[u8]>) -> Option<Compared> {
    if !on() {
        return None;
    }
    count_on(site, left, right)
}

/// The counting itself, without the switch check, so a test can drive it with
/// the switch off (the env is a `OnceLock`, not settable in a test).
fn count_on(site: Site, left: Option<&[u8]>, right: Option<&[u8]>) -> Option<Compared> {
    let c = &COUNTERS[site.index()];
    // An attempt is issued whether or not the capture produced bytes.
    c.issued.fetch_add(1, Relaxed);
    let (Some(left), Some(right)) = (left, right) else {
        c.failed.fetch_add(1, Relaxed);
        return None;
    };
    let outcome = compare(left, right);
    match outcome {
        Compared::Same => {
            c.same.fetch_add(1, Relaxed);
        }
        Compared::Mismatch { at, left, right } => {
            c.differing.fetch_add(1, Relaxed);
            tracing::warn!(
                site = site.word(),
                at,
                left = format_args!("{left:#04x}"),
                right = format_args!("{right:#04x}"),
                "v21b compare: mismatch at the first differing byte"
            );
        }
        Compared::Length { left, right } => {
            c.differing.fetch_add(1, Relaxed);
            tracing::warn!(
                site = site.word(),
                left,
                right,
                "v21b compare: outputs differ in length"
            );
        }
    }
    Some(outcome)
}

/// Records one deliberate-error control at `site`: `control` says what was
/// corrupted, so a log line or a counter names which one failed. A control
/// passes only when `corrupted` differs, so a comparator that always says
/// `Same` fails it.
///
/// It takes the [`Control`] it is for because V6's acceptance rule is "each
/// control caught", not "some control caught": without the word the counter
/// cannot tell `wrong output` from `wrong texel` from `wrong constant`, and a
/// run that caught one of the three would read the same as one that caught
/// all three.
pub fn counted_control(site: Site, control: Control, corrupted: Compared) -> bool {
    if !on() {
        return false;
    }
    count_control_on(site, control, corrupted)
}

/// The counting itself, without the switch check, so a test can drive it with
/// the switch off (the env is a `OnceLock`, not settable in a test).
fn count_control_on(site: Site, control: Control, corrupted: Compared) -> bool {
    let c = &COUNTERS[site.index()];
    let i = control.index();
    c.controls[i].fetch_add(1, Relaxed);
    let caught = control_caught(corrupted);
    if caught {
        c.controls_caught[i].fetch_add(1, Relaxed);
    } else {
        tracing::warn!(
            site = site.word(),
            control = control.word(),
            "v21b compare: a deliberate-error control was not caught (the comparator read a corrupted output as same)"
        );
    }
    caught
}

/// Counts one presented frame: the line divides comparisons by it.
pub fn end_frame() {
    if on() {
        FRAMES.fetch_add(1, Relaxed);
    }
}

/// Zeroes one site's counters, so the next report is "since the last reset".
pub fn reset(site: Site) {
    let c = &COUNTERS[site.index()];
    for a in [&c.issued, &c.failed, &c.same, &c.differing] {
        a.store(0, Relaxed);
    }
    for a in c.controls.iter().chain(c.controls_caught.iter()) {
        a.store(0, Relaxed);
    }
}

/// Each site's controls, caught/issued per kind, for the report line.
///
/// V6's rule is "each control caught", so the line names each kind separately:
/// a bare total ("caught 2") cannot say *which* of the three failed, which is
/// the one thing a person reading the log needs.
fn control_summary(site: Site) -> String {
    let c = &COUNTERS[site.index()];
    [
        Control::WrongOutput,
        Control::WrongTexel,
        Control::WrongConstant,
    ]
    .map(|control| {
        let i = control.index();
        format!(
            "{} {}/{}",
            control.word(),
            c.controls_caught[i].load(Relaxed),
            c.controls[i].load(Relaxed)
        )
    })
    .join(", ")
}

/// The acceptance line (our own `v21b compare` shape) for one site, when its
/// comparison window ends. Off, prints nothing.
pub fn report(site: Site) {
    if !on() {
        return;
    }
    let frames = FRAMES.load(Relaxed);
    let c = &COUNTERS[site.index()];
    let (issued, failed, same, differing) = (
        c.issued.load(Relaxed),
        c.failed.load(Relaxed),
        c.same.load(Relaxed),
        c.differing.load(Relaxed),
    );
    let controls: u64 = c.controls.iter().map(|a| a.load(Relaxed)).sum();
    let caught: u64 = c.controls_caught.iter().map(|a| a.load(Relaxed)).sum();
    let each = control_summary(site);
    // `compared` is the pairs actually compared (both runs produced bytes), the
    // number the floor N and the "differing = 0" rule are checked against; a
    // failed capture is `issued` minus `compared`, so a run where every capture
    // fails shows `compared 0`, not a floor-meeting figure.
    let compared = issued.saturating_sub(failed);
    tracing::info!(
        site = site.word(),
        issued,
        compared,
        same,
        differing,
        failed,
        controls,
        controls_caught = caught,
        frames,
        "v21b compare: {} compare: issued {}, compared {}, same {}, differing {}, failed {}; controls {}, caught {} ({}); over {} frames",
        site.word(),
        issued,
        compared,
        same,
        differing,
        failed,
        controls,
        caught,
        each,
        frames,
    );
}

/// Decides whether the comparator arms at a site. Off, returns `false`. With
/// the site unknown it logs that and returns `false`, hooking nothing.
pub fn arm(site: Site) -> bool {
    arm_with(on(), site, site.rva())
}

fn arm_with(on: bool, site: Site, rva: Option<u32>) -> bool {
    if !on {
        return false;
    }
    match rva {
        None => {
            tracing::info!(
                site = site.word(),
                "v21b compare: no call site known for this site, nothing armed (the probe names it first)"
            );
            false
        }
        Some(_) => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switch_is_on_only_for_one() {
        assert!(!switch_is_on(None));
        assert!(!switch_is_on(Some(OsStr::new("0"))));
        assert!(!switch_is_on(Some(OsStr::new("on"))));
        assert!(!switch_is_on(Some(OsStr::new(""))));
        assert!(switch_is_on(Some(OsStr::new("1"))));
    }

    #[test]
    fn identical_outputs_are_same() {
        assert_eq!(compare(b"abcd", b"abcd"), Compared::Same);
        assert_eq!(compare(b"", b""), Compared::Same);
    }

    #[test]
    fn the_first_differing_byte_is_reported() {
        assert_eq!(
            compare(b"abcd", b"abXd"),
            Compared::Mismatch {
                at: 2,
                left: b'c',
                right: b'X'
            }
        );
    }

    #[test]
    fn different_lengths_are_not_same() {
        assert_eq!(
            compare(b"abc", b"abcd"),
            Compared::Length { left: 3, right: 4 }
        );
    }

    #[test]
    fn a_control_is_caught_only_when_the_comparator_reports_a_difference() {
        for _control in [
            Control::WrongOutput,
            Control::WrongTexel,
            Control::WrongConstant,
        ] {
            // A corrupted output that differs is caught.
            assert!(control_caught(Compared::Mismatch {
                at: 0,
                left: 0,
                right: 1
            }));
            // A corrupted output that read as same was not caught: the control fails.
            assert!(!control_caught(Compared::Same));
            // A corrupted pair that came back a different length is a
            // difference too: it must never count as `Same`, or a control that
            // resized its output would pass unseen.
            assert!(control_caught(Compared::Length { left: 3, right: 4 }));
        }
    }

    #[test]
    fn the_report_line_names_each_control() {
        // The line is only useful if a reader can see *which* control failed:
        // `each_control_is_counted_in_its_own_slot` proves the slots, this
        // proves the text the operator actually reads renders them.
        let _g = counter_lock();
        reset(Site::V5);
        let diff = Compared::Mismatch {
            at: 0,
            left: 0,
            right: 1,
        };
        count_control_on(Site::V5, Control::WrongOutput, diff);
        count_control_on(Site::V5, Control::WrongTexel, Compared::Same);
        count_control_on(Site::V5, Control::WrongConstant, diff);
        assert_eq!(
            control_summary(Site::V5),
            "output 1/1, texel 0/1, constant 1/1"
        );
        reset(Site::V5);
    }

    #[test]
    fn each_control_is_counted_in_its_own_slot() {
        // V6's rule is "each deliberate-error control caught", so catching one
        // of the three must not read like catching all three. This fails if
        // `count_control_on` stops using `control.index()`.
        let _g = counter_lock();
        reset(Site::V5);
        let diff = Compared::Mismatch {
            at: 0,
            left: 0,
            right: 1,
        };
        assert!(count_control_on(Site::V5, Control::WrongOutput, diff));
        assert!(!count_control_on(
            Site::V5,
            Control::WrongTexel,
            Compared::Same
        ));
        assert!(count_control_on(Site::V5, Control::WrongConstant, diff));
        let c = &COUNTERS[Site::V5.index()];
        let issued: Vec<u64> = c.controls.iter().map(|a| a.load(Relaxed)).collect();
        let caught: Vec<u64> = c.controls_caught.iter().map(|a| a.load(Relaxed)).collect();
        assert_eq!(issued, vec![1, 1, 1], "one issued per kind");
        assert_eq!(caught, vec![1, 0, 1], "texel was the one not caught");
        // The other half of the change: reset must zero all six slots. Without
        // this a `reset` that drops the trailing slots (say `.take(1)` on the
        // chain) passes every test, and the next window's line carries stale
        // texel and constant counts.
        reset(Site::V5);
        let c = &COUNTERS[Site::V5.index()];
        let after: Vec<u64> = c
            .controls
            .iter()
            .chain(c.controls_caught.iter())
            .map(|a| a.load(Relaxed))
            .collect();
        assert_eq!(after, vec![0; 6], "reset zeroes every control slot");
        // And the per-site split: a V5 count must leave V6's slots alone.
        let v6 = &COUNTERS[Site::V6.index()];
        let v6_before: Vec<u64> = v6
            .controls
            .iter()
            .chain(v6.controls_caught.iter())
            .map(|a| a.load(Relaxed))
            .collect();
        count_control_on(Site::V5, Control::WrongOutput, diff);
        let v6_after: Vec<u64> = v6
            .controls
            .iter()
            .chain(v6.controls_caught.iter())
            .map(|a| a.load(Relaxed))
            .collect();
        assert_eq!(v6_before, v6_after, "a V5 count never moves V6's slots");
        reset(Site::V5);
    }

    #[test]
    fn arm_refuses_off_and_unknown_sites() {
        assert!(!arm_with(false, Site::V5, None));
        assert!(!arm_with(false, Site::V5, Some(0)));
        assert!(!arm_with(true, Site::V5, None));
        assert!(!arm_with(true, Site::V6, None));
        assert!(arm_with(true, Site::V5, Some(0x1234)));
    }

    // The counters are global; these tests serialize on one lock so they do not
    // interleave, and reset their two sites before and after.
    fn counter_lock() -> std::sync::MutexGuard<'static, ()> {
        static L: std::sync::Mutex<()> = std::sync::Mutex::new(());
        L.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn snap(site: Site) -> (u64, u64, u64, u64, u64, u64) {
        let c = &COUNTERS[site.index()];
        (
            c.issued.load(Relaxed),
            c.failed.load(Relaxed),
            c.same.load(Relaxed),
            c.differing.load(Relaxed),
            c.controls.iter().map(|a| a.load(Relaxed)).sum(),
            c.controls_caught.iter().map(|a| a.load(Relaxed)).sum(),
        )
    }

    #[test]
    fn a_v6_mismatch_does_not_count_at_the_v5_site() {
        let _g = counter_lock();
        reset(Site::V5);
        reset(Site::V6);
        // A mismatch at V6, via the same path `counted` uses when on.
        count_on(Site::V6, Some(b"abcd"), Some(b"abXd"));
        let v5 = snap(Site::V5);
        let v6 = snap(Site::V6);
        assert_eq!(v5, (0, 0, 0, 0, 0, 0), "the V5 site must stay untouched");
        assert_eq!(v6.3, 1, "the V6 site counts the mismatch");
        reset(Site::V6);
    }

    #[test]
    fn a_failed_capture_is_issued_but_not_compared() {
        let _g = counter_lock();
        reset(Site::V5);
        // Two compared pairs and one failed capture: issued is 3 (every
        // attempt), compared is 2 (the pairs whose bytes were compared), so a
        // run whose captures all fail shows compared 0, not a floor figure.
        count_on(Site::V5, Some(b"abcd"), Some(b"abcd"));
        count_on(Site::V5, Some(b"wxyz"), Some(b"wxyz"));
        count_on(Site::V5, None, None);
        let (issued, failed, ..) = snap(Site::V5);
        assert_eq!(issued, 3, "every attempt is issued, the failure included");
        assert_eq!(failed, 1, "and the failure is counted failed");
        assert_eq!(issued - failed, 2, "compared excludes the failure");
        reset(Site::V5);
    }
}
