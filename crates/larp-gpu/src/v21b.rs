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
//!
//! V42 (moesuito-dev/porto#745) adds a third site, [`Site::P25`]: phase 25
//! (cascade shadows 2), found by E28's phase tag (`LARP_E28_PHASE_TAG=1`), at
//! which larp's own translation of one depth-writing mesh or indirect call a
//! frame runs twice ([`p25_pick`], [`twice`]). Before the first run the call's
//! depth target (and its colour targets) are saved to twins on the same list,
//! and before the second run they are copied back, so both runs start from
//! the same bytes (`v21b_readback`). The depth target is an output, compared
//! byte for byte with the rest. Two controls act on the second run itself:
//! the call drawn with its depth comparison reversed ([`Control::WrongDepthFunc`])
//! and the call skipped ([`Control::SkippedDraw`]).

use std::cell::Cell;
use std::collections::VecDeque;
use std::ffi::OsStr;
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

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
    /// Phase 25's depth-writing mesh and indirect calls (V42), picked by
    /// E28's phase tag; no title address.
    P25,
}

/// How many sites there are (the per-site arrays' length).
const SITES: usize = 3;

impl Site {
    /// The site word in a log line: `v5`, `v6` or `p25`.
    fn word(self) -> &'static str {
        match self {
            Site::V5 => "v5",
            Site::V6 => "v6",
            Site::P25 => "p25",
        }
    }

    /// This site's slot in the per-site counter arrays.
    fn index(self) -> usize {
        match self {
            Site::V5 => 0,
            Site::V6 => 1,
            Site::P25 => 2,
        }
    }

    /// The call site's RVA, if known. Phase 25's site has none: it is the
    /// phase, found by its tag ([`p25_pick`]).
    fn rva(self) -> Option<u32> {
        match self {
            Site::V5 => V5_SITE,
            Site::V6 => V6_SITE,
            Site::P25 => None,
        }
    }
}

/// The kind of call a capture follows, as larp counts it: an
/// `ExecuteIndirect` is one call whatever its command count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Call {
    /// `Dispatch` (and `DispatchX`).
    Dispatch,
    /// `DrawInstanced`.
    Draw,
    /// `DispatchMesh`.
    Mesh,
    /// `ExecuteIndirect` with a one-argument signature of this kind (PC
    /// numbering: 0 draw, 1 indexed draw, 2 dispatch, 10 mesh dispatch).
    Indirect(u32),
}

/// The indirect argument kinds larp runs (`State::execute_indirect_in`).
const INDIRECT_DRAW: u32 = 0;
const INDIRECT_INDEXED: u32 = 1;
const INDIRECT_DISPATCH: u32 = 2;
const INDIRECT_MESH: u32 = 10;

/// What a capture after a call reads back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Capture {
    /// A compute call: its written views only, no targets.
    pub compute: bool,
    /// The bound colour targets are outputs.
    pub colour: bool,
    /// The bound depth target is an output (when the call writes it).
    pub depth: bool,
}

impl Call {
    /// The capture this call takes: a dispatch (or a compute-kind indirect
    /// execution) its written views; any graphics call its written views,
    /// its colour targets and its depth target.
    pub fn capture(self) -> Capture {
        let compute = self.compute();
        Capture {
            compute,
            colour: !compute,
            depth: !compute,
        }
    }

    /// A compute call (a dispatch, or an indirect dispatch).
    pub fn compute(self) -> bool {
        matches!(self, Call::Dispatch | Call::Indirect(INDIRECT_DISPATCH))
    }

    /// A graphics call larp runs (a draw, a mesh dispatch, or an indirect
    /// draw, indexed draw or mesh dispatch).
    pub fn graphics(self) -> bool {
        match self {
            Call::Draw | Call::Mesh => true,
            Call::Indirect(kind) => matches!(kind, INDIRECT_DRAW | INDIRECT_INDEXED | INDIRECT_MESH),
            Call::Dispatch => false,
        }
    }

    /// Whether the call's cover of its colour targets is known whole: a
    /// plain draw at V6's site is a full-target draw (V21d's poison is the
    /// check there); a mesh or indirect call's cover is not known.
    fn covers_whole(self) -> bool {
        matches!(self, Call::Draw)
    }

    /// The call's slot in the per-kind counters: dispatch, draw, mesh,
    /// indirect (a compute-kind indirect one counts as a dispatch).
    fn slot(self) -> usize {
        match self {
            Call::Dispatch | Call::Indirect(INDIRECT_DISPATCH) => 0,
            Call::Draw => 1,
            Call::Mesh => 2,
            Call::Indirect(_) => 3,
        }
    }
}

/// The per-kind slots' words in the report line.
const CALL_WORDS: [&str; 4] = ["dispatch", "draw", "mesh", "indirect"];

/// Whether a call needs its targets saved before its first run and restored
/// before its second (V42): a call that writes its depth target, and a
/// graphics call with colour targets whose cover is not known whole.
/// Nothing for a compute call, or a plain draw without depth (V6's, whose
/// whole-target cover V21d's poison checks).
pub fn needs_save(call: Call, writes_depth: bool, colour_targets: usize) -> bool {
    if !call.graphics() {
        return false;
    }
    writes_depth || (colour_targets > 0 && !call.covers_whole())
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
    /// V42, on the second run itself: the call drawn with a pipeline whose
    /// depth comparison is reversed ([`wrong_depth_func`]).
    WrongDepthFunc,
    /// V42, on the second run itself: the call not drawn. With the targets
    /// restored, a recorder that draws nothing leaves them as they were
    /// before the first run, which must differ.
    SkippedDraw,
}

