//! V21d counters-only probe (porto#621): V6's graphics pass on larp. It
//! counts the calls of V6's draw call site per frame, by recording thread and
//! by context, records the pipeline's shape and whether its shader is a
//! replacement, counts the context reader's failures by kind, and checks the
//! site's bytes, for the stop rule of the probe.
//!
//! Behind `LARP_V21D_PROBE=1`, off by default. With the switch off every entry
//! point here returns before it does anything, and `larp_hle::v21d` places no
//! hook. With it on, [`arm`] checks the bytes around the call site and, only
//! when they are the reference build's, `larp_hle::v21d` redirects that one
//! call through `callhook` to [`on_call`], which reads the context and counts,
//! then the title's call runs as before. It changes nothing the game draws.
//! The recorder waits for V21c (the task's step rule).

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::sync::{Mutex, OnceLock};

/// The switch that turns the probe on.
pub const SWITCH: &str = "LARP_V21D_PROBE";

/// V6's call site on the reference build (1.0.2.1): the `call` instruction
/// to the three-argument draw thunk, as an RVA. Its draw has 3 vertices from
/// vertex 0, one instance: a full-screen pass.
pub const CALL_SITE_RVA: u32 = 0x0110_9bff;

/// The draw thunk the call at [`CALL_SITE_RVA`] goes to, as an RVA.
pub const THUNK_RVA: u32 = 0x0517_acc0;

/// Bytes kept on each side of the 5-byte call for the window hash (V6's).
pub const WINDOW_BEFORE: usize = 16;
pub const WINDOW_AFTER: usize = 16;
/// The whole window: the bytes before, the call, the bytes after.
pub const WINDOW_LEN: usize = WINDOW_BEFORE + 5 + WINDOW_AFTER;

/// V6's window hash of the reference build (FNV-1a over the bytes before,
/// the `0xe8` opcode and the bytes after; the displacement left out).
pub const WINDOW_HASH: u64 = 0xced5_7e78_4b50_693f;

/// The draw V6 records: vertices and first vertex.
pub const VERTICES: u32 = 3;
pub const START_VERTEX: u32 = 0;

/// Whether the probe is on. Off, nothing below is reached past this check.
#[inline]
pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| switch_is_on(std::env::var_os(SWITCH).as_deref()))
}

fn switch_is_on(value: Option<&OsStr>) -> bool {
    value.and_then(|v| v.to_str()) == Some("1")
}

/// FNV-1a over `before`, the opcode and `after` (V6's `window_hash`).
pub fn window_hash(before: &[u8], opcode: u8, after: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for &byte in before.iter().chain(std::iter::once(&opcode)).chain(after) {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// What the bytes around the call site say.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Site {
    /// The window hashes to [`WINDOW_HASH`] and the call goes to the thunk.
    Unchanged,
    /// The window is shorter than [`WINDOW_LEN`] or could not be read.
    Unread,
    /// The byte at the site is not a `call rel32`.
    NotACall,
    /// The window's bytes differ from the reference build's.
    OtherBytes,
    /// The bytes match but the call goes somewhere else.
    OtherTarget,
}

/// Checks `window`: the [`WINDOW_LEN`] bytes that start [`WINDOW_BEFORE`]
/// bytes before the call at `call_rva`, with the expected `hash` and `thunk`.
pub fn check_window(window: &[u8], call_rva: u32, hash: u64, thunk: u32) -> Site {
    if window.len() < WINDOW_LEN {
        return Site::Unread;
    }
    let call = &window[WINDOW_BEFORE..WINDOW_BEFORE + 5];
    if call[0] != 0xe8 {
        return Site::NotACall;
    }
    let after = &window[WINDOW_BEFORE + 5..WINDOW_LEN];
    if window_hash(&window[..WINDOW_BEFORE], call[0], after) != hash {
        return Site::OtherBytes;
    }
    let displacement = i32::from_le_bytes([call[1], call[2], call[3], call[4]]);
    let target = i64::from(call_rva) + 5 + i64::from(displacement);
    if target != i64::from(thunk) {
        return Site::OtherTarget;
    }
    Site::Unchanged
}

/// The pipeline's shape at one call, read from the context at the call.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Shape {
    /// Colour targets bound.
    pub colour_targets: u8,
    /// A depth target is bound.
    pub depth: bool,
    /// The first colour target's format (DXGI).
    pub format: u32,
    /// The first colour target's size.
    pub width: u32,
    pub height: u32,
    /// The primitive topology (D3D).
    pub topology: u8,
    /// The draw's vertices and first vertex.
    pub vertices: u32,
    pub start_vertex: u32,
    /// The pixel shader is one larp replaces.
    pub replaced_shader: bool,
}

