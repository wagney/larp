//! V21c counters-only probe (porto#616): counts the candidate compute passes
//! per frame and records their shape, for the stop rule of the probe.
//!
//! Behind `LARP_V21C_PROBE=1`, off by default. With the switch off every
//! entry point here returns before it does anything. With it on, it only
//! counts: it changes nothing the game draws. The app patches the title's
//! call to `gfx_dispatch` at [`CALL_SITE_RVA`] (a call to [`DISPATCH_RVA`])
//! only when the bytes there match the expected call ([`arm`], [`site_matches`]);
//! the hook calls [`note_site`] and then the title's own code.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::pipeline::Translated;
use crate::pipeline::host::{HostPipeline, Stage};
use larp_shader::{ResourceType, RootType};
use windows::Win32::Graphics::Dxgi::{IDXGIAdapter3, IDXGIDevice};
use windows::core::Interface;

/// The context reader, re-exported so the app's hook reaches it through
/// `larp_hle::v21c::reader`.
pub use crate::v21c_reader as reader;

/// The direct compute recorder, re-exported so the app's hook reaches it
/// through `larp_hle::v21c::direct`.
pub use crate::v21c_direct as direct;

/// The switch that turns the probe on.
pub const SWITCH: &str = "LARP_V21C_PROBE";

/// The title's compute dispatch entry (`gfx_dispatch`), as an RVA of build
/// 1.0.2.1. The target of the call at [`CALL_SITE_RVA`].
pub const DISPATCH_RVA: u32 = 0x56a20;

/// The title's five-byte `call gfx_dispatch` (`E8 rel32`), as an RVA of build
/// 1.0.2.1. The probe patches this call, not the entry.
///
/// Evidence: A for the arm on build 1.0.2.1 (machine F, the armed line logs the
/// site and the window digest match, runs de87fb9); B for the source, the V5
/// recording in victory-native (`AE_CLEAR`, `call_site_rva` 0x1469811 with the
/// window hash [`SITE_FNV1A64`]), which the same window read from the executable
/// confirms: the call at this RVA targets [`DISPATCH_RVA`].
pub const CALL_SITE_RVA: u32 = 0x1469811;

/// The dispatch group counts of the compute calls the probe counts (V5).
pub const SITE_GROUPS: [u64; 3] = [1, 1, 1];

/// Bytes before the call that the site check reads.
pub const SITE_WINDOW_BEFORE: usize = 16;

/// Bytes after the call that the site check reads.
pub const SITE_WINDOW_AFTER: usize = 16;

/// The whole window: the bytes before, the five-byte call, the bytes after.
pub const SITE_WINDOW_LEN: usize = SITE_WINDOW_BEFORE + 5 + SITE_WINDOW_AFTER;

/// The digest input: the window without the call's four operand bytes.
pub const SITE_DIGEST_LEN: usize = SITE_WINDOW_BEFORE + 1 + SITE_WINDOW_AFTER;

/// FNV-1a 64-bit of the [`SITE_DIGEST_LEN`] digest bytes around
/// [`CALL_SITE_RVA`] in build 1.0.2.1. A digest only: no game bytes are in the
/// repository.
pub const SITE_FNV1A64: u64 = 0x0c98d1b3dd32532d;

/// The five bytes the call at [`CALL_SITE_RVA`] must hold: `E8`, then the
/// 32-bit displacement that reaches [`DISPATCH_RVA`] from the next instruction.
pub const fn expected_call_bytes() -> [u8; 5] {
    let rel = (DISPATCH_RVA as i32)
        .wrapping_sub(CALL_SITE_RVA.wrapping_add(5) as i32)
        .to_le_bytes();
    [0xE8, rel[0], rel[1], rel[2], rel[3]]
}

/// FNV-1a 64-bit hash of `bytes`.
pub fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Whether the probe is on. Off, nothing below is reached past this check.
#[inline]
pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| switch_is_on(std::env::var_os(SWITCH).as_deref()))
}

fn switch_is_on(value: Option<&OsStr>) -> bool {
    value.and_then(|v| v.to_str()) == Some("1")
}

/// The shape of one candidate pass: its root signature and its UAV.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Shape {
    /// Stages of the pipeline (1 for a compute pipeline).
    pub stages: u8,
    /// Root parameters that are descriptor tables.
    pub tables: u8,
    /// Root parameters that are root views (CBV, SRV or UAV addresses).
    pub root_views: u8,
    /// Root parameters that are root constants (32-bit values).
    pub constants: u8,
    /// The UAV is a texture, not a buffer.
    pub uav_texture: bool,
}

/// Why the recorder refuses a call (counted by name, never recorded). One name
/// per check of victory's `Pipe::new` that larp can read (see [`refusal_of`]);
/// `Builder` is the structure builder's pipeline, dropped before the probe sees
/// its shape (counted by [`note_builder_refusal`] at the dispatch's early return).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Refusal {
    /// More than one stage.
    MoreStages,
    /// Not a compute pipeline.
    NotCompute,
    /// The stage does not read exactly one constant word from user data, or
    /// has no translated shader to read it from.
    ConstantsNotOne,
    /// The constant word is not in a descriptor table.
    NotTable,
    /// The constant word lies past its parameter, or the parameter has more
    /// dwords than the recorder carries.
    ConstantsDoNotFit,
    /// A root SRV other than the strides table, or more than one root SRV.
    RootSrv,
    /// A root CBV or a root UAV.
    RootCbvUav,
    /// A table with indexed views or a CBV entry.
    TableShape,
    /// The structure builder's pipeline.
    Builder,
}

/// The parts of a host pipeline that [`refusal_of_parts`] reads, as plain values
/// so the checks can be tested without a device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recorded {
    pub compute: bool,
    pub stages: usize,
    /// The first stage's constant words: each one's root is a table, and its dword.
    pub words: Vec<(bool, u32)>,
    /// The first stage's user-data entry: (root parameter, dwords), if any.
    pub user_data: Option<(u32, u32)>,
    /// The first stage's root SRVs, by title root parameter.
    pub root_srvs: Vec<u8>,
    /// The first stage's root CBVs and UAVs, together.
    pub root_views: usize,
    /// Whether no table of the first stage has indexed views or a CBV entry.
    pub table_shape_ok: bool,
}

/// The most dwords of a constant parameter the recorder carries (victory's
/// `MOST_DWORDS`, the check in `Pipe::new`).
pub const MOST_DWORDS: u32 = 16;

