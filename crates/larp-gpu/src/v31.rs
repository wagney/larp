//! V31 counters-only probe (porto#681): measures `phase 25: cascade shadows 2`
//! (the next pass in V21e's plan after `phase-78` tripped V31's stop rule on
//! Machine A) before any recorder code is written.
//!
//! Behind `LARP_V31_PROBE=1`, off by default. Off, every entry point returns at
//! its first check, nothing is allocated, and the boot log states so once. On,
//! it only counts and times: it changes nothing the game draws and installs no
//! title-function detours (so it has zero conflict with `LARP_E25_PROBE=1`).
//!
//! Questions answered per 30 s window:
//! - Phase CPU split: total wall-clock CPU time spent inside phase 25 vs time
//!   spent inside larp's command-list draw / mesh / dispatch / `ExecuteIndirect`
//!   translators (`list.rs`), both with this probe's own overhead subtracted.
//! - Per-kind breakdown: calls/frame and CPU ms/frame split across `draw`,
//!   `draw_indexed`, `mesh`, `dispatch`, `indirect_draw`, `indirect_indexed`,
//!   `indirect_mesh`, `indirect_dispatch`, and `indirect_other`.
//! - `ExecuteIndirect` signatures: `(kind, stride, has_count_buffer)` counts.
//! - Command lists & recording threads: distinct `HostList` pointers and
//!   Windows thread IDs making phase 25's calls.
//! - Pipelines & shapes: distinct host pipelines, mesh/compute flags, `Shape`
//!   (distinct `RootType::Table` and `RootType::Constants` root parameters plus
//!   root views), and whether any stage uses a larp replacement shader.
//! - Stop-rule verdict (`Continue`, `ChooseAnother(...)`, or `Incomplete`).

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::OsStr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::pipeline::Translated;
use crate::pipeline::host::{HostPipeline, Stage};
use crate::v21c::Shape;
use larp_shader::RootType;

/// The switch that turns the V31 probe on (`docs/fork/switches/LARP_V31_PROBE.md`).
pub const SWITCH: &str = "LARP_V31_PROBE";

/// Reporting window length in seconds.
pub const WINDOW_SECS: u64 = 30;

/// Render phase targeted by V31 (`phase 25: cascade shadows 2`, selected per
/// V21e's fallback order after `phase-78` tripped V31's stop rule).
pub const PHASE_ID: u32 = 25;

/// Stop-rule minimum list-call CPU time per frame (ms) to clear the 5 % noise floor.
pub const STOP_RULE_MIN_MS_PER_FRAME: f64 = 1.0;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentThreadId() -> u32;
}

/// Command-list call kind observed in `list.rs` inside phase 25.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum CallKind {
    Draw,
    DrawIndexed,
    Mesh,
    Dispatch,
    IndirectDraw,
    IndirectIndexed,
    IndirectMesh,
    IndirectDispatch,
    IndirectOther,
}

impl CallKind {
    pub fn as_str(self) -> &'static str {
        match self {
            CallKind::Draw => "draw",
            CallKind::DrawIndexed => "draw_indexed",
            CallKind::Mesh => "mesh",
            CallKind::Dispatch => "dispatch",
            CallKind::IndirectDraw => "indirect_draw",
            CallKind::IndirectIndexed => "indirect_indexed",
            CallKind::IndirectMesh => "indirect_mesh",
            CallKind::IndirectDispatch => "indirect_dispatch",
            CallKind::IndirectOther => "indirect_other",
        }
    }

    /// Maps a D3D12 indirect argument kind (from `signature::layout`) to [`CallKind`].
    pub fn from_indirect(kind: Option<u32>) -> Self {
        match kind {
            Some(0) => CallKind::IndirectDraw,
            Some(1) => CallKind::IndirectIndexed,
            Some(2) | Some(105) => CallKind::IndirectDispatch,
            Some(10) => CallKind::IndirectMesh,
            _ => CallKind::IndirectOther,
        }
    }
}

thread_local! {
    /// True while the current recording thread is executing inside render phase 25.
    static IN_TARGET_PHASE: Cell<bool> = const { Cell::new(false) };
    /// Probe bookkeeping nanoseconds accumulated inside the currently timed
    /// command-list call (`at_pipeline`), subtracted from `call_cpu_ns`.
    static CALL_OVERHEAD_NS: Cell<u64> = const { Cell::new(0) };
    /// Total probe bookkeeping nanoseconds accumulated during the current
    /// phase-25 invocation, subtracted from `phase_cpu_ns`.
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
                "v31 probe: on ({SWITCH}=1); counters-only probe of phase-{PHASE_ID} (cascade shadows 2) list calls"
            );
        } else {
            tracing::info!(
                "v31 probe: off ({SWITCH} is not 1; nothing installed or allocated)"
            );
        }
    }
    enabled
}

