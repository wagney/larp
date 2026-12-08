//! V31 counters-only probe (porto#681): measures `phase-78` (render phase 78,
//! compute) on larp before any recorder code is written.
//!
//! Behind `LARP_V31_PROBE=1`, off by default. Off, every entry point returns at
//! its first check, nothing is hooked or allocated, and the boot log states so
//! once. On, it only counts and times: it changes nothing the game draws.
//!
//! Questions answered per 30 s window:
//! - Call sites: how many distinct caller RVAs in the title invoke `gfx_dispatch`
//!   during phase 78, and whether one carries most of the calls.
//! - Contexts & recording threads: which graphics contexts (`ctx`) and Windows
//!   thread IDs make the calls.
//! - Context reader: failure counts from `v21c::reader::read(ctx, base)` (read-only).
//! - Pipelines & shapes: how many distinct host pipelines phase 78 dispatches,
//!   their `Shape` (distinct `RootType::Table` and `RootType::Constants` root
//!   parameters plus root views), whether any stage uses a larp replacement
//!   shader, and how many calls `v21c::refusal_of` would refuse (and why).
//! - Phase CPU split: total wall-clock CPU time spent inside phase 78 vs time
//!   spent inside `gfx_dispatch` calls, both with this probe's own overhead
//!   subtracted so `dispatch_ms_per_frame` and the stop-rule verdict are not
//!   contaminated by probe bookkeeping.
//! - Stop-rule verdict (`Continue`, `ChooseAnother(...)`, or `Incomplete`).

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::OsStr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::pipeline::Translated;
use crate::pipeline::host::{HostPipeline, Stage};
use crate::v21c::{Refusal, Shape};
use larp_shader::RootType;

/// The switch that turns the V31 probe on (`docs/fork/switches/LARP_V31_PROBE.md`).
pub const SWITCH: &str = "LARP_V31_PROBE";

/// Reporting window length in seconds.
pub const WINDOW_SECS: u64 = 30;

/// Render phase targeted by V31 (`phase-78`, named by V21e / porto#700).
pub const PHASE_ID: u32 = 78;

/// Stop-rule minimum dispatch CPU time per frame (ms) to clear the 5 % noise floor.
pub const STOP_RULE_MIN_MS_PER_FRAME: f64 = 1.0;

thread_local! {
    /// True while the current recording thread is executing inside render phase 78.
    static IN_PHASE_78: Cell<bool> = const { Cell::new(false) };
    /// Probe bookkeeping nanoseconds accumulated inside the currently timed
    /// `gfx_dispatch` call (e.g. `at_dispatch` / `note_builder_refusal`),
    /// subtracted from `dispatch_cpu_ns`.
    static DISPATCH_OVERHEAD_NS: Cell<u64> = const { Cell::new(0) };
    /// Total probe bookkeeping nanoseconds accumulated during the current
    /// phase-78 invocation, subtracted from `phase_cpu_ns`.
    static PHASE_OVERHEAD_NS: Cell<u64> = const { Cell::new(0) };
}

/// Token returned by [`phase_enter`] and consumed by [`phase_leave`].
pub struct PhaseToken {
    prev_in: bool,
    prev_overhead_ns: u64,
    started: Option<Instant>,
}

/// Whether the V31 probe is enabled (`LARP_V31_PROBE=1`).
#[inline]
pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| switch_is_on(std::env::var_os(SWITCH).as_deref()))
}

fn switch_is_on(value: Option<&OsStr>) -> bool {
    value.and_then(|v| v.to_str()).map(str::trim) == Some("1")
}

fn window_duration() -> Duration {
    Duration::from_secs(WINDOW_SECS)
}

/// Announces once at startup whether the probe is on or off; returns [`on`].
pub fn announce() -> bool {
    static SAID: AtomicBool = AtomicBool::new(false);
    let enabled = on();
    if !SAID.swap(true, Ordering::Relaxed) {
        if enabled {
            tracing::info!(
                phase = PHASE_ID,
                window_secs = window_duration().as_secs(),
                "v31 probe: on ({SWITCH}=1); counters-only probe of phase-{PHASE_ID} dispatches"
            );
        } else {
            tracing::info!(
                "v31 probe: off ({SWITCH} is not 1; nothing installed or allocated)"
            );
        }
    }
    enabled
}

