//! E29 (T3 of ADR 0055; moesuito-dev/porto#717): plain-load context reader
//! (zero OS calls) and per-(phase, wrapper kind) call-shape census at the 16
//! `list-wrapper` entries.
//!
//! Behind [`SWITCH`] (`LARP_E29_CENSUS=1`, off by default). Changes nothing
//! drawn. Shares E25's existing wrapper entry hooks (`e25_hook.rs`, Rule 10)
//! and reads the active render phase from E28's tag-only phase hook
//! (`LARP_E28_PHASE_TAG=1`).

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::ffi::OsStr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::e28;

/// Switch for E29's plain-load context reader and shape census (off by default).
pub const SWITCH: &str = "LARP_E29_CENSUS";

/// Sampling stride for `rdtsc` timing (1 in N calls) and TLS flush cadence.
/// Offset to phase `SAMPLE_PHASE` (32) so when `LARP_E28_PROBE=1` (phase 0)
/// runs in the same session, neither timer times the same call.
pub const SAMPLE_STRIDE: u64 = 64;
const SAMPLE_PHASE: u64 = 32;

/// Reporting window length in seconds (closed on Present via `e28::end_frame`).
pub const WINDOW_SECS: u64 = 30;

/// Max timing samples retained per `(phase, wrapper_kind)` per window.
const MAX_TIMED_SAMPLES: usize = 4096;

// --- Build 1.0.2.1 context offsets (Level A from E2a, E2b, E2d, v21c_reader) ---

const USER_MIN: u64 = 0x1_0000;
const USER_LIMIT: u64 = 0x8000_0000_0000;

/// Common pending dirty word (`ctx+0x20` / `ccx+0x20`).
const CTX_PENDING: usize = 0x20;
/// Graphics active dirty word low half (`ctx+0x12520`, E2b §1).
const CTX_DIRTY_LO: usize = 0x12520;
/// Graphics-compute active dirty word high half (`ctx+0x12528`, E2d §1).
const CTX_DIRTY_HI: usize = 0x12528;
/// `gfx_dirty_merge_mask` low half (E2b §1).
const MERGE_LO: u64 = 0x0000_03ff_fffd_ffff;
/// `gfx_dirty_merge_mask` high half (E2b §1 / E2d §1).
const MERGE_HI: u64 = 0x0000_0372_0002_f0ff;

/// Graphics PSO dirty mask (`{16, 18, 19, 20, 21, 22, 23, 31}`, E2b §2).
const GFX_PSO_DIRTY_MASK: u64 = 0x80fd_0000;
/// Graphics root dirty mask (stage tables `0..7, 12..15` + root SRV/UAV/const `36..38`, E2b §1).
const GFX_ROOT_DIRTY_MASK: u64 = 0x70_0000_f0ff;
/// Graphics render-target dirty bit (bit 22, E2a).
const GFX_RT_DIRTY_BIT: u64 = 0x0040_0000;
/// Compute root dirty mask (stage tables `0..7, 12..15`, bit 17, root SRV/UAV/const `36..38`, E2d §2).
const CMP_ROOT_DIRTY_MASK: u64 = 0x70_0002_f0ff;
/// Compute program-changed bit (bit 17, E2d §2).
const CMP_PROG_DIRTY_BIT: u64 = 0x0002_0000;
/// Queued-barriers dirty bit (bit 33, E2d §2).
const BARRIER_DIRTY_BIT: u64 = 1u64 << 33;
/// Pre-draw / pre-dispatch callback bits (bits 40..41, E2b §1 / E2d §2).
const CALLBACK_BITS: u64 = 0x300_0000_0000;

/// Graphics shader program pointer (`ctx+0x12328`, E2b §3).
const GFX_PROGRAM: usize = 0x12328;
/// Graphics PSO override entry (`ctx+0x12330`, E2b §3).
const GFX_PSO_OVERRIDE: usize = 0x12330;
/// Graphics cached PSO entry (`ctx+0x123b0`, E2b §3).
const GFX_PSO_CACHE: usize = 0x123b0;
/// Graphics shader program root signature (`program+0x80`, E2b §4).
const GFX_PROG_ROOT_SIG: usize = 0x80;
/// Graphics depth-target view pointer (`ctx+0x12680`, E2a).
const GFX_DSV_PTR: usize = 0x12680;
/// Graphics colour-target count (`ctx+0x1268c`, E2a).
const GFX_RT_COUNT: usize = 0x1268c;
/// Graphics queued barrier group count (`holder + 0x1b1a0 = 0x12780 + 0x1b1a0`, v21c_reader).
const GFX_BARRIER_COUNT: usize = 0x12780 + 0x1b1a0;

