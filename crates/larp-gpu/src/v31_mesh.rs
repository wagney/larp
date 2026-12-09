//! V31 mesh recorder (moesuito-dev/porto#681): records one mesh dispatch of
//! phase 25 (`cascade shadows 2`) straight onto larp's `HostList` and
//! `draw::State`, in place of the title's flush and larp's translated path,
//! with V21d's state model (`crate::v21d_direct`). Two calls are recordable:
//!
//! - **`DispatchMesh(x, y, z)`**, as larp's translated path runs it
//!   (`draw::State::dispatch_mesh`): `DispatchMesh(x, 1, 1)`. The console
//!   numbers mesh groups in x only and the translated path drops y and z and
//!   cuts x to 65,535 (D3D12's limit); a call where that would change
//!   anything (y or z not 1, x over 65,535) is refused, so a recorded one is
//!   the translated one exactly.
//! - **`ExecuteIndirect`** with the title's mesh signature: one argument of
//!   kind 10 (`D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH_MESH`), records 12 bytes
//!   apart, no count buffer. As the translated path
//!   (`draw::State::execute_indirect_in`, kind `MESH`): the records are found
//!   in the host copy of the title buffer that holds
//!   `stride * max(1, max)` bytes from the first (the fed heap's copy first,
//!   then `crate::shadow::find`), the copy is refreshed on the list, and the
//!   host executes `max` records where the copy holds them, with a host
//!   signature of the same description (one argument, the same stride, no
//!   root signature). The records are the title's, unclamped: the host reads
//!   their three dwords as the three counts, as on the translated path.
//!
//! **Depth-only draws** (the shadow cascades: a depth target, no colour, a
//! trivial or no pixel stage) are recordable. A [`MeshPass`] carries 0 to 8
//! colour targets and a depth target, set through larp's own `set_targets`
//! (the DSV as the flush would set it, its depth-plane upkeep included), and
//! a mesh pipeline with no pixel stage is taken ([`MeshSpec::check`]). The
//! depth-stencil state, depth bias, its clamp and slope, depth clip and the
//! rest of the rasterizer state are the host pipeline's: larp bakes them
//! into the pipeline it makes for the title's (it sets none of them on the
//! list), and the recorder binds that same pipeline object, so they are the
//! translated path's by construction. The dynamic ones, stencil reference
//! and depth bounds, go through larp's setters. This recorder does not use
//! V21d's reader, whose head refuses a depth view (`targets`): V31's reader
//! fills [`MeshPass::depth`] itself.
//!
//! **Not wired.** Nothing in larp calls this module; V31's dispatcher
//! (moesuito-dev/larp#82's seam) does, with a [`MeshPass`] read from the
//! title's context, when [`is_direct`] (`LARP_V31_MESH=direct`). Off, nothing
//! here runs.
//!
//! **What falls back** (the translated path runs, and the call is counted as
//! `fallback` under its reason; never a guess):
//! - the call: y or z groups, over 65,535 groups, a signature of another kind
//!   or stride, a count buffer, no arguments, arguments outside title buffers
//!   or not 4-byte aligned in their copy, no host signature;
//! - the pipeline ([`MeshSpec::check`]): not a mesh pipeline, more than a
//!   mesh and a pixel stage, or a stage of another shape than V21d takes (one
//!   table read through `SLOT_TABLES`, at most one constant view, no root
//!   CBVs, UAVs or other root SRVs, no memory or ray-tracing structures, no
//!   half views, no replaced or larp's own shader, no quad variant);
//! - larp's state: a quad sample mask set, the hudless capture wanted, a
//!   query open on the list (the translated path notes the draw in it),
//!   V21b's comparator running (mesh draws are not comparable before V42: the
//!   comparator neither keeps depth targets nor knows a mesh pipeline's
//!   blend, whose state text is empty);
//! - the table: as V21d (layout, views gone, heaps, no dynamic slots or
//!   scratch memory).
//!
//! **Lost:** an `Ok` whose call never [`landed`] is [`Refusal::Lost`]
//! ([`checked`]); a recorded call whose list never reached the card is lost
//! through [`Draws`], once a `HostList` carries one (wiring, as V21d's
//! `v21d_draws`).
//!
//! **Invariance before fallback:** every refusal comes before any state is
//! set, or after only larp's own setters (the original then sets the same),
//! as in V21d. The argument copy is refreshed only once nothing refuses.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_SIGNATURE_DESC, D3D12_GPU_DESCRIPTOR_HANDLE, D3D12_INDIRECT_ARGUMENT_DESC,
    D3D12_INDIRECT_ARGUMENT_TYPE, D3D12_VIEWPORT, ID3D12CommandSignature,
    ID3D12GraphicsCommandList6, ID3D12PipelineState, ID3D12RootSignature,
};
use windows::core::Interface;

use crate::host::HostList;
use crate::object::This;
use crate::v21c_reader::{DirectView, Heaps};
use crate::v21d_direct::{GfxParts, GfxSpec, MOST_DWORDS, StageParts, StageSpec, Table};
use crate::v21d_reader::{CONSTANT_BYTES, Constants, Refusal, VIEWS_MOST};

/// Switch enabling the recorder (`direct`) or the baseline timing (`time`)
/// for V31's dispatcher. Off by default.
pub const SWITCH: &str = "LARP_V31_MESH";
/// `D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH_MESH`: the title's mesh signature's
/// one argument (larp's translated path calls it `MESH`).
pub const MESH_KIND: u32 = 10;
/// Bytes between the title's mesh records: `D3D12_DISPATCH_MESH_ARGUMENTS`.
pub const MESH_STRIDE: u32 = 12;
/// The most groups the host runs in a dimension (the translated path cuts
/// to it).
pub const MOST_GROUPS: u32 = 65_535;
/// Colour targets a [`MeshPass`] carries.
pub const TARGETS_MOST: usize = 8;
/// Cap per-window latency sample buffers.
const MAX_SAMPLES: usize = 100_000;

const fn no(why: &'static str) -> Refusal {
    Refusal::Why(why)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Record admitted calls onto the host list and skip the original.
    Direct,
    /// Run the original unchanged while timing it at the call site.
    Time,
}

