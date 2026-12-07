//! V21b image comparator on larp (porto#620, V6's part 1 for both sites).
//!
//! Runs a pass twice by larp's own path and compares the two outputs byte for
//! byte, with the deliberate-error controls V6 names (output, textures,
//! constants), so a difference at either of V5's and V6's sites is caught
//! before a recorder trusts them ([ADR 0052], the G5 image rule on larp).
//!
//! Behind `LARP_V21B_COMPARE=1`, off by default. With the switch off every
//! entry point returns before it does anything, and nothing is installed or
//! allocated. With it on, [`V5_SITE`] and [`V6_SITE`] arm via the shared V21c
//! and V21d call-site hooks (one patch per site) after verifying the reference
//! build's site bytes, running each pass twice and capturing both outputs
//! through `v21b_readback` (compiled in both release and diagnostics builds)
//! for fence-gated byte comparison.
//!
//! The comparison is a pure function ([`compare`]) so it is unit-tested
//! without a device; the wiring that captures the two outputs through
//! `v21b_readback` is the part the machine-A smoke exercises. The `report()` line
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

use std::cell::Cell;
use std::collections::VecDeque;
use std::ffi::OsStr;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

/// The switch that turns the comparator on.
pub const SWITCH: &str = "LARP_V21B_COMPARE";

/// The title's V5 site (one compute dispatch) as an RVA of build 1.0.2.1,
/// shared with V21c's probe ([`crate::v21c::CALL_SITE_RVA`]).
pub const V5_SITE: Option<u32> = Some(crate::v21c::CALL_SITE_RVA);

/// The title's V6 site (one graphics draw) as an RVA of build 1.0.2.1,
/// shared with V21d's probe ([`crate::v21d::CALL_SITE_RVA`]).
pub const V6_SITE: Option<u32> = Some(crate::v21d::CALL_SITE_RVA);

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

/// Why a compared pass execution was skipped rather than captured.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkipReason {
    /// No bound UAV buffer, UAV texture, or render target was found.
    NoOutput,
    /// Output footprint was 0 bytes or exceeded the staging cap.
    SizeOutOfRange,
    /// Pending capture queue was at `MAX_PENDING_CAPTURES`.
    QueueFull,
    /// D3D12 readback staging buffer allocation or host lookup failed.
    AllocFailed,
    /// Mapping a completed readback buffer failed.
    MapFailed,
}

impl SkipReason {
    fn index(self) -> usize {
        match self {
            SkipReason::NoOutput => 0,
            SkipReason::SizeOutOfRange => 1,
            SkipReason::QueueFull => 2,
            SkipReason::AllocFailed => 3,
            SkipReason::MapFailed => 4,
        }
    }

    fn word(self) -> &'static str {
        match self {
            SkipReason::NoOutput => "no_output",
            SkipReason::SizeOutOfRange => "size_cap",
            SkipReason::QueueFull => "queue_full",
            SkipReason::AllocFailed => "alloc_fail",
            SkipReason::MapFailed => "map_fail",
        }
    }
}

/// Why one output of a capture was not read back (the capture goes on with
/// its other outputs). Counted per run, so a pass whose output is skipped in
/// both runs adds two.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputSkip {
    /// A multisampled texture, or a texture of buffer dimension.
    Unsupported,
    /// A zero footprint, or one over the per-output cap (4 MiB).
    SizeCap,
    /// Past the per-capture cap of outputs (8).
    OverCap,
    /// A UAV buffer whose address is not inside the host copy it resolved to.
    NoCopy,
}

impl OutputSkip {
    const ALL: [OutputSkip; 4] = [
        OutputSkip::Unsupported,
        OutputSkip::SizeCap,
        OutputSkip::OverCap,
        OutputSkip::NoCopy,
    ];

    fn index(self) -> usize {
        match self {
            OutputSkip::Unsupported => 0,
            OutputSkip::SizeCap => 1,
            OutputSkip::OverCap => 2,
            OutputSkip::NoCopy => 3,
        }
    }

    fn word(self) -> &'static str {
        match self {
            OutputSkip::Unsupported => "unsupported",
            OutputSkip::SizeCap => "size_cap",
            OutputSkip::OverCap => "over_cap",
            OutputSkip::NoCopy => "no_copy",
        }
    }
}