/// Why a shape is refused (V6's filter on the candidate: one colour target,
/// no depth, a topology the PC has, the full-screen draw).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Refusal {
    /// Not exactly one colour target.
    ColourTargets,
    /// A depth target is bound.
    Depth,
    /// A topology the PC does not have (rectangles, quads, points lists of
    /// the console's own kinds).
    Topology,
    /// Not 3 vertices from vertex 0.
    UnexpectedShape,
}

/// The console topologies with no PC equivalent (V6's candidate filter).
const CONSOLE_TOPOLOGIES: [u8; 3] = [6, 0x11, 0x13];

impl Shape {
    /// The first reason the recorder would refuse this shape, if any. A
    /// replaced shader is not a refusal: it is counted for the image rule.
    pub fn refusal(&self) -> Option<Refusal> {
        if self.colour_targets != 1 {
            Some(Refusal::ColourTargets)
        } else if self.depth {
            Some(Refusal::Depth)
        } else if CONSOLE_TOPOLOGIES.contains(&self.topology) {
            Some(Refusal::Topology)
        } else if self.vertices != VERTICES || self.start_vertex != START_VERTEX {
            Some(Refusal::UnexpectedShape)
        } else {
            None
        }
    }
}

/// Why the context reader could not read a call (the kinds of V6's reader).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ReadFailure {
    /// The context could not be read.
    Unreadable,
    /// No command list on the context.
    NoList,
    /// No program bound.
    NoProgram,
    /// The pipeline is still being made.
    PipelinePending,
    /// No root signature.
    NoRootSignature,
    /// The render targets could not be read.
    Targets,
    /// The vertex or index state could not be read.
    Geometry,
    /// A callback is pending on the context.
    Callback,
    /// The root arguments could not be read.
    RootArguments,
}

/// One reason the stop rule sends us to another pass.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum StopReason {
    /// The bytes at the site are not the reference build's.
    SiteChanged(Site),
    /// Fewer than one call per frame on average over the window.
    LowRate(f64),
    /// Calls of a refused shape, this many times.
    Refused(Refusal, u64),
    /// The context reader failed this many times, for this reason.
    ReadFailed(ReadFailure, u64),
}

/// The stop rule's outcome for a window.
#[derive(Clone, Debug, PartialEq)]
pub enum Verdict {
    /// No frame was counted and nothing stops the pass yet.
    Incomplete,
    /// No stop reason: the pass may go on to the recorder step.
    Continue,
    /// Choose another pass; the reasons say why.
    ChooseAnother(Vec<StopReason>),
}

/// Counts for one window of frames.
#[derive(Debug)]
pub struct Counters {
    site: Option<Site>,
    /// Frames since the first call: the menu and the load never draw the
    /// pass, so the frames before it are not counted against its rate.
    frames: u64,
    calls: u64,
    frame_calls: u64,
    /// Frames and calls since the last report.
    window_frames: u64,
    window_calls: u64,
    /// Calls in a frame -> number of frames with that many calls.
    per_frame: BTreeMap<u64, u64>,
    /// Calls by recording thread (OS thread id).
    by_thread: BTreeMap<u32, u64>,
    /// Calls by context (its address).
    by_context: BTreeMap<usize, u64>,
    by_shape: BTreeMap<Shape, u64>,
    refused: BTreeMap<Refusal, u64>,
    read_failed: BTreeMap<ReadFailure, u64>,
}