pub fn parse_mode(value: Option<&OsStr>) -> Option<Mode> {
    let raw = value?.to_str()?.trim();
    if raw.is_empty() || raw == "0" {
        return None;
    }
    if raw.eq_ignore_ascii_case("direct") {
        Some(Mode::Direct)
    } else if raw.eq_ignore_ascii_case("time") {
        Some(Mode::Time)
    } else {
        tracing::warn!("V31 mesh: ignoring unknown {SWITCH}={raw:?} (expected direct or time)");
        None
    }
}

#[inline]
pub fn mode() -> Option<Mode> {
    static MODE: OnceLock<Option<Mode>> = OnceLock::new();
    *MODE.get_or_init(|| parse_mode(std::env::var_os(SWITCH).as_deref()))
}

#[inline]
pub fn on() -> bool {
    mode().is_some()
}

#[inline]
pub fn is_direct() -> bool {
    mode() == Some(Mode::Direct)
}

#[inline]
pub fn is_time() -> bool {
    mode() == Some(Mode::Time)
}

/// The mesh call, as the title makes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Call {
    /// `DispatchMesh(x, y, z)`.
    Mesh { x: u32, y: u32, z: u32 },
    /// `ExecuteIndirect` with the title's signature (`kind`, `stride`; see
    /// [`signature_of`]), at most `max` records, the first at the title
    /// address `arguments` ([`arguments_at`]), and the title address of the
    /// count if the title passed a count buffer.
    Indirect {
        kind: u32,
        stride: u32,
        max: u32,
        arguments: u64,
        count: Option<u64>,
    },
}

/// What a recordable [`Call`] runs on the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostCall {
    /// `DispatchMesh(x, 1, 1)`.
    Mesh { x: u32 },
    /// `ExecuteIndirect(mesh signature, max, copy, copy's offset of
    /// arguments, no count)`, reading `len` bytes from `arguments`.
    Indirect { max: u32, arguments: u64, len: u64 },
}

/// The bytes an indirect execution of `max` records `stride` bytes apart
/// reads, as larp's translated path finds them: one record at least.
pub fn arguments_len(stride: u32, max: u32) -> u64 {
    u64::from(stride) * u64::from(max.max(1))
}

impl Call {
    /// What the host runs for it, or why it is not recorded.
    pub fn host(&self) -> Result<HostCall, &'static str> {
        match *self {
            Call::Mesh { x, y, z } => {
                if y != 1 || z != 1 {
                    // The translated path runs x groups only.
                    return Err("mesh: y or z groups");
                }
                if x > MOST_GROUPS {
                    // The translated path cuts x to 65,535.
                    return Err("mesh: over 65,535 groups");
                }
                Ok(HostCall::Mesh { x })
            }
            Call::Indirect {
                kind,
                stride,
                max,
                arguments,
                count,
            } => {
                if kind != MESH_KIND {
                    return Err("indirect: not a mesh signature");
                }
                if stride != MESH_STRIDE {
                    return Err("indirect: mesh records not 12 bytes apart");
                }
                if count.is_some() {
                    return Err("indirect: count buffer");
                }
                if arguments == 0 {
                    return Err("indirect: no arguments");
                }
                Ok(HostCall::Indirect {
                    max,
                    arguments,
                    len: arguments_len(stride, max),
                })
            }
        }
    }

    fn kind(&self) -> CallKind {
        match self {
            Call::Mesh { .. } => CallKind::Mesh,
            Call::Indirect { .. } => CallKind::Indirect,
        }
    }
}

/// The title signature's one argument's kind and its stride, as larp's
/// translated path reads them (`crate::signature::layout`); `None` for a
/// signature of other than one argument. `signature`: the title's signature
/// object.
pub fn signature_of(signature: u64) -> Option<(u32, u32)> {
    one_argument(crate::signature::layout(signature as This)?)
}

/// [`signature_of`] from the layout: `(kind, stride)` of a one-argument
/// signature.
pub fn one_argument((stride, arguments): (u32, &[[u32; 4]])) -> Option<(u32, u32)> {
    match arguments {
        [[kind, ..]] => Some((*kind, stride)),
        _ => None,
    }
}

/// The title address of an indirect execution's first record, as larp's
/// translated path takes it: the argument buffer's bytes, plus `offset`.
/// `buffer`: the title's buffer object.
pub fn arguments_at(buffer: u64, offset: u64) -> Option<u64> {
    crate::resource::buffer_bytes(buffer as This).map(|(p, _)| p as u64 + offset)
}

/// The host signature's argument: the title's mesh signature's, as larp's
/// translated path describes it (`draw.rs`, `host_signature_made`).
pub fn mesh_argument() -> D3D12_INDIRECT_ARGUMENT_DESC {
    D3D12_INDIRECT_ARGUMENT_DESC {
        Type: D3D12_INDIRECT_ARGUMENT_TYPE(MESH_KIND as i32),
        ..Default::default()
    }
}

/// The host signature's description around `argument`: one argument,
/// records [`MESH_STRIDE`] bytes apart, all nodes. No root arguments, so it
/// is made with no root signature.
pub fn mesh_signature_desc(argument: &D3D12_INDIRECT_ARGUMENT_DESC) -> D3D12_COMMAND_SIGNATURE_DESC {
    D3D12_COMMAND_SIGNATURE_DESC {
        ByteStride: MESH_STRIDE,
        NumArgumentDescs: 1,
        pArgumentDescs: argument,
        NodeMask: 0,
    }
}

/// The host mesh signature, made once for the process (as larp's own; a
/// failed make is tried again at the next call).
fn mesh_signature() -> Option<&'static ID3D12CommandSignature> {
    static MADE: Mutex<Option<&'static ID3D12CommandSignature>> = Mutex::new(None);
    let mut made = MADE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(signature) = *made {
        return Some(signature);
    }
    let argument = mesh_argument();
    let desc = mesh_signature_desc(&argument);
    let mut signature: Option<ID3D12CommandSignature> = None;
    // SAFETY: a description of one argument that `argument` outlives; no
    // root arguments.
    let result = unsafe {
        crate::host::host()?.device.CreateCommandSignature(
            &desc,
            None::<&ID3D12RootSignature>,
            &mut signature,
        )
    };
    if let Err(e) = result {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::warn!(error = %e, "V31 mesh: host mesh signature refused (said once)"));
        return None;
    }
    let signature = signature?;
    #[cfg(feature = "diagnostics")]
    crate::passes::signature(&signature, MESH_KIND);
    // Process-lifetime, as larp's own signatures.
    let leaked: &'static ID3D12CommandSignature = Box::leak(Box::new(signature));
    *made = Some(leaked);
    Some(leaked)
}