/// How many control kinds there are (the per-control arrays' length).
const CONTROLS: usize = 5;

impl Control {
    const ALL: [Control; CONTROLS] = [
        Control::WrongOutput,
        Control::WrongTexel,
        Control::WrongConstant,
        Control::WrongDepthFunc,
        Control::SkippedDraw,
    ];

    /// The control's word in the log.
    fn word(self) -> &'static str {
        match self {
            Control::WrongOutput => "output",
            Control::WrongTexel => "texel",
            Control::WrongConstant => "constant",
            Control::WrongDepthFunc => "depth_func",
            Control::SkippedDraw => "skipped_draw",
        }
    }

    /// This control's slot in a per-control counter array.
    fn index(self) -> usize {
        match self {
            Control::WrongOutput => 0,
            Control::WrongTexel => 1,
            Control::WrongConstant => 2,
            Control::WrongDepthFunc => 3,
            Control::SkippedDraw => 4,
        }
    }

    /// A control that acts on the second run (rather than on a copy of the
    /// read-back bytes).
    fn on_second_run(self) -> bool {
        matches!(self, Control::WrongDepthFunc | Control::SkippedDraw)
    }
}

/// Which second-run control, if any, the compared call of sequence number
/// `seq` takes: one call in four is drawn skipped, one in four with its
/// depth comparison reversed, the other half are plain comparisons. Only a
/// call whose targets were saved takes one ([`twice`]).
pub fn control_for(seq: u64) -> Option<Control> {
    match seq % 4 {
        1 => Some(Control::SkippedDraw),
        3 => Some(Control::WrongDepthFunc),
        _ => None,
    }
}

/// The reversed depth comparison of `func` (a `D3D12_COMPARISON_FUNC`):
/// less and greater swap (with or without equal), equal and not-equal swap,
/// never and always swap. `None` for a value outside D3D12's eight.
pub fn wrong_depth_func(func: i32) -> Option<i32> {
    const NEVER: i32 = 1;
    const LESS: i32 = 2;
    const EQUAL: i32 = 3;
    const LESS_EQUAL: i32 = 4;
    const GREATER: i32 = 5;
    const NOT_EQUAL: i32 = 6;
    const GREATER_EQUAL: i32 = 7;
    const ALWAYS: i32 = 8;
    Some(match func {
        NEVER => ALWAYS,
        LESS => GREATER,
        EQUAL => NOT_EQUAL,
        LESS_EQUAL => GREATER_EQUAL,
        GREATER => LESS,
        NOT_EQUAL => EQUAL,
        GREATER_EQUAL => LESS_EQUAL,
        ALWAYS => NEVER,
        _ => return None,
    })
}

/// How a second-run control ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlOutcome {
    /// The second run differs from the first: caught.
    Caught,
    /// The second run reads the same as the first although the first run
    /// changed its depth target: the comparator missed it.
    Missed,
    /// The first run left its depth target as it was before it (compared
    /// with the saved twin): the call writes nothing here, so no control
    /// can be judged on it. Not issued.
    Void,
    /// A capture of the three produced no bytes. Not issued.
    Failed,
}

/// The verdict of a second-run control. Pure, so it is tested without a
/// device.
///
/// `first` and `second` are the two runs' captures; `first_depth` the first
/// run's depth output and `saved_depth` the same subresources read from the
/// twin saved before the first run. The control is judged only when the
/// first run changed its depth target (else [`ControlOutcome::Void`]): a call
/// that writes nothing cannot tell a recorder that draws nothing from one
/// that draws. The twin is read right after the save, before either run, so
/// a restore that did nothing makes the skipped draw read as missed, not void.
pub fn control_verdict(
    first: Option<&[Vec<u8>]>,
    second: Option<&[Vec<u8>]>,
    first_depth: Option<&[u8]>,
    saved_depth: Option<&[u8]>,
) -> ControlOutcome {
    let (Some(first), Some(second), Some(first_depth), Some(saved_depth)) = (first, second, first_depth, saved_depth)
    else {
        return ControlOutcome::Failed;
    };
    if compare(first_depth, saved_depth) == Compared::Same {
        return ControlOutcome::Void;
    }
    if control_caught(compare_outputs(first, second).0) {
        ControlOutcome::Caught
    } else {
        ControlOutcome::Missed
    }
}

/// A capture's outputs as the comparison may use them: none when an output
/// that must be compared (the depth target of a call that writes it) was not
/// read back, so the pair counts as failed and never as same.
pub fn judged(outputs: Option<&[Vec<u8>]>, missing_required: bool) -> Option<&[Vec<u8>]> {
    if missing_required { None } else { outputs }
}

/// Whether `phase` (E28's tag, `phase N: name`) is phase 25.
pub fn is_phase_25(phase: &str) -> bool {
    phase == "phase 25" || phase.starts_with("phase 25:")
}

/// Whether the eligible call of ordinal `n` in this frame is the one
/// compared: the frame's number modulo last frame's eligible count, so the
/// compared call walks through the phase's calls over the frames (one a
/// frame, whatever their number).
pub fn pick_now(n: u64, frame: u64, last_count: u64) -> bool {
    n == frame % last_count.max(1)
}

/// A depth or colour view's shape, as far as the save and the readback need
/// it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewShape {
    /// No description: mip 0, slice 0 of a 2D texture.
    Whole,
    /// One mip of a 2D texture (plane `plane` for a colour view).
    Texture2D { mip: u32, plane: u32 },
    /// One mip of a range of slices of a 2D array (`count` `u32::MAX`: to the
    /// end).
    Texture2DArray { mip: u32, first: u32, count: u32, plane: u32 },
    /// Anything else (1D, multisampled, 3D, buffer): not saved nor read.
    Other,
}