/// This site's counters, as atomics so `counted` takes no lock on the frame
/// path (switch on only).
struct Counters {
    /// Hook invocations reaching this site while armed (even if no GPU capture
    /// is issued), so a log with `issued 0` immediately distinguishes "hook
    /// never called" from "called but skipped".
    hook_calls: AtomicU64,
    /// Number of `v21b_readback::capture_after` calls that got past
    /// `active_run()` for this site, so `hook_calls > 0, reached 0` immediately
    /// identifies an early return before `Dispatch`/`DrawInstanced` on the
    /// calling thread.
    reached: AtomicU64,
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
    /// Skip counts by [`SkipReason`], reported alongside `issued`/`compared`.
    skips: [AtomicU64; 5],
    /// Output pairs compared inside the compared captures (a pass that writes
    /// two UAVs adds two per capture), and those that differed, so a pass
    /// whose second output is wrong shows it even though the capture already
    /// counts as differing.
    outputs: AtomicU64,
    outputs_differing: AtomicU64,
    /// Outputs not read back, by [`OutputSkip`], so an output the comparison
    /// does not see is never silent.
    output_skips: [AtomicU64; 4],
}

/// One set of counters per site (`Site::index`), so a V6 result never prints
/// under `site=v5`.
static COUNTERS: [Counters; 2] = [Counters::new(), Counters::new()];

impl Counters {
    const fn new() -> Self {
        Counters {
            hook_calls: AtomicU64::new(0),
            reached: AtomicU64::new(0),
            issued: AtomicU64::new(0),
            failed: AtomicU64::new(0),
            same: AtomicU64::new(0),
            differing: AtomicU64::new(0),
            controls: [const { AtomicU64::new(0) }; 3],
            controls_caught: [const { AtomicU64::new(0) }; 3],
            skips: [const { AtomicU64::new(0) }; 5],
            outputs: AtomicU64::new(0),
            outputs_differing: AtomicU64::new(0),
            output_skips: [const { AtomicU64::new(0) }; 4],
        }
    }
}

/// Counts one armed hook invocation at `site`. Off, does nothing.
#[inline]
pub fn note_hook_call(site: Site) {
    if on() {
        COUNTERS[site.index()].hook_calls.fetch_add(1, Relaxed);
    }
}

/// Counts one `v21b_readback::capture_after` entry that got past `active_run()`
/// for `site`. Off, does nothing.
#[inline]
pub fn note_reached(site: Site) {
    if on() {
        COUNTERS[site.index()].reached.fetch_add(1, Relaxed);
    }
}

/// Counts one output at `site` that was not read back, with its reason. Off,
/// does nothing.
#[inline]
pub fn note_output_skip(site: Site, reason: OutputSkip) {
    if on() {
        COUNTERS[site.index()].output_skips[reason.index()].fetch_add(1, Relaxed);
    }
}