/// The host copy that holds `len` bytes at `address`, found as larp's
/// translated path finds indirect arguments (its memo's `find`: the fed
/// heap's copy, else `crate::shadow::find`).
fn arguments_copy(address: u64, len: u64) -> Option<Arc<crate::shadow::Shadow>> {
    if let Some(fed) = crate::heapfeed::copy_holding(address, len) {
        return Some(Arc::clone(fed));
    }
    crate::shadow::find(address, len)
}

/// One mesh call of phase 25, read whole from the title's context (plain
/// values; no D3D12 type crosses the hook), with V21d's table and state.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MeshPass {
    pub list: u64,
    pub pipeline: u64,
    pub heaps: Heaps,
    /// The colour targets' descriptor handles (the title's view records),
    /// the first `target_count` of them, and the depth target's (0: none).
    pub targets: [u64; TARGETS_MOST],
    pub target_count: u32,
    pub depth: u64,
    /// The engine's topology value, as the flush sends it to the title's API
    /// (a mesh pipeline does not read it; larp's view of the list keeps it).
    pub topology: u8,
    pub viewport: [f32; 6],
    /// Left, top, right, bottom, clamped as the flush does it.
    pub scissor: [i32; 4],
    pub blend_factor: [f32; 4],
    pub stencil_ref: u32,
    pub depth_bounds: [f32; 2],
    /// The one table: its root index, length, views and constants.
    pub root_index: u32,
    pub len: u32,
    pub count: u32,
    pub views: [DirectView; VIEWS_MOST],
    pub constants: Constants,
    pub call: Call,
}

impl MeshPass {
    /// The table's shader resource views.
    pub fn views(&self) -> &[DirectView] {
        &self.views[..(self.count as usize).min(VIEWS_MOST)]
    }

    /// The colour targets' handles.
    pub fn colour_targets(&self) -> &[u64] {
        &self.targets[..(self.target_count as usize).min(TARGETS_MOST)]
    }

    /// Whether the table and the targets are of a shape the recorder takes.
    pub fn layout(&self) -> Result<(), &'static str> {
        if self.count as usize > VIEWS_MOST
            || self.len == 0
            || self.views().iter().any(|v| u32::from(v.at) >= self.len)
            || (self.constants.len != 0 && u32::from(self.constants.at) >= self.len)
        {
            return Err("layout");
        }
        if self.constants.len as usize > CONSTANT_BYTES {
            return Err("layout");
        }
        if self.target_count as usize > TARGETS_MOST {
            return Err("targets");
        }
        Ok(())
    }

    fn viewport_and_scissor(&self) -> (D3D12_VIEWPORT, RECT) {
        let [x, y, w, h, min, max] = self.viewport;
        let [left, top, right, bottom] = self.scissor;
        (
            D3D12_VIEWPORT {
                TopLeftX: x,
                TopLeftY: y,
                Width: w,
                Height: h,
                MinDepth: min,
                MaxDepth: max,
            },
            RECT {
                left,
                top,
                right,
                bottom,
            },
        )
    }
}

/// A recordable mesh pipeline's layout: the mesh stage, then the pixel
/// stage, as [`GfxSpec`]'s vertex and pixel stages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MeshSpec {
    pub stages: [StageSpec; 2],
    /// Entries the shaders name: the list is at least this long.
    pub reach: usize,
}

/// A stage that reads nothing (a mesh pipeline's missing pixel stage).
fn reads_nothing() -> StageParts {
    StageParts {
        quad: false,
        replaced: false,
        extra: false,
        words: Vec::new(),
        user_data: None,
        root_srvs: Vec::new(),
        root_cbvs: 0,
        root_uavs: 0,
        lists: false,
        memory: false,
        structures: false,
        walks_listed: false,
        heap_structures: false,
        has_half_views: false,
        tables: Vec::new(),
    }
}

impl MeshSpec {
    /// A mesh pipeline whose stages V21d would take. larp binds a mesh
    /// pipeline's stages as a vertex and pixel pipeline's (`prepare_with`:
    /// the same `bind`, graphics root signature and root arguments), so
    /// each stage is checked by [`GfxSpec::check`], the mesh stage where
    /// the vertex stage stands.
    pub fn check(parts: &GfxParts, table: u32) -> Result<Self, &'static str> {
        if parts.is_builder_or_skipped {
            return Err("builder or skipped pipeline");
        }
        if parts.compute || !parts.mesh {
            return Err("not a mesh pipeline");
        }
        if parts.stages.is_empty() || parts.stages.len() > 2 {
            return Err("not a mesh and pixel pipeline");
        }
        let mut as_gfx = parts.clone();
        as_gfx.mesh = false;
        if as_gfx.stages.len() == 1 {
            as_gfx.stages.push(reads_nothing());
        }
        let spec = GfxSpec::check(&as_gfx, table)?;
        Ok(Self {
            stages: spec.stages,
            reach: spec.reach,
        })
    }
}

struct Pipe {
    title: usize,
    table: u32,
    spec: MeshSpec,
    pso: ID3D12PipelineState,
    root: ID3D12RootSignature,
    name: String,
}

thread_local! {
    static PIPES: RefCell<Vec<Pipe>> = const { RefCell::new(Vec::new()) };
}