/// The subresources a view names (by D3D12's index: mip, then slice, then
/// plane), and the barrier range over them (`[first mip, mips, first slice,
/// slices, first plane, planes]`). `planes`: the planes of a depth view (1,
/// or 2 for a depth-stencil format); a colour view takes its own plane.
/// `None` for a shape the comparator does not handle or a view outside its
/// texture.
pub fn view_subresources(shape: ViewShape, mips: u32, array: u32, planes: u32, depth: bool) -> Option<(Vec<u32>, [u32; 6])> {
    let (mip, first, count, plane) = match shape {
        ViewShape::Whole => (0, 0, 1, 0),
        ViewShape::Texture2D { mip, plane } => (mip, 0, 1, plane),
        ViewShape::Texture2DArray { mip, first, count, plane } => {
            let count = if count == u32::MAX { array.checked_sub(first)? } else { count };
            (mip, first, count, plane)
        }
        ViewShape::Other => return None,
    };
    let (first_plane, plane_count) = if depth { (0, planes) } else { (plane, 1) };
    if mips == 0 || mip >= mips || count == 0 || first.checked_add(count)? > array || first_plane + plane_count > planes.max(1) {
        return None;
    }
    let mut subs = Vec::with_capacity((count * plane_count) as usize);
    for p in first_plane..first_plane + plane_count {
        for slice in first..first + count {
            subs.push(mip + slice * mips + p * mips * array);
        }
    }
    Some((subs, [mip, 1, first, count, first_plane, plane_count]))
}

/// The planes of a host texture format (a `DXGI_FORMAT` value): 2 for the
/// depth-stencil formats and their typeless and view formats, else 1.
pub fn format_planes(format: i32) -> u32 {
    // R32G8X24_TYPELESS, D32_FLOAT_S8X24_UINT, R32_FLOAT_X8X24_TYPELESS,
    // X32_TYPELESS_G8X24_UINT, R24G8_TYPELESS, D24_UNORM_S8_UINT,
    // R24_UNORM_X8_TYPELESS, X24_TYPELESS_G8_UINT.
    if matches!(format, 19..=22 | 44..=47) { 2 } else { 1 }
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
    /// V42: a target that needed saving was not saved (a twin not made, or
    /// a view shape the save does not handle): the second run cannot start
    /// from the first's bytes, so the pair is not judged.
    SaveFailed,
    /// V42: the depth target that must be compared was not read back (not
    /// hosted, multisampled, its view not handled, or over its cap): the pair
    /// is not judged, never read as same.
    DepthNotRead,
}

const SKIPS: usize = 7;

impl SkipReason {
    const ALL: [SkipReason; SKIPS] = [
        SkipReason::NoOutput,
        SkipReason::SizeOutOfRange,
        SkipReason::QueueFull,
        SkipReason::AllocFailed,
        SkipReason::MapFailed,
        SkipReason::SaveFailed,
        SkipReason::DepthNotRead,
    ];

    fn index(self) -> usize {
        match self {
            SkipReason::NoOutput => 0,
            SkipReason::SizeOutOfRange => 1,
            SkipReason::QueueFull => 2,
            SkipReason::AllocFailed => 3,
            SkipReason::MapFailed => 4,
            SkipReason::SaveFailed => 5,
            SkipReason::DepthNotRead => 6,
        }
    }