/// Counts a skipped capture at `site` with its reason. Off, does nothing.
#[inline]
pub fn note_skip(site: Site, reason: SkipReason) {
    if on() {
        COUNTERS[site.index()].skips[reason.index()].fetch_add(1, Relaxed);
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
    let outcome = match (left, right) {
        (Some(left), Some(right)) => Some(compare(left, right)),
        _ => None,
    };
    tally(site, outcome)
}

/// The verdict of a capture of several outputs (every UAV a pass writes, in
/// the order both runs collect them), with how many output pairs were compared
/// and how many differed. Pure, so it is tested without a device.
///
/// The capture is `Same` only when both runs have the same number of outputs
/// and every pair is identical. A `Mismatch` reports its byte offset counted
/// over the outputs laid end to end, so `at` past the first output's length
/// names a later output. Different output counts are a `Length` of the two
/// counts, and every unpaired output counts as differing.
pub fn compare_outputs(left: &[Vec<u8>], right: &[Vec<u8>]) -> (Compared, u64, u64) {
    let pairs = left.len().min(right.len());
    let mut first: Option<Compared> = None;
    let mut differing = left.len().abs_diff(right.len()) as u64;
    let mut offset = 0usize;
    for (l, r) in left.iter().zip(right) {
        let outcome = compare(l, r);
        if outcome != Compared::Same {
            differing += 1;
            if first.is_none() {
                first = Some(match outcome {
                    Compared::Mismatch { at, left, right } => Compared::Mismatch {
                        at: offset + at,
                        left,
                        right,
                    },
                    other => other,
                });
            }
        }
        offset += l.len();
    }
    let verdict = if left.len() != right.len() {
        Compared::Length {
            left: left.len(),
            right: right.len(),
        }
    } else {
        first.unwrap_or(Compared::Same)
    };
    (verdict, pairs as u64, differing)
}

/// Records one comparison of a site's two captures, each a list of outputs
/// ([`compare_outputs`]). `None` is a capture that produced no bytes. Off,
/// returns at once.
pub fn counted_outputs(
    site: Site,
    left: Option<&[Vec<u8>]>,
    right: Option<&[Vec<u8>]>,
) -> Option<Compared> {
    if !on() {
        return None;
    }
    count_outputs_on(site, left, right)
}

fn count_outputs_on(
    site: Site,
    left: Option<&[Vec<u8>]>,
    right: Option<&[Vec<u8>]>,
) -> Option<Compared> {
    let outcome = match (left, right) {
        (Some(left), Some(right)) => {
            let (verdict, pairs, differing) = compare_outputs(left, right);
            let c = &COUNTERS[site.index()];
            c.outputs.fetch_add(pairs, Relaxed);
            c.outputs_differing.fetch_add(differing, Relaxed);
            Some(verdict)
        }
        _ => None,
    };
    tally(site, outcome)
}

/// Counts one comparison's verdict (`None`: the capture failed).
fn tally(site: Site, outcome: Option<Compared>) -> Option<Compared> {
    let c = &COUNTERS[site.index()];
    // An attempt is issued whether or not the capture produced bytes.
    c.issued.fetch_add(1, Relaxed);
    let Some(outcome) = outcome else {
        c.failed.fetch_add(1, Relaxed);
        return None;
    };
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

/// Counts one presented frame and drains completed GPU readback pairs.
pub fn end_frame() {
    if on() {
        FRAMES.fetch_add(1, Relaxed);
        crate::v21b_readback::drain_completed(crate::host::finished());
    }
}

/// Zeroes one site's counters, so the next report is "since the last reset".
pub fn reset(site: Site) {
    let c = &COUNTERS[site.index()];
    for a in [
        &c.hook_calls,
        &c.reached,
        &c.issued,
        &c.failed,
        &c.same,
        &c.differing,
        &c.outputs,
        &c.outputs_differing,
    ] {
        a.store(0, Relaxed);
    }
    for a in c
        .controls
        .iter()
        .chain(c.controls_caught.iter())
        .chain(c.skips.iter())
        .chain(c.output_skips.iter())
    {
        a.store(0, Relaxed);
    }
}

fn output_skip_summary(site: Site) -> String {
    let c = &COUNTERS[site.index()];
    OutputSkip::ALL
        .map(|r| format!("{} {}", r.word(), c.output_skips[r.index()].load(Relaxed)))
        .join(", ")
}

fn skip_summary(site: Site) -> String {
    let c = &COUNTERS[site.index()];
    [
        SkipReason::NoOutput,
        SkipReason::SizeOutOfRange,
        SkipReason::QueueFull,
        SkipReason::AllocFailed,
        SkipReason::MapFailed,
    ]
    .map(|r| format!("{} {}", r.word(), c.skips[r.index()].load(Relaxed)))
    .join(", ")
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
    let (hook_calls, reached, issued, failed, same, differing) = (
        c.hook_calls.load(Relaxed),
        c.reached.load(Relaxed),
        c.issued.load(Relaxed),
        c.failed.load(Relaxed),
        c.same.load(Relaxed),
        c.differing.load(Relaxed),
    );
    let controls: u64 = c.controls.iter().map(|a| a.load(Relaxed)).sum();
    let caught: u64 = c.controls_caught.iter().map(|a| a.load(Relaxed)).sum();
    let each = control_summary(site);
    let skips = skip_summary(site);
    let (outputs, outputs_differing) = (c.outputs.load(Relaxed), c.outputs_differing.load(Relaxed));
    let outputs_skipped = output_skip_summary(site);
    // `compared` is the pairs actually compared (both runs produced bytes), the
    // number the floor N and the "differing = 0" rule are checked against; a
    // failed capture is `issued` minus `compared`, so a run where every capture
    // fails shows `compared 0`, not a floor-meeting figure.
    let compared = issued.saturating_sub(failed);
    tracing::info!(
        site = site.word(),
        hook_calls,
        reached,
        issued,
        compared,
        same,
        differing,
        failed,
        controls,
        controls_caught = caught,
        outputs,
        outputs_differing,
        frames,
        "v21b compare: {} compare: hook_calls {}, reached {}, issued {}, compared {}, same {}, differing {}, failed {}; controls {}, caught {} ({}); outputs {}, outputs differing {}, outputs skipped ({}); skips ({}); over {} frames",
        site.word(),
        hook_calls,
        reached,
        issued,
        compared,
        same,
        differing,
        failed,
        controls,
        caught,
        each,
        outputs,
        outputs_differing,
        outputs_skipped,
        skips,
        frames,
    );
}

/// Which of the two compared executions of a pass is currently running on this
/// thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PassRun {
    /// First execution of the pass (reference output).
    First,
    /// Second execution of the pass (compared byte-for-byte against `First`).
    Second,
}

static ARMED: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];
static NEXT_CALL_SEQ: [AtomicU64; 2] = [AtomicU64::new(1), AtomicU64::new(1)];