enum Lookup {
    Is(usize),
    Making,
    Odd(&'static str),
}

/// Whether a cached entry made for host pipeline `cached` still names the
/// title pipeline's host pipeline `now` (`None` while one is being made):
/// by host object, as larp's own bind (larp#87).
fn still_current(cached: usize, now: Option<usize>) -> bool {
    now == Some(cached)
}

impl Pipe {
    fn find(pipes: &mut Vec<Pipe>, title: usize, table: u32) -> Lookup {
        let host = crate::pipeline::host_pipeline(title as This);
        if let Some(i) = pipes.iter().position(|p| p.title == title && p.table == table) {
            if still_current(pipes[i].pso.as_raw() as usize, host.map(|h| h.pso.as_raw() as usize)) {
                return Lookup::Is(i);
            }
            pipes.swap_remove(i);
        }
        let Some(host) = host else {
            return Lookup::Making;
        };
        let spec = match MeshSpec::check(&crate::v21d_direct::parts_of(host, title), table) {
            Ok(spec) => spec,
            Err(why) => return Lookup::Odd(why),
        };
        pipes.push(Pipe {
            title,
            table,
            spec,
            pso: host.pso.clone(),
            root: host.root.clone(),
            name: host.name.clone(),
        });
        Lookup::Is(pipes.len() - 1)
    }
}

thread_local! {
    /// Whether the current call was recorded on a host list.
    static LANDED: Cell<bool> = const { Cell::new(false) };
}

/// Clears [`landed`] at the start of a call.
pub fn clear_marks() {
    LANDED.with(|l| l.set(false));
}

/// Whether the last [`record`] on this thread recorded its call on a host list.
pub fn landed() -> bool {
    LANDED.with(Cell::get)
}

/// An `Ok` whose call never [`landed`] becomes [`Refusal::Lost`].
pub fn checked(result: Result<(), Refusal>) -> Result<(), Refusal> {
    checked_with(result, landed())
}

/// [`checked`] with `landed` given, for the tests.
pub fn checked_with(result: Result<(), Refusal>, landed: bool) -> Result<(), Refusal> {
    match result {
        Ok(()) if !landed => Err(Refusal::Lost),
        other => other,
    }
}

/// Records `m` directly onto the open `HostList` behind `m.list`. On any
/// `Err`, the caller runs the original (the translated path) and counts the
/// refusal ([`note_refused`]).
pub fn record(m: &MeshPass) -> Result<(), Refusal> {
    clear_marks();
    crate::list::with_recording(m.list as This, |list, state| state.record_v31_mesh(list, m))
        .unwrap_or(Err(no("list closed")))
}

/// What a call records with, found before anything is set.
enum Run {
    /// The list's `DispatchMesh`, and x.
    Mesh(ID3D12GraphicsCommandList6, u32),
    Indirect(Indirect),
}

/// What an indirect call records with.
struct Indirect {
    signature: &'static ID3D12CommandSignature,
    copy: Arc<crate::shadow::Shadow>,
    arguments: u64,
    at: u64,
    len: u64,
    max: u32,
}

impl crate::draw::State {
    pub(crate) fn record_v31_mesh(&mut self, list: &HostList, m: &MeshPass) -> Result<(), Refusal> {
        let call = m.call.host().map_err(no)?;
        m.layout().map_err(no)?;
        if self.v21d_quad_mask() {
            return Err(no("quad mask set"));
        }
        if crate::hudless::wanted() {
            return Err(no("hudless wanted"));
        }
        if list.queries().open() {
            return Err(no("a query is open"));
        }
        if crate::v21b::on() && crate::v21b::active_run().is_some() {
            return Err(no("compare: mesh draws not comparable before V42"));
        }
        let views_heap_this = m.heaps.views as This;
        let samplers_heap_this = m.heaps.samplers as This;
        if !crate::descriptor::is_live_shader_heap(views_heap_this as usize)
            || !crate::descriptor::is_live_shader_heap(samplers_heap_this as usize)
        {
            return Err(no("a descriptor heap is not a live shader heap"));
        }
        let views_heap = crate::descriptor::heap(views_heap_this);
        let samplers_heap = crate::descriptor::heap(samplers_heap_this);
        if views_heap.samplers() || !samplers_heap.samplers() {
            return Err(no("descriptor heap kind mismatch"));
        }
        let host_views = views_heap.host().ok_or(no("view heap has no host heap"))?;
        let host_samplers = samplers_heap
            .host()
            .ok_or(no("sampler heap has no host heap"))?;
        let heap_key = std::ptr::from_ref(views_heap) as usize;
        let views = m.views();
        let records = views
            .iter()
            .map(crate::v21d_direct::record_of)
            .collect::<Result<Vec<_>, _>>()?;

        // The call's own needs, before any state.
        let run = match call {
            HostCall::Mesh { x } => {
                let l6 = list
                    .list
                    .cast::<ID3D12GraphicsCommandList6>()
                    .map_err(|_| no("mesh: host list has no DispatchMesh"))?;
                Run::Mesh(l6, x)
            }
            HostCall::Indirect {
                max,
                arguments,
                len,
            } => {
                let signature = mesh_signature().ok_or(no("indirect: no host signature"))?;
                let copy = arguments_copy(arguments, len)
                    .ok_or(no("indirect: arguments outside title buffers"))?;
                let at = copy.offset(arguments);
                if at % 4 != 0 {
                    return Err(no("indirect: arguments not 4-byte aligned"));
                }
                Run::Indirect(Indirect {
                    signature,
                    copy,
                    arguments,
                    at,
                    len,
                    max,
                })
            }
        };

        PIPES.with_borrow_mut(|pipes| {
            let pipe = match Pipe::find(pipes, m.pipeline as usize, m.root_index) {
                Lookup::Is(i) => &pipes[i],
                Lookup::Making => return Err(no("pipeline making")),
                Lookup::Odd(why) => return Err(no(why)),
            };
            let shifts_gpu = if pipe.spec.stages.iter().any(|s| s.shifts_param.is_some()) {
                Some(host_views.shifts_gpu().ok_or(no("host heap has no shifts table"))?)
            } else {
                None
            };

            // The state, through larp's setters (each sends only what
            // differs from larp's view of the list).
            let (viewport, scissor) = m.viewport_and_scissor();
            self.set_topology(list, u32::from(m.topology));
            self.set_viewports(list, &[viewport]);
            self.set_scissors(list, &[scissor]);
            self.set_blend_factor(list, Some(&m.blend_factor));
            self.set_stencil_ref(list, m.stencil_ref);
            self.set_depth_bounds(list, m.depth_bounds[0], m.depth_bounds[1]);
            self.set_targets(list, m.colour_targets(), m.depth);

            // The table, as V21d's: dynamic slots of the host heap, views
            // made held, the constants raw in the list's scratch memory.
            let n = m.len;
            let first = host_views
                .dynamic(n)
                .ok_or(no("no dynamic descriptor slots are free"))?;
            let mut table = Table::new(heap_key, host_views.id(), first, n);
            let named = |k: u32| {
                views.iter().any(|v| u32::from(v.at) == k)
                    || (m.constants.len != 0 && u32::from(m.constants.at) == k)
            };
            for k in (0..n).filter(|&k| !named(k)) {
                host_views.make_null(first + k);
            }
            for (view, record) in views.iter().zip(&records) {
                if let Some(kept) = host_views.make_held(first + u32::from(view.at), record) {
                    table.keep(kept);
                }
            }
            if m.constants.len != 0 {
                let (buffer, offset, _gpu, data) = list
                    .scratch_view(CONSTANT_BYTES as u64)
                    .ok_or(no("no scratch memory for constants"))?;
                // SAFETY: `data` is `CONSTANT_BYTES` bytes of the list's upload
                // memory, held until its reset.
                unsafe {
                    std::ptr::copy_nonoverlapping(m.constants.bytes.as_ptr(), data, CONSTANT_BYTES)
                };
                if !host_views.raw_at(
                    first + u32::from(m.constants.at),
                    &buffer,
                    offset,
                    CONSTANT_BYTES as u64,
                ) {
                    return Err(no("constant view could not be made"));
                }
            }
            let table = Arc::new(table);

            let list_len = (m.len as usize).max(pipe.spec.reach);
            let mut list_words = vec![host_views.title_null(); list_len];
            for view in views {
                list_words[view.at as usize] = first + u32::from(view.at);
            }
            if m.constants.len != 0 {
                list_words[m.constants.at as usize] = first + u32::from(m.constants.at);
            }
            let (table_gpu, table_offset) = self
                .v21c_put_list(list, heap_key, host_views, &list_words)
                .ok_or(no("no scratch memory for table list"))?;
            let list_word = (table_offset * 8) as u32;

            // Nothing refuses from here on: upkeep and commands.
            for record in &records {
                Self::v21d_readable(list, record);
            }
            crate::cardzones::mark(list, pipe.pso.as_raw() as u64, || {
                std::borrow::Cow::Owned(pipe.name.clone())
            });
            self.v21d_prepare_bind(
                list,
                [m.heaps.views as usize, m.heaps.samplers as usize],
                [Some(host_views.heap.clone()), Some(host_samplers.heap.clone())],
                &pipe.pso,
                &pipe.root,
                &pipe.name,
            );
            let l = &list.list;
            for stage in &pipe.spec.stages {
                if let Some(param) = stage.tables_param {
                    // SAFETY: an open host list with heaps and the graphics root
                    // signature set by `v21d_prepare_bind`.
                    unsafe {
                        l.SetGraphicsRootDescriptorTable(
                            param,
                            D3D12_GPU_DESCRIPTOR_HANDLE { ptr: table_gpu },
                        )
                    };
                }
                if let (Some(param), Some(gpu)) = (stage.shifts_param, shifts_gpu) {
                    // SAFETY: as above; the heap's shifts buffer lives with it.
                    unsafe { l.SetGraphicsRootShaderResourceView(param, gpu) };
                }
                if let Some((param, dwords, place)) = stage.user {
                    let mut words = [0u32; MOST_DWORDS];
                    words[place] = list_word;
                    // SAFETY: as above; `words` covers `dwords`.
                    unsafe {
                        l.SetGraphicsRoot32BitConstants(param, dwords as u32, words.as_ptr().cast(), 0)
                    };
                }
            }
            self.v21d_hold_table(table);
            let _ = self.v21d_targets_used(list);
            match run {
                Run::Mesh(l6, x) => {
                    // SAFETY: an open list with everything set above.
                    unsafe { l6.DispatchMesh(x, 1, 1) };
                }
                Run::Indirect(i) => {
                    // The copy brought up to date when the list is submitted
                    // and kept until its reset, as the translated path's.
                    i.copy.refresh(
                        list,
                        i.arguments,
                        i.len,
                        crate::askwhy::Ask::sized(crate::askwhy::Who::Indirect, i.len),
                    );
                    list.keep(&i.copy.buffer);
                    // SAFETY: an open list with everything set; the copy is
                    // held by the list, the signature for the process.
                    unsafe { l.ExecuteIndirect(i.signature, i.max, &i.copy.buffer, i.at, None, 0) };
                }
            }
            LANDED.with(|c| c.set(true));
            Ok(())
        })
    }
}

/// The two recordable calls, for the counters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallKind {
    Mesh,
    Indirect,
}