/// Returns true if the current thread is inside render phase 78.
#[inline]
pub fn in_phase_78() -> bool {
    IN_PHASE_78.with(Cell::get)
}

/// Clears and returns the per-dispatch probe overhead accumulated on this thread.
#[inline]
pub fn take_dispatch_overhead_ns() -> u64 {
    DISPATCH_OVERHEAD_NS.with(|c| c.replace(0))
}

/// Adds probe bookkeeping time (e.g. stack capture, reader check, mutex update)
/// to the current phase-78 invocation's subtracted overhead.
#[inline]
pub fn add_phase_overhead_ns(ns: u64) {
    PHASE_OVERHEAD_NS.with(|c| c.set(c.get().saturating_add(ns)));
}

#[inline]
fn add_dispatch_overhead_ns(ns: u64) {
    DISPATCH_OVERHEAD_NS.with(|c| c.set(c.get().saturating_add(ns)));
}

/// Marks entry into a render phase on the current thread.
#[inline]
pub fn phase_enter(id: u32) -> PhaseToken {
    if !on() {
        return PhaseToken {
            prev_in: false,
            prev_overhead_ns: 0,
            started: None,
        };
    }
    let prev_in = IN_PHASE_78.with(Cell::get);
    let prev_overhead_ns = PHASE_OVERHEAD_NS.with(Cell::get);
    if id == PHASE_ID {
        IN_PHASE_78.with(|c| c.set(true));
        if !prev_in {
            PHASE_OVERHEAD_NS.with(|c| c.set(0));
        }
        PhaseToken {
            prev_in,
            prev_overhead_ns,
            started: if prev_in { None } else { Some(Instant::now()) },
        }
    } else {
        IN_PHASE_78.with(|c| c.set(false));
        PhaseToken {
            prev_in,
            prev_overhead_ns,
            started: None,
        }
    }
}

/// Marks exit from a render phase on the current thread, recording net
/// phase-78 CPU time (excluding this probe's own bookkeeping overhead).
#[inline]
pub fn phase_leave(token: PhaseToken) {
    if !on() {
        return;
    }
    IN_PHASE_78.with(|c| c.set(token.prev_in));
    if let Some(started) = token.started {
        let raw_ns = started.elapsed().as_nanos() as u64;
        let overhead_ns = PHASE_OVERHEAD_NS.with(|c| c.replace(token.prev_overhead_ns));
        let net_ns = raw_ns.saturating_sub(overhead_ns);
        with_state(|s| {
            s.phase_invocations += 1;
            s.phase_cpu_ns = s.phase_cpu_ns.saturating_add(net_ns);
            s.probe_overhead_ns = s.probe_overhead_ns.saturating_add(overhead_ns);
        });
    } else {
        PHASE_OVERHEAD_NS.with(|c| c.set(token.prev_overhead_ns));
    }
}

static WINDOW_INDEX: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct PipelineKey {
    name: String,
    shape: Shape,
    replaced: bool,
    refusal: Option<Refusal>,
}

/// All per-window counters and maps live under the single [`STATE`] mutex so
/// window closes in [`end_frame`] take one consistent snapshot without mixing
/// adjacent windows.
#[derive(Default)]
struct WindowState {
    started: Option<Instant>,
    frames: u64,
    phase_invocations: u64,
    phase_cpu_ns: u64,
    probe_overhead_ns: u64,
    calls: u64,
    dispatch_cpu_ns: u64,
    reader_ok: u64,
    builder_refusals: u64,
    call_sites: HashMap<u32, u64>,
    contexts: HashMap<u64, u64>,
    threads: HashMap<u32, u64>,
    reader_failures: BTreeMap<&'static str, u64>,
    /// Pointer-keyed cache within the window so repeat dispatches of the same
    /// `HostPipeline` avoid cloning `p.name` or recomputing `refusal_of(p)`.
    pipeline_cache: HashMap<usize, PipelineKey>,
    pipelines: BTreeMap<PipelineKey, u64>,
    refusals: BTreeMap<Refusal, u64>,
    accepted: u64,
    refused: u64,
}