thread_local! {
    static ACTIVE_RUN: Cell<Option<(Site, PassRun, u64)>> = const { Cell::new(None) };
}

/// Allocates a monotonically increasing per-site call sequence number so
/// `PassRun::First` and `PassRun::Second` from the same hook invocation pair
/// strictly by call identity rather than arrival order.
#[inline]
pub fn next_call_seq(site: Site) -> u64 {
    NEXT_CALL_SEQ[site.index()].fetch_add(1, Relaxed)
}

/// Marks a site as armed (hook placed after site-byte verification).
pub fn set_armed(site: Site, armed: bool) {
    ARMED[site.index()].store(armed, Relaxed);
}

/// Whether `site` is armed and running in this process.
#[inline]
pub fn is_armed(site: Site) -> bool {
    ARMED[site.index()].load(Relaxed)
}

/// Marks the start of one execution (`First` or `Second`) of `site` with call
/// sequence number `seq` on this thread. Off, does nothing.
#[inline]
pub fn enter_run(site: Site, run: PassRun, seq: u64) {
    if on() {
        enter_run_on(site, run, seq);
    }
}

fn enter_run_on(site: Site, run: PassRun, seq: u64) {
    ACTIVE_RUN.with(|cell| cell.set(Some((site, run, seq))));
}

/// Marks the end of the active comparison execution on this thread. Off, does
/// nothing.
#[inline]
pub fn leave_run() {
    if on() {
        leave_run_on();
    }
}

fn leave_run_on() {
    ACTIVE_RUN.with(|cell| cell.set(None));
}

/// The active `(Site, PassRun, seq)` on this thread, if inside a compared call.
///
/// Read at **command-record time** on the title/calling thread (inside
/// `State::dispatch` / `State::draw` via `v21b_readback::capture_after`) so
/// the recorded capture carries `(Site, PassRun, seq)` across to the GPU
/// readback drain, which reads the tag off the completed queue entry rather
/// than this thread-local.
#[inline]
pub fn active_run() -> Option<(Site, PassRun, u64)> {
    ACTIVE_RUN.with(Cell::get)
}

/// Exercises all three V6 deliberate-error control slots (`WrongOutput`,
/// `WrongTexel`, `WrongConstant`) on real GPU-readback `baseline` bytes by
/// feeding the comparator a copy with one field changed per control
/// (invert-all, flip-first, flip-last) and confirming it reports a mismatch.
/// Returns `true` only if every control slot records a caught mismatch.
pub fn run_controls(site: Site, baseline: &[u8]) -> bool {
    if !on() {
        return false;
    }
    run_controls_on(site, baseline)
}

fn run_controls_on(site: Site, baseline: &[u8]) -> bool {
    // 1. WrongOutput: invert every byte (or append a byte if empty).
    let wrong_output: Vec<u8> = if baseline.is_empty() {
        vec![0xFF]
    } else {
        baseline.iter().map(|b| !b).collect()
    };
    let c_out = count_control_on(site, Control::WrongOutput, compare(baseline, &wrong_output));

    // 2. WrongTexel: flip the first byte (or append a byte if empty).
    let mut wrong_texel = baseline.to_vec();
    if let Some(first) = wrong_texel.first_mut() {
        *first ^= 0x01;
    } else {
        wrong_texel.push(0x01);
    }
    let c_tex = count_control_on(site, Control::WrongTexel, compare(baseline, &wrong_texel));

    // 3. WrongConstant: flip the last byte (or append a different byte if empty).
    let mut wrong_const = baseline.to_vec();
    if let Some(last) = wrong_const.last_mut() {
        *last ^= 0x80;
    } else {
        wrong_const.push(0x80);
    }
    let c_const = count_control_on(site, Control::WrongConstant, compare(baseline, &wrong_const));

    c_out && c_tex && c_const
}

/// The three deliberate errors of [`run_controls`] on a capture of several
/// outputs, each a copy of `baseline` with one change: every byte of every
/// output inverted (an empty capture gets one output of one byte), the first
/// byte of the first output flipped, the last byte of the last output flipped
/// (an empty output gets a byte). Pure, so it is tested without a device.
pub fn corrupted_outputs(baseline: &[Vec<u8>]) -> [(Control, Vec<Vec<u8>>); 3] {
    let wrong_output: Vec<Vec<u8>> = if baseline.is_empty() {
        vec![vec![0xFF]]
    } else {
        baseline
            .iter()
            .map(|o| if o.is_empty() { vec![0xFF] } else { o.iter().map(|b| !b).collect() })
            .collect()
    };
    let mut wrong_texel = baseline.to_vec();
    match wrong_texel.first_mut() {
        Some(first) => match first.first_mut() {
            Some(byte) => *byte ^= 0x01,
            None => first.push(0x01),
        },
        None => wrong_texel.push(vec![0x01]),
    }
    let mut wrong_const = baseline.to_vec();
    match wrong_const.last_mut() {
        Some(last) => match last.last_mut() {
            Some(byte) => *byte ^= 0x80,
            None => last.push(0x80),
        },
        None => wrong_const.push(vec![0x80]),
    }
    [
        (Control::WrongOutput, wrong_output),
        (Control::WrongTexel, wrong_texel),
        (Control::WrongConstant, wrong_const),
    ]
}