#[derive(Default)]
struct Stats {
    recorded: [u64; 2],
    fallback: [u64; 2],
    lost: u64,
    refused: BTreeMap<&'static str, u64>,
    direct_ns: Vec<u64>,
    original_ns: Vec<u64>,
}

static STATS: Mutex<Stats> = Mutex::new(Stats {
    recorded: [0; 2],
    fallback: [0; 2],
    lost: 0,
    refused: BTreeMap::new(),
    direct_ns: Vec::new(),
    original_ns: Vec::new(),
});

/// Counts a recorded call of `call`'s kind, which took `elapsed_ns`.
pub fn note_recorded(call: &Call, elapsed_ns: u64) {
    let mut s = STATS.lock().unwrap_or_else(|e| e.into_inner());
    s.recorded[call.kind() as usize] += 1;
    if s.direct_ns.len() < MAX_SAMPLES {
        s.direct_ns.push(elapsed_ns);
    }
}

/// Times an original call (`time` mode).
pub fn note_original(elapsed_ns: u64) {
    let mut s = STATS.lock().unwrap_or_else(|e| e.into_inner());
    if s.original_ns.len() < MAX_SAMPLES {
        s.original_ns.push(elapsed_ns);
    }
}

/// Counts a call not recorded: [`Refusal::Lost`] as `lost`, any other as a
/// `fallback` of its kind under its reason.
pub fn note_refused(call: &Call, why: Refusal) {
    let mut s = STATS.lock().unwrap_or_else(|e| e.into_inner());
    if why == Refusal::Lost {
        s.lost += 1;
        return;
    }
    s.fallback[call.kind() as usize] += 1;
    *s.refused.entry(why.name()).or_default() += 1;
}