/// Compute program pointer (`ctx+0x10` / `ccx+0x10`, E2d §3).
const CMP_PROGRAM: usize = 0x10;
/// Compute PSO object cache on graphics context (`ctx+0x32148`, E2d §3).
const GFX_CMP_PSO_CACHE: usize = 0x32148;
/// Compute PSO object cache on async compute context (`ccx+0x31cc8`, E2d §3).
const ASYNC_CMP_PSO_CACHE: usize = 0x31cc8;
/// Compute program root signature (`program+0x118`, E2d §3).
const CMP_PROG_ROOT_SIG: usize = 0x118;
/// Compute program PSO (`program+0x120`, E2d §3).
const CMP_PROG_PSO: usize = 0x120;

/// Wrapper context class matching E2b and E2d.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContextClass {
    Graphics,
    GraphicsCompute,
    AsyncCompute,
}

/// Wrapper call kind matching E25's 16-wrapper table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum WrapperKind {
    Draw = 0,
    DrawIndexed = 1,
    Mesh = 2,
    Dispatch = 3,
    IndirectDraw = 4,
    IndirectIndexed = 5,
    IndirectMesh = 6,
    IndirectDispatch = 7,
}

impl WrapperKind {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Draw => "draw",
            Self::DrawIndexed => "draw_indexed",
            Self::Mesh => "mesh",
            Self::Dispatch => "dispatch",
            Self::IndirectDraw => "indirect_draw",
            Self::IndirectIndexed => "indirect_indexed",
            Self::IndirectMesh => "indirect_mesh",
            Self::IndirectDispatch => "indirect_dispatch",
        }
    }

    pub const fn is_indirect(self) -> bool {
        matches!(
            self,
            Self::IndirectDraw
                | Self::IndirectIndexed
                | Self::IndirectMesh
                | Self::IndirectDispatch
        )
    }
}

/// Maps each of the 16 `e25::WRAPPERS` indices to `(ContextClass, WrapperKind)`.
pub const fn wrapper_meta(index: usize) -> (ContextClass, WrapperKind) {
    match index {
        0 => (ContextClass::Graphics, WrapperKind::Draw),                  // gfx_draw
        1 => (ContextClass::Graphics, WrapperKind::DrawIndexed),           // gfx_draw_indexed
        2 => (ContextClass::Graphics, WrapperKind::DrawIndexed),           // gfx_draw_indexed_alt
        3 => (ContextClass::GraphicsCompute, WrapperKind::Dispatch),       // gfx_dispatch
        4 => (ContextClass::AsyncCompute, WrapperKind::Dispatch),          // gfx_compute_dispatch
        5 => (ContextClass::Graphics, WrapperKind::Mesh),                  // gfx_dispatch_mesh
        6 => (ContextClass::GraphicsCompute, WrapperKind::IndirectDispatch), // gfx_execute_indirect
        7 => (ContextClass::AsyncCompute, WrapperKind::IndirectDispatch),  // gfx_execute_indirect_v2
        8 => (ContextClass::GraphicsCompute, WrapperKind::IndirectDispatch), // gfx_execute_indirect_v3
        9 => (ContextClass::AsyncCompute, WrapperKind::IndirectDispatch),  // gfx_execute_indirect_v4
        10 => (ContextClass::Graphics, WrapperKind::IndirectDraw),         // gfx_execute_indirect_v5
        11 => (ContextClass::Graphics, WrapperKind::IndirectDraw),         // gfx_execute_indirect_v6
        12 => (ContextClass::Graphics, WrapperKind::IndirectIndexed),      // gfx_execute_indirect_v7
        13 => (ContextClass::Graphics, WrapperKind::IndirectIndexed),      // gfx_execute_indirect_v8
        14 => (ContextClass::Graphics, WrapperKind::IndirectMesh),         // gfx_execute_indirect_v9
        _ => (ContextClass::Graphics, WrapperKind::IndirectMesh),          // gfx_execute_indirect_v10
    }
}

fn switch_is_on(value: Option<&OsStr>) -> bool {
    value.and_then(|v| v.to_str()).map(str::trim) == Some("1")
}

/// Whether `LARP_E29_CENSUS=1` is set.
#[inline]
pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| switch_is_on(std::env::var_os(SWITCH).as_deref()))
}

/// Announces once at startup whether `LARP_E29_CENSUS` is on or off.
pub fn announce() -> bool {
    static SAID: AtomicBool = AtomicBool::new(false);
    let enabled = on();
    if !SAID.swap(true, Ordering::Relaxed) {
        if enabled {
            let cal = calibration();
            tracing::info!(
                stride = SAMPLE_STRIDE,
                window_secs = WINDOW_SECS,
                tsc_per_ns = format_args!("{:.3}", cal.tsc_per_ns),
                empty_median_ns = format_args!("{:.2}", cal.empty_median_ns),
                empty_spread_ns = format_args!("{:.2}", cal.empty_spread_ns),
                resolved = cal.resolved,
                "E29 census: on ({SWITCH}=1); plain-load context read (zero syscalls) + shape census"
            );
        } else {
            tracing::info!("E29 census: off ({SWITCH} is not 1; nothing installed or allocated)");
        }
    }
    enabled
}

// --- Calibrated RDTSC (identical methodology to V35) ---