/// [`run_controls`] for a capture of several outputs: each deliberate error
/// goes through [`compare_outputs`], the comparison the captures themselves go
/// through. Returns `true` only if every control is caught.
pub fn run_controls_outputs(site: Site, baseline: &[Vec<u8>]) -> bool {
    if !on() {
        return false;
    }
    corrupted_outputs(baseline)
        .into_iter()
        .map(|(control, corrupted)| {
            count_control_on(site, control, compare_outputs(baseline, &corrupted).0)
        })
        .fold(true, |all, caught| all && caught)
}

/// [`self_compare_ok`] for a capture of several outputs, through
/// [`compare_outputs`].
pub fn self_compare_outputs_ok(site: Site, copy_a: &[Vec<u8>], copy_b: &[Vec<u8>]) -> bool {
    let (outcome, _, differing) = compare_outputs(copy_a, copy_b);
    let ok = matches!(outcome, Compared::Same);
    if !ok {
        tracing::warn!(
            site = site.word(),
            outputs_a = copy_a.len(),
            outputs_b = copy_b.len(),
            differing,
            ?outcome,
            "v21b compare: two-copy self-compare control failed (readback/plumbing fault)"
        );
    }
    ok
}

/// Deliberate-identical control: compares two independent readback copies
/// (`copy_a`, `copy_b`) of the same execution's output and expects
/// `Compared::Same`. Paired with [`counted`], this separates a capture or
/// readback plumbing fault from pass non-idempotency on a first-compare
/// mismatch.
pub fn self_compare_ok(site: Site, copy_a: &[u8], copy_b: &[u8]) -> bool {
    let outcome = compare(copy_a, copy_b);
    let ok = matches!(outcome, Compared::Same);
    if !ok {
        tracing::warn!(
            site = site.word(),
            len_a = copy_a.len(),
            len_b = copy_b.len(),
            ?outcome,
            "v21b compare: two-copy self-compare control failed (readback/plumbing fault)"
        );
    }
    ok
}

/// Maximum pending GPU readback entries per queue before new captures are
/// refused to bound staging memory without dropping in-flight GPU resources.
pub const MAX_PENDING_CAPTURES: usize = 64;

/// Maximum completed-but-unmatched `PassRun::First` captures retained per site
/// before the oldest unmatched `First` is evicted as a failed capture (and its
/// staging buffers released).
pub const MAX_FIRST_READY: usize = 2;

/// A pending capture entry waiting for command-list submission and GPU fence
/// completion before its bytes are paired and compared.
#[derive(Debug)]
struct PendingCapture<T> {
    list_id: u64,
    site: Site,
    run: PassRun,
    seq: u64,
    ordinal: Option<u64>,
    payload: Option<T>,
}

/// Pure, device-free pairing queue for `(PassRun::First, PassRun::Second)` GPU
/// readback captures. Command-record time pushes entries tagged with
/// `(list_id, site, run, seq)`; submission stamps the host ordinal; frame
/// present drains completed pairs once `ordinal <= finished`, matching strictly
/// by `seq` so an orphaned `First` can neither leak staging buffers nor shift
/// later pairs.
#[derive(Debug)]
pub struct PairQueue<T> {
    pending: Vec<PendingCapture<T>>,
    first_ready: [VecDeque<(u64, Option<T>)>; 2],
}

impl<T> Default for PairQueue<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> PairQueue<T> {
    /// Creates an empty pairing queue.
    pub const fn new() -> Self {
        Self {
            pending: Vec::new(),
            first_ready: [VecDeque::new(), VecDeque::new()],
        }
    }

    /// Whether the queue has room for `run` without exceeding
    /// [`MAX_PENDING_CAPTURES`]. `PassRun::First` reserves two slots so a pair
    /// is never split by the cap between `First` and `Second`.
    pub fn has_room(&self, run: PassRun) -> bool {
        match run {
            PassRun::First => self.pending.len() + 2 <= MAX_PENDING_CAPTURES,
            PassRun::Second => self.pending.len() < MAX_PENDING_CAPTURES,
        }
    }