/// Adds `n` recorded calls whose list never reached the card to `lost`.
pub fn note_lost(n: u64) {
    if n != 0 {
        STATS.lock().unwrap_or_else(|e| e.into_inner()).lost += n;
    }
}

/// A host list's account of recorded calls, as V21d's: a call recorded onto
/// a list never handed to the card reports as `lost`. (Wiring: a field of
/// `HostList`, `submit` beside V21d's and `take_and_report` in its `clear`
/// and `Drop`, as `v21d_draws`; not wired by this module.)
pub struct Draws {
    recorded: AtomicU64,
    submitted: AtomicU64,
}

impl Draws {
    pub const fn new() -> Self {
        Draws {
            recorded: AtomicU64::new(0),
            submitted: AtomicU64::new(0),
        }
    }

    pub fn record(&self) {
        self.recorded.fetch_add(1, Ordering::Relaxed);
    }

    pub fn submit(&self) {
        self.submitted
            .store(self.recorded.load(Ordering::Relaxed), Ordering::Relaxed);
    }

    pub fn take_and_report(&self) {
        let lost = self
            .recorded
            .swap(0, Ordering::Relaxed)
            .saturating_sub(self.submitted.swap(0, Ordering::Relaxed));
        note_lost(lost);
    }
}

impl Default for Draws {
    fn default() -> Self {
        Self::new()
    }
}

fn summarize_us(samples: &mut [u64]) -> (usize, f64, f64, f64) {
    if samples.is_empty() {
        return (0, 0.0, 0.0, 0.0);
    }
    samples.sort_unstable();
    let n = samples.len();
    let sum: u128 = samples.iter().map(|&v| u128::from(v)).sum();
    let mean = sum as f64 / n as f64 / 1000.0;
    let median = if n % 2 == 1 {
        samples[n / 2] as f64 / 1000.0
    } else {
        (samples[n / 2 - 1] + samples[n / 2]) as f64 / 2.0 / 1000.0
    };
    let p95 = samples[(n - 1) * 95 / 100] as f64 / 1000.0;
    (n, mean, median, p95)
}