impl Counters {
    pub const fn new() -> Self {
        Self {
            site: None,
            frames: 0,
            calls: 0,
            frame_calls: 0,
            window_frames: 0,
            window_calls: 0,
            per_frame: BTreeMap::new(),
            by_thread: BTreeMap::new(),
            by_context: BTreeMap::new(),
            by_shape: BTreeMap::new(),
            refused: BTreeMap::new(),
            read_failed: BTreeMap::new(),
        }
    }

    /// What the site's bytes said when the probe armed.
    pub fn site(&mut self, site: Site) {
        self.site = Some(site);
    }

    /// One call at the site in the current frame, on `thread`, with the
    /// context at `context`. `shape` is `Err` when the reader failed.
    pub fn call(&mut self, thread: u32, context: usize, shape: Result<Shape, ReadFailure>) {
        self.calls += 1;
        self.frame_calls += 1;
        self.window_calls += 1;
        *self.by_thread.entry(thread).or_default() += 1;
        *self.by_context.entry(context).or_default() += 1;
        match shape {
            Ok(shape) => {
                *self.by_shape.entry(shape).or_default() += 1;
                if let Some(why) = shape.refusal() {
                    *self.refused.entry(why).or_default() += 1;
                }
            }
            Err(why) => *self.read_failed.entry(why).or_default() += 1,
        }
    }