#[derive(Clone, Copy, Debug)]
pub struct TscCalibration {
    pub tsc_per_ns: f64,
    pub empty_median_ticks: u64,
    pub empty_median_ns: f64,
    pub empty_spread_ns: f64,
    pub resolved: bool,
}

#[inline(always)]
#[cfg(target_arch = "x86_64")]
fn rdtsc_now() -> u64 {
    // SAFETY: `rdtsc` is always available on x86-64.
    unsafe { core::arch::x86_64::_rdtsc() }
}

#[inline(always)]
#[cfg(not(target_arch = "x86_64"))]
fn rdtsc_now() -> u64 {
    0
}

fn calibrate_tsc() -> TscCalibration {
    let t0 = Instant::now();
    let c0 = rdtsc_now();
    std::thread::sleep(Duration::from_millis(20));
    let c1 = rdtsc_now();
    let elapsed_ns = t0.elapsed().as_nanos().max(1) as f64;
    let tsc_per_ns = (c1.saturating_sub(c0) as f64 / elapsed_ns).max(0.001);

    let mut pairs = [0u64; 1000];
    for slot in &mut pairs {
        let a = rdtsc_now();
        let b = rdtsc_now();
        *slot = b.saturating_sub(a);
    }
    pairs.sort_unstable();
    let p5 = pairs[50] as f64 / tsc_per_ns;
    let med_ticks = pairs[500];
    let med_ns = med_ticks as f64 / tsc_per_ns;
    let p95 = pairs[950] as f64 / tsc_per_ns;
    let spread_ns = (p95 - p5).max(0.0);

    TscCalibration {
        tsc_per_ns,
        empty_median_ticks: med_ticks,
        empty_median_ns: med_ns,
        empty_spread_ns: spread_ns,
        resolved: spread_ns <= 10.0,
    }
}

pub fn calibration() -> TscCalibration {
    static CAL: OnceLock<TscCalibration> = OnceLock::new();
    *CAL.get_or_init(calibrate_tsc)
}

// --- Plain-load reader (zero syscalls) ---

#[inline(always)]
fn valid_user_ptr(addr: u64) -> bool {
    addr >= USER_MIN && addr < USER_LIMIT && (addr & 0x7) == 0
}

#[inline(always)]
unsafe fn load_u64(base: u64, offset: usize) -> u64 {
    // SAFETY: caller verified `base` is a live title context/program pointer
    // on the calling thread and `offset` is a verified Level-A field read by
    // the wrapper itself before its list call.
    unsafe { *((base as usize + offset) as *const u64) }
}

#[inline(always)]
unsafe fn load_u32(base: u64, offset: usize) -> u32 {
    // SAFETY: same as `load_u64`.
    unsafe { *((base as usize + offset) as *const u32) }
}

/// Raw fields read by plain loads at wrapper entry. Never logged directly;
/// folded into a run-local [`ShapeKey`] hash.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContextRead {
    pub pso_or_program: u64,
    pub root_sig: u64,
    pub pipeline_dirty: bool,
    pub pipeline_group_dirty: bool,
    pub root_dirty_mask: u64,
    pub rt_dirty: bool,
    pub rt_count: u8,
    pub has_dsv: bool,
    pub barrier_pending: bool,
    pub callback_pending: bool,
    pub arg_shape: u32,
    pub unk_pipe: bool,
    pub unk_root: bool,
    pub unk_rt: bool,
    pub unk_barrier: bool,
}

/// Compact shape key hashed per call. Only run-local counts and shares are
/// ever reported; no pointer or address leaves memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ShapeKey {
    pub kind: u8,
    pub dirty_flags: u8,
    pub rt_shape: u8,
    pub unk_flags: u8,
    pub arg_shape: u32,
    pub pso_or_program: u64,
    pub root_sig: u64,
}

#[inline(always)]
fn fold_args(wrapper: usize, kind: WrapperKind, rdx: u64, r8: u64, r9: u64) -> u32 {
    if kind.is_indirect() {
        // Indirect wrappers fix their command signature by wrapper identity
        // (E25). Avoid hashing transient buffer pointer addresses (`rdx`) into
        // fake shapes; distinguish whether `r8` (offset / secondary argument
        // depending on indirect wrapper variant) is non-zero, and bucket `r9`.
        let r8_nonzero = u32::from(r8 != 0);
        let max_bucket = match r9 as u32 {
            0 => 0u32,
            1 => 1,
            2..=16 => 2,
            17..=256 => 3,
            _ => 4,
        };
        ((wrapper as u32) << 8) | (r8_nonzero << 4) | max_bucket
    } else {
        // Direct draws / dispatches / mesh dispatches: fold (x, y, z) counts.
        let mut h: u32 = 0x811c_9dc5 ^ (wrapper as u32);
        for v in [rdx as u32, r8 as u32, r9 as u32] {
            h ^= v;
            h = h.wrapping_mul(0x0100_0193);
        }
        h
    }
}