static STATE: Mutex<Option<WindowState>> = Mutex::new(None);

fn with_state<R>(f: impl FnOnce(&mut WindowState) -> R) -> R {
    let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let state = guard.get_or_insert_with(WindowState::default);
    f(state)
}

/// Records one `gfx_dispatch` invocation made while executing inside phase 78.
pub fn note_dispatch_call(
    caller_rva: u32,
    ctx: u64,
    thread_id: u32,
    reader_result: Result<(), &'static str>,
    net_dispatch_ns: u64,
) {
    if !on() {
        return;
    }
    with_state(|s| {
        s.calls += 1;
        s.dispatch_cpu_ns = s.dispatch_cpu_ns.saturating_add(net_dispatch_ns);
        match reader_result {
            Ok(()) => s.reader_ok += 1,
            Err(reason) => {
                *s.reader_failures.entry(reason).or_insert(0) += 1;
            }
        }
        *s.call_sites.entry(caller_rva).or_insert(0) += 1;
        *s.contexts.entry(ctx).or_insert(0) += 1;
        *s.threads.entry(thread_id).or_insert(0) += 1;
    });
}

/// Counts a structure-builder pipeline dropped inside phase 78.
pub(crate) fn note_builder_refusal() {
    if !on() || !in_phase_78() {
        return;
    }
    let t0 = Instant::now();
    with_state(|s| {
        s.builder_refusals += 1;
        s.refused += 1;
        *s.refusals.entry(Refusal::Builder).or_insert(0) += 1;
    });
    add_dispatch_overhead_ns(t0.elapsed().as_nanos() as u64);
}

/// Observes a host pipeline dispatched inside phase 78 from `draw.rs`.
///
/// The time spent classifying and recording this observation is tracked in
/// [`DISPATCH_OVERHEAD_NS`] and subtracted from `dispatch_cpu_ns` (and
/// `phase_cpu_ns`) so the probe's own work does not inflate the CPU figures.
pub(crate) fn at_dispatch(p: &HostPipeline) {
    if !on() || !in_phase_78() {
        return;
    }
    let t0 = Instant::now();
    let ptr = std::ptr::from_ref(p) as usize;
    with_state(|s| {
        let key = match s.pipeline_cache.get(&ptr) {
            Some(cached) if cached.name == p.name => cached.clone(),
            _ => {
                let built = PipelineKey {
                    name: p.name.clone(),
                    shape: shape_of(p),
                    replaced: p.stages.iter().any(stage_replaced),
                    refusal: crate::v21c::refusal_of(p),
                };
                s.pipeline_cache.insert(ptr, built.clone());
                built
            }
        };
        let refusal = key.refusal;
        *s.pipelines.entry(key).or_insert(0) += 1;
        match refusal {
            None => s.accepted += 1,
            Some(r) => {
                s.refused += 1;
                *s.refusals.entry(r).or_insert(0) += 1;
            }
        }
    });
    add_dispatch_overhead_ns(t0.elapsed().as_nanos() as u64);
}

fn translated_of(s: &Stage) -> Option<&Translated> {
    if s.quad {
        s.shader.quad_translated()
    } else {
        s.shader.translated()
    }
}

fn stage_replaced(s: &Stage) -> bool {
    translated_of(s).is_some_and(|t| t.replaced)
}

/// Counts distinct descriptor-table root parameters and distinct root-constant
/// parameters from `user_data` entries (`(stage_index, slot)` deduplicated by
/// `RootType`).
fn count_user_data_roots(entries: impl Iterator<Item = (usize, u8, RootType)>) -> (u8, u8) {
    let mut table_slots = BTreeSet::new();
    let mut const_slots = BTreeSet::new();
    for (stage_idx, slot, root) in entries {
        match root {
            RootType::Table => {
                table_slots.insert((stage_idx, slot));
            }
            RootType::Constants => {
                const_slots.insert((stage_idx, slot));
            }
            _ => {}
        }
    }
    let sat = |n: usize| u8::try_from(n).unwrap_or(u8::MAX);
    (sat(table_slots.len()), sat(const_slots.len()))
}