/// Takes the window's counters as one log line, if anything happened.
pub fn take_report_line() -> Option<String> {
    let mut s = {
        let mut guard = STATS.lock().unwrap_or_else(|e| e.into_inner());
        if guard.recorded == [0; 2]
            && guard.fallback == [0; 2]
            && guard.lost == 0
            && guard.original_ns.is_empty()
        {
            return None;
        }
        std::mem::take(&mut *guard)
    };
    let d = summarize_us(&mut s.direct_ns);
    let o = summarize_us(&mut s.original_ns);
    let mode = match mode() {
        Some(Mode::Direct) => "direct",
        Some(Mode::Time) => "time",
        None => "off",
    };
    Some(format!(
        "V31 mesh: mode={mode} recorded={} (mesh {}, indirect {}) fallback={} (mesh {}, indirect {}) lost={} \
         direct_us(n={}, mean={:.2}, median={:.2}, p95={:.2}) \
         original_us(n={}, mean={:.2}, median={:.2}, p95={:.2}) refused={:?}",
        s.recorded[0] + s.recorded[1],
        s.recorded[0],
        s.recorded[1],
        s.fallback[0] + s.fallback[1],
        s.fallback[0],
        s.fallback[1],
        s.lost,
        d.0,
        d.1,
        d.2,
        d.3,
        o.0,
        o.1,
        o.2,
        o.3,
        s.refused,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use larp_shader::RootType;
    use larp_shader::emit::SLOT_TABLES;
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_DISPATCH_MESH_ARGUMENTS, D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH_MESH,
    };

    /// The counters are one process-wide window: the tests that read them
    /// take turns.
    static COUNTERS: Mutex<()> = Mutex::new(());

    #[test]
    fn mode_parser_defaults_off_and_rejects_unknown() {
        assert_eq!(parse_mode(None), None);
        assert_eq!(parse_mode(Some(OsStr::new(""))), None);
        assert_eq!(parse_mode(Some(OsStr::new("0"))), None);
        assert_eq!(parse_mode(Some(OsStr::new(" Direct "))), Some(Mode::Direct));
        assert_eq!(parse_mode(Some(OsStr::new("time"))), Some(Mode::Time));
        assert_eq!(parse_mode(Some(OsStr::new("1"))), None);
    }

    #[test]
    fn the_signature_is_the_titles_mesh_argument_twelve_bytes_apart() {
        let argument = mesh_argument();
        assert_eq!(argument.Type, D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH_MESH);
        assert_eq!(argument.Type.0 as u32, MESH_KIND);
        let desc = mesh_signature_desc(&argument);
        assert_eq!(desc.ByteStride, MESH_STRIDE);
        assert_eq!(desc.NumArgumentDescs, 1);
        assert_eq!(desc.NodeMask, 0);
        assert!(std::ptr::eq(desc.pArgumentDescs, &argument));
    }

    #[test]
    fn a_mesh_record_is_three_counts_in_twelve_bytes() {
        assert_eq!(std::mem::size_of::<D3D12_DISPATCH_MESH_ARGUMENTS>(), MESH_STRIDE as usize);
        assert_eq!(std::mem::offset_of!(D3D12_DISPATCH_MESH_ARGUMENTS, ThreadGroupCountX), 0);
        assert_eq!(std::mem::offset_of!(D3D12_DISPATCH_MESH_ARGUMENTS, ThreadGroupCountY), 4);
        assert_eq!(std::mem::offset_of!(D3D12_DISPATCH_MESH_ARGUMENTS, ThreadGroupCountZ), 8);
        // The bytes read: `max` records, one at least (as the translated path).
        assert_eq!(arguments_len(MESH_STRIDE, 0), 12);
        assert_eq!(arguments_len(MESH_STRIDE, 1), 12);
        assert_eq!(arguments_len(MESH_STRIDE, 815), 9_780);
        assert_eq!(arguments_len(MESH_STRIDE, u32::MAX), 12 * u64::from(u32::MAX));
    }

    #[test]
    fn a_title_signature_of_one_argument_gives_its_kind_and_stride() {
        assert_eq!(one_argument((12, &[[10, 0, 0, 0]])), Some((10, 12)));
        assert_eq!(one_argument((16, &[[0, 0, 0, 0]])), Some((0, 16)));
        assert_eq!(one_argument((12, &[])), None);
        assert_eq!(one_argument((24, &[[5, 0, 0, 0], [10, 0, 0, 0]])), None);
    }

    fn indirect(max: u32) -> Call {
        Call::Indirect {
            kind: MESH_KIND,
            stride: MESH_STRIDE,
            max,
            arguments: 0x1_0000,
            count: None,
        }
    }

    #[test]
    fn recordable_calls_run_as_the_translated_path_runs_them() {
        assert_eq!(Call::Mesh { x: 7, y: 1, z: 1 }.host(), Ok(HostCall::Mesh { x: 7 }));
        assert_eq!(Call::Mesh { x: 0, y: 1, z: 1 }.host(), Ok(HostCall::Mesh { x: 0 }));
        assert_eq!(
            Call::Mesh { x: MOST_GROUPS, y: 1, z: 1 }.host(),
            Ok(HostCall::Mesh { x: MOST_GROUPS })
        );
        // The max-command count passes as is.
        assert_eq!(
            indirect(815).host(),
            Ok(HostCall::Indirect {
                max: 815,
                arguments: 0x1_0000,
                len: 9_780
            })
        );
        assert_eq!(
            indirect(0).host(),
            Ok(HostCall::Indirect {
                max: 0,
                arguments: 0x1_0000,
                len: 12
            })
        );
    }

    #[test]
    fn calls_the_recorder_cannot_reproduce_fall_back_with_their_reason() {
        let with = |f: &dyn Fn(&mut Call)| {
            let mut c = indirect(4);
            f(&mut c);
            c.host()
        };
        let cases: Vec<(Result<HostCall, &str>, &str)> = vec![
            (Call::Mesh { x: 1, y: 2, z: 1 }.host(), "mesh: y or z groups"),
            (Call::Mesh { x: 1, y: 1, z: 0 }.host(), "mesh: y or z groups"),
            (Call::Mesh { x: MOST_GROUPS + 1, y: 1, z: 1 }.host(), "mesh: over 65,535 groups"),
            (
                with(&|c| {
                    if let Call::Indirect { kind, .. } = c {
                        *kind = 0;
                    }
                }),
                "indirect: not a mesh signature",
            ),
            (
                with(&|c| {
                    if let Call::Indirect { stride, .. } = c {
                        *stride = 16;
                    }
                }),
                "indirect: mesh records not 12 bytes apart",
            ),
            (
                with(&|c| {
                    if let Call::Indirect { count, .. } = c {
                        *count = Some(0x2_0000);
                    }
                }),
                "indirect: count buffer",
            ),
            (
                with(&|c| {
                    if let Call::Indirect { arguments, .. } = c {
                        *arguments = 0;
                    }
                }),
                "indirect: no arguments",
            ),
        ];
        for (got, why) in cases {
            assert_eq!(got, Err(why), "{why}");
        }
    }

    fn pass() -> MeshPass {
        let mut views = [DirectView::default(); VIEWS_MOST];
        views[0].at = 0;
        views[1].at = 2;
        MeshPass {
            list: 1,
            pipeline: 2,
            heaps: Heaps::default(),
            targets: [0; TARGETS_MOST],
            target_count: 0,
            depth: 0x40,
            topology: 4,
            viewport: [0.0, 0.0, 2048.0, 2048.0, 0.0, 1.0],
            scissor: [0, 0, 2048, 2048],
            blend_factor: [0.0; 4],
            stencil_ref: 0,
            depth_bounds: [0.0, 1.0],
            root_index: 3,
            len: 4,
            count: 2,
            views,
            constants: Constants {
                at: 3,
                len: 64,
                ..Constants::default()
            },
            call: Call::Mesh { x: 1, y: 1, z: 1 },
        }
    }

    #[test]
    fn the_table_and_targets_layout_is_checked() {
        assert_eq!(pass().layout(), Ok(()));
        assert_eq!(pass().colour_targets(), &[] as &[u64]);
        let cases: Vec<(Box<dyn Fn(&mut MeshPass)>, &str)> = vec![
            (Box::new(|p| p.len = 0), "layout"),
            (Box::new(|p| p.views[1].at = 4), "layout"),
            (Box::new(|p| p.constants.at = 4), "layout"),
            (Box::new(|p| p.count = VIEWS_MOST as u32 + 1), "layout"),
            (Box::new(|p| p.constants.len = CONSTANT_BYTES as u32 + 1), "layout"),
            (Box::new(|p| p.target_count = TARGETS_MOST as u32 + 1), "targets"),
        ];
        for (change, why) in cases {
            let mut p = pass();
            change(&mut p);
            assert_eq!(p.layout(), Err(why), "{why}");
        }
        // No constants: their place is not checked.
        let mut p = pass();
        p.constants.len = 0;
        p.constants.at = 99;
        assert_eq!(p.layout(), Ok(()));
        let mut p = pass();
        p.target_count = 2;
        p.targets[..2].copy_from_slice(&[0x10, 0x20]);
        assert_eq!(p.colour_targets(), &[0x10, 0x20]);
    }

    #[test]
    fn a_depth_only_pass_is_of_a_recordable_layout() {
        // A shadow cascade: no colour target, a depth target, no pixel stage.
        let p = pass();
        assert_eq!(p.colour_targets(), &[] as &[u64]);
        assert_eq!(p.depth, 0x40);
        assert_eq!(p.layout(), Ok(()));
        let mut alone = mesh();
        alone.stages.pop();
        assert!(MeshSpec::check(&alone, 3).is_ok());
        // Colour and depth together are as recordable.
        let mut both = pass();
        both.target_count = 1;
        both.targets[0] = 0x10;
        assert_eq!(both.layout(), Ok(()));
        assert_eq!(both.colour_targets(), &[0x10]);
    }

    fn stage(words: Vec<(RootType, u8, u32)>, tables: usize) -> StageParts {
        StageParts {
            user_data: (!words.is_empty()).then_some((4, 2)),
            words,
            root_srvs: vec![(SLOT_TABLES, 1)],
            lists: true,
            tables: (0..tables)
                .map(|_| crate::v21d_direct::TableParts {
                    slot: 3,
                    indexed_empty: true,
                    half_dwords_empty: true,
                    named_len: 5,
                    views_and_constants: true,
                })
                .collect(),
            ..reads_nothing()
        }
    }

    /// A shadow pass's shape: a mesh stage reading table 3, a pixel stage
    /// reading nothing.
    fn mesh() -> GfxParts {
        GfxParts {
            compute: false,
            mesh: true,
            rects: false,
            quad_stage: false,
            slots: 0,
            is_builder_or_skipped: false,
            stages: vec![stage(vec![(RootType::Table, 3, 1)], 1), reads_nothing()],
        }
    }

    #[test]
    fn a_mesh_pipeline_of_v21ds_shape_is_taken() {
        let spec = MeshSpec::check(&mesh(), 3).expect("taken");
        assert_eq!(spec.reach, 5);
        assert_eq!(spec.stages[0].user, Some((4, 2, 1)));
        assert_eq!(spec.stages[0].tables_param, Some(1));
        assert_eq!(spec.stages[1], StageSpec::default());
        // No pixel stage.
        let mut alone = mesh();
        alone.stages.pop();
        assert_eq!(MeshSpec::check(&alone, 3), Ok(spec));
        // The pixel stage reads it too.
        let mut both = mesh();
        both.stages[1] = both.stages[0].clone();
        assert!(MeshSpec::check(&both, 3).is_ok());
    }

    #[test]
    fn other_pipelines_fall_back_with_their_reason() {
        let cases: Vec<(Box<dyn Fn(&mut GfxParts)>, &str)> = vec![
            (Box::new(|p| p.is_builder_or_skipped = true), "builder or skipped pipeline"),
            (Box::new(|p| p.mesh = false), "not a mesh pipeline"),
            (Box::new(|p| p.compute = true), "not a mesh pipeline"),
            (Box::new(|p| p.stages.clear()), "not a mesh and pixel pipeline"),
            (Box::new(|p| p.stages.push(reads_nothing())), "not a mesh and pixel pipeline"),
            (Box::new(|p| p.quad_stage = true), "rectangle or quad pipeline"),
            (Box::new(|p| p.stages[0].replaced = true), "replaced shader"),
            (Box::new(|p| p.stages[1].extra = true), "larp's own shader"),
            (Box::new(|p| p.stages[0].root_uavs = 1), "shader has root CBVs or root UAVs"),
            (
                Box::new(|p| p.stages[0].memory = true),
                "shader uses memory or ray-tracing structures",
            ),
            (Box::new(|p| p.stages[0].has_half_views = true), "shader uses half-view twins"),
            (
                Box::new(|p| p.stages[0].words.push((RootType::Table, 3, 0))),
                "shader does not read exactly one user-data word",
            ),
            (
                Box::new(|p| p.stages[0].root_srvs.push((200, 7))),
                "shader has unsupported root SRVs",
            ),
            (
                Box::new(|p| p.stages[0].lists = false),
                "shader does not read its table through SLOT_TABLES",
            ),
            (
                Box::new(|p| {
                    p.stages[0] = reads_nothing();
                }),
                "no stage reads the table",
            ),
        ];
        for (change, why) in cases {
            let mut p = mesh();
            change(&mut p);
            assert_eq!(MeshSpec::check(&p, 3), Err(why), "{why}");
        }
        assert_eq!(
            MeshSpec::check(&mesh(), 2),
            Err("shader table plan is of another shape")
        );
    }

    #[test]
    fn a_cached_pipeline_is_kept_only_for_the_same_host_object() {
        assert!(still_current(0x1000, Some(0x1000)));
        assert!(!still_current(0x1000, Some(0x2000)));
        assert!(!still_current(0x1000, None));
    }

    #[test]
    fn an_ok_without_a_landed_call_is_lost() {
        LANDED.with(|l| l.set(true));
        clear_marks();
        assert!(!landed());
        assert_eq!(checked_with(Ok(()), false), Err(Refusal::Lost));
        assert_eq!(checked_with(Ok(()), true), Ok(()));
        assert_eq!(checked_with(Err(no("x")), true), Err(no("x")));
    }

    #[test]
    fn the_counters_split_recorded_fallback_and_lost_by_kind() {
        let _turn = COUNTERS.lock().unwrap_or_else(|e| e.into_inner());
        let _ = take_report_line();
        let mesh = Call::Mesh { x: 1, y: 1, z: 1 };
        let ind = indirect(1);
        note_recorded(&mesh, 1_000);
        note_recorded(&ind, 3_000);
        note_recorded(&ind, 2_000);
        note_refused(&mesh, no("mesh: y or z groups"));
        note_refused(&ind, no("indirect: count buffer"));
        note_refused(&ind, no("indirect: count buffer"));
        note_refused(&ind, Refusal::Lost);
        note_original(5_000);
        let line = take_report_line().expect("a line");
        assert!(
            line.contains("recorded=3 (mesh 1, indirect 2) fallback=3 (mesh 1, indirect 2) lost=1"),
            "{line}"
        );
        assert!(line.contains("\"indirect: count buffer\": 2"), "{line}");
        assert!(line.contains("\"mesh: y or z groups\": 1"), "{line}");
        assert!(line.contains("direct_us(n=3, mean=2.00, median=2.00"), "{line}");
        assert!(line.contains("original_us(n=1"), "{line}");
        assert_eq!(take_report_line(), None);
    }

    #[test]
    fn recorded_calls_never_submitted_are_lost() {
        let _turn = COUNTERS.lock().unwrap_or_else(|e| e.into_inner());
        let _ = take_report_line();
        let draws = Draws::new();
        draws.record();
        draws.record();
        draws.submit();
        draws.record();
        draws.take_and_report();
        // Taken: nothing more to report.
        draws.take_and_report();
        let line = take_report_line().expect("a line");
        assert!(line.contains("recorded=0 (mesh 0, indirect 0) fallback=0 (mesh 0, indirect 0) lost=1"), "{line}");
        assert_eq!(take_report_line(), None);
    }
}