/// The checks of `Pipe::new` over [`Recorded`], in its order: the first one that
/// fails gives the refusal. `None` when the pass would be recorded.
pub fn refusal_of_parts(r: &Recorded) -> Option<Refusal> {
    if r.stages != 1 {
        return Some(Refusal::MoreStages);
    }
    let (true, Some((_, dwords))) = (r.words.len() == 1, r.user_data) else {
        return Some(Refusal::ConstantsNotOne);
    };
    if r.root_srvs
        .iter()
        .any(|&slot| slot != larp_shader::emit::SLOT_STRIDES)
        || r.root_srvs.len() > 1
    {
        return Some(Refusal::RootSrv);
    }
    if !r.compute {
        return Some(Refusal::NotCompute);
    }
    if r.root_views > 0 {
        return Some(Refusal::RootCbvUav);
    }
    let (table, dword) = r.words[0];
    if !table {
        return Some(Refusal::NotTable);
    }
    if dword >= dwords || dwords > MOST_DWORDS {
        return Some(Refusal::ConstantsDoNotFit);
    }
    if !r.table_shape_ok {
        return Some(Refusal::TableShape);
    }
    None
}

/// Whether a root SRV slot is larp's own infrastructure (a table, the memory
/// directory, the fault notes, the shifts, the strides, a ray-tracing slot), not
/// a title's raw view.
fn is_infrastructure_srv(slot: u8) -> bool {
    use larp_shader::emit::{SLOT_FAULTS, SLOT_MEMORY, SLOT_SHIFTS, SLOT_STRIDES, SLOT_TABLES};
    slot == SLOT_TABLES
        || slot == SLOT_MEMORY
        || slot == SLOT_FAULTS
        || slot == SLOT_SHIFTS
        || slot == SLOT_STRIDES
        || larp_shader::emit::sites::is_rtas_slot(slot)
}

/// The recorder's view of a host pipeline: the first stage's words, user data
/// and views, and the table shape of its plan.
fn recorded_of(p: &HostPipeline) -> Recorded {
    let stage = p.stages.first();
    let translated = stage.and_then(translated_of);
    Recorded {
        compute: p.compute,
        stages: p.stages.len(),
        words: translated.map_or_else(Vec::new, |t| {
            t.host
                .user_data
                .iter()
                .map(|w| (w.root == RootType::Table, w.dword))
                .collect()
        }),
        user_data: stage.and_then(|s| s.user_data),
        // Larp's own root SRVs are not the title's raw views: the table lists,
        // the memory directory, the fault notes, the shifts and the ray-tracing
        // slots are the tables victory's `Pipe::new` sees as `Table` ranges, so
        // they are left out. What is left is the title's root SRVs.
        root_srvs: stage.map_or_else(Vec::new, |s| {
            s.root_srvs
                .iter()
                .map(|&(slot, _)| slot)
                .filter(|&slot| !is_infrastructure_srv(slot))
                .collect()
        }),
        root_views: stage.map_or(0, |s| s.root_cbvs.len() + s.root_uavs.len()),
        table_shape_ok: stage.map_or(true, |s| {
            s.plan.tables.iter().all(|t| {
                t.indexed.is_empty() && !t.used.iter().any(|u| u.kind == ResourceType::Cbv)
            })
        }),
    }
}

/// Why the recorder would refuse a call of this host pipeline, if it would.
pub(crate) fn refusal_of(p: &HostPipeline) -> Option<Refusal> {
    refusal_of_parts(&recorded_of(p))
}

/// Counts the structure builder's dispatch as a refusal, when it is the first
/// dispatch inside a call through the call site (the same flag [`at_dispatch`]
/// takes). Called by the dispatch where it drops that pipeline. Does nothing
/// with the switch off.
pub fn note_builder_refusal() {
    if !on() {
        return;
    }
    if IN_SITE.with(|f| f.replace(false)) {
        with(|c| c.refuse(Refusal::Builder));
    }
}

/// One reason the stop rule sends us to another pass.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum StopReason {
    /// Fewer than one call per frame on average over the window.
    LowRate(f64),
    /// The recorder refused calls of this shape or kind, this many times.
    Refused(Refusal, u64),
    /// The context reader failed on this many calls.
    ContextFailed(u64),
}

/// The stop rule's outcome for a window.
#[derive(Clone, Debug, PartialEq)]
pub enum Verdict {
    /// No frame was counted, so the rule cannot be evaluated.
    Incomplete,
    /// No stop reason: the pass may go on to the recorder step.
    Continue,
    /// Choose another pass; the reasons say why.
    ChooseAnother(Vec<StopReason>),
}

/// Counts for one window of frames.
#[derive(Debug)]
pub struct Counters {
    frames: u64,
    calls: u64,
    /// Every call through the call site, whatever its groups (the window's).
    site_calls: u64,
    groups: u64,
    frame_calls: u64,
    /// Calls in a frame -> number of frames with that many calls.
    per_frame: BTreeMap<u64, u64>,
    by_shape: BTreeMap<Shape, u64>,
    refused: BTreeMap<Refusal, u64>,
    context_failed: u64,
    /// The context reader's failures in this window, by check name
    /// ([`crate::v21c_reader::ReadFailure::name`]). Their sum is `context_failed`.
    reader_failures: BTreeMap<&'static str, u64>,
    /// Whether the shape of a call was recorded in this window, by
    /// [`Counters::call`] or [`Counters::observe`]. Without it the window has no
    /// shape evidence, so it is `Incomplete`.
    shape_measured: bool,
    /// Whether the context reader read at least one head in this window
    /// ([`Counters::context_read`]). Without it no window says `Continue`.
    reader_measured: bool,
    /// Whether every refusal the recorder can make has been evaluated live
    /// ([`Counters::mark_refusals_measured`]): set by each observed dispatch, and
    /// the builder's refusal is counted where that dispatch is dropped. Without
    /// it no window says `Continue`.
    refusals_measured: bool,
    /// Dispatches seen through the call site whose shape was recorded.
    observed: u64,
    /// Of those, the calls that ran a replacement pipeline (`Translated.replaced`).
    replaced: u64,
    /// The distinct pipelines seen in this window, by address.
    pipelines: BTreeSet<usize>,
}