fn shape_of(p: &HostPipeline) -> Shape {
    let sat = |n: usize| u8::try_from(n).unwrap_or(u8::MAX);
    let (tables, constants) = count_user_data_roots(
        p.stages
            .iter()
            .enumerate()
            .flat_map(|(stage_idx, s)| {
                translated_of(s)
                    .into_iter()
                    .flat_map(move |t| t.host.user_data.iter().map(move |ud| (stage_idx, ud.slot, ud.root)))
            }),
    );
    let views: usize = p
        .stages
        .iter()
        .map(|s| s.root_cbvs.len() + s.root_srvs.len() + s.root_uavs.len())
        .sum();
    Shape {
        stages: sat(p.stages.len()),
        tables,
        root_views: sat(views),
        constants,
        uav_texture: false,
    }
}

/// Stop-rule verdict for a V31 probe window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// All stop-rule checks pass; proceed to the V31 recorder.
    Continue,
    /// Stop rule triggered: choose the next pass in V21e's plan.
    ChooseAnother(StopReason),
    /// Not enough data in this window to judge (e.g. 0 frames or no dispatches observed yet).
    Incomplete,
}

/// Specific stop-rule reason from `V31-the-first-pass-of-the-pass-plan-on-larp.md`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopReason {
    /// Fewer than 1 call per frame.
    LowRate,
    /// Any context-reader failure occurred.
    ReaderFailure,
    /// Every observed dispatch was refused by shape.
    AllRefused,
    /// Dispatch CPU time per frame is below 1.0 ms (under the 5 % noise floor).
    LowCpuShare,
}

impl Verdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Verdict::Continue => "Continue",
            Verdict::ChooseAnother(StopReason::LowRate) => "ChooseAnother(LowRate)",
            Verdict::ChooseAnother(StopReason::ReaderFailure) => "ChooseAnother(ReaderFailure)",
            Verdict::ChooseAnother(StopReason::AllRefused) => "ChooseAnother(AllRefused)",
            Verdict::ChooseAnother(StopReason::LowCpuShare) => "ChooseAnother(LowCpuShare)",
            Verdict::Incomplete => "Incomplete",
        }
    }
}

/// Evaluates the V31 stop rule for a closed window.
pub fn judge_window(
    frames: u64,
    calls: u64,
    phase_invocations: u64,
    dispatch_cpu_ns: u64,
    accepted: u64,
    refused: u64,
    reader_failures: u64,
) -> Verdict {
    if frames == 0 {
        return Verdict::Incomplete;
    }
    let calls_per_frame = calls as f64 / frames as f64;
    if calls_per_frame < 1.0 {
        return Verdict::ChooseAnother(StopReason::LowRate);
    }
    if reader_failures > 0 {
        return Verdict::ChooseAnother(StopReason::ReaderFailure);
    }
    let observed = accepted + refused;
    if observed == 0 {
        return Verdict::Incomplete;
    }
    if accepted == 0 {
        return Verdict::ChooseAnother(StopReason::AllRefused);
    }
    if phase_invocations > 0 {
        let dispatch_ms_per_frame = (dispatch_cpu_ns as f64 / 1_000_000.0) / frames as f64;
        if dispatch_ms_per_frame < STOP_RULE_MIN_MS_PER_FRAME {
            return Verdict::ChooseAnother(StopReason::LowCpuShare);
        }
    }
    Verdict::Continue
}