    /// Records a capture issued on `list_id` for `(site, run, seq)`. Returns
    /// `false` without evicting older in-flight captures if [`has_room`] is
    /// false.
    pub fn push(
        &mut self,
        list_id: u64,
        site: Site,
        run: PassRun,
        seq: u64,
        payload: Option<T>,
    ) -> bool {
        if !self.has_room(run) {
            return false;
        }
        self.pending.push(PendingCapture {
            list_id,
            site,
            run,
            seq,
            ordinal: None,
            payload,
        });
        true
    }

    /// Stamps all unsubmitted captures on `list_id` with host submission `ordinal`.
    pub fn mark_submitted(&mut self, list_id: u64, ordinal: u64) {
        for item in &mut self.pending {
            if item.list_id == list_id && item.ordinal.is_none() {
                item.ordinal = Some(ordinal);
            }
        }
    }

    /// Drains all `(First, Second)` pairs whose GPU work has completed
    /// (`ordinal <= finished`), matching strictly by call sequence number `seq`.
    /// Any `First` older than a completed `Second` of the same site, or pushed
    /// past [`MAX_FIRST_READY`], is dropped (releasing its staging buffers) and
    /// emitted as a failed capture `(site, None, None)`.
    pub fn drain_ready(&mut self, finished: u64) -> Vec<(Site, Option<T>, Option<T>)> {
        let mut ready = Vec::new();
        let mut keep = Vec::with_capacity(self.pending.len());
        for item in self.pending.drain(..) {
            if item.ordinal.is_some_and(|o| o <= finished) {
                let idx = item.site.index();
                match item.run {
                    PassRun::First => {
                        while self.first_ready[idx].len() >= MAX_FIRST_READY {
                            let _ = self.first_ready[idx].pop_front();
                            // Unmatched First evicted to keep staging memory bounded:
                            // count as a failed capture.
                            ready.push((item.site, None, None));
                        }
                        self.first_ready[idx].push_back((item.seq, item.payload));
                    }
                    PassRun::Second => {
                        // Drop any Firsts older than this Second as failed captures.
                        while self
                            .first_ready[idx]
                            .front()
                            .is_some_and(|(f_seq, _)| *f_seq < item.seq)
                        {
                            let _ = self.first_ready[idx].pop_front();
                            ready.push((item.site, None, None));
                        }
                        if self
                            .first_ready[idx]
                            .front()
                            .is_some_and(|(f_seq, _)| *f_seq == item.seq)
                        {
                            let (_, first) = self.first_ready[idx].pop_front().unwrap();
                            ready.push((item.site, first, item.payload));
                        } else {
                            // Second completed without a matching First of the same seq:
                            // count as failed capture without disturbing later Firsts.
                            ready.push((item.site, None, item.payload));
                        }
                    }
                }
            } else {
                keep.push(item);
            }
        }
        self.pending = keep;
        ready
    }

    /// Number of captures still awaiting submission or GPU completion.
    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    /// Number of completed `First` captures currently waiting for their `Second`
    /// at `site`.
    pub fn first_ready_len(&self, site: Site) -> usize {
        self.first_ready[site.index()].len()
    }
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
    fn every_output_is_compared_not_only_the_first() {
        let left = vec![b"abcd".to_vec(), b"wxyz".to_vec()];
        assert_eq!(compare_outputs(&left, &left.clone()), (Compared::Same, 2, 0));
        // V5's pass writes two UAVs: a wrong second output must be caught.
        let right = vec![b"abcd".to_vec(), b"wxQz".to_vec()];
        assert_eq!(
            compare_outputs(&left, &right),
            (
                Compared::Mismatch {
                    at: 6,
                    left: b'y',
                    right: b'Q'
                },
                2,
                1
            )
        );
    }

    #[test]
    fn every_control_on_a_list_of_outputs_is_caught_by_compare_outputs() {
        let baselines: [Vec<Vec<u8>>; 4] = [
            vec![b"abcd".to_vec(), b"wxyz".to_vec()],
            vec![Vec::new(), b"z".to_vec()],
            vec![Vec::new()],
            Vec::new(),
        ];
        for baseline in &baselines {
            for (control, corrupted) in corrupted_outputs(baseline) {
                assert!(
                    control_caught(compare_outputs(baseline, &corrupted).0),
                    "{control:?} not caught on {baseline:?}"
                );
            }
        }
        // The texel and constant controls touch the first and the last output.
        let [_, (_, texel), (_, constant)] = corrupted_outputs(&baselines[0]);
        assert_eq!(texel[1], baselines[0][1]);
        assert_ne!(texel[0], baselines[0][0]);
        assert_eq!(constant[0], baselines[0][0]);
        assert_ne!(constant[1], baselines[0][1]);
    }