/// Returns true if the current thread is inside render phase 25.
#[inline]
pub fn in_target_phase() -> bool {
    IN_TARGET_PHASE.with(Cell::get)
}

#[inline]
fn take_call_overhead_ns() -> u64 {
    CALL_OVERHEAD_NS.with(|c| c.replace(0))
}

#[inline]
fn add_call_overhead_ns(ns: u64) {
    CALL_OVERHEAD_NS.with(|c| c.set(c.get().saturating_add(ns)));
}

#[inline]
fn add_phase_overhead_ns(ns: u64) {
    PHASE_OVERHEAD_NS.with(|c| c.set(c.get().saturating_add(ns)));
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
    let prev_in = IN_TARGET_PHASE.with(Cell::get);
    let prev_overhead_ns = PHASE_OVERHEAD_NS.with(Cell::get);
    if id == PHASE_ID {
        IN_TARGET_PHASE.with(|c| c.set(true));
        if !prev_in {
            PHASE_OVERHEAD_NS.with(|c| c.set(0));
        }
        PhaseToken {
            prev_in,
            prev_overhead_ns,
            started: if prev_in { None } else { Some(Instant::now()) },
        }
    } else {
        IN_TARGET_PHASE.with(|c| c.set(false));
        PhaseToken {
            prev_in,
            prev_overhead_ns,
            started: None,
        }
    }
}

/// Marks exit from a render phase on the current thread, recording net
/// phase-25 CPU time (excluding this probe's own bookkeeping overhead).
#[inline]
pub fn phase_leave(token: PhaseToken) {
    if !on() {
        return;
    }
    IN_TARGET_PHASE.with(|c| c.set(token.prev_in));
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
    mesh: bool,
    compute: bool,
    shape: Shape,
    replaced: bool,
}

#[derive(Default, Clone, Copy)]
struct KindStats {
    count: u64,
    cpu_ns: u64,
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
    call_cpu_ns: u64,
    by_kind: BTreeMap<CallKind, KindStats>,
    /// `ExecuteIndirect` signatures: `(kind, stride, has_count_buffer) -> count`.
    indirect_sigs: BTreeMap<(u32, u32, bool), u64>,
    lists: HashMap<usize, u64>,
    threads: HashMap<u32, u64>,
    /// Pointer-keyed cache within the window (validated against `p.name`) so
    /// repeat draws of the same `HostPipeline` avoid cloning `p.name` or
    /// recomputing `shape_of(p)`.
    pipeline_cache: HashMap<usize, PipelineKey>,
    pipelines: BTreeMap<PipelineKey, u64>,
}

static STATE: Mutex<Option<WindowState>> = Mutex::new(None);

fn with_state<R>(f: impl FnOnce(&mut WindowState) -> R) -> R {
    let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let state = guard.get_or_insert_with(WindowState::default);
    f(state)
}

/// Active RAII timer for one command-list recording call inside phase 25.
struct ActiveCall {
    kind: CallKind,
    list_ptr: usize,
    indirect_sig: Option<(u32, u32, bool)>,
    started: Instant,
}

/// RAII guard returned by [`call_guard`]. Inert (`None`) when `LARP_V31_PROBE`
/// is off or the thread is outside phase 25.
pub(crate) struct CallGuard(Option<ActiveCall>);

impl Drop for CallGuard {
    fn drop(&mut self) {
        let Some(active) = self.0.take() else {
            return;
        };
        let raw_ns = active.started.elapsed().as_nanos() as u64;
        let post_t0 = Instant::now();
        let inside_overhead_ns = take_call_overhead_ns();
        let net_ns = raw_ns.saturating_sub(inside_overhead_ns);
        // SAFETY: `GetCurrentThreadId` has no preconditions.
        let thread_id = unsafe { GetCurrentThreadId() };

        with_state(|s| {
            s.calls += 1;
            s.call_cpu_ns = s.call_cpu_ns.saturating_add(net_ns);
            let entry = s.by_kind.entry(active.kind).or_default();
            entry.count += 1;
            entry.cpu_ns = entry.cpu_ns.saturating_add(net_ns);
            if let Some(sig) = active.indirect_sig {
                *s.indirect_sigs.entry(sig).or_insert(0) += 1;
            }
            *s.lists.entry(active.list_ptr).or_insert(0) += 1;
            *s.threads.entry(thread_id).or_insert(0) += 1;
        });
        let post_ns = post_t0.elapsed().as_nanos() as u64;
        add_phase_overhead_ns(inside_overhead_ns.saturating_add(post_ns));
    }
}