impl Counters {
    pub const fn new() -> Self {
        Self {
            frames: 0,
            calls: 0,
            site_calls: 0,
            groups: 0,
            frame_calls: 0,
            per_frame: BTreeMap::new(),
            by_shape: BTreeMap::new(),
            refused: BTreeMap::new(),
            context_failed: 0,
            reader_failures: BTreeMap::new(),
            shape_measured: false,
            reader_measured: false,
            refusals_measured: false,
            observed: 0,
            replaced: 0,
            pipelines: BTreeSet::new(),
        }
    }

    /// One call of a candidate pass in the current frame.
    pub fn call(&mut self, shape: Shape, groups: u64, context_read_ok: bool) {
        self.shape_measured = true;
        self.calls += 1;
        self.frame_calls += 1;
        self.groups += groups;
        *self.by_shape.entry(shape).or_default() += 1;
        if !context_read_ok {
            self.context_failed += 1;
        }
    }

    /// One dispatch seen through the call site, with its recorded shape: the
    /// shape count, whether it ran a replacement, and its pipeline (by address,
    /// for the distinct count). Does not count a call (the hook's `note_site`
    /// does), and sets the shape evidence.
    pub fn observe(&mut self, shape: Shape, replaced: bool, pipeline: usize) {
        self.shape_measured = true;
        self.observed += 1;
        *self.by_shape.entry(shape).or_default() += 1;
        if replaced {
            self.replaced += 1;
        }
        self.pipelines.insert(pipeline);
    }

    /// `n` dispatch entries in the current frame, counted without a shape.
    pub fn add_calls(&mut self, n: u64) {
        self.calls += n;
        self.frame_calls += n;
    }

    /// One call the recorder refused.
    pub fn refuse(&mut self, why: Refusal) {
        *self.refused.entry(why).or_default() += 1;
    }

    /// Declares that every refusal the recorder can make is evaluated in this
    /// window. Called by each observed dispatch, after its refusal is checked.
    pub fn mark_refusals_measured(&mut self) {
        self.refusals_measured = true;
    }

    /// The result of one context read, made before the original runs. A success
    /// sets the reader evidence; a failure counts under its check's name. It
    /// counts no call: the call counts come from the site ([`note_site`]) and
    /// the shape from [`Counters::observe`].
    pub fn context_read(&mut self, result: Result<(), &'static str>) {
        match result {
            Ok(()) => self.reader_measured = true,
            Err(name) => {
                self.context_failed += 1;
                *self.reader_failures.entry(name).or_default() += 1;
            }
        }
    }

    /// Closes the current frame.
    pub fn end_frame(&mut self) {
        self.frames += 1;
        *self.per_frame.entry(self.frame_calls).or_default() += 1;
        self.frame_calls = 0;
    }

    /// Mean calls per counted frame (0 when no frame is counted).
    pub fn calls_per_frame(&self) -> f64 {
        if self.frames == 0 {
            0.0
        } else {
            self.calls as f64 / self.frames as f64
        }
    }

    /// The stop rule: fewer than one call per frame, any refused call, or
    /// any failed context read sends us to another pass.
    ///
    /// A window without shape evidence is `Incomplete`, whatever the dispatch
    /// counts say. Stop reasons (a low rate, a refusal, a failed read) choose
    /// another pass whatever the reader says. `Continue` needs shape, reader and
    /// refusal evidence all measured, and no stop reason; with no stop reason
    /// but any of those unmeasured the window is `Incomplete`, not `Continue`
    /// (porto#616's stop rule).
    pub fn verdict(&self) -> Verdict {
        if !self.shape_measured {
            return Verdict::Incomplete;
        }
        let mut reasons = Vec::new();
        for (&why, &n) in &self.refused {
            reasons.push(StopReason::Refused(why, n));
        }
        if self.context_failed > 0 {
            reasons.push(StopReason::ContextFailed(self.context_failed));
        }
        if self.frames == 0 {
            // No rate to judge: refusals and failed reads still stop the pass,
            // and only a window with nothing counted at all is incomplete.
            return if reasons.is_empty() {
                Verdict::Incomplete
            } else {
                Verdict::ChooseAnother(reasons)
            };
        }
        let rate = self.calls_per_frame();
        if rate < 1.0 {
            reasons.push(StopReason::LowRate(rate));
        }
        if !reasons.is_empty() {
            Verdict::ChooseAnother(reasons)
        } else if self.reader_measured && self.refusals_measured {
            Verdict::Continue
        } else {
            Verdict::Incomplete
        }
    }

    /// One line per fact, for the probe's log.
    pub fn summary(&self) -> String {
        let max = self.per_frame.keys().next_back().copied().unwrap_or(0);
        format!(
            "V21c probe: {} frames, {} calls ({:.2} per frame, max {} in a frame), {} groups, \
             {} shapes, refused {:?}, context reads failed {}",
            self.frames,
            self.calls,
            self.calls_per_frame(),
            max,
            self.groups,
            self.by_shape.len(),
            self.refused,
            self.context_failed,
        )
    }
}

impl Default for Counters {
    fn default() -> Self {
        Self::new()
    }
}

static COUNTERS: Mutex<Counters> = Mutex::new(Counters::new());

fn with<R>(f: impl FnOnce(&mut Counters) -> R) -> R {
    let mut guard = COUNTERS.lock().unwrap_or_else(|e| e.into_inner());
    f(&mut guard)
}

/// Counts one call of a candidate pass. Does nothing with the switch off.
pub fn note_call(shape: Shape, groups: u64, context_read_ok: bool) {
    if !on() {
        return;
    }
    with(|c| c.call(shape, groups, context_read_ok));
}

/// Counts one refused call. Does nothing with the switch off.
pub fn note_refusal(why: Refusal) {
    if !on() {
        return;
    }
    with(|c| c.refuse(why));
}

/// Counts the result of one context read (the hook's, before the original runs).
/// `Ok` sets the reader evidence; `Err` counts the failing check by name. Does
/// nothing with the switch off.
pub fn note_context_read(result: Result<(), &'static str>) {
    if !on() {
        return;
    }
    with(|c| c.context_read(result));
}

/// Compute calls (groups [`SITE_GROUPS`]) since the last frame boundary. The
/// hook adds to it lock-free; [`end_frame`] takes it.
static DISPATCHES: AtomicU64 = AtomicU64::new(0);

/// Every call through the call site since the clock opened, or since the last
/// window closed. The hook adds to it lock-free; [`end_frame`] takes it when a
/// window closes.
static SITE_CALLS: AtomicU64 = AtomicU64::new(0);