    #[test]
    fn a_missing_output_is_not_same() {
        let left = vec![b"abcd".to_vec(), b"wxyz".to_vec()];
        let right = vec![b"abcd".to_vec()];
        assert_eq!(
            compare_outputs(&left, &right),
            (Compared::Length { left: 2, right: 1 }, 1, 1)
        );
        assert_eq!(compare_outputs(&[], &[]), (Compared::Same, 0, 0));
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

    #[test]
    fn v5_and_v6_sites_match_probe_rvas() {
        assert_eq!(V5_SITE, Some(crate::v21c::CALL_SITE_RVA));
        assert_eq!(V6_SITE, Some(crate::v21d::CALL_SITE_RVA));
        assert_eq!(Site::V5.rva(), Some(crate::v21c::CALL_SITE_RVA));
        assert_eq!(Site::V6.rva(), Some(crate::v21d::CALL_SITE_RVA));
    }

    #[test]
    fn enter_and_leave_run_track_active_pass() {
        assert_eq!(active_run(), None);
        enter_run_on(Site::V5, PassRun::First, 7);
        assert_eq!(active_run(), Some((Site::V5, PassRun::First, 7)));
        enter_run_on(Site::V5, PassRun::Second, 7);
        assert_eq!(active_run(), Some((Site::V5, PassRun::Second, 7)));
        leave_run_on();
        assert_eq!(active_run(), None);
    }

    #[test]
    fn armed_flags_are_independent_per_site() {
        let _g = counter_lock();
        set_armed(Site::V5, false);
        set_armed(Site::V6, false);
        set_armed(Site::V5, true);
        assert!(is_armed(Site::V5));
        assert!(!is_armed(Site::V6));
        set_armed(Site::V5, false);
    }

    #[test]
    fn run_controls_catches_all_three_controls_including_empty_output() {
        let _g = counter_lock();
        reset(Site::V5);
        assert!(run_controls_on(Site::V5, b"hello-pass"));
        assert_eq!(
            control_summary(Site::V5),
            "output 1/1, texel 1/1, constant 1/1"
        );
        assert!(run_controls_on(Site::V5, b""));
        assert_eq!(
            control_summary(Site::V5),
            "output 2/2, texel 2/2, constant 2/2"
        );
        reset(Site::V5);
    }

    #[test]
    fn self_compare_control_matches_identical_and_catches_differing_copies() {
        assert!(self_compare_ok(Site::V5, b"hello-pass", b"hello-pass"));
        assert!(self_compare_ok(Site::V5, b"", b""));
        assert!(self_compare_ok(Site::V6, &[0u8; 64], &[0u8; 64]));
        assert!(!self_compare_ok(Site::V5, b"hello-pass", b"hello-pasX"));
        assert!(!self_compare_ok(Site::V6, b"short", b"longer"));
    }

    #[test]
    fn pair_queue_pairs_completed_runs_per_site_and_preserves_failures() {
        let mut q: PairQueue<Vec<u8>> = PairQueue::new();
        assert!(q.push(10, Site::V5, PassRun::First, 1, Some(b"same".to_vec())));
        assert!(q.push(10, Site::V5, PassRun::Second, 1, Some(b"same".to_vec())));
        assert!(q.push(11, Site::V6, PassRun::First, 1, Some(b"v6-a".to_vec())));
        assert!(q.push(11, Site::V6, PassRun::Second, 1, None));

        // Before submission nothing drains.
        assert!(q.drain_ready(100).is_empty());
        assert_eq!(q.pending_len(), 4);

        // Submit list 10 at ordinal 5, list 11 at ordinal 9.
        q.mark_submitted(10, 5);
        q.mark_submitted(11, 9);

        // At finished=4, still waiting.
        assert!(q.drain_ready(4).is_empty());

        // At finished=5, only V5 drains; V6 stays pending.
        let r5 = q.drain_ready(5);
        assert_eq!(r5.len(), 1);
        assert_eq!(r5[0].0, Site::V5);
        assert_eq!(r5[0].1.as_deref(), Some(b"same".as_slice()));
        assert_eq!(r5[0].2.as_deref(), Some(b"same".as_slice()));
        assert_eq!(q.pending_len(), 2);

        // At finished=9, V6 drains with its None second capture preserved.
        let r9 = q.drain_ready(9);
        assert_eq!(r9.len(), 1);
        assert_eq!(r9[0].0, Site::V6);
        assert_eq!(r9[0].1.as_deref(), Some(b"v6-a".as_slice()));
        assert_eq!(r9[0].2, None);
        assert_eq!(q.pending_len(), 0);
    }

    #[test]
    fn pair_queue_preserves_fifo_order_when_two_firsts_complete_before_seconds() {
        let mut q: PairQueue<u8> = PairQueue::new();
        assert!(q.push(1, Site::V5, PassRun::First, 1, Some(10)));
        assert!(q.push(2, Site::V5, PassRun::First, 2, Some(20)));
        assert!(q.push(3, Site::V5, PassRun::Second, 1, Some(11)));
        assert!(q.push(4, Site::V5, PassRun::Second, 2, Some(21)));
        q.mark_submitted(1, 1);
        q.mark_submitted(2, 2);
        q.mark_submitted(3, 3);
        q.mark_submitted(4, 4);
        let drained = q.drain_ready(4);
        assert_eq!(
            drained,
            vec![
                (Site::V5, Some(10), Some(11)),
                (Site::V5, Some(20), Some(21)),
            ]
        );
    }

    #[test]
    fn pair_queue_evicts_unmatched_firsts_as_failed_and_stays_bounded() {
        // Case (a): Second never records anything (e.g. pass cannot run twice in place).
        // `first_ready` must stay capped at MAX_FIRST_READY (releasing old staging buffers)
        // and each evicted First must be reported as a failed capture `(site, None, None)`.
        let mut q: PairQueue<u64> = PairQueue::new();
        let total = 10u64;
        for seq in 1..=total {
            assert!(q.push(seq, Site::V5, PassRun::First, seq, Some(seq)));
            q.mark_submitted(seq, seq);
        }
        let drained = q.drain_ready(total);
        assert_eq!(q.first_ready_len(Site::V5), MAX_FIRST_READY);
        assert_eq!(drained.len(), total as usize - MAX_FIRST_READY);
        assert!(drained.iter().all(|p| *p == (Site::V5, None, None)));
    }

    #[test]
    fn pair_queue_refused_second_does_not_shift_later_pairs() {
        // Case (b): First of seq 1 has no Second, then seq 2 runs both First and Second.
        // Seq 1's First must be dropped as failed and seq 2's First must pair with seq 2's Second.
        let mut q: PairQueue<u64> = PairQueue::new();
        assert!(q.push(1, Site::V5, PassRun::First, 1, Some(100)));
        assert!(q.push(2, Site::V5, PassRun::First, 2, Some(200)));
        assert!(q.push(2, Site::V5, PassRun::Second, 2, Some(200)));
        q.mark_submitted(1, 1);
        q.mark_submitted(2, 2);
        let drained = q.drain_ready(2);
        assert_eq!(
            drained,
            vec![
                (Site::V5, None, None),
                (Site::V5, Some(200), Some(200)),
            ]
        );
        assert_eq!(q.first_ready_len(Site::V5), 0);
    }

    #[test]
    fn pair_queue_reserves_two_slots_for_first_and_never_evicts_inflight() {
        let mut q: PairQueue<u64> = PairQueue::new();
        // Fill 62 slots with 31 pairs; 2 slots remain, so one more First+Second fits.
        for pair in 0..(MAX_PENDING_CAPTURES / 2 - 1) {
            let seq = pair as u64 + 1;
            assert!(q.has_room(PassRun::First));
            assert!(q.push(seq, Site::V5, PassRun::First, seq, Some(seq)));
            assert!(q.has_room(PassRun::Second));
            assert!(q.push(seq, Site::V5, PassRun::Second, seq, Some(seq)));
            q.mark_submitted(seq, seq);
        }
        assert_eq!(q.pending_len(), MAX_PENDING_CAPTURES - 2);
        // One more First succeeds (uses slot 63), reserving slot 64 for its Second.
        let last_seq = (MAX_PENDING_CAPTURES / 2) as u64;
        assert!(q.has_room(PassRun::First));
        assert!(q.push(last_seq, Site::V5, PassRun::First, last_seq, Some(last_seq)));
        // At 63 pending, a NEW First is refused (would lack room for its Second),
        // while the matching Second for slot 64 is still accepted.
        assert!(!q.has_room(PassRun::First));
        assert!(!q.push(999, Site::V5, PassRun::First, 999, Some(999)));
        assert!(q.has_room(PassRun::Second));
        assert!(q.push(last_seq, Site::V5, PassRun::Second, last_seq, Some(last_seq)));
        assert_eq!(q.pending_len(), MAX_PENDING_CAPTURES);
        // Further pushes are refused without evicting entry 1.
        assert!(!q.push(1000, Site::V5, PassRun::Second, 1000, Some(1000)));
        q.mark_submitted(last_seq, last_seq);
        let pairs = q.drain_ready(1);
        assert_eq!(pairs, vec![(Site::V5, Some(1), Some(1))]);
    }
}