/// Reads the recording context fields at wrapper entry using plain memory loads
/// only (zero OS / kernel calls).
///
/// Each field read is one the wrapper itself reads before its list call on the
/// title's recording thread (Level A in E2a, E2b, E2d): graphics wrappers read
/// `ctx+0x20`, `ctx+0x12520`, `ctx+0x12328` (`program` -> `+0x80` root sig in
/// `gfx_flush_state` / `gfx_flush_root_params`), `ctx+0x12330`/`0x123b0`,
/// `ctx+0x12680`/`0x1268c`, and `ctx+0x2d920`; compute wrappers read `ctx+0x10`
/// (`program` -> `+0x118`/`+0x120` in `gfx_compute_flush_state[_alt]`).
///
/// # Safety
/// `rcx` must be the live recording context pointer passed to `wrapper` on the
/// calling thread (null or non-canonical values are rejected before any load
/// and mark the affected groups unknown).
#[inline]
pub unsafe fn read_entry(
    wrapper: usize,
    rcx: u64,
    rdx: u64,
    r8: u64,
    r9: u64,
) -> ContextRead {
    let (class, kind) = wrapper_meta(wrapper);
    let arg_shape = fold_args(wrapper, kind, rdx, r8, r9);

    if !valid_user_ptr(rcx) {
        return ContextRead {
            pso_or_program: 0,
            root_sig: 0,
            pipeline_dirty: false,
            pipeline_group_dirty: false,
            root_dirty_mask: 0,
            rt_dirty: false,
            rt_count: 0,
            has_dsv: false,
            barrier_pending: false,
            callback_pending: false,
            arg_shape,
            unk_pipe: true,
            unk_root: true,
            unk_rt: matches!(class, ContextClass::Graphics),
            unk_barrier: true,
        };
    }

    match class {
        ContextClass::Graphics => {
            // SAFETY: `rcx` is a live graphics context; offsets are Level A (E2a, E2b, v21c_reader).
            let pending = unsafe { load_u64(rcx, CTX_PENDING) };
            let active_lo = unsafe { load_u64(rcx, CTX_DIRTY_LO) };
            let merged_lo = active_lo | (pending & MERGE_LO);

            let pso_override = unsafe { load_u64(rcx, GFX_PSO_OVERRIDE) };
            let pso_cache = unsafe { load_u64(rcx, GFX_PSO_CACHE) };
            let pipeline_group_dirty = (merged_lo & GFX_PSO_DIRTY_MASK) != 0;
            let pipeline_dirty = if pso_override != 0 {
                pso_override != pso_cache
            } else {
                pipeline_group_dirty
            };

            let program = unsafe { load_u64(rcx, GFX_PROGRAM) };
            let (root_sig, unk_root) = if valid_user_ptr(program) {
                (unsafe { load_u64(program, GFX_PROG_ROOT_SIG) }, false)
            } else {
                (0, true)
            };

            let rt_dirty = (merged_lo & GFX_RT_DIRTY_BIT) != 0;
            let rt_count = unsafe { load_u32(rcx, GFX_RT_COUNT) }.min(8) as u8;
            let has_dsv = unsafe { load_u64(rcx, GFX_DSV_PTR) } != 0;
            let barrier_count = unsafe { load_u32(rcx, GFX_BARRIER_COUNT) };
            let barrier_pending = barrier_count != 0 || (pending & BARRIER_DIRTY_BIT) != 0;

            ContextRead {
                pso_or_program: if pso_override != 0 { pso_override } else { pso_cache },
                root_sig,
                pipeline_dirty,
                pipeline_group_dirty,
                root_dirty_mask: merged_lo & GFX_ROOT_DIRTY_MASK,
                rt_dirty,
                rt_count,
                has_dsv,
                barrier_pending,
                callback_pending: (merged_lo & CALLBACK_BITS) != 0,
                arg_shape,
                unk_pipe: false,
                unk_root,
                unk_rt: false,
                unk_barrier: false,
            }
        }
        ContextClass::GraphicsCompute => {
            // SAFETY: `rcx` is a live graphics context on a compute wrapper (E2d).
            let pending = unsafe { load_u64(rcx, CTX_PENDING) };
            let active_hi = unsafe { load_u64(rcx, CTX_DIRTY_HI) };
            let merged_hi = active_hi | (pending & MERGE_HI);

            let program = unsafe { load_u64(rcx, CMP_PROGRAM) };
            let pso_cache = unsafe { load_u64(rcx, GFX_CMP_PSO_CACHE) };
            let pipeline_group_dirty = (merged_hi & CMP_PROG_DIRTY_BIT) != 0;
            let (pipeline_dirty, root_sig, unk_pipe, unk_root) = if valid_user_ptr(program) {
                let prog_pso = unsafe { load_u64(program, CMP_PROG_PSO) };
                let rsig = unsafe { load_u64(program, CMP_PROG_ROOT_SIG) };
                let pdirty = pipeline_group_dirty || prog_pso != pso_cache;
                (pdirty, rsig, false, false)
            } else {
                (false, 0, true, true)
            };

            let barrier_count = unsafe { load_u32(rcx, GFX_BARRIER_COUNT) };
            let barrier_pending = barrier_count != 0 || (pending & BARRIER_DIRTY_BIT) != 0;

            ContextRead {
                pso_or_program: program,
                root_sig,
                pipeline_dirty,
                pipeline_group_dirty,
                root_dirty_mask: merged_hi & CMP_ROOT_DIRTY_MASK,
                rt_dirty: false,
                rt_count: 0,
                has_dsv: false,
                barrier_pending,
                callback_pending: (merged_hi & CALLBACK_BITS) != 0,
                arg_shape,
                unk_pipe,
                unk_root,
                unk_rt: false,
                unk_barrier: false,
            }
        }
        ContextClass::AsyncCompute => {
            // SAFETY: `rcx` is a live async compute context (E2d).
            let merged_hi = unsafe { load_u64(rcx, CTX_PENDING) };
            let program = unsafe { load_u64(rcx, CMP_PROGRAM) };
            let pso_cache = unsafe { load_u64(rcx, ASYNC_CMP_PSO_CACHE) };
            let pipeline_group_dirty = (merged_hi & CMP_PROG_DIRTY_BIT) != 0;
            let (pipeline_dirty, root_sig, unk_pipe, unk_root) = if valid_user_ptr(program) {
                let prog_pso = unsafe { load_u64(program, CMP_PROG_PSO) };
                let rsig = unsafe { load_u64(program, CMP_PROG_ROOT_SIG) };
                let pdirty = pipeline_group_dirty || prog_pso != pso_cache;
                (pdirty, rsig, false, false)
            } else {
                (false, 0, true, true)
            };

            ContextRead {
                pso_or_program: program,
                root_sig,
                pipeline_dirty,
                pipeline_group_dirty,
                root_dirty_mask: merged_hi & CMP_ROOT_DIRTY_MASK,
                rt_dirty: false,
                rt_count: 0,
                has_dsv: false,
                barrier_pending: (merged_hi & BARRIER_DIRTY_BIT) != 0,
                callback_pending: (merged_hi & CALLBACK_BITS) != 0,
                arg_shape,
                unk_pipe,
                unk_root,
                unk_rt: false,
                unk_barrier: false,
            }
        }
    }
}