/// Called once per presented frame (`host.rs::presented`); closes and logs a
/// single consistent window snapshot when [`window_duration`] has elapsed.
pub(crate) fn end_frame() {
    if !on() {
        return;
    }
    let now = Instant::now();
    let dur = window_duration();
    let closed = with_state(|s| {
        let started = *s.started.get_or_insert(now);
        s.frames += 1;
        if now.duration_since(started) < dur {
            return None;
        }
        let elapsed = now.duration_since(started);
        let mut taken = std::mem::take(s);
        s.started = Some(now);
        taken.started = Some(started);
        Some((elapsed, taken))
    });
    let Some((elapsed, w)) = closed else {
        return;
    };
    let win = WINDOW_INDEX.fetch_add(1, Ordering::Relaxed) + 1;
    let calls = w.calls;
    let dispatch_cpu_ns = w.dispatch_cpu_ns;
    let phase_invocations = w.phase_invocations;
    let phase_cpu_ns = w.phase_cpu_ns;
    let probe_overhead_ns = w.probe_overhead_ns;
    let reader_ok = w.reader_ok;
    let reader_fail: u64 = w.reader_failures.values().copied().sum();

    let verdict = judge_window(
        w.frames,
        calls,
        phase_invocations,
        dispatch_cpu_ns,
        w.accepted,
        w.refused,
        reader_fail,
    );

    let frames_f = w.frames.max(1) as f64;
    let calls_per_frame = calls as f64 / frames_f;
    let phase_ms_per_frame = (phase_cpu_ns as f64 / 1_000_000.0) / frames_f;
    let dispatch_ms_per_frame = (dispatch_cpu_ns as f64 / 1_000_000.0) / frames_f;
    let non_dispatch_ms_per_frame =
        (phase_cpu_ns.saturating_sub(dispatch_cpu_ns) as f64 / 1_000_000.0) / frames_f;
    let probe_overhead_ms_per_frame = (probe_overhead_ns as f64 / 1_000_000.0) / frames_f;
    let dispatch_share_pct = if phase_cpu_ns > 0 {
        (dispatch_cpu_ns as f64 * 100.0) / phase_cpu_ns as f64
    } else {
        0.0
    };
    let us_per_call = if calls > 0 {
        (dispatch_cpu_ns as f64 / 1_000.0) / calls as f64
    } else {
        0.0
    };

    let mut sites: Vec<(u32, u64)> = w.call_sites.into_iter().collect();
    sites.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let top_site = sites
        .first()
        .map(|&(rva, count)| {
            let pct = if calls > 0 {
                (count as f64 * 100.0) / calls as f64
            } else {
                0.0
            };
            format!("{rva:#x}({pct:.1}%)")
        })
        .unwrap_or_else(|| "none".to_owned());

    let replaced_pipelines = w.pipelines.keys().filter(|k| k.replaced).count();
    let total_pipelines = w.pipelines.len();

    tracing::info!(
        "v31 probe: window {win} frames={} secs={:.1} calls={calls} calls_per_frame={calls_per_frame:.1} \
         phase_invocations={phase_invocations} phase_ms_per_frame={phase_ms_per_frame:.2} \
         dispatch_ms_per_frame={dispatch_ms_per_frame:.2} non_dispatch_ms_per_frame={non_dispatch_ms_per_frame:.2} \
         probe_overhead_ms_per_frame={probe_overhead_ms_per_frame:.3} \
         dispatch_share_pct={dispatch_share_pct:.1} us_per_call={us_per_call:.2} \
         call_sites={} top_site={top_site} contexts={} threads={} \
         pipelines={total_pipelines} replaced_pipelines={replaced_pipelines} \
         accepted={} refused={} reader_ok={reader_ok} reader_fail={reader_fail} verdict={}",
        w.frames,
        elapsed.as_secs_f64(),
        sites.len(),
        w.contexts.len(),
        w.threads.len(),
        w.accepted,
        w.refused,
        verdict.as_str(),
    );

    if !sites.is_empty() {
        let top5: Vec<String> = sites
            .iter()
            .take(5)
            .map(|(rva, c)| format!("{rva:#x}={c}"))
            .collect();
        tracing::info!("v31 probe: window {win} top_call_sites: {}", top5.join(", "));
    }

    if !w.reader_failures.is_empty() {
        let fails: Vec<String> = w
            .reader_failures
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect();
        tracing::info!(
            "v31 probe: window {win} reader_failures: {}",
            fails.join(", ")
        );
    }

    if !w.refusals.is_empty() {
        let refs: Vec<String> = w
            .refusals
            .iter()
            .map(|(k, v)| format!("{k:?}={v}"))
            .collect();
        tracing::info!("v31 probe: window {win} refusals: {}", refs.join(", "));
    }

    if !w.pipelines.is_empty() {
        let mut pipes: Vec<(PipelineKey, u64)> = w.pipelines.into_iter().collect();
        pipes.sort_by_key(|p| std::cmp::Reverse(p.1));
        let top5: Vec<String> = pipes
            .iter()
            .take(5)
            .map(|(k, c)| {
                format!(
                    "{}(n={c},stages={},tables={},consts={},views={},replaced={},refusal={:?})",
                    k.name,
                    k.shape.stages,
                    k.shape.tables,
                    k.shape.constants,
                    k.shape.root_views,
                    k.replaced,
                    k.refusal
                )
            })
            .collect();
        tracing::info!("v31 probe: window {win} top_pipelines: {}", top5.join("; "));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switch_requires_exact_one() {
        assert!(!switch_is_on(None));
        assert!(!switch_is_on(Some(OsStr::new(""))));
        assert!(!switch_is_on(Some(OsStr::new("0"))));
        assert!(!switch_is_on(Some(OsStr::new("true"))));
        assert!(switch_is_on(Some(OsStr::new("1"))));
        assert!(switch_is_on(Some(OsStr::new(" 1 "))));
    }

    #[test]
    fn judge_window_continue_when_all_criteria_hold() {
        let v = judge_window(100, 45_000, 100, 800_000_000, 45_000, 0, 0);
        assert_eq!(v, Verdict::Continue);
    }

    #[test]
    fn judge_window_stop_rules() {
        assert_eq!(judge_window(0, 0, 0, 0, 0, 0, 0), Verdict::Incomplete);
        assert_eq!(
            judge_window(100, 50, 100, 500_000_000, 50, 0, 0),
            Verdict::ChooseAnother(StopReason::LowRate)
        );
        assert_eq!(
            judge_window(100, 500, 100, 500_000_000, 500, 0, 1),
            Verdict::ChooseAnother(StopReason::ReaderFailure)
        );
        assert_eq!(
            judge_window(100, 500, 100, 500_000_000, 0, 500, 0),
            Verdict::ChooseAnother(StopReason::AllRefused)
        );
        assert_eq!(
            judge_window(100, 500, 100, 50_000_000, 500, 0, 0),
            Verdict::ChooseAnother(StopReason::LowCpuShare)
        );
        assert_eq!(
            judge_window(100, 500, 100, 500_000_000, 0, 0, 0),
            Verdict::Incomplete
        );
    }

    #[test]
    fn count_user_data_roots_deduplicates_slots_and_separates_constants() {
        let entries = [
            // Two dwords in the same Table root parameter (slot 0) -> 1 table
            (0, 0, RootType::Table),
            (0, 0, RootType::Table),
            // Another distinct Table root parameter (slot 2) -> 2 tables total
            (0, 2, RootType::Table),
            // Three dwords in one Constants root parameter (slot 1) -> 1 constant param
            (0, 1, RootType::Constants),
            (0, 1, RootType::Constants),
            (0, 1, RootType::Constants),
            // Non-table / non-constant entries ignored
            (0, 3, RootType::Descriptor),
            (0, 4, RootType::ResourceHeap),
        ];
        assert_eq!(count_user_data_roots(entries.into_iter()), (2, 1));
    }

    #[test]
    fn dispatch_overhead_accumulates_and_resets_cleanly() {
        let _ = take_dispatch_overhead_ns();
        add_dispatch_overhead_ns(1_200);
        add_dispatch_overhead_ns(800);
        assert_eq!(take_dispatch_overhead_ns(), 2_000);
        assert_eq!(take_dispatch_overhead_ns(), 0);
    }

    #[test]
    fn phase_78_thread_local_tracks_nesting_when_set_directly() {
        IN_PHASE_78.with(|c| c.set(false));
        assert!(!in_phase_78());
        IN_PHASE_78.with(|c| c.set(true));
        assert!(in_phase_78());
        IN_PHASE_78.with(|c| c.set(false));
        assert!(!in_phase_78());
    }
}