/// Set once, by the first call through the call site ([`note_site`]).
static FIRST_CALL: AtomicBool = AtomicBool::new(false);

/// Set by the first Present after [`FIRST_CALL`]. Counting starts with the next
/// Present.
static CLOCK_OPEN: AtomicBool = AtomicBool::new(false);

/// Set by the reporter ([`request_close`]). The next Present finishes its frame
/// and moves the window into [`CLOSED`].
static CLOSE: AtomicBool = AtomicBool::new(false);

/// The clock's start and the start of the window in progress, as offsets from
/// the clock's start.
struct Clock {
    start: Option<Instant>,
    window_from: Duration,
}

static CLOCK: Mutex<Clock> = Mutex::new(Clock {
    start: None,
    window_from: Duration::ZERO,
});

/// The window that [`end_frame`] closed, until the reporter takes it.
static CLOSED: Mutex<Option<Closed>> = Mutex::new(None);

/// One window as [`end_frame`] closed it: its counts, and its span as offsets
/// from the clock's start.
#[derive(Debug)]
pub struct Closed {
    counts: Counters,
    from: Duration,
    to: Duration,
}

thread_local! {
    /// Whether the call through the title's call site is in progress on this
    /// thread: set by the hook around the original call, so only the first
    /// dispatch inside it is recorded ([`at_dispatch`]).
    static IN_SITE: Cell<bool> = const { Cell::new(false) };
}

/// Marks the start of a call through the call site on this thread. Does nothing
/// with the switch off.
pub fn site_enter() {
    if on() {
        IN_SITE.with(|f| f.set(true));
    }
}

/// Marks the end of a call through the call site on this thread.
pub fn site_leave() {
    if on() {
        IN_SITE.with(|f| f.set(false));
    }
}

/// Records the shape of the dispatch that the title's call site makes, on this
/// thread. Only the first dispatch inside the call takes the flag set by
/// [`site_enter`], so a call that dispatches twice is recorded once. Called from
/// `State::dispatch` once the pipeline is resolved. It changes nothing the
/// dispatch does, never panics, and does nothing with the switch off.
pub(crate) fn at_dispatch(p: &HostPipeline) {
    if !on() {
        return;
    }
    if !IN_SITE.with(|f| f.replace(false)) {
        return;
    }
    let shape = shape_of(p);
    let replaced = p.stages.iter().any(stage_replaced);
    let pipeline = p as *const HostPipeline as usize;
    let refused = refusal_of(p);
    with(|c| {
        c.observe(shape, replaced, pipeline);
        if let Some(why) = refused {
            c.refuse(why);
        }
        c.mark_refusals_measured();
    });
}

/// The shape of a host pipeline: its stage count, the user-data tables of its
/// translated shaders, and the root views (CBV, SRV, UAV) of its stages.
/// `constants` and `uav_texture` are not read here (a stage carries no
/// root-constant count and no texture-UAV count), so they stay 0 and must not
/// be read from this record.
fn shape_of(p: &HostPipeline) -> Shape {
    let sat = |n: usize| u8::try_from(n).unwrap_or(u8::MAX);
    let tables: usize = p
        .stages
        .iter()
        .map(|s| translated_of(s).map_or(0, |t| t.host.user_data.len()))
        .sum();
    let views: usize = p
        .stages
        .iter()
        .map(|s| s.root_cbvs.len() + s.root_srvs.len() + s.root_uavs.len())
        .sum();
    Shape {
        stages: sat(p.stages.len()),
        tables: sat(tables),
        root_views: sat(views),
        constants: 0,
        uav_texture: false,
    }
}

/// The translation a stage runs: its quad mask variant when it has one.
fn translated_of(s: &Stage) -> Option<&Translated> {
    if s.quad {
        s.shader.quad_translated()
    } else {
        s.shader.translated()
    }
}

/// Whether a stage runs a replacement's code (`Translated.replaced`).
fn stage_replaced(s: &Stage) -> bool {
    translated_of(s).is_some_and(|t| t.replaced)
}