/// Builds a [`ShapeKey`] from a [`ContextRead`]. Timed separately from
/// [`read_entry`] on sampled calls to report both read cost and shape-check cost.
#[inline(always)]
pub fn build_shape_key(kind: WrapperKind, r: &ContextRead) -> ShapeKey {
    let mut dirty_flags = 0u8;
    if r.pipeline_dirty {
        dirty_flags |= 1 << 0;
    }
    if (r.root_dirty_mask & 0xf0ff) != 0 {
        dirty_flags |= 1 << 1;
    }
    if (r.root_dirty_mask & (1u64 << 36)) != 0 {
        dirty_flags |= 1 << 2;
    }
    if (r.root_dirty_mask & (1u64 << 37)) != 0 {
        dirty_flags |= 1 << 3;
    }
    if (r.root_dirty_mask & (1u64 << 38)) != 0 {
        dirty_flags |= 1 << 4;
    }
    if r.rt_dirty {
        dirty_flags |= 1 << 5;
    }
    if r.barrier_pending {
        dirty_flags |= 1 << 6;
    }
    if r.callback_pending {
        dirty_flags |= 1 << 7;
    }

    let mut unk_flags = 0u8;
    if r.unk_pipe {
        unk_flags |= 1 << 0;
    }
    if r.unk_root {
        unk_flags |= 1 << 1;
    }
    if r.unk_rt {
        unk_flags |= 1 << 2;
    }
    if r.unk_barrier {
        unk_flags |= 1 << 3;
    }

    ShapeKey {
        kind: kind as u8,
        dirty_flags,
        rt_shape: r.rt_count | (u8::from(r.has_dsv) << 4),
        unk_flags,
        arg_shape: r.arg_shape,
        pso_or_program: r.pso_or_program,
        root_sig: r.root_sig,
    }
}

// --- Per-(phase, wrapper_kind) aggregation & thread-local batching ---

#[derive(Default)]
struct PairStats {
    calls: u64,
    pipe_dirty: u64,
    pipe_group_dirty: u64,
    root_dirty: u64,
    rt_dirty: u64,
    barrier_pending: u64,
    unk_pipe: u64,
    unk_root: u64,
    unk_rt: u64,
    unk_barrier: u64,
    shapes: HashMap<ShapeKey, u64>,
    state_shapes: HashMap<ShapeKey, u64>,
    read_ticks: Vec<u64>,
    shape_ticks: Vec<u64>,
}