    fn word(self) -> &'static str {
        match self {
            SkipReason::NoOutput => "no_output",
            SkipReason::SizeOutOfRange => "size_cap",
            SkipReason::QueueFull => "queue_full",
            SkipReason::AllocFailed => "alloc_fail",
            SkipReason::MapFailed => "map_fail",
            SkipReason::SaveFailed => "save_fail",
            SkipReason::DepthNotRead => "depth_not_read",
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
    controls: [AtomicU64; CONTROLS],
    controls_caught: [AtomicU64; CONTROLS],
    /// Second-run controls not issued ([`ControlOutcome::Void`] and
    /// [`ControlOutcome::Failed`]), per control.
    controls_void: [AtomicU64; CONTROLS],
    controls_failed: [AtomicU64; CONTROLS],
    /// Skip counts by [`SkipReason`], reported alongside `issued`/`compared`.
    skips: [AtomicU64; SKIPS],
    /// Compared pairs by call kind ([`Call::slot`]): compared, same, differing.
    by_call: [[AtomicU64; 3]; 4],
    /// V42: saves made, and the bytes they copied (a save's twins; a restore
    /// copies the same again).
    saves: AtomicU64,
    saved_bytes: AtomicU64,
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
static COUNTERS: [Counters; SITES] = [Counters::new(), Counters::new(), Counters::new()];

impl Counters {
    const fn new() -> Self {
        Counters {
            hook_calls: AtomicU64::new(0),
            reached: AtomicU64::new(0),
            issued: AtomicU64::new(0),
            failed: AtomicU64::new(0),
            same: AtomicU64::new(0),
            differing: AtomicU64::new(0),
            controls: [const { AtomicU64::new(0) }; CONTROLS],
            controls_caught: [const { AtomicU64::new(0) }; CONTROLS],
            controls_void: [const { AtomicU64::new(0) }; CONTROLS],
            controls_failed: [const { AtomicU64::new(0) }; CONTROLS],
            skips: [const { AtomicU64::new(0) }; SKIPS],
            by_call: [const { [const { AtomicU64::new(0) }; 3] }; 4],
            saves: AtomicU64::new(0),
            saved_bytes: AtomicU64::new(0),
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

/// Records one comparison of a site's two captures of a `call`, each a list
/// of outputs ([`compare_outputs`]). `None` is a capture that produced no
/// bytes, or one that lacks an output it must compare ([`judged`]). Off,
/// returns at once.
pub fn counted_outputs(
    site: Site,
    call: Call,
    left: Option<&[Vec<u8>]>,
    right: Option<&[Vec<u8>]>,
) -> Option<Compared> {
    if !on() {
        return None;
    }
    count_outputs_on(site, call, left, right)
}

fn count_outputs_on(
    site: Site,
    call: Call,
    left: Option<&[Vec<u8>]>,
    right: Option<&[Vec<u8>]>,
) -> Option<Compared> {
    let c = &COUNTERS[site.index()];
    let outcome = match (left, right) {
        (Some(left), Some(right)) => {
            let (verdict, pairs, differing) = compare_outputs(left, right);
            c.outputs.fetch_add(pairs, Relaxed);
            c.outputs_differing.fetch_add(differing, Relaxed);
            Some(verdict)
        }
        _ => None,
    };
    if let Some(outcome) = outcome {
        let by = &c.by_call[call.slot()];
        by[0].fetch_add(1, Relaxed);
        by[if outcome == Compared::Same { 1 } else { 2 }].fetch_add(1, Relaxed);
    }
    tally(site, outcome)
}

/// Counts one save of a call's targets at `site` that copied `bytes`. Off,
/// does nothing.
pub fn note_save(site: Site, bytes: u64) {
    if on() {
        let c = &COUNTERS[site.index()];
        c.saves.fetch_add(1, Relaxed);
        c.saved_bytes.fetch_add(bytes, Relaxed);
    }
}

/// Records one second-run control at `site` ([`control_verdict`]): issued
/// and caught or missed, or not issued (void, failed). Off, returns `false`.
pub fn counted_second_control(site: Site, control: Control, outcome: ControlOutcome) -> bool {
    if !on() {
        return false;
    }
    count_second_control_on(site, control, outcome)
}

fn count_second_control_on(site: Site, control: Control, outcome: ControlOutcome) -> bool {
    let c = &COUNTERS[site.index()];
    let i = control.index();
    match outcome {
        ControlOutcome::Void => {
            c.controls_void[i].fetch_add(1, Relaxed);
            false
        }
        ControlOutcome::Failed => {
            c.controls_failed[i].fetch_add(1, Relaxed);
            false
        }
        ControlOutcome::Caught => count_control_on(site, control, Compared::Mismatch { at: 0, left: 0, right: 1 }),
        ControlOutcome::Missed => count_control_on(site, control, Compared::Same),
    }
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

/// Counts one presented frame, drains completed GPU readback pairs, and
/// closes phase 25's picking frame and report window.
pub fn end_frame() {
    if on() {
        FRAMES.fetch_add(1, Relaxed);
        P25_LAST.store(P25_ORDINAL.swap(0, Relaxed), Relaxed);
        crate::v21b_readback::drain_completed(crate::host::finished());
        if is_armed(Site::P25) {
            report_p25_window(Instant::now());
        }
    }
}

/// Seconds per phase 25 report line (V5's and V6's lines come from the
/// `v21b-report` thread at the same rate).
const P25_REPORT_SECS: u64 = 30;

/// Prints phase 25's line once per [`P25_REPORT_SECS`] (from the frame end,
/// as it has no hook thread of its own).
fn report_p25_window(now: Instant) {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    match *last {
        None => *last = Some(now),
        Some(at) if now.duration_since(at) >= Duration::from_secs(P25_REPORT_SECS) => {
            *last = Some(now);
            drop(last);
            report(Site::P25);
        }
        Some(_) => {}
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
        &c.saves,
        &c.saved_bytes,
    ] {
        a.store(0, Relaxed);
    }
    for a in c
        .controls
        .iter()
        .chain(c.controls_caught.iter())
        .chain(c.controls_void.iter())
        .chain(c.controls_failed.iter())
        .chain(c.skips.iter())
        .chain(c.output_skips.iter())
        .chain(c.by_call.iter().flatten())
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
    SkipReason::ALL
        .map(|r| format!("{} {}", r.word(), c.skips[r.index()].load(Relaxed)))
        .join(", ")
}

/// The compared pairs by call kind, `kind compared/same/differing`.
fn call_summary(site: Site) -> String {
    let c = &COUNTERS[site.index()];
    CALL_WORDS
        .iter()
        .zip(&c.by_call)
        .map(|(word, by)| format!("{word} {}/{}/{}", by[0].load(Relaxed), by[1].load(Relaxed), by[2].load(Relaxed)))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Each site's controls, caught/issued per kind, for the report line; the
/// second-run controls also say how many were not issued (void: the call
/// wrote nothing; failed: a capture produced no bytes).
///
/// V6's rule is "each control caught", so the line names each kind separately:
/// a bare total ("caught 2") cannot say *which* of the three failed, which is
/// the one thing a person reading the log needs.
fn control_summary(site: Site) -> String {
    let c = &COUNTERS[site.index()];
    Control::ALL
        .map(|control| {
            let i = control.index();
            let mut text = format!(
                "{} {}/{}",
                control.word(),
                c.controls_caught[i].load(Relaxed),
                c.controls[i].load(Relaxed)
            );
            if control.on_second_run() {
                text += &format!(
                    " (void {}, failed {})",
                    c.controls_void[i].load(Relaxed),
                    c.controls_failed[i].load(Relaxed)
                );
            }
            text
        })
        .join(", ")
}

/// The save line: saves, and the bytes one copies on average (a restore
/// copies as many again).
fn save_summary(site: Site) -> String {
    let c = &COUNTERS[site.index()];
    let (saves, bytes) = (c.saves.load(Relaxed), c.saved_bytes.load(Relaxed));
    format!("saves {saves}, {} bytes a save", bytes.checked_div(saves).unwrap_or(0))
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
    let by_call = call_summary(site);
    let saved = save_summary(site);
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
        "v21b compare: {} compare: hook_calls {}, reached {}, issued {}, compared {}, same {}, differing {}, failed {}; by call compared/same/differing ({}); controls {}, caught {} ({}); outputs {}, outputs differing {}, outputs skipped ({}); skips ({}); {}; over {} frames",
        site.word(),
        hook_calls,
        reached,
        issued,
        compared,
        same,
        differing,
        failed,
        by_call,
        controls,
        caught,
        each,
        outputs,
        outputs_differing,
        outputs_skipped,
        skips,
        saved,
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

static ARMED: [AtomicBool; SITES] = [const { AtomicBool::new(false) }; SITES];
static NEXT_CALL_SEQ: [AtomicU64; SITES] = [const { AtomicU64::new(1) }; SITES];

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

thread_local! {
    /// The last call whose targets were saved before its first run on this
    /// thread, and whether the save was whole: `(site, seq, ok)`.
    static SAVED: Cell<Option<(Site, u64, bool)>> = const { Cell::new(None) };
    /// The second-run control [`twice`] asked of the second run under way.
    static SECOND_CONTROL: Cell<Option<Control>> = const { Cell::new(None) };
}

/// Notes that the targets of `(site, seq)` were saved before its first run
/// (`ok`), or that a save was needed and not made (`!ok`).
pub fn note_saved(site: Site, seq: u64, ok: bool) {
    SAVED.with(|c| c.set(Some((site, seq, ok))));
}

/// Whether the targets of `(site, seq)` were saved, whole, on this thread.
pub fn saved(site: Site, seq: u64) -> bool {
    SAVED.with(Cell::get) == Some((site, seq, true))
}

/// Whether a save was needed for `(site, seq)` and not made: the second run
/// cannot start from the first's bytes.
pub fn save_missing(site: Site, seq: u64) -> bool {
    SAVED.with(Cell::get) == Some((site, seq, false))
}

/// The second-run control asked of the second run under way on this thread
/// ([`twice`]), if any.
pub fn second_control() -> Option<Control> {
    SECOND_CONTROL.with(Cell::get)
}

/// The switch that turns the save and the restore off at phase 25's site,
/// for the cross-check: with it on, a depth-writing call must differ.
pub const NO_RESTORE_SWITCH: &str = "LARP_V42_NO_RESTORE";

/// Whether the save and the restore are off (`LARP_V42_NO_RESTORE=1`).
pub fn no_restore() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| switch_is_on(std::env::var_os(NO_RESTORE_SWITCH).as_deref()))
}

/// Eligible calls in phase 25 this frame, and last frame ([`pick_now`]).
static P25_ORDINAL: AtomicU64 = AtomicU64::new(0);
static P25_LAST: AtomicU64 = AtomicU64::new(0);

/// Arms phase 25's site once, on its first eligible call: on only with the
/// comparator on and E28's phase tag tracking phases (`LARP_E28_PHASE_TAG=1`
/// or `LARP_E28_PROBE=1`). Says once which.
fn p25_armed() -> bool {
    static ARMED_ONCE: OnceLock<bool> = OnceLock::new();
    *ARMED_ONCE.get_or_init(|| {
        let tagged = crate::e28::phase_tracking_active();
        if tagged {
            set_armed(Site::P25, true);
            tracing::info!(
                site = "p25",
                restore = !no_restore(),
                "v21b compare: armed at phase 25 (E28's phase tag), one depth-writing mesh or indirect call a frame, larp's path twice"
            );
        } else {
            tracing::info!(
                "v21b compare: site=p25 armed=no ({} is not 1: phase 25 is not tagged)",
                crate::e28::PHASE_TAG_SWITCH
            );
        }
        tagged
    })
}

/// Phase 25's site (V42): whether this call is the one compared this frame,
/// and its call sequence number if so. Eligible: a graphics `call` that
/// writes its depth target (`writes_depth`), recorded inside phase 25, not
/// itself inside a compared run. Off, returns at once.
#[inline]
pub fn p25_pick(writes_depth: bool, call: Call) -> Option<u64> {
    if !on() {
        return None;
    }
    p25_pick_on(writes_depth, call)
}

fn p25_pick_on(writes_depth: bool, call: Call) -> Option<u64> {
    if !writes_depth || !call.graphics() || active_run().is_some() || !p25_armed() {
        return None;
    }
    if !crate::e28::current_phase().is_some_and(is_phase_25) {
        return None;
    }
    let n = P25_ORDINAL.fetch_add(1, Relaxed);
    if !pick_now(n, FRAMES.load(Relaxed), P25_LAST.load(Relaxed)) {
        return None;
    }
    note_hook_call(Site::P25);
    Some(next_call_seq(Site::P25))
}

/// Runs a picked call of phase 25 twice by larp's own path, as V6's hook runs
/// its draw twice: `run(true)` records the call; `run(false)` records what a
/// recorder that draws nothing would (the restore and the capture, no call).
/// The second run takes the control [`control_for`] names when the first
/// run's save was whole; else it is a plain comparison. Returns the result of
/// the last run that recorded the call.
pub fn twice<R>(seq: u64, mut run: impl FnMut(bool) -> R) -> R {
    let site = Site::P25;
    enter_run_on(site, PassRun::First, seq);
    let first = run(true);
    leave_run_on();
    let control = if saved(site, seq) { control_for(seq) } else { None };
    SECOND_CONTROL.with(|c| c.set(control));
    enter_run_on(site, PassRun::Second, seq);
    let result = if control == Some(Control::SkippedDraw) {
        let _ = run(false);
        first
    } else {
        run(true)
    };
    leave_run_on();
    SECOND_CONTROL.with(|c| c.set(None));
    result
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
    first_ready: [VecDeque<(u64, Option<T>)>; SITES],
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
            first_ready: [VecDeque::new(), VecDeque::new(), VecDeque::new()],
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
            "output 1/1, texel 0/1, constant 1/1, depth_func 0/0 (void 0, failed 0), skipped_draw 0/0 (void 0, failed 0)"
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
        assert_eq!(issued, vec![1, 1, 1, 0, 0], "one issued per kind");
        assert_eq!(caught, vec![1, 0, 1, 0, 0], "texel was the one not caught");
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
        assert_eq!(after, vec![0; 2 * CONTROLS], "reset zeroes every control slot");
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
            "output 1/1, texel 1/1, constant 1/1, depth_func 0/0 (void 0, failed 0), skipped_draw 0/0 (void 0, failed 0)"
        );
        assert!(run_controls_on(Site::V5, b""));
        assert_eq!(
            control_summary(Site::V5),
            "output 2/2, texel 2/2, constant 2/2, depth_func 0/0 (void 0, failed 0), skipped_draw 0/0 (void 0, failed 0)"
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

    // V42 (moesuito-dev/porto#745): the pure parts of the depth-tested
    // comparison and the mesh and indirect captures.

    #[test]
    fn a_save_is_needed_for_a_depth_write_or_an_unknown_cover() {
        // A call that writes its depth target, of any graphics kind.
        for call in [Call::Draw, Call::Mesh, Call::Indirect(0), Call::Indirect(1), Call::Indirect(10)] {
            assert!(needs_save(call, true, 0), "{call:?} with depth");
            assert!(needs_save(call, true, 2), "{call:?} with depth and colour");
        }
        // Colour without depth: a mesh or indirect call's cover is not known,
        // V6's plain draw covers its target (V21d's poison checks it).
        assert!(needs_save(Call::Mesh, false, 1));
        assert!(needs_save(Call::Indirect(0), false, 1));
        assert!(!needs_save(Call::Draw, false, 1));
        // Nothing bound, or a compute call: nothing to save.
        assert!(!needs_save(Call::Mesh, false, 0));
        assert!(!needs_save(Call::Dispatch, true, 1));
        assert!(!needs_save(Call::Indirect(2), true, 1));
        assert!(!needs_save(Call::Indirect(7), true, 1));
    }

    #[test]
    fn each_call_kind_takes_its_capture() {
        let compute = Capture { compute: true, colour: false, depth: false };
        let graphics = Capture { compute: false, colour: true, depth: true };
        assert_eq!(Call::Dispatch.capture(), compute);
        assert_eq!(Call::Draw.capture(), graphics);
        assert_eq!(Call::Mesh.capture(), graphics);
        assert_eq!(Call::Indirect(0).capture(), graphics, "indirect draw");
        assert_eq!(Call::Indirect(1).capture(), graphics, "indirect indexed draw");
        assert_eq!(Call::Indirect(10).capture(), graphics, "indirect mesh dispatch");
        // A compute-kind indirect execution is captured as a dispatch.
        assert_eq!(Call::Indirect(2).capture(), compute, "indirect dispatch");
        // Counted by kind: an indirect dispatch with the dispatches.
        assert_eq!(Call::Indirect(2).slot(), Call::Dispatch.slot());
        assert_eq!(Call::Indirect(10).slot(), Call::Indirect(0).slot());
        assert_ne!(Call::Mesh.slot(), Call::Indirect(10).slot());
        // Only graphics calls are picked at phase 25's site.
        assert!(Call::Indirect(10).graphics() && Call::Mesh.graphics());
        assert!(!Call::Indirect(2).graphics() && !Call::Dispatch.graphics());
    }

    #[test]
    fn a_save_pairs_with_the_restore_of_the_same_call_only() {
        note_saved(Site::P25, 7, true);
        assert!(saved(Site::P25, 7));
        assert!(!saved(Site::P25, 8), "another call's second run finds no save");
        assert!(!saved(Site::V6, 7), "nor another site's");
        assert!(!save_missing(Site::P25, 7));
        note_saved(Site::P25, 8, false);
        assert!(!saved(Site::P25, 7), "a later save replaces the earlier");
        assert!(save_missing(Site::P25, 8));
        SAVED.with(|c| c.set(None));
    }

    #[test]
    fn twice_runs_the_call_twice_and_skips_only_a_saved_control_call() {
        // Seq 1 takes the skipped-draw control, 3 the depth-func one, 2 none.
        assert_eq!(control_for(1), Some(Control::SkippedDraw));
        assert_eq!(control_for(3), Some(Control::WrongDepthFunc));
        assert_eq!(control_for(2), None);
        assert_eq!(control_for(4), None);
        for (seq, save, expect, control) in [
            (2u64, true, vec![true, true], None),
            (1, true, vec![true, false], Some(Control::SkippedDraw)),
            // Without a whole save no control: the restore is what makes it fair.
            (1, false, vec![true, true], None),
            (3, true, vec![true, true], Some(Control::WrongDepthFunc)),
        ] {
            let mut runs = Vec::new();
            let result = twice(seq, |draw| {
                let (site, run, at) = active_run().expect("inside a compared run");
                assert_eq!((site, at), (Site::P25, seq));
                if run == PassRun::First {
                    assert_eq!(second_control(), None);
                    note_saved(Site::P25, seq, save);
                } else {
                    assert_eq!(second_control(), control, "seq {seq}");
                }
                runs.push(draw);
                runs.len()
            });
            assert_eq!(runs, expect, "seq {seq}, saved {save}");
            // The result is the last run that recorded the call.
            assert_eq!(result, if expect[1] { 2 } else { 1 });
            assert_eq!(active_run(), None);
            assert_eq!(second_control(), None);
        }
        SAVED.with(|c| c.set(None));
    }

    #[test]
    fn the_second_run_controls_are_caught_only_when_they_differ() {
        let first = vec![b"colour".to_vec(), b"depth-after".to_vec()];
        let same = first.clone();
        let other = vec![b"colour".to_vec(), b"depth-saved".to_vec()];
        let (after, saved) = (b"depth-after".as_slice(), b"depth-saved".as_slice());
        assert_eq!(control_verdict(Some(first.as_slice()), Some(other.as_slice()), Some(after), Some(saved)), ControlOutcome::Caught);
        assert_eq!(control_verdict(Some(first.as_slice()), Some(same.as_slice()), Some(after), Some(saved)), ControlOutcome::Missed);
        // The first run left its depth as saved: the call wrote nothing.
        assert_eq!(control_verdict(Some(first.as_slice()), Some(other.as_slice()), Some(saved), Some(saved)), ControlOutcome::Void);
        assert_eq!(control_verdict(None, Some(other.as_slice()), Some(after), Some(saved)), ControlOutcome::Failed);
        assert_eq!(control_verdict(Some(first.as_slice()), Some(other.as_slice()), Some(after), None), ControlOutcome::Failed);

        let _g = counter_lock();
        reset(Site::P25);
        assert!(count_second_control_on(Site::P25, Control::WrongDepthFunc, ControlOutcome::Caught));
        assert!(!count_second_control_on(Site::P25, Control::SkippedDraw, ControlOutcome::Missed));
        assert!(!count_second_control_on(Site::P25, Control::SkippedDraw, ControlOutcome::Void));
        assert!(!count_second_control_on(Site::P25, Control::WrongDepthFunc, ControlOutcome::Failed));
        assert!(count_second_control_on(Site::P25, Control::SkippedDraw, ControlOutcome::Caught));
        assert_eq!(
            control_summary(Site::P25),
            "output 0/0, texel 0/0, constant 0/0, depth_func 1/1 (void 0, failed 1), skipped_draw 1/2 (void 1, failed 0)"
        );
        reset(Site::P25);
        assert_eq!(
            control_summary(Site::P25),
            "output 0/0, texel 0/0, constant 0/0, depth_func 0/0 (void 0, failed 0), skipped_draw 0/0 (void 0, failed 0)"
        );
    }

    #[test]
    fn a_skipped_depth_output_never_counts_as_same() {
        let outputs = vec![b"colour".to_vec()];
        assert_eq!(judged(Some(outputs.as_slice()), false), Some(outputs.as_slice()));
        assert_eq!(judged(Some(outputs.as_slice()), true), None);
        let _g = counter_lock();
        reset(Site::P25);
        // Both runs read the colour the same, and neither read its depth.
        let left = judged(Some(outputs.as_slice()), true);
        let right = judged(Some(outputs.as_slice()), true);
        assert_eq!(count_outputs_on(Site::P25, Call::Mesh, left, right), None);
        let (issued, failed, same, differing, ..) = snap(Site::P25);
        assert_eq!((issued, failed, same, differing), (1, 1, 0, 0), "failed, not same");
        assert_eq!(call_summary(Site::P25), "dispatch 0/0/0, draw 0/0/0, mesh 0/0/0, indirect 0/0/0");
        reset(Site::P25);
    }

    #[test]
    fn the_report_line_counts_by_call_kind_and_saves() {
        let _g = counter_lock();
        reset(Site::P25);
        let a = vec![b"abcd".to_vec()];
        let b = vec![b"abXd".to_vec()];
        count_outputs_on(Site::P25, Call::Mesh, Some(a.as_slice()), Some(a.as_slice()));
        count_outputs_on(Site::P25, Call::Indirect(10), Some(a.as_slice()), Some(b.as_slice()));
        count_outputs_on(Site::P25, Call::Indirect(1), Some(a.as_slice()), Some(a.as_slice()));
        count_outputs_on(Site::P25, Call::Indirect(2), Some(a.as_slice()), Some(a.as_slice()));
        assert_eq!(call_summary(Site::P25), "dispatch 1/1/0, draw 0/0/0, mesh 1/1/0, indirect 2/1/1");
        COUNTERS[Site::P25.index()].saves.fetch_add(2, Relaxed);
        COUNTERS[Site::P25.index()].saved_bytes.fetch_add(3 << 20, Relaxed);
        assert_eq!(save_summary(Site::P25), "saves 2, 1572864 bytes a save");
        assert!(skip_summary(Site::P25).ends_with("save_fail 0, depth_not_read 0"));
        reset(Site::P25);
        assert_eq!(save_summary(Site::P25), "saves 0, 0 bytes a save");
        assert_eq!(call_summary(Site::P25), "dispatch 0/0/0, draw 0/0/0, mesh 0/0/0, indirect 0/0/0");
    }

    #[test]
    fn the_wrong_depth_func_is_the_reversed_comparison() {
        for f in 1..=8 {
            let wrong = wrong_depth_func(f).expect("one of D3D12's eight");
            assert_ne!(wrong, f, "{f} must change");
            assert_eq!(wrong_depth_func(wrong), Some(f), "{f} reverses back");
        }
        assert_eq!(wrong_depth_func(2), Some(5), "LESS to GREATER");
        assert_eq!(wrong_depth_func(7), Some(4), "GREATER_EQUAL to LESS_EQUAL");
        assert_eq!(wrong_depth_func(0), None);
        assert_eq!(wrong_depth_func(9), None);
    }

    #[test]
    fn a_view_names_its_subresources_and_every_depth_plane() {
        // A cascade: slice 2 of a 4-slice array with one mip, depth only.
        let cascade = ViewShape::Texture2DArray { mip: 0, first: 2, count: 1, plane: 0 };
        assert_eq!(view_subresources(cascade, 1, 4, 1, true), Some((vec![2], [0, 1, 2, 1, 0, 1])));
        // The same view of a depth-stencil format: both planes.
        assert_eq!(view_subresources(cascade, 1, 4, 2, true), Some((vec![2, 6], [0, 1, 2, 1, 0, 2])));
        // Mip 1 of a 2D texture with 3 mips.
        let mip1 = ViewShape::Texture2D { mip: 1, plane: 0 };
        assert_eq!(view_subresources(mip1, 3, 1, 1, true), Some((vec![1], [1, 1, 0, 1, 0, 1])));
        // No description: the first subresource (both planes for depth).
        assert_eq!(view_subresources(ViewShape::Whole, 1, 1, 2, true), Some((vec![0, 1], [0, 1, 0, 1, 0, 2])));
        // A colour view takes only its own plane.
        assert_eq!(view_subresources(ViewShape::Whole, 1, 1, 1, false), Some((vec![0], [0, 1, 0, 1, 0, 1])));
        // "To the end" of the array.
        let rest = ViewShape::Texture2DArray { mip: 0, first: 1, count: u32::MAX, plane: 0 };
        assert_eq!(view_subresources(rest, 1, 3, 1, true), Some((vec![1, 2], [0, 1, 1, 2, 0, 1])));
        // Outside the texture, or a shape not handled: nothing.
        assert_eq!(view_subresources(ViewShape::Texture2D { mip: 3, plane: 0 }, 3, 1, 1, true), None);
        let past = ViewShape::Texture2DArray { mip: 0, first: 3, count: 2, plane: 0 };
        assert_eq!(view_subresources(past, 1, 4, 1, true), None);
        assert_eq!(view_subresources(ViewShape::Other, 1, 1, 1, true), None);
        // Planes by format: D32_FLOAT one, D24_UNORM_S8_UINT and D32_FLOAT_S8X24_UINT two.
        assert_eq!(format_planes(40), 1);
        assert_eq!(format_planes(45), 2);
        assert_eq!(format_planes(20), 2);
        assert_eq!(format_planes(39), 1);
    }

    #[test]
    fn one_call_a_frame_is_picked_and_the_pick_walks_the_phase() {
        // With 10 eligible calls last frame, frame 13 compares the fourth.
        let picked: Vec<u64> = (0..10).filter(|&n| pick_now(n, 13, 10)).collect();
        assert_eq!(picked, vec![3]);
        // Over 10 frames each of the 10 calls is compared once.
        let mut seen: Vec<u64> = (0..10u64).flat_map(|f| (0..10).filter(move |&n| pick_now(n, f, 10))).collect();
        seen.sort_unstable();
        assert_eq!(seen, (0..10).collect::<Vec<_>>());
        // No count yet (the first frame): the first call.
        assert!(pick_now(0, 5, 0));
        assert!(!pick_now(1, 5, 0));
        assert!(is_phase_25("phase 25: cascade shadows 2"));
        assert!(is_phase_25("phase 25"));
        assert!(!is_phase_25("phase 250: other"));
        assert!(!is_phase_25("phase 2: lighting"));
    }

    #[test]
    fn phase_25_picks_nothing_with_the_comparator_off_or_inside_a_run() {
        // The switch is off in tests: nothing is picked, counted or armed.
        assert!(!on());
        assert_eq!(p25_pick(true, Call::Mesh), None);
        assert!(!is_armed(Site::P25));
        // Inside a compared run (the second call of `twice`), nothing either.
        enter_run_on(Site::P25, PassRun::First, 1);
        assert_eq!(p25_pick_on(true, Call::Mesh), None);
        leave_run_on();
        // Nor a call that does not write depth, or a compute one.
        assert_eq!(p25_pick_on(false, Call::Mesh), None);
        assert_eq!(p25_pick_on(true, Call::Indirect(2)), None);
    }

    #[test]
    fn the_third_site_has_its_own_slots() {
        assert_eq!(Site::P25.index(), SITES - 1);
        assert_eq!(Site::P25.word(), "p25");
        assert_eq!(Site::P25.rva(), None, "phase 25's site is the phase, not an address");
        assert!(!arm_with(true, Site::P25, Site::P25.rva()));
        let mut q: PairQueue<u8> = PairQueue::new();
        assert!(q.push(1, Site::P25, PassRun::First, 1, Some(1)));
        assert!(q.push(1, Site::P25, PassRun::Second, 1, Some(2)));
        q.mark_submitted(1, 1);
        assert_eq!(q.drain_ready(1), vec![(Site::P25, Some(1), Some(2))]);
    }
}