/// Counts one call through the title's call site, with its group counts.
/// Called from the hook: a few atomic stores and adds, nothing else. Does
/// nothing with the switch off.
#[inline]
pub fn note_site(groups: [u64; 3]) {
    if on() {
        FIRST_CALL.store(true, Ordering::Relaxed);
        SITE_CALLS.fetch_add(1, Ordering::Relaxed);
        if groups == SITE_GROUPS {
            DISPATCHES.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Closes the frame on each Present; the dispatch entries since the last one
/// are its calls. The first Present after the first call through the site
/// opens the clock instead: its frame is not counted, and the call counters
/// start from zero, so boot and menu are out of the call count. When the
/// reporter has set [`CLOSE`], this frame is the window's last: it finishes the
/// frame and moves the counters into [`CLOSED`] in the same call. Does nothing
/// with the switch off.
pub fn end_frame() {
    crate::v21b::end_frame(); // porto: V21b image comparator (LARP_V21B_COMPARE), moesuito-dev/porto#620.
    if !on() {
        return;
    }
    if !CLOCK_OPEN.load(Ordering::Acquire) {
        if FIRST_CALL.load(Ordering::Relaxed) {
            DISPATCHES.store(0, Ordering::Relaxed);
            SITE_CALLS.store(0, Ordering::Relaxed);
            let _ = take();
            lock_clock().start = Some(Instant::now());
            CLOCK_OPEN.store(true, Ordering::Release);
            tracing::info!(
                "V21c probe: clock started at the first Present after the first call through the site"
            );
        }
        return;
    }
    let calls = DISPATCHES.swap(0, Ordering::Relaxed);
    with(|c| {
        c.add_calls(calls);
        c.end_frame();
    });
    if CLOSE.swap(false, Ordering::AcqRel) {
        close_window();
    }
}

/// Moves the window in progress into [`CLOSED`], with the site counter.
fn close_window() {
    let site = SITE_CALLS.swap(0, Ordering::Relaxed);
    let mut counts = take();
    counts.site_calls += site;
    let (from, to) = {
        let mut clock = lock_clock();
        let Some(start) = clock.start else { return };
        let to = start.elapsed();
        (std::mem::replace(&mut clock.window_from, to), to)
    };
    *CLOSED.lock().unwrap_or_else(|e| e.into_inner()) = Some(Closed { counts, from, to });
}

fn lock_clock() -> std::sync::MutexGuard<'static, Clock> {
    CLOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether the clock is open, that is, counting has started. The reporter waits
/// for it.
pub fn clock_open() -> bool {
    CLOCK_OPEN.load(Ordering::Acquire)
}

/// Asks the next Present to close the window in progress. Called by the reporter.
pub fn request_close() {
    CLOSE.store(true, Ordering::Release);
}

/// The window that the last close produced, if the reporter has not taken it.
pub fn take_closed() -> Option<Closed> {
    CLOSED.lock().unwrap_or_else(|e| e.into_inner()).take()
}

/// Takes the counts of the window so far and starts the next one.
pub fn take() -> Counters {
    with(std::mem::take)
}

/// The adapter's name and driver version, logged by the host once it is known.
static DRIVER: OnceLock<String> = OnceLock::new();

/// Records the adapter text the probe's lines carry.
pub fn set_driver(text: String) {
    let _ = DRIVER.set(text);
}

/// Logs the adapter's name and user-mode driver version once, and records them
/// for the armed line. The name is the DXGI description; the version is
/// `CheckInterfaceSupport`'s (the Windows driver string is not in DXGI). Called by
/// the host right after the adapter is made. Does nothing with the switch off.
pub fn note_adapter(adapter: Option<&IDXGIAdapter3>) {
    if !on() {
        return;
    }
    let Some(a) = adapter else {
        return;
    };
    // SAFETY: `a` is a live adapter the host holds for the device's life; both
    // calls only read it.
    let (name, umd) = unsafe {
        let name = a
            .GetDesc1()
            .map(|d| {
                let n = d
                    .Description
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(d.Description.len());
                String::from_utf16_lossy(&d.Description[..n])
            })
            .unwrap_or_else(|_| "adapter name unknown".into());
        let umd = a.CheckInterfaceSupport(&IDXGIDevice::IID).map(|v| {
            let (hi, lo) = ((v >> 32) as u32, v as u32);
            format!("{}.{}.{}.{}", hi >> 16, hi & 0xffff, lo >> 16, lo & 0xffff)
        });
        (name, umd)
    };
    let text = format!(
        "{name}; {}",
        umd.unwrap_or_else(|_| "UMD version unavailable".into())
    );
    tracing::info!("V21c probe: adapter {text}");
    set_driver(text);
}

/// The line logged once when the probe arms: the call site it patched, the
/// target it leads to, the driver text when it is known, and the subrender
/// workers field. The workers field is the RAW `LARP_SUBRENDER_WORKERS` value
/// (or `"default"` when unset), not the effective worker count: the game trims
/// the value and accepts 6..=8 only. Read the game's own `recording threads`
/// warn line in the same log for the count it applied. The driver is usually
/// not read yet at install time; the adapter line is logged separately as
/// `V21c probe: adapter ...`. The last field is `frame_generation`: the RAW
/// `LARP_FRAME_GENERATION` value, quoted, or `unset` when the variable is not
/// set. The other fields are unchanged.
pub fn armed_line(site: usize) -> String {
    let driver = DRIVER.get().map_or("driver not read", String::as_str);
    let workers = std::env::var("LARP_SUBRENDER_WORKERS").ok();
    let workers = workers.as_deref().unwrap_or("default");
    let frame_generation = match std::env::var("LARP_FRAME_GENERATION") {
        Ok(raw) => format!("{raw:?}"),
        Err(_) => "unset".to_owned(),
    };
    format!(
        "V21c probe: armed=yes site={site:#x} (title+{CALL_SITE_RVA:#x}) target=title+{DISPATCH_RVA:#x} driver=\"{driver}\" workers={workers:?} frame_generation={frame_generation}"
    )
}

/// Why [`site_matches`] refuses the call site.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SiteMismatch {
    /// The byte at the call site is not `E8`: not a direct call.
    NotCall,
    /// The five bytes are a call, but not the expected call to the target.
    WrongTarget,
    /// The bytes around the call do not hash to [`SITE_FNV1A64`].
    WindowDiffers,
}

/// The digest input of a site window: the bytes before the call and its opcode,
/// then the bytes after it. The four operand bytes are left out.
fn site_digest_input(window: &[u8; SITE_WINDOW_LEN]) -> [u8; SITE_DIGEST_LEN] {
    let mut digest = [0u8; SITE_DIGEST_LEN];
    let head = SITE_WINDOW_BEFORE + 1;
    digest[..head].copy_from_slice(&window[..head]);
    digest[head..].copy_from_slice(&window[SITE_WINDOW_BEFORE + 5..]);
    digest
}

/// Checks a [`SITE_WINDOW_LEN`]-byte window (the bytes from
/// [`SITE_WINDOW_BEFORE`] before [`CALL_SITE_RVA`]) against the call the probe
/// was written for. It reads no memory. In order: the call's opcode, its five
/// bytes, then the digest of the bytes around it.
pub fn site_matches(window: &[u8; SITE_WINDOW_LEN]) -> Result<(), SiteMismatch> {
    let call = &window[SITE_WINDOW_BEFORE..SITE_WINDOW_BEFORE + 5];
    if call[0] != 0xE8 {
        return Err(SiteMismatch::NotCall);
    }
    if call != expected_call_bytes().as_slice() {
        return Err(SiteMismatch::WrongTarget);
    }
    if fnv1a64(&site_digest_input(window)) != SITE_FNV1A64 {
        return Err(SiteMismatch::WindowDiffers);
    }
    Ok(())
}

/// The offset in the image of the site window, if the whole window lies inside
/// an image `image_len` bytes long.
pub fn site_window_start(image_len: usize) -> Option<usize> {
    let start = (CALL_SITE_RVA as usize).checked_sub(SITE_WINDOW_BEFORE)?;
    let end = start.checked_add(SITE_WINDOW_LEN)?;
    (end <= image_len).then_some(start)
}

/// Checks that the call at `base + CALL_SITE_RVA` matches the reference build
/// ([`site_matches`]), regardless of whether `LARP_V21C_PROBE` is on, so a
/// shared hook (such as V21b's comparator) can verify the same call site
/// without enabling V21c's probe.
///
/// # Safety
/// `base` is the mapped title image, `image_len` bytes long.
pub unsafe fn site_ok(base: usize, image_len: usize) -> bool {
    let Some(start) = site_window_start(image_len) else {
        tracing::warn!(
            "V21c site check: the call site at title+{CALL_SITE_RVA:#x} is outside the image ({image_len} bytes); not armed"
        );
        return false;
    };
    // SAFETY: the mapped image, and the window is inside it (checked above).
    let bytes = unsafe { std::slice::from_raw_parts((base + start) as *const u8, SITE_WINDOW_LEN) };
    let mut window = [0u8; SITE_WINDOW_LEN];
    window.copy_from_slice(bytes);
    match site_matches(&window) {
        Ok(()) => true,
        Err(SiteMismatch::WindowDiffers) => {
            let digest = fnv1a64(&site_digest_input(&window));
            tracing::warn!(
                "V21c site check: the call site at title+{CALL_SITE_RVA:#x} does not match (WindowDiffers; window digest 0x{digest:016x}); not armed"
            );
            false
        }
        Err(reason) => {
            tracing::warn!(
                "V21c site check: the call site at title+{CALL_SITE_RVA:#x} does not match ({reason:?}); not armed"
            );
            false
        }
    }
}

/// Whether the probe arms: the call at `base + CALL_SITE_RVA` is the one the
/// probe was written for ([`site_matches`]). Off, it returns `false` and reads
/// nothing. A window outside the image, or one that does not match, is logged
/// with its reason and does not arm.
///
/// # Safety
/// `base` is the mapped title image, `image_len` bytes long.
pub unsafe fn arm(base: usize, image_len: usize) -> bool {
    if !on() {
        return false;
    }
    // SAFETY: caller's contract matches `site_ok`.
    unsafe { site_ok(base, image_len) }
}

/// The line for window `window`, from the window the reporter took out of
/// [`take_closed`].
pub fn report_line(window: u64, closed: &Closed) -> String {
    format_window(window, closed)
}

/// `{k:n,...}` for the frame histogram: calls in a frame -> frames.
fn per_frame_text(per_frame: &BTreeMap<u64, u64>) -> String {
    let parts: Vec<String> = per_frame.iter().map(|(k, v)| format!("{k}:{v}")).collect();
    format!("{{{}}}", parts.join(","))
}

/// `{name:n,...}` for the reader's failures by check name, or `none`.
fn reader_failures_text(failures: &BTreeMap<&'static str, u64>) -> String {
    if failures.is_empty() {
        return "none".to_string();
    }
    let parts: Vec<String> = failures.iter().map(|(k, v)| format!("{k}:{v}")).collect();
    format!("{{{}}}", parts.join(","))
}

/// The window line. `calls` comes from the dispatch counter and `site_calls`
/// from the call site's counter; the two are swapped under separate locks, so
/// they can differ by a few per window. That is accepted (not a bug).
fn format_window(window: u64, closed: &Closed) -> String {
    let c = &closed.counts;
    let secs = (closed.to - closed.from).as_secs_f64();
    let fps = if secs > 0.0 {
        c.frames as f64 / secs
    } else {
        0.0
    };
    // Continue with the three checks that are static only (no larp counterpart,
    // or no candidate table): labelled, so nobody reads them as measured.
    let verdict = match c.verdict() {
        Verdict::Continue => "Continue (static: ambient, probe, table-slot)".to_owned(),
        other => format!("{other:?}"),
    };
    format!(
        "V21c probe: window {window} counted-from=first-call+{:.2}-{:.2}s secs={secs:.2} frames={} calls={} site_calls={} observed={} calls_per_frame={:.4} per_frame={} fps={fps:.2} reader_failures={} refusals={} verdict={verdict}",
        closed.from.as_secs_f64(),
        closed.to.as_secs_f64(),
        c.frames,
        c.calls,
        c.site_calls,
        c.observed,
        c.calls_per_frame(),
        per_frame_text(&c.per_frame),
        reader_failures_text(&c.reader_failures),
        if c.refusals_measured {
            "measured"
        } else {
            "unmeasured"
        },
    )
}

/// The stop rule over the counts so far. `Incomplete` with the switch off.
pub fn verdict() -> Verdict {
    if !on() {
        return Verdict::Incomplete;
    }
    with(|c| c.verdict())
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONE: Shape = Shape {
        stages: 1,
        tables: 1,
        root_views: 2,
        constants: 0,
        uav_texture: false,
    };

    #[test]
    fn switch_is_on_only_for_one() {
        assert!(!switch_is_on(None));
        assert!(!switch_is_on(Some(OsStr::new("0"))));
        assert!(!switch_is_on(Some(OsStr::new("on"))));
        assert!(!switch_is_on(Some(OsStr::new(""))));
        assert!(switch_is_on(Some(OsStr::new("1"))));
    }

    #[test]
    fn counts_calls_per_frame() {
        let mut c = Counters::new();
        for n in [2u64, 0, 4] {
            for _ in 0..n {
                c.call(ONE, 8, true);
            }
            c.end_frame();
        }
        assert_eq!(c.calls, 6);
        assert_eq!(c.frames, 3);
        assert_eq!(c.calls_per_frame(), 2.0);
        assert_eq!(c.per_frame.get(&0), Some(&1));
        assert_eq!(c.per_frame.get(&2), Some(&1));
        assert_eq!(c.per_frame.get(&4), Some(&1));
        assert_eq!(c.groups, 48);
        assert!(c.summary().contains("max 4 in a frame"));
    }

    #[test]
    fn no_frames_is_incomplete() {
        let mut c = Counters::new();
        c.call(ONE, 1, true);
        assert_eq!(c.verdict(), Verdict::Incomplete);
    }

    #[test]
    fn one_call_per_frame_or_more_continues() {
        let mut c = Counters::new();
        for _ in 0..3 {
            c.call(ONE, 1, true);
            c.end_frame();
        }
        // Continue needs the reader and the refusals too.
        c.reader_measured = true;
        c.mark_refusals_measured();
        assert_eq!(c.verdict(), Verdict::Continue);
    }

    #[test]
    fn clean_window_without_refusals_measured_is_incomplete() {
        let mut c = Counters::new();
        for _ in 0..3 {
            c.call(ONE, 1, true);
            c.end_frame();
        }
        c.reader_measured = true;
        assert!(!c.refusals_measured);
        assert_eq!(c.verdict(), Verdict::Incomplete);
    }

    #[test]
    fn shape_without_reader_is_incomplete_not_continue() {
        let mut c = Counters::new();
        for _ in 0..3 {
            c.call(ONE, 1, true);
            c.end_frame();
        }
        assert!(c.shape_measured);
        assert!(!c.reader_measured);
        assert_eq!(c.verdict(), Verdict::Incomplete);
    }

    #[test]
    fn observe_counts_shape_replacements_and_distinct_pipelines() {
        let mut c = Counters::new();
        c.observe(ONE, false, 0x10);
        c.observe(ONE, true, 0x10);
        c.observe(ONE, false, 0x20);
        assert!(c.shape_measured);
        assert_eq!(c.observed, 3);
        assert_eq!(c.replaced, 1);
        assert_eq!(c.pipelines.len(), 2);
        assert_eq!(c.by_shape.get(&ONE), Some(&3));
        assert_eq!(c.calls, 0, "observe does not count a call");
    }

    #[test]
    fn observed_shape_without_reader_is_incomplete() {
        let mut c = Counters::new();
        for _ in 0..2 {
            c.observe(ONE, false, 1);
            c.add_calls(1);
            c.end_frame();
        }
        assert_eq!(c.verdict(), Verdict::Incomplete);
    }

    #[test]
    fn calls_without_shape_are_incomplete_even_with_a_reader() {
        let mut c = Counters::new();
        for _ in 0..3 {
            c.add_calls(2);
            c.end_frame();
        }
        c.reader_measured = true;
        assert!(!c.shape_measured);
        assert_eq!(c.verdict(), Verdict::Incomplete);
    }

    #[test]
    fn fewer_than_one_call_per_frame_chooses_another_pass() {
        let mut c = Counters::new();
        c.call(ONE, 1, true);
        c.end_frame();
        c.end_frame();
        assert_eq!(
            c.verdict(),
            Verdict::ChooseAnother(vec![StopReason::LowRate(0.5)])
        );
    }

    /// A compute pass that the recorder takes: one stage, one table constant
    /// word at dword 0 of a 2-dword parameter, no views, no indexed tables.
    fn clean() -> Recorded {
        Recorded {
            compute: true,
            stages: 1,
            words: vec![(true, 0)],
            user_data: Some((3, 2)),
            root_srvs: Vec::new(),
            root_views: 0,
            table_shape_ok: true,
        }
    }

    #[test]
    fn larps_own_srv_slots_are_not_title_views() {
        use larp_shader::emit::{SLOT_MEMORY, SLOT_STRIDES, SLOT_TABLES};
        assert!(is_infrastructure_srv(SLOT_TABLES));
        assert!(is_infrastructure_srv(SLOT_MEMORY));
        assert!(is_infrastructure_srv(SLOT_STRIDES));
        assert!(
            !is_infrastructure_srv(3),
            "a title's raw view is not infrastructure"
        );
    }

    #[test]
    fn a_clean_compute_pass_is_not_refused() {
        assert_eq!(refusal_of_parts(&clean()), None);
    }

    #[test]
    fn each_check_refuses_with_its_name() {
        let mut r = clean();
        r.stages = 2;
        assert_eq!(refusal_of_parts(&r), Some(Refusal::MoreStages));

        let mut r = clean();
        r.words.push((true, 1));
        assert_eq!(refusal_of_parts(&r), Some(Refusal::ConstantsNotOne));

        let mut r = clean();
        r.user_data = None;
        assert_eq!(refusal_of_parts(&r), Some(Refusal::ConstantsNotOne));

        let mut r = clean();
        r.root_srvs = vec![7];
        assert_eq!(refusal_of_parts(&r), Some(Refusal::RootSrv));

        let mut r = clean();
        r.root_srvs = vec![larp_shader::emit::SLOT_STRIDES];
        assert_eq!(refusal_of_parts(&r), None, "the strides table is allowed");

        let mut r = clean();
        r.root_srvs = vec![
            larp_shader::emit::SLOT_STRIDES,
            larp_shader::emit::SLOT_STRIDES,
        ];
        assert_eq!(refusal_of_parts(&r), Some(Refusal::RootSrv));

        let mut r = clean();
        r.compute = false;
        assert_eq!(refusal_of_parts(&r), Some(Refusal::NotCompute));

        let mut r = clean();
        r.root_views = 1;
        assert_eq!(refusal_of_parts(&r), Some(Refusal::RootCbvUav));

        let mut r = clean();
        r.words = vec![(false, 0)];
        assert_eq!(refusal_of_parts(&r), Some(Refusal::NotTable));

        let mut r = clean();
        r.words = vec![(true, 2)];
        assert_eq!(refusal_of_parts(&r), Some(Refusal::ConstantsDoNotFit));

        let mut r = clean();
        r.user_data = Some((3, MOST_DWORDS + 1));
        r.words = vec![(true, 0)];
        assert_eq!(refusal_of_parts(&r), Some(Refusal::ConstantsDoNotFit));

        let mut r = clean();
        r.table_shape_ok = false;
        assert_eq!(refusal_of_parts(&r), Some(Refusal::TableShape));
    }

    #[test]
    fn refused_or_unread_calls_choose_another_pass() {
        let mut c = Counters::new();
        for _ in 0..2 {
            c.call(ONE, 1, true);
            c.end_frame();
        }
        c.refuse(Refusal::RootSrv);
        c.refuse(Refusal::RootSrv);
        c.call(ONE, 1, false);
        assert_eq!(
            c.verdict(),
            Verdict::ChooseAnother(vec![
                StopReason::Refused(Refusal::RootSrv, 2),
                StopReason::ContextFailed(1),
            ])
        );
    }

    #[test]
    fn zero_frames_with_a_context_failure_chooses_another() {
        let mut c = Counters::new();
        c.call(ONE, 1, false);
        assert_eq!(
            c.verdict(),
            Verdict::ChooseAnother(vec![StopReason::ContextFailed(1)])
        );
    }

    #[test]
    fn zero_frames_and_nothing_counted_is_incomplete() {
        let c = Counters::new();
        assert_eq!(c.verdict(), Verdict::Incomplete);
    }

    #[test]
    fn expected_call_is_e8_to_the_dispatch_entry() {
        assert_eq!(expected_call_bytes(), [0xE8, 0x0A, 0xD2, 0xBE, 0xFE]);
    }

    #[test]
    fn fnv1a64_known_vectors() {
        assert_eq!(fnv1a64(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a64(b"a"), 0xaf63_dc4c_8601_ec8c);
    }

    /// Synthetic window: NOP filler with `call` as the five bytes at the call.
    fn synthetic_window(call: [u8; 5]) -> [u8; SITE_WINDOW_LEN] {
        let mut window = [0x90u8; SITE_WINDOW_LEN];
        window[SITE_WINDOW_BEFORE..SITE_WINDOW_BEFORE + 5].copy_from_slice(&call);
        window
    }

    #[test]
    fn site_refuses_a_non_call() {
        let mut window = synthetic_window(expected_call_bytes());
        window[SITE_WINDOW_BEFORE] = 0xE9;
        assert_eq!(site_matches(&window), Err(SiteMismatch::NotCall));
        assert_eq!(
            site_matches(&synthetic_window([0; 5])),
            Err(SiteMismatch::NotCall)
        );
    }

    #[test]
    fn site_refuses_a_call_to_another_target() {
        let mut call = expected_call_bytes();
        call[1] ^= 0x01;
        assert_eq!(
            site_matches(&synthetic_window(call)),
            Err(SiteMismatch::WrongTarget)
        );
    }

    #[test]
    fn site_refuses_a_window_that_differs() {
        // The right call with synthetic neighbours: the digest cannot match.
        assert_eq!(
            site_matches(&synthetic_window(expected_call_bytes())),
            Err(SiteMismatch::WindowDiffers)
        );
    }

    #[test]
    fn digest_leaves_out_the_call_operand() {
        let a = synthetic_window(expected_call_bytes());
        let mut b = a;
        b[SITE_WINDOW_BEFORE + 1..SITE_WINDOW_BEFORE + 5].fill(0x77);
        assert_eq!(site_digest_input(&a), site_digest_input(&b));
        assert_eq!(site_digest_input(&a).len(), 33);
    }

    #[test]
    fn site_window_must_fit_in_the_image() {
        let end = CALL_SITE_RVA as usize + 5 + SITE_WINDOW_AFTER;
        assert_eq!(
            site_window_start(end),
            Some(CALL_SITE_RVA as usize - SITE_WINDOW_BEFORE)
        );
        assert_eq!(site_window_start(end - 1), None);
        assert_eq!(site_window_start(0), None);
    }

    #[test]
    fn dispatches_fold_into_the_frame() {
        let mut c = Counters::new();
        c.add_calls(3);
        c.end_frame();
        c.add_calls(1);
        c.end_frame();
        assert_eq!(c.frames, 2);
        assert_eq!(c.calls, 4);
        assert_eq!(c.per_frame.get(&3), Some(&1));
        assert_eq!(c.per_frame.get(&1), Some(&1));
    }

    #[test]
    fn window_line_has_counts_and_verdict() {
        let mut c = Counters::new();
        for n in [2u64, 4] {
            c.call(ONE, 1, true);
            c.add_calls(n);
            c.end_frame();
        }
        c.site_calls = 9;
        c.observed = 5;
        c.reader_measured = true;
        c.mark_refusals_measured();
        let closed = Closed {
            counts: c,
            from: Duration::from_secs(240),
            to: Duration::from_secs(360),
        };
        assert_eq!(
            format_window(3, &closed),
            "V21c probe: window 3 counted-from=first-call+240.00-360.00s secs=120.00 frames=2 \
             calls=8 site_calls=9 observed=5 calls_per_frame=4.0000 per_frame={3:1,5:1} \
             fps=0.02 reader_failures=none refusals=measured verdict=Continue (static: ambient, probe, table-slot)"
        );
    }

    /// The live path: each frame's dispatches (`note_site` with [1,1,1]) are
    /// folded in by `end_frame` through `add_calls`, and no `note_call` runs.
    /// `note_site` itself reads the env switch and global atomics, so this
    /// drives `Counters` the way that path does.
    #[test]
    fn dispatch_only_window_is_incomplete() {
        assert_eq!(SITE_GROUPS, [1, 1, 1]);
        let mut c = Counters::new();
        for _ in 0..3 {
            c.add_calls(1);
            c.end_frame();
        }
        c.site_calls = 3;
        assert_eq!(c.verdict(), Verdict::Incomplete);
        let closed = Closed {
            counts: c,
            from: Duration::ZERO,
            to: Duration::from_secs(60),
        };
        assert!(format_window(1, &closed).ends_with("verdict=Incomplete"));
    }

    #[test]
    fn reader_success_sets_evidence_and_failures_count_by_name() {
        let mut c = Counters::new();
        c.context_read(Err("ListNull"));
        c.context_read(Err("ListNull"));
        c.context_read(Err("ProgramRead"));
        assert!(!c.reader_measured, "failures are not success");
        assert_eq!(c.context_failed, 3);
        assert_eq!(c.reader_failures.get("ListNull"), Some(&2));
        assert_eq!(c.reader_failures.get("ProgramRead"), Some(&1));
        assert_eq!(c.calls, 0, "a context read counts no call");
        c.context_read(Ok(()));
        assert!(c.reader_measured);
    }

    #[test]
    fn reader_failures_with_shape_choose_another_not_continue() {
        let mut c = Counters::new();
        for _ in 0..3 {
            c.observe(ONE, false, 1);
            c.add_calls(1);
            c.end_frame();
        }
        c.context_read(Ok(()));
        c.context_read(Err("HeapGlobal"));
        assert_eq!(
            c.verdict(),
            Verdict::ChooseAnother(vec![StopReason::ContextFailed(1)])
        );
    }

    #[test]
    fn clean_reader_and_shape_continue() {
        let mut c = Counters::new();
        for _ in 0..3 {
            c.observe(ONE, false, 1);
            c.add_calls(1);
            c.end_frame();
        }
        c.context_read(Ok(()));
        c.mark_refusals_measured();
        assert_eq!(c.verdict(), Verdict::Continue);
    }

    #[test]
    fn window_line_names_reader_failures() {
        let mut c = Counters::new();
        c.observe(ONE, false, 1);
        c.add_calls(1);
        c.end_frame();
        c.context_read(Err("ListNull"));
        c.context_read(Err("ListNull"));
        c.context_read(Err("PipelineNull"));
        let closed = Closed {
            counts: c,
            from: Duration::ZERO,
            to: Duration::from_secs(120),
        };
        let line = format_window(2, &closed);
        assert!(
            line.contains("reader_failures={ListNull:2,PipelineNull:1} "),
            "{line}"
        );
        assert!(
            line.ends_with("verdict=ChooseAnother([ContextFailed(3)])"),
            "{line}"
        );
    }
}