/// Starts an RAII timer for one command-list recording call (`list.rs`) when
/// inside phase 25. Returns an inert guard when off or outside phase 25.
#[inline]
pub(crate) fn call_guard(
    kind: CallKind,
    list_ptr: usize,
    indirect_sig: Option<(u32, u32, bool)>,
) -> CallGuard {
    if !on() || !in_target_phase() {
        return CallGuard(None);
    }
    let _ = take_call_overhead_ns();
    CallGuard(Some(ActiveCall {
        kind,
        list_ptr,
        indirect_sig,
        started: Instant::now(),
    }))
}

/// Observes a host pipeline recorded inside phase 25 from `draw.rs`.
///
/// Bookkeeping time is accumulated in [`CALL_OVERHEAD_NS`] and subtracted from
/// both `call_cpu_ns` and `phase_cpu_ns`.
pub(crate) fn at_pipeline(p: &HostPipeline) {
    if !on() || !in_target_phase() {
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
                    mesh: p.mesh,
                    compute: p.compute,
                    shape: shape_of(p),
                    replaced: p.stages.iter().any(stage_replaced),
                };
                s.pipeline_cache.insert(ptr, built.clone());
                built
            }
        };
        *s.pipelines.entry(key).or_insert(0) += 1;
    });
    add_call_overhead_ns(t0.elapsed().as_nanos() as u64);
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
        p.stages.iter().enumerate().flat_map(|(stage_idx, s)| {
            translated_of(s).into_iter().flat_map(move |t| {
                t.host
                    .user_data
                    .iter()
                    .map(move |ud| (stage_idx, ud.slot, ud.root))
            })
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
    /// All stop-rule checks pass; proceed when the graphics recorder is ready.
    Continue,
    /// Stop rule triggered: choose the next pass in V21e's plan.
    ChooseAnother(StopReason),
    /// Not enough data in this window to judge (e.g. 0 frames).
    Incomplete,
}

/// Specific stop-rule reason from `V31-the-first-pass-of-the-pass-plan-on-larp.md`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopReason {
    /// Fewer than 1 call per frame.
    LowRate,
    /// List-call CPU time per frame is below 1.0 ms (under the 5 % noise floor).
    LowCpuShare,
}