impl PairStats {
    fn merge_from(&mut self, other: &mut PairStats) {
        self.calls += other.calls;
        self.pipe_dirty += other.pipe_dirty;
        self.pipe_group_dirty += other.pipe_group_dirty;
        self.root_dirty += other.root_dirty;
        self.rt_dirty += other.rt_dirty;
        self.barrier_pending += other.barrier_pending;
        self.unk_pipe += other.unk_pipe;
        self.unk_root += other.unk_root;
        self.unk_rt += other.unk_rt;
        self.unk_barrier += other.unk_barrier;
        for (k, v) in other.shapes.drain() {
            *self.shapes.entry(k).or_insert(0) += v;
        }
        for (k, v) in other.state_shapes.drain() {
            *self.state_shapes.entry(k).or_insert(0) += v;
        }
        for t in other.read_ticks.drain(..) {
            if self.read_ticks.len() < MAX_TIMED_SAMPLES {
                self.read_ticks.push(t);
            }
        }
        for t in other.shape_ticks.drain(..) {
            if self.shape_ticks.len() < MAX_TIMED_SAMPLES {
                self.shape_ticks.push(t);
            }
        }
    }
}

type PairKey = (&'static str, WrapperKind);

struct TlsBatch {
    pairs: BTreeMap<PairKey, PairStats>,
    pending_calls: u64,
}

impl Default for TlsBatch {
    fn default() -> Self {
        Self {
            pairs: BTreeMap::new(),
            pending_calls: 0,
        }
    }
}

struct WindowState {
    window: u64,
    started: Option<Instant>,
    start_frame: u64,
    pairs: BTreeMap<PairKey, PairStats>,
}

impl Default for WindowState {
    fn default() -> Self {
        Self {
            window: 0,
            started: None,
            start_frame: 0,
            pairs: BTreeMap::new(),
        }
    }
}

static STATE: OnceLock<Mutex<WindowState>> = OnceLock::new();
static FRAMES: AtomicU64 = AtomicU64::new(0);

fn state() -> &'static Mutex<WindowState> {
    STATE.get_or_init(|| Mutex::new(WindowState::default()))
}

thread_local! {
    static CALL_SEQ: Cell<u64> = const { Cell::new(0) };
    static TLS_BATCH: RefCell<TlsBatch> = RefCell::new(TlsBatch::default());
}

fn flush_tls(batch: &mut TlsBatch) {
    if batch.pending_calls == 0 {
        return;
    }
    if let Ok(mut guard) = state().lock() {
        for (k, mut v) in std::mem::take(&mut batch.pairs) {
            guard.pairs.entry(k).or_default().merge_from(&mut v);
        }
    } else {
        batch.pairs.clear();
    }
    batch.pending_calls = 0;
}

/// Called from `e25_hook.rs` (or V35's dispatcher) at wrapper entry when
/// `LARP_E29_CENSUS=1`.
///
/// # Safety
/// `rcx` must be the live recording context pointer passed to `wrapper`.
pub unsafe fn on_wrapper_enter(wrapper: usize, rcx: u64, rdx: u64, r8: u64, r9: u64) {
    if !on() {
        return;
    }
    let (_, kind) = wrapper_meta(wrapper);
    let phase = e28::current_phase().unwrap_or("<unknown>");
    let seq = CALL_SEQ.with(|c| {
        let n = c.get();
        c.set(n.wrapping_add(1));
        n
    });
    let sample = (seq % SAMPLE_STRIDE) == SAMPLE_PHASE;

    let (read, key, read_dt, shape_dt) = if sample {
        let cal = calibration();
        let t0 = rdtsc_now();
        // SAFETY: forwarded from caller.
        let read = unsafe { read_entry(wrapper, rcx, rdx, r8, r9) };
        let t1 = rdtsc_now();
        let key = build_shape_key(kind, &read);
        let t2 = rdtsc_now();
        (
            read,
            key,
            Some(t1.saturating_sub(t0).saturating_sub(cal.empty_median_ticks)),
            Some(t2.saturating_sub(t1).saturating_sub(cal.empty_median_ticks)),
        )
    } else {
        // SAFETY: forwarded from caller.
        let read = unsafe { read_entry(wrapper, rcx, rdx, r8, r9) };
        let key = build_shape_key(kind, &read);
        (read, key, None, None)
    };

    TLS_BATCH.with(|cell| {
        let mut batch = cell.borrow_mut();
        let entry = batch.pairs.entry((phase, kind)).or_default();
        entry.calls += 1;
        if read.pipeline_dirty {
            entry.pipe_dirty += 1;
        }
        if read.pipeline_group_dirty {
            entry.pipe_group_dirty += 1;
        }
        if read.root_dirty_mask != 0 {
            entry.root_dirty += 1;
        }
        if read.rt_dirty {
            entry.rt_dirty += 1;
        }
        if read.barrier_pending {
            entry.barrier_pending += 1;
        }
        if read.unk_pipe {
            entry.unk_pipe += 1;
        }
        if read.unk_root {
            entry.unk_root += 1;
        }
        if read.unk_rt {
            entry.unk_rt += 1;
        }
        if read.unk_barrier {
            entry.unk_barrier += 1;
        }
        *entry.shapes.entry(key).or_insert(0) += 1;
        let state_key = ShapeKey { arg_shape: 0, ..key };
        *entry.state_shapes.entry(state_key).or_insert(0) += 1;
        if let Some(rt) = read_dt {
            if entry.read_ticks.len() < MAX_TIMED_SAMPLES {
                entry.read_ticks.push(rt);
            }
        }
        if let Some(st) = shape_dt {
            if entry.shape_ticks.len() < MAX_TIMED_SAMPLES {
                entry.shape_ticks.push(st);
            }
        }
        batch.pending_calls += 1;
        if batch.pending_calls >= SAMPLE_STRIDE {
            flush_tls(&mut batch);
        }
    });
}