    /// Closes the current frame (counted only once the site has been called).
    pub fn end_frame(&mut self) {
        if self.calls == 0 {
            return;
        }
        self.frames += 1;
        self.window_frames += 1;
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

    /// The stop rule: changed bytes at the site, fewer than one call per
    /// frame, a refused shape or a reader failure sends us to another pass.
    pub fn verdict(&self) -> Verdict {
        let mut reasons = Vec::new();
        if let Some(site) = self.site.filter(|&s| s != Site::Unchanged) {
            reasons.push(StopReason::SiteChanged(site));
        }
        for (&why, &n) in &self.refused {
            reasons.push(StopReason::Refused(why, n));
        }
        for (&why, &n) in &self.read_failed {
            reasons.push(StopReason::ReadFailed(why, n));
        }
        if self.frames == 0 {
            // No rate to judge: the other reasons still stop the pass, and
            // only a window with nothing against it is incomplete.
            return if reasons.is_empty() {
                Verdict::Incomplete
            } else {
                Verdict::ChooseAnother(reasons)
            };
        }
        // The rate of the last window: the first frames after the first call
        // can still be the scene coming up (108 frames without a call in one
        // street run), which a rate since the first call would hold forever.
        let rate = if self.window_frames > 0 {
            self.window_calls as f64 / self.window_frames as f64
        } else {
            self.calls_per_frame()
        };
        if rate < 1.0 {
            reasons.push(StopReason::LowRate(rate));
        }
        if reasons.is_empty() {
            Verdict::Continue
        } else {
            Verdict::ChooseAnother(reasons)
        }
    }

    /// Starts a new window for the "since the last line" counts.
    pub fn new_window(&mut self) {
        self.window_frames = 0;
        self.window_calls = 0;
    }

    /// One line, for the probe's log.
    pub fn summary(&self) -> String {
        let max = self.per_frame.keys().next_back().copied().unwrap_or(0);
        let replaced: u64 = self
            .by_shape
            .iter()
            .filter(|(s, _)| s.replaced_shader)
            .map(|(_, n)| n)
            .sum();
        format!(
            "V21d probe: site {:?}, {} frames since the first call, {} calls ({:.2} per frame, \
             max {} in a frame; since the last line {} calls in {} frames), \
             {} recording threads, {} contexts, {} shapes ({} calls with a replaced shader), \
             refused {:?}, reader failed {:?}; shapes {:?}",
            self.site,
            self.frames,
            self.calls,
            self.calls_per_frame(),
            max,
            self.window_calls,
            self.window_frames,
            self.by_thread.len(),
            self.by_context.len(),
            self.by_shape.len(),
            replaced,
            self.refused,
            self.read_failed,
            self.by_shape,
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

/// Counts one call at the site. Does nothing with the switch off.
pub fn note_call(thread: u32, context: usize, shape: Result<Shape, ReadFailure>) {
    if !on() {
        return;
    }
    with(|c| c.call(thread, context, shape));
}

/// Context fields the reader looks at, from V6's probe (the title's own
/// layout, the same on every profile of one build).
mod field {
    /// The command list; 0 when the context has none.
    pub const LIST: usize = 0x127c8;
    /// The program (pipeline) bound; 0 when none is.
    pub const PROGRAM: usize = 0x12328;
    /// Colour targets bound (`u32`).
    pub const TARGET_COUNT: usize = 0x1268c;
    /// The depth target's view (`u64`, 0 when none).
    pub const DEPTH: usize = 0x12680;
    /// The colour targets' formats, one byte each.
    pub const TARGET_FORMATS: usize = 0x12410;
    /// The targets' size, two `u32`.
    pub const TARGET_SIZE: usize = 0x126e4;
    /// The primitive topology (one byte).
    pub const TOPOLOGY: usize = 0x1237d;
}

/// Reads a `T` at `at` through the kernel, so that an unmapped page fails
/// the read instead of faulting.
fn read<T: Copy>(at: usize) -> Option<T> {
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut value = std::mem::MaybeUninit::<T>::uninit();
    let mut done = 0usize;
    // SAFETY: a read of our own process into a local of the right size.
    let ok = unsafe {
        ReadProcessMemory(
            GetCurrentProcess(),
            at as *const _,
            value.as_mut_ptr().cast(),
            size_of::<T>(),
            &mut done,
        )
    };
    // SAFETY: the kernel wrote all `size_of::<T>()` bytes.
    (ok != 0 && done == size_of::<T>()).then(|| unsafe { value.assume_init() })
}

/// The [`WINDOW_LEN`] bytes around the call site in the image at `base`.
pub fn window_at(base: usize) -> Option<[u8; WINDOW_LEN]> {
    read(base + CALL_SITE_RVA as usize - WINDOW_BEFORE)
}

/// Reads the pipeline's shape from the context `ctx` at a call of the site.
fn read_shape(ctx: usize, vertices: u32, start_vertex: u32) -> Result<Shape, ReadFailure> {
    let get = |offset| read::<u64>(ctx + offset).ok_or(ReadFailure::Unreadable);
    if get(field::LIST)? == 0 {
        return Err(ReadFailure::NoList);
    }
    if get(field::PROGRAM)? == 0 {
        return Err(ReadFailure::NoProgram);
    }
    let targets: u32 = read(ctx + field::TARGET_COUNT).ok_or(ReadFailure::Targets)?;
    let depth: u64 = read(ctx + field::DEPTH).ok_or(ReadFailure::Targets)?;
    let format: u8 = read(ctx + field::TARGET_FORMATS).ok_or(ReadFailure::Targets)?;
    let [width, height]: [u32; 2] = read(ctx + field::TARGET_SIZE).ok_or(ReadFailure::Targets)?;
    let topology: u8 = read(ctx + field::TOPOLOGY).ok_or(ReadFailure::Geometry)?;
    Ok(Shape {
        colour_targets: u8::try_from(targets).unwrap_or(u8::MAX),
        depth: depth != 0,
        format: u32::from(format),
        width,
        height,
        topology,
        vertices,
        start_vertex,
        // The host pipeline of the context's ready-made pipeline runs a
        // replacement's code in some stage (V21d recorder, porto#621).
        replaced_shader: replaced_at(ctx),
    })
}

/// Whether the ready-made pipeline the context draws with is one larp
/// replaces a shader of (false when it cannot be told).
fn replaced_at(ctx: usize) -> bool {
    /// The ready-made pipeline's entry, and its pipeline (V4's pipeline group).
    const OVERRIDE: usize = 0x12330;
    const ENTRY_PIPELINE: usize = 0x38;
    let Some(entry) = read::<u64>(ctx + OVERRIDE).filter(|&e| e != 0) else {
        return false;
    };
    let Some(pipeline) = read::<u64>(entry as usize + ENTRY_PIPELINE).filter(|&p| p != 0) else {
        return false;
    };
    crate::pipeline::host_pipeline(pipeline as crate::object::This)
        .is_some_and(crate::v21d_direct::replaced)
}

/// One call of the site, from the hook, with the call's arguments: the
/// context, the vertices and the first vertex. Does nothing with the switch
/// off.
pub fn on_call(ctx: usize, vertices: u32, start_vertex: u32) {
    if !on() {
        return;
    }
    // SAFETY: no arguments; the calling thread's id.
    let thread = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
    with(|c| c.call(thread, ctx, read_shape(ctx, vertices, start_vertex)));
}

/// How often the counts and the verdict are logged.
const REPORT_EVERY: std::time::Duration = std::time::Duration::from_secs(30);

/// Closes the frame, and every [`REPORT_EVERY`] logs the counts and the
/// verdict. Does nothing with the switch off.
pub fn end_frame() {
    if !on() {
        return;
    }
    static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    with(|c| c.end_frame());
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let now = std::time::Instant::now();
    match *last {
        None => *last = Some(now),
        Some(at) if now - at >= REPORT_EVERY => {
            *last = Some(now);
            drop(last);
            report();
        }
        Some(_) => {}
    }
}

/// The stop rule over the counts so far. `Incomplete` with the switch off.
pub fn verdict() -> Verdict {
    if !on() {
        return Verdict::Incomplete;
    }
    with(|c| c.verdict())
}

/// Logs the counts and the verdict. Does nothing with the switch off.
pub fn report() {
    if !on() {
        return;
    }
    let (line, verdict) = with(|c| {
        let out = (c.summary(), c.verdict());
        c.new_window();
        out
    });
    tracing::info!("{line}; verdict {verdict:?}");
}

/// Arms the probe with the bytes read around the call site (`None` when the
/// title's image could not be read there). Off, returns `false`. On, it checks
/// the bytes, counts what they say, and returns whether the site is the
/// reference build's: only then does the caller (`larp_hle::v21d`) redirect
/// the call.
pub fn arm(window: Option<&[u8]>) -> bool {
    arm_with(on(), window)
}

fn arm_with(on: bool, window: Option<&[u8]>) -> bool {
    if !on {
        return false;
    }
    let site = window.map_or(Site::Unread, |w| {
        check_window(w, CALL_SITE_RVA, WINDOW_HASH, THUNK_RVA)
    });
    with(|c| c.site(site));
    if site == Site::Unchanged {
        tracing::info!("V21d probe: call site at +{CALL_SITE_RVA:#x} unchanged");
        true
    } else {
        tracing::warn!("V21d probe: call site at +{CALL_SITE_RVA:#x} is {site:?}, not armed");
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn full_screen() -> Shape {
        Shape {
            colour_targets: 1,
            depth: false,
            format: 54,
            width: 480,
            height: 270,
            topology: 4,
            vertices: VERTICES,
            start_vertex: START_VERTEX,
            replaced_shader: false,
        }
    }

    /// A made-up window (not the title's bytes) with a call at `call_rva` to
    /// `thunk`, and its hash.
    fn window(call_rva: u32, thunk: u32) -> (Vec<u8>, u64) {
        let mut w: Vec<u8> = (0..WINDOW_LEN as u8).map(|i| i.wrapping_mul(37)).collect();
        let displacement = (i64::from(thunk) - (i64::from(call_rva) + 5)) as i32;
        w[WINDOW_BEFORE] = 0xe8;
        w[WINDOW_BEFORE + 1..WINDOW_BEFORE + 5].copy_from_slice(&displacement.to_le_bytes());
        let hash = window_hash(&w[..WINDOW_BEFORE], 0xe8, &w[WINDOW_BEFORE + 5..]);
        (w, hash)
    }

    #[test]
    fn switch_is_on_only_for_one() {
        assert!(!switch_is_on(None));
        assert!(!switch_is_on(Some(OsStr::new("0"))));
        assert!(!switch_is_on(Some(OsStr::new("on"))));
        assert!(!switch_is_on(Some(OsStr::new(" 1"))));
        assert!(switch_is_on(Some(OsStr::new("1"))));
    }

    #[test]
    fn the_hash_is_fnv_1a_64() {
        // FNV-1a 64 of "a" (0x61), a published test vector.
        assert_eq!(window_hash(&[], 0x61, &[]), 0xaf63_dc4c_8601_ec8c);
    }

    #[test]
    fn the_hash_leaves_the_displacement_out() {
        let (mut w, hash) = window(0x1000, 0x9000);
        w[WINDOW_BEFORE + 2] ^= 0xff;
        let again = window_hash(&w[..WINDOW_BEFORE], 0xe8, &w[WINDOW_BEFORE + 5..]);
        assert_eq!(again, hash);
    }

    #[test]
    fn a_matching_window_is_unchanged() {
        let (w, hash) = window(0x1000, 0x9000);
        assert_eq!(check_window(&w, 0x1000, hash, 0x9000), Site::Unchanged);
    }

    #[test]
    fn each_kind_of_change_is_named() {
        let (w, hash) = window(0x1000, 0x9000);
        assert_eq!(
            check_window(&w[..WINDOW_LEN - 1], 0x1000, hash, 0x9000),
            Site::Unread
        );
        let mut not_call = w.clone();
        not_call[WINDOW_BEFORE] = 0xe9;
        assert_eq!(
            check_window(&not_call, 0x1000, hash, 0x9000),
            Site::NotACall
        );
        let mut other = w.clone();
        other[0] ^= 1;
        assert_eq!(check_window(&other, 0x1000, hash, 0x9000), Site::OtherBytes);
        assert_eq!(check_window(&w, 0x1000, hash, 0x9010), Site::OtherTarget);
    }

    #[test]
    fn the_full_screen_draw_is_not_refused_and_others_are() {
        assert_eq!(full_screen().refusal(), None);
        assert_eq!(
            Shape {
                replaced_shader: true,
                ..full_screen()
            }
            .refusal(),
            None
        );
        assert_eq!(
            Shape {
                colour_targets: 2,
                ..full_screen()
            }
            .refusal(),
            Some(Refusal::ColourTargets)
        );
        assert_eq!(
            Shape {
                depth: true,
                ..full_screen()
            }
            .refusal(),
            Some(Refusal::Depth)
        );
        assert_eq!(
            Shape {
                topology: 0x13,
                ..full_screen()
            }
            .refusal(),
            Some(Refusal::Topology)
        );
        assert_eq!(
            Shape {
                vertices: 4,
                ..full_screen()
            }
            .refusal(),
            Some(Refusal::UnexpectedShape)
        );
        assert_eq!(
            Shape {
                start_vertex: 1,
                ..full_screen()
            }
            .refusal(),
            Some(Refusal::UnexpectedShape)
        );
    }

    #[test]
    fn one_good_call_a_frame_continues() {
        let mut c = Counters::new();
        c.site(Site::Unchanged);
        for _ in 0..300 {
            c.call(7, 0x1000, Ok(full_screen()));
            c.end_frame();
        }
        assert_eq!(c.verdict(), Verdict::Continue);
        assert_eq!(c.calls_per_frame(), 1.0);
    }

    #[test]
    fn frames_before_the_first_call_are_not_counted() {
        let mut c = Counters::new();
        for _ in 0..1000 {
            c.end_frame();
        }
        assert_eq!(c.verdict(), Verdict::Incomplete);
        for _ in 0..10 {
            c.call(7, 0x1000, Ok(full_screen()));
            c.end_frame();
        }
        assert_eq!(c.verdict(), Verdict::Continue);
        let line = c.summary();
        assert!(line.contains("10 frames since the first call"), "{line}");
        c.new_window();
        let line = c.summary();
        assert!(
            line.contains("since the last line 0 calls in 0 frames"),
            "{line}"
        );
    }

    #[test]
    fn the_rate_is_the_last_window_s() {
        let mut c = Counters::new();
        c.call(7, 0x1000, Ok(full_screen()));
        for _ in 0..100 {
            c.end_frame();
        }
        c.new_window();
        for _ in 0..50 {
            c.call(7, 0x1000, Ok(full_screen()));
            c.end_frame();
        }
        assert_eq!(c.verdict(), Verdict::Continue);
    }

    #[test]
    fn fewer_than_one_call_a_frame_stops() {
        let mut c = Counters::new();
        c.call(7, 0x1000, Ok(full_screen()));
        c.end_frame();
        c.end_frame();
        assert_eq!(
            c.verdict(),
            Verdict::ChooseAnother(vec![StopReason::LowRate(0.5)])
        );
    }

    #[test]
    fn a_refused_shape_a_failed_read_or_changed_bytes_stop() {
        let mut c = Counters::new();
        c.site(Site::OtherBytes);
        c.call(
            7,
            0x1000,
            Ok(Shape {
                depth: true,
                ..full_screen()
            }),
        );
        c.call(8, 0x2000, Err(ReadFailure::NoList));
        c.end_frame();
        assert_eq!(
            c.verdict(),
            Verdict::ChooseAnother(vec![
                StopReason::SiteChanged(Site::OtherBytes),
                StopReason::Refused(Refusal::Depth, 1),
                StopReason::ReadFailed(ReadFailure::NoList, 1),
            ])
        );
    }

    #[test]
    fn nothing_counted_is_incomplete() {
        assert_eq!(Counters::new().verdict(), Verdict::Incomplete);
        let mut c = Counters::new();
        c.site(Site::Unchanged);
        assert_eq!(c.verdict(), Verdict::Incomplete);
    }

    #[test]
    fn threads_and_contexts_are_counted_apart() {
        let mut c = Counters::new();
        for t in 0..8 {
            c.call(t, 0x1000 + (t as usize % 2) * 0x100, Ok(full_screen()));
        }
        c.end_frame();
        let line = c.summary();
        assert!(line.contains("8 recording threads"), "{line}");
        assert!(line.contains("2 contexts"), "{line}");
        assert!(line.contains("max 8 in a frame"), "{line}");
    }

    #[test]
    fn the_reader_reads_a_context_and_names_what_is_missing() {
        let mut ctx = vec![0u8; 0x12800];
        let put = |c: &mut Vec<u8>, at: usize, b: &[u8]| c[at..at + b.len()].copy_from_slice(b);
        let base = ctx.as_ptr() as usize;
        assert_eq!(read_shape(base, 3, 0), Err(ReadFailure::NoList));
        put(&mut ctx, field::LIST, &1u64.to_le_bytes());
        assert_eq!(read_shape(base, 3, 0), Err(ReadFailure::NoProgram));
        put(&mut ctx, field::PROGRAM, &1u64.to_le_bytes());
        put(&mut ctx, field::TARGET_COUNT, &1u32.to_le_bytes());
        put(&mut ctx, field::TARGET_FORMATS, &[54]);
        put(
            &mut ctx,
            field::TARGET_SIZE,
            &[480u32.to_le_bytes(), 270u32.to_le_bytes()].concat(),
        );
        put(&mut ctx, field::TOPOLOGY, &[4]);
        assert_eq!(read_shape(base, 3, 0), Ok(full_screen()));
        // A kernel address: never readable from user mode.
        assert_eq!(
            read_shape(0xffff_8000_0000_0000, 3, 0),
            Err(ReadFailure::Unreadable)
        );
    }

    #[test]
    fn off_it_does_not_arm() {
        let (w, _) = window(CALL_SITE_RVA, THUNK_RVA);
        assert!(!arm_with(false, Some(&w)));
        assert!(!arm_with(false, None));
    }
}