impl Verdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Verdict::Continue => "Continue(rate+cpu; shape/reader pending V21d)",
            Verdict::ChooseAnother(StopReason::LowRate) => "ChooseAnother(LowRate)",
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
    call_cpu_ns: u64,
) -> Verdict {
    if frames == 0 {
        return Verdict::Incomplete;
    }
    let calls_per_frame = calls as f64 / frames as f64;
    if calls_per_frame < 1.0 {
        return Verdict::ChooseAnother(StopReason::LowRate);
    }
    if phase_invocations > 0 {
        let call_ms_per_frame = (call_cpu_ns as f64 / 1_000_000.0) / frames as f64;
        if call_ms_per_frame < STOP_RULE_MIN_MS_PER_FRAME {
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
    let verdict = judge_window(w.frames, w.calls, w.phase_invocations, w.call_cpu_ns);

    let frames_f = w.frames.max(1) as f64;
    let calls_per_frame = w.calls as f64 / frames_f;
    let phase_ms_per_frame = (w.phase_cpu_ns as f64 / 1_000_000.0) / frames_f;
    let call_ms_per_frame = (w.call_cpu_ns as f64 / 1_000_000.0) / frames_f;
    let non_call_ms_per_frame =
        (w.phase_cpu_ns.saturating_sub(w.call_cpu_ns) as f64 / 1_000_000.0) / frames_f;
    let probe_overhead_ms_per_frame = (w.probe_overhead_ns as f64 / 1_000_000.0) / frames_f;
    let call_share_pct = if w.phase_cpu_ns > 0 {
        (w.call_cpu_ns as f64 * 100.0) / w.phase_cpu_ns as f64
    } else {
        0.0
    };
    let us_per_call = if w.calls > 0 {
        (w.call_cpu_ns as f64 / 1_000.0) / w.calls as f64
    } else {
        0.0
    };

    let total_pipelines = w.pipelines.len();
    let mesh_pipelines = w.pipelines.keys().filter(|k| k.mesh).count();
    let replaced_pipelines = w.pipelines.keys().filter(|k| k.replaced).count();

    tracing::info!(
        "v31 probe: window {win} phase={PHASE_ID} frames={} secs={:.1} calls={} calls_per_frame={calls_per_frame:.1} \
         phase_invocations={} phase_ms_per_frame={phase_ms_per_frame:.2} \
         call_ms_per_frame={call_ms_per_frame:.2} non_call_ms_per_frame={non_call_ms_per_frame:.2} \
         probe_overhead_ms_per_frame={probe_overhead_ms_per_frame:.3} \
         call_share_pct={call_share_pct:.1} us_per_call={us_per_call:.2} \
         lists={} threads={} pipelines={total_pipelines} mesh_pipelines={mesh_pipelines} \
         replaced_pipelines={replaced_pipelines} verdict={}",
        w.frames,
        elapsed.as_secs_f64(),
        w.calls,
        w.phase_invocations,
        w.lists.len(),
        w.threads.len(),
        verdict.as_str(),
    );

    if !w.by_kind.is_empty() {
        let mut kinds: Vec<(CallKind, KindStats)> = w.by_kind.into_iter().collect();
        kinds.sort_by_key(|(_, st)| std::cmp::Reverse(st.count));
        let summary: Vec<String> = kinds
            .iter()
            .map(|(k, st)| {
                let c_pf = st.count as f64 / frames_f;
                let ms_pf = (st.cpu_ns as f64 / 1_000_000.0) / frames_f;
                format!("{}={:.1}/f({:.2}ms/f)", k.as_str(), c_pf, ms_pf)
            })
            .collect();
        tracing::info!("v31 probe: window {win} by_kind: {}", summary.join(", "));
    }

    if !w.indirect_sigs.is_empty() {
        let sigs: Vec<String> = w
            .indirect_sigs
            .iter()
            .map(|((k, stride, has_cnt), c)| {
                format!("kind={k}/stride={stride}/count={has_cnt}={c}")
            })
            .collect();
        tracing::info!("v31 probe: window {win} indirect_sigs: {}", sigs.join(", "));
    }

    if !w.pipelines.is_empty() {
        let mut pipes: Vec<(PipelineKey, u64)> = w.pipelines.into_iter().collect();
        pipes.sort_by_key(|p| std::cmp::Reverse(p.1));
        let top5: Vec<String> = pipes
            .iter()
            .take(5)
            .map(|(k, c)| {
                format!(
                    "{}(n={c},mesh={},compute={},stages={},tables={},consts={},views={},replaced={})",
                    k.name,
                    k.mesh,
                    k.compute,
                    k.shape.stages,
                    k.shape.tables,
                    k.shape.constants,
                    k.shape.root_views,
                    k.replaced,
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
    fn judge_window_continue_and_stop_rules() {
        assert_eq!(judge_window(0, 0, 0, 0), Verdict::Incomplete);
        assert_eq!(
            judge_window(100, 50, 100, 500_000_000),
            Verdict::ChooseAnother(StopReason::LowRate)
        );
        assert_eq!(
            judge_window(100, 50_000, 100, 50_000_000),
            Verdict::ChooseAnother(StopReason::LowCpuShare)
        );
        assert_eq!(
            judge_window(100, 80_000, 100, 400_000_000),
            Verdict::Continue
        );
    }

    #[test]
    fn indirect_kind_maps_known_and_unknown_signatures() {
        assert_eq!(CallKind::from_indirect(Some(0)), CallKind::IndirectDraw);
        assert_eq!(CallKind::from_indirect(Some(1)), CallKind::IndirectIndexed);
        assert_eq!(CallKind::from_indirect(Some(2)), CallKind::IndirectDispatch);
        assert_eq!(CallKind::from_indirect(Some(105)), CallKind::IndirectDispatch);
        assert_eq!(CallKind::from_indirect(Some(10)), CallKind::IndirectMesh);
        assert_eq!(CallKind::from_indirect(Some(99)), CallKind::IndirectOther);
        assert_eq!(CallKind::from_indirect(None), CallKind::IndirectOther);
    }

    #[test]
    fn count_user_data_roots_deduplicates_slots_and_separates_constants() {
        let entries = [
            (0, 0, RootType::Table),
            (0, 0, RootType::Table),
            (0, 2, RootType::Table),
            (0, 1, RootType::Constants),
            (0, 1, RootType::Constants),
            (0, 3, RootType::Descriptor),
        ];
        assert_eq!(count_user_data_roots(entries.into_iter()), (2, 1));
    }

    #[test]
    fn call_overhead_accumulates_and_resets_cleanly() {
        let _ = take_call_overhead_ns();
        add_call_overhead_ns(1_200);
        add_call_overhead_ns(800);
        assert_eq!(take_call_overhead_ns(), 2_000);
        assert_eq!(take_call_overhead_ns(), 0);
    }
}