/// Computes `(cover90, cover99)`: the minimum number of distinct shapes needed
/// to cover 90 % and 99 % of `total_calls`.
pub fn shape_coverage(counts: &[u64], total_calls: u64) -> (usize, usize) {
    if counts.is_empty() || total_calls == 0 {
        return (0, 0);
    }
    let mut sorted = counts.to_vec();
    sorted.sort_unstable_by(|a, b| b.cmp(a));
    let target90 = (total_calls as f64) * 0.90;
    let target99 = (total_calls as f64) * 0.99;
    let mut acc = 0u64;
    let mut c90 = 0usize;
    let mut c99 = 0usize;
    for (i, &n) in sorted.iter().enumerate() {
        acc += n;
        if c90 == 0 && (acc as f64) >= target90 {
            c90 = i + 1;
        }
        if c99 == 0 && (acc as f64) >= target99 {
            c99 = i + 1;
            break;
        }
    }
    if c90 == 0 {
        c90 = sorted.len();
    }
    if c99 == 0 {
        c99 = sorted.len();
    }
    (c90, c99)
}

fn percentiles_ns(samples: &mut [u64], tsc_per_ns: f64) -> (f64, f64) {
    if samples.is_empty() {
        return (0.0, 0.0);
    }
    samples.sort_unstable();
    let n = samples.len();
    let med = samples[n / 2] as f64 / tsc_per_ns;
    let p95 = samples[(n * 95) / 100] as f64 / tsc_per_ns;
    (med, p95)
}

/// Called once per presented frame (from `e28::end_frame`). Closes the 30 s
/// window and logs the census and timing lines.
pub fn end_frame() {
    if !on() {
        return;
    }
    let frame = FRAMES.fetch_add(1, Ordering::Relaxed) + 1;
    let now = Instant::now();
    let Ok(mut guard) = state().lock() else {
        return;
    };
    let Some(started) = guard.started else {
        guard.started = Some(now);
        guard.start_frame = frame;
        guard.pairs.clear();
        return;
    };
    let elapsed = now.duration_since(started);
    if elapsed < Duration::from_secs(WINDOW_SECS) {
        return;
    }

    guard.window += 1;
    let window = guard.window;
    let f0 = guard.start_frame;
    let f1 = frame;
    let frames = f1.saturating_sub(f0).max(1) as f64;
    let secs = elapsed.as_secs_f64();
    let pairs = std::mem::take(&mut guard.pairs);
    guard.started = Some(now);
    guard.start_frame = frame;
    drop(guard);

    let cal = calibration();
    let mut rows: Vec<(PairKey, PairStats)> = pairs.into_iter().collect();
    rows.sort_by(|a, b| b.1.calls.cmp(&a.1.calls));
    let total_calls: u64 = rows.iter().map(|(_, s)| s.calls).sum();

    tracing::info!(
        window,
        frames = format_args!("{f0}..{f1}"),
        secs = format_args!("{secs:.2}"),
        total_calls,
        pairs = rows.len(),
        tsc_per_ns = format_args!("{:.3}", cal.tsc_per_ns),
        empty_median_ns = format_args!("{:.2}", cal.empty_median_ns),
        empty_spread_ns = format_args!("{:.2}", cal.empty_spread_ns),
        resolved = cal.resolved,
        "E29 summary"
    );

    for ((phase, kind), mut s) in rows {
        if s.calls == 0 {
            continue;
        }
        let c = s.calls as f64;
        let counts: Vec<u64> = s.shapes.values().copied().collect();
        let distinct = counts.len();
        let (cover90, cover99) = shape_coverage(&counts, s.calls);
        let state_counts: Vec<u64> = s.state_shapes.values().copied().collect();
        let state_distinct = state_counts.len();
        let (state_c90, state_c99) = shape_coverage(&state_counts, s.calls);
        let timed_n = s.read_ticks.len();
        let (read_med, read_p95) = percentiles_ns(&mut s.read_ticks, cal.tsc_per_ns);
        let (shape_med, shape_p95) = percentiles_ns(&mut s.shape_ticks, cal.tsc_per_ns);

        tracing::info!(
            window,
            phase = format_args!("[{phase}]"),
            kind = kind.name(),
            calls = s.calls,
            calls_per_frame = format_args!("{:.2}", c / frames),
            distinct,
            cover90,
            cover99,
            state_distinct,
            state_c90,
            state_c99,
            pipe_dirty = format_args!("{:.1}%", 100.0 * s.pipe_dirty as f64 / c),
            pipe_group = format_args!("{:.1}%", 100.0 * s.pipe_group_dirty as f64 / c),
            root_dirty = format_args!("{:.1}%", 100.0 * s.root_dirty as f64 / c),
            rt_dirty = format_args!("{:.1}%", 100.0 * s.rt_dirty as f64 / c),
            barrier = format_args!("{:.1}%", 100.0 * s.barrier_pending as f64 / c),
            unk_pipe = s.unk_pipe,
            unk_root = s.unk_root,
            unk_rt = s.unk_rt,
            unk_bar = s.unk_barrier,
            read_med_ns = format_args!("{:.1}", read_med),
            read_p95_ns = format_args!("{:.1}", read_p95),
            shape_med_ns = format_args!("{:.1}", shape_med),
            shape_p95_ns = format_args!("{:.1}", shape_p95),
            timed_n,
            "E29 pair"
        );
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
    fn null_or_noncanonical_context_marks_groups_unknown() {
        // SAFETY: `read_entry` rejects null pointers before any load.
        let r = unsafe { read_entry(0, 0, 10, 0, 0) };
        assert!(r.unk_pipe);
        assert!(r.unk_root);
        assert!(r.unk_rt);
        assert!(r.unk_barrier);

        // SAFETY: `read_entry` rejects non-canonical pointers before any load.
        let noncanon = unsafe { read_entry(0, 0xFFFF_8000_0000_0000, 10, 0, 0) };
        assert!(noncanon.unk_pipe);
        assert!(noncanon.unk_root);
    }

    #[test]
    fn plain_load_reader_reads_graphics_and_compute_synthetic_contexts() {
        // Synthetic 256 KiB aligned context + 512 B program buffer on the heap.
        let mut ctx = vec![0u64; 0x38000 / 8];
        let mut prog = vec![0u64; 0x200 / 8];
        let ctx_ptr = ctx.as_mut_ptr() as u64;
        let prog_ptr = prog.as_mut_ptr() as u64;

        // Populate graphics fields: pending bit 0 (SRV) + bit 33 (barrier), active bit 16 (PSO) + bit 22 (RT)
        ctx[CTX_PENDING / 8] = 0x1 | BARRIER_DIRTY_BIT;
        ctx[CTX_DIRTY_LO / 8] = 0x0001_0000 | GFX_RT_DIRTY_BIT;
        ctx[GFX_PSO_CACHE / 8] = 0xDEAD_BEE0;
        ctx[GFX_PROGRAM / 8] = prog_ptr;
        prog[GFX_PROG_ROOT_SIG / 8] = 0xCAFE_BAB0;
        ctx[GFX_DSV_PTR / 8] = 0x1234_5678;
        // SAFETY: `GFX_RT_COUNT` and `GFX_BARRIER_COUNT` lie inside the 256 KiB `ctx` buffer.
        unsafe {
            *((ctx_ptr as usize + GFX_RT_COUNT) as *mut u32) = 3;
            *((ctx_ptr as usize + GFX_BARRIER_COUNT) as *mut u32) = 2;
        }

        // SAFETY: `ctx_ptr` and `prog_ptr` point to live aligned test buffers.
        let g = unsafe { read_entry(1, ctx_ptr, 36, 0, 0) };
        assert!(!g.unk_pipe && !g.unk_root && !g.unk_rt && !g.unk_barrier);
        assert!(g.pipeline_dirty);
        assert!(g.pipeline_group_dirty);
        assert_ne!(g.root_dirty_mask, 0);
        assert!(g.rt_dirty);
        assert_eq!(g.rt_count, 3);
        assert!(g.has_dsv);
        assert!(g.barrier_pending);
        assert_eq!(g.root_sig, 0xCAFE_BAB0);

        // Populate compute fields on the same graphics context (wrapper 3 = gfx_dispatch).
        ctx[CMP_PROGRAM / 8] = prog_ptr;
        ctx[GFX_CMP_PSO_CACHE / 8] = 0xAAAA_0000;
        prog[CMP_PROG_PSO / 8] = 0xAAAA_0000;
        prog[CMP_PROG_ROOT_SIG / 8] = 0xBBBB_0000;
        ctx[CTX_DIRTY_HI / 8] = 0x1000; // CBV table dirty, program unchanged

        // SAFETY: `ctx_ptr` and `prog_ptr` point to live aligned test buffers.
        let c = unsafe { read_entry(3, ctx_ptr, 8, 8, 1) };
        assert!(!c.unk_pipe && !c.unk_root && !c.unk_barrier);
        assert!(!c.pipeline_dirty);
        assert_ne!(c.root_dirty_mask, 0);
        assert!(c.barrier_pending);
        assert_eq!(c.root_sig, 0xBBBB_0000);
    }

    #[test]
    fn shape_coverage_computes_cover90_and_cover99() {
        // 100 calls: 70 + 20 + 9 + 1 -> cover90 = 2 (90), cover99 = 3 (99).
        let (c90, c99) = shape_coverage(&[1, 70, 9, 20], 100);
        assert_eq!((c90, c99), (2, 3));
    }
}
