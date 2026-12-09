//! V21d direct graphics-pass recorder (moesuito-dev/porto#621): records V6's
//! full-screen pass straight onto larp's `HostList` and `draw::State` behind
//! `LARP_V21D_PASS=direct` (off by default), in place of the title's flush and
//! larp's general draw path.
//!
//! Ported from `victory-native`'s V6 `direct` (`victory-gpu/src/draw/v6_direct.rs`)
//! onto V21c's scheme (`crate::v21c_direct`): one table read by the shaders
//! through `SLOT_TABLES`, made of dynamic slots of the title's host heap.
//!
//! - **Pipeline.** [`GfxSpec::check`] (pure) takes only a vertex and a pixel
//!   stage that read one table of shader resource views and at most one
//!   constant buffer, through `SLOT_TABLES`, with no vertex buffers, no root
//!   views, no memory, no ray tracing and no replaced shader, and none of
//!   larp's own extras (quad mask, the hudless capture, the HUD and frontend
//!   shaders).
//! - **The constant buffer** is the payload's bytes (V6 copies them by value):
//!   written into the list's scratch memory and viewed raw at a slot of the
//!   table, the form larp's own table entries give a constant view
//!   (`Constants::At` in `draw.rs`).
//! - **State.** Topology, viewport, scissor, blend factor, stencil reference,
//!   depth bounds and the target go through larp's own `draw::State` setters
//!   (each only where larp's view differs, V6's `v6_set`), so larp's view of
//!   the list stays true and its next draw is as if ours had been the
//!   title's. Root signature, pipeline and root arguments are ours; larp's next
//!   bind sets its own again (`v21d_prepare_bind`). This is V6's `v6_put_back`
//!   by construction.
//! - **Compare** (V21b, `LARP_V21B_COMPARE=1`): the hook runs larp's path
//!   first, then this recorder; the target is cleared to a poison colour first,
//!   so a recorded draw that writes nothing cannot pass. A pipeline that blends,
//!   writes part of the target's channels, or reads its own target is refused
//!   under compare (its second run would differ for a reason not ours).
//!
//! **Invariance before fallback:** every refusal before the table is made
//! leaves only state larp's own setters set (the original then sets the same).

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use larp_shader::emit::{SLOT_SHIFTS, SLOT_TABLES};
use larp_shader::{ResourceType, RootType};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_GPU_DESCRIPTOR_HANDLE, D3D12_VIEWPORT, ID3D12PipelineState, ID3D12Resource,
    ID3D12RootSignature,
};
use windows::core::Interface;

use crate::host::HostList;
use crate::object::This;
use crate::pipeline::host::{HostPipeline, Stage};
use crate::v21c_direct::{
    MOST_VIEWS, ShapeKey, Shapes, V37Count, V37Counts, ViewMiss, memo_stands, shape_cache_on, v37_look,
};
use crate::v21c_reader::DirectView;
use crate::v21d_reader::{CONSTANT_BYTES, Direct, Refusal};

/// Switch enabling the recorder (`direct`) or the baseline timing (`time`).
pub const SWITCH: &str = "LARP_V21D_PASS";
/// Optional comma-separated control flags (`wrong-output`).
pub const CONTROL_SWITCH: &str = "LARP_V21D_CONTROL";
/// Most user-data dwords a stage's root constants may have.
pub const MOST_DWORDS: usize = 16;
/// Cap per-window latency sample buffers.
const MAX_SAMPLES: usize = 100_000;
/// Shaders larp's draw treats on its own (`hud_viewport`,
/// `native_frontend_viewport` in `draw.rs`): a pipeline with one is refused.
const EXTRA_SHADERS: [&str; 5] = [
    "2372f66e8b65736f",
    "67e814f3c3be6dac",
    "46447d58f4954cd1",
    "0602c2384acbb3b2",
    "a78d088fa55aa495",
];
/// The colour the target is cleared to before a compared recorded draw: a
/// NaN in every channel of a float target, odd bytes in a unorm one.
const POISON: [f32; 4] = [f32::from_bits(0x7fc0_a5a5); 4];

const fn no(why: &'static str) -> Refusal {
    Refusal::Why(why)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Record admitted draws onto the host list and skip the original.
    Direct,
    /// Run the original unchanged while timing it at the call site.
    Time,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Controls {
    /// Give every view of the table a null view, so the draw's output is
    /// wrong (deliberate-error control).
    pub wrong_output: bool,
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
        tracing::warn!("V21d direct: ignoring unknown {SWITCH}={raw:?} (expected direct or time)");
        None
    }
}

pub fn parse_controls(value: Option<&OsStr>) -> Controls {
    let Some(raw) = value.and_then(|v| v.to_str()) else {
        return Controls::default();
    };
    let mut controls = Controls::default();
    for part in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        if part.eq_ignore_ascii_case("wrong-output") {
            controls.wrong_output = true;
        } else {
            tracing::warn!("V21d direct: ignoring unknown {CONTROL_SWITCH} flag {part:?}");
        }
    }
    controls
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

pub fn controls() -> Controls {
    static CONTROLS: OnceLock<Controls> = OnceLock::new();
    *CONTROLS.get_or_init(|| parse_controls(std::env::var_os(CONTROL_SWITCH).as_deref()))
}

/// A table plan of a stage, as plain values.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableParts {
    pub slot: u8,
    pub indexed_empty: bool,
    pub half_dwords_empty: bool,
    pub named_len: usize,
    /// Every entry it names is a shader resource or a constant view.
    pub views_and_constants: bool,
}

/// A stage of a host pipeline, as plain values.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StageParts {
    pub quad: bool,
    pub replaced: bool,
    pub extra: bool,
    pub words: Vec<(RootType, u8, u32)>,
    pub user_data: Option<(u32, u32)>,
    pub root_srvs: Vec<(u8, u32)>,
    pub root_cbvs: usize,
    pub root_uavs: usize,
    pub lists: bool,
    pub memory: bool,
    pub structures: bool,
    pub walks_listed: bool,
    pub heap_structures: bool,
    pub has_half_views: bool,
    pub tables: Vec<TableParts>,
}

/// A host pipeline, as plain values, for the device-free check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GfxParts {
    pub compute: bool,
    pub mesh: bool,
    pub rects: bool,
    pub quad_stage: bool,
    pub slots: u32,
    pub stages: Vec<StageParts>,
    pub is_builder_or_skipped: bool,
}

/// How one stage takes the table.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StageSpec {
    /// Its root constants: parameter, dwords, and the table word's place.
    pub user: Option<(u32, usize, usize)>,
    /// Its `SLOT_TABLES` and `SLOT_SHIFTS` root parameters.
    pub tables_param: Option<u32>,
    pub shifts_param: Option<u32>,
}

/// A recordable graphics pipeline's layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GfxSpec {
    pub stages: [StageSpec; 2],
    /// Entries the shaders name: the list is at least this long.
    pub reach: usize,
}

impl GfxSpec {
    pub fn check(parts: &GfxParts, table: u32) -> Result<Self, &'static str> {
        if parts.is_builder_or_skipped {
            return Err("builder or skipped pipeline");
        }
        if parts.compute || parts.mesh {
            return Err("not a vertex and pixel pipeline");
        }
        if parts.rects || parts.quad_stage {
            return Err("rectangle or quad pipeline");
        }
        if parts.slots != 0 {
            return Err("pipeline reads vertex buffers");
        }
        if parts.stages.len() != 2 {
            return Err("not a vertex and pixel pipeline");
        }
        let mut stages = [StageSpec::default(); 2];
        let mut reach = 0usize;
        let mut reads = false;
        for (spec, s) in stages.iter_mut().zip(&parts.stages) {
            if s.quad {
                return Err("rectangle or quad pipeline");
            }
            if s.replaced {
                return Err("replaced shader");
            }
            if s.extra {
                return Err("larp's own shader");
            }
            if s.root_cbvs != 0 || s.root_uavs != 0 {
                return Err("shader has root CBVs or root UAVs");
            }
            if s.memory || s.structures || s.walks_listed || s.heap_structures {
                return Err("shader uses memory or ray-tracing structures");
            }
            if s.has_half_views {
                return Err("shader uses half-view twins");
            }
            for tp in &s.tables {
                if u32::from(tp.slot) != table
                    || !tp.indexed_empty
                    || !tp.half_dwords_empty
                    || !tp.views_and_constants
                {
                    return Err("shader table plan is of another shape");
                }
                reach = reach.max(tp.named_len);
            }
            match s.words.as_slice() {
                [] => {}
                [(root, slot, index)] => {
                    if *root != RootType::Table || u32::from(*slot) != table {
                        return Err("user-data word does not name the table");
                    }
                    let Some((param, dwords)) = s.user_data else {
                        return Err("shader has no user-data constant parameter");
                    };
                    let dwords = dwords as usize;
                    if dwords == 0 || dwords > MOST_DWORDS || *index as usize >= dwords {
                        return Err("user-data constants do not fit");
                    }
                    spec.user = Some((param, dwords, *index as usize));
                }
                _ => return Err("shader does not read exactly one user-data word"),
            }
            if spec.user.is_none() && s.user_data.is_some() {
                return Err("shader reads user data that is not the table");
            }
            for &(srv_slot, param) in &s.root_srvs {
                let into = if srv_slot == SLOT_TABLES {
                    &mut spec.tables_param
                } else if srv_slot == SLOT_SHIFTS {
                    &mut spec.shifts_param
                } else {
                    return Err("shader has unsupported root SRVs");
                };
                if into.replace(param).is_some() {
                    return Err("duplicate list root SRV");
                }
            }
            let uses = spec.user.is_some() || !s.tables.is_empty();
            if uses && (spec.tables_param.is_none() || !s.lists || spec.user.is_none()) {
                return Err("shader does not read its table through SLOT_TABLES");
            }
            reads |= uses;
        }
        if !reads {
            return Err("no stage reads the table");
        }
        Ok(Self { stages, reach })
    }
}

fn translated_of(s: &Stage) -> Option<&crate::pipeline::Translated> {
    if s.quad {
        s.shader.quad_translated()
    } else {
        s.shader.translated()
    }
}

pub(crate) fn parts_of(host: &HostPipeline, title: usize) -> GfxParts {
    let builder_or_skipped =
        crate::pipeline::is_builder(title as This) || crate::pipeline::is_skipped(title as This);
    GfxParts {
        compute: host.compute,
        mesh: host.mesh,
        rects: host.rects,
        quad_stage: host.quad_stage,
        slots: host.slots,
        is_builder_or_skipped: builder_or_skipped,
        stages: host
            .stages
            .iter()
            .map(|stage| {
                let t = translated_of(stage);
                StageParts {
                    quad: stage.quad,
                    replaced: t.is_some_and(|t| t.replaced),
                    extra: EXTRA_SHADERS.contains(&stage.shader.hash.as_str()),
                    words: t.map_or_else(Vec::new, |t| {
                        t.host
                            .user_data
                            .iter()
                            .map(|u| (u.root, u.slot, u.index))
                            .collect()
                    }),
                    user_data: stage.user_data,
                    root_srvs: stage.root_srvs.clone(),
                    root_cbvs: stage.root_cbvs.len(),
                    root_uavs: stage.root_uavs.len(),
                    lists: stage.plan.lists,
                    memory: stage.plan.memory,
                    structures: stage.plan.structures,
                    walks_listed: stage.walks_listed,
                    heap_structures: stage.heap_structures,
                    has_half_views: t.is_some_and(|t| !t.host.half_views.is_empty()),
                    tables: stage
                        .plan
                        .tables
                        .iter()
                        .map(|tp| TableParts {
                            slot: tp.slot,
                            indexed_empty: tp.indexed.is_empty(),
                            half_dwords_empty: tp.half_dwords.is_empty(),
                            named_len: tp.named.len(),
                            views_and_constants: tp
                                .used
                                .iter()
                                .all(|u| matches!(u.kind, ResourceType::Srv | ResourceType::Cbv)),
                        })
                        .collect(),
                }
            })
            .collect(),
    }
}

/// Whether any stage of `host` runs a replacement's code (for the probe).
pub(crate) fn replaced(host: &HostPipeline) -> bool {
    host.stages
        .iter()
        .any(|s| translated_of(s).is_some_and(|t| t.replaced))
}

/// What the compare needs to know of the pipeline's output: whether its
/// first target blends, and its write mask (from the host pipeline's state
/// text, `HostPipeline::state`). `None` if the text does not say.
pub fn blend_of(state: &str) -> Option<(bool, u32)> {
    let after = state.split("; blend ").nth(1)?;
    let blends = match after.split(' ').next()? {
        "true" => true,
        "false" => false,
        _ => return None,
    };
    let mask = after.rsplit("mask ").next()?.trim();
    let mask = u32::from_str_radix(mask.trim_start_matches("0x"), 16).ok()?;
    Some((blends, mask))
}

struct Pipe {
    title: usize,
    table: u32,
    spec: GfxSpec,
    pso: ID3D12PipelineState,
    root: ID3D12RootSignature,
    name: String,
    /// Under compare: why its second run would differ, if it would.
    compare_refusal: Option<&'static str>,
}

thread_local! {
    static PIPES: RefCell<Vec<Pipe>> = const { RefCell::new(Vec::new()) };
}

enum Lookup {
    Is(usize),
    Making,
    Odd(&'static str),
}

impl Pipe {
    fn find(pipes: &mut Vec<Pipe>, title: usize, table: u32) -> Lookup {
        let host = crate::pipeline::host_pipeline(title as This);
        if let Some(i) = pipes
            .iter()
            .position(|p| p.title == title && p.table == table)
        {
            // By host object, as larp's own bind: a title pipeline released and
            // another made at its address is another host pipeline (larp#87).
            match still_current(pipes[i].pso.as_raw() as usize, host.map(|h| h.pso.as_raw() as usize)) {
                Hit::Current => return Lookup::Is(i),
                Hit::Stale => {
                    pipes.swap_remove(i);
                }
            }
        }
        let Some(host) = host else {
            return Lookup::Making;
        };
        match Self::make(host, title, table) {
            Ok(pipe) => {
                pipes.push(pipe);
                Lookup::Is(pipes.len() - 1)
            }
            Err(why) => Lookup::Odd(why),
        }
    }

    /// The entry for the host's pipeline at the title address `title`, for `table`.
    fn make(host: &HostPipeline, title: usize, table: u32) -> Result<Pipe, &'static str> {
        let spec = GfxSpec::check(&parts_of(host, title), table)?;
        let compare_refusal = match blend_of(&host.state) {
            None => Some("compare: blend state unknown"),
            Some((true, _)) => Some("compare: pipeline blends"),
            Some((false, mask)) if mask != 0xf => Some("compare: partial write mask"),
            Some(_) => None,
        };
        Ok(Pipe {
            title,
            table,
            spec,
            pso: host.pso.clone(),
            root: host.root.clone(),
            name: host.name.clone(),
            compare_refusal,
        })
    }

    /// V37 (`LARP_V37_SHAPE_CACHE`, on only): the entry for `host`, decided
    /// by larp#95's `pick` as V21c's site does. A stale entry is rebuilt in
    /// place, never removed, so the places the shapes keep never move; the
    /// shapes that named it are let go.
    fn find_by_host(pipes: &mut Vec<Pipe>, title: usize, table: u32, host: &HostPipeline) -> Lookup {
        let picked = crate::v21c_direct::pick(
            pipes.iter().map(|p| (p.title, p.table, p.pso.as_raw() as usize)),
            title,
            table,
            Some(host.pso.as_raw() as usize),
        );
        match picked {
            crate::v21c_direct::Pick::Is(i) => Lookup::Is(i),
            crate::v21c_direct::Pick::Stale(i) => match Self::make(host, title, table) {
                Ok(pipe) => {
                    pipes[i] = pipe;
                    V37D.note(V37Count::PipeRemade);
                    V37D_SHAPES.with_borrow_mut(|s| s.drop_pipe(i));
                    Lookup::Is(i)
                }
                Err(why) => Lookup::Odd(why),
            },
            crate::v21c_direct::Pick::New => match Self::make(host, title, table) {
                Ok(pipe) => {
                    pipes.push(pipe);
                    Lookup::Is(pipes.len() - 1)
                }
                Err(why) => Lookup::Odd(why),
            },
            // `host` is given, so `pick` never answers `Making` here.
            crate::v21c_direct::Pick::Making => Lookup::Making,
        }
    }
}

/// Whether a cached entry still names the title pipeline's host object.
#[derive(Debug, PartialEq, Eq)]
enum Hit {
    Current,
    Stale,
}

/// A cached entry made for host pipeline `cached` against the title
/// pipeline's host pipeline `now` (`None` while one is being made).
fn still_current(cached: usize, now: Option<usize>) -> Hit {
    if now == Some(cached) { Hit::Current } else { Hit::Stale }
}

// --- V37: the shape cache at V21d's site (`LARP_V37_SHAPE_CACHE`, off), moesuito-dev/porto#726 ---
//
// The shape, its look-up and the rules for a kept record are V21c's site's
// (`v21c_direct`); V21d keeps its own shapes, records and counts. V21d looks
// up no host copy, so only the record is kept; its held and readable views
// stay table work (V39). The target's record is a plain read of its slot, so
// it is not kept.

/// V21d's V37 counts, on the `V21d direct:` line.
static V37D: V37Counts = V37Counts::new();

/// A view's record as resolved, with how long it stands and the count of
/// table entries moved (`descriptor::v37_moved`) when it was resolved.
struct RecordMemo {
    record: crate::descriptor::View,
    stands: crate::descriptor::V37Stands,
    moved: u64,
}

type RecordMemos = std::collections::HashMap<
    u64,
    RecordMemo,
    std::hash::BuildHasherDefault<crate::descriptor::stage::KeyHasher>,
>;

thread_local! {
    /// The shapes seen on this thread, each with its pipeline's place in
    /// V21d's `PIPES`.
    static V37D_SHAPES: RefCell<Shapes> = const { RefCell::new(Shapes::new()) };
    /// Each view's record as resolved on this thread, by its record words.
    static V37D_RECORDS: RefCell<RecordMemos> = RefCell::new(RecordMemos::default());
}

/// Whether a call goes through the shape cache: the `wrong-output` control
/// bypasses it (V21d has no `new-tables` control).
fn v37d_takes(controls: Controls) -> bool {
    !controls.wrong_output
}

/// A call's shape, as V21c's: the title pipeline and its host pipeline (by
/// object), the table's root index, the two heaps, the table's length, and
/// the shader heaps' list as published.
fn v37d_shape(d: &Direct, host: &HostPipeline) -> (ShapeKey, Option<usize>) {
    let key = ShapeKey {
        title: d.pipeline as usize,
        pso: host.pso.as_raw() as usize,
        table: d.root_index,
        views_heap: d.heaps.views as usize,
        samplers_heap: d.heaps.samplers as usize,
        len: d.len,
        epoch: crate::descriptor::shader_heaps_epoch(),
    };
    let hit = V37D_SHAPES.with_borrow_mut(|s| v37_look(s, &V37D, &key));
    (key, hit)
}

/// The record kept for `word`, if it still stands with `now_moved` table
/// entries moved so far; one that no longer stands is let go. V21d keeps no
/// host copy, so only the record's own rule applies.
fn v37d_kept(memos: &mut RecordMemos, word: u64, now_moved: u64) -> Result<crate::descriptor::View, ViewMiss> {
    let Some(memo) = memos.get(&word) else {
        return Err(ViewMiss::New);
    };
    match memo_stands(memo.stands, memo.moved, now_moved, 0, 0, || false) {
        Ok(()) => Ok(memo.record.clone()),
        Err(why) => {
            memos.remove(&word);
            Err(why)
        }
    }
}

/// [`record_of`] through the kept records: a view seen before is not looked
/// up again while its record stands.
fn v37d_record_of(view: &DirectView) -> Result<crate::descriptor::View, Refusal> {
    let [tag, i, generation] = view.words;
    let stands = crate::descriptor::v37_stands(generation);
    if tag != crate::descriptor::VIEW_TAG || stands == crate::descriptor::V37Stands::NotKept {
        V37D.note(V37Count::ViewNotKept);
        return record_of(view);
    }
    let word = u64::from(generation) << 32 | u64::from(i);
    // Read before any look-up: an entry moved during one shows at the next call.
    let now_moved = crate::descriptor::v37_moved();
    match V37D_RECORDS.with_borrow_mut(|memos| v37d_kept(memos, word, now_moved)) {
        Ok(record) => {
            V37D.note(V37Count::ViewHit);
            return Ok(record);
        }
        Err(ViewMiss::Moved) => V37D.note(V37Count::ViewMoved),
        Err(ViewMiss::New | ViewMiss::Copy) => V37D.note(V37Count::ViewNew),
    }
    let record = record_of(view)?;
    V37D_RECORDS.with_borrow_mut(|memos| {
        if memos.len() >= MOST_VIEWS {
            memos.clear();
        }
        memos.insert(
            word,
            RecordMemo {
                record: record.clone(),
                stands,
                moved: now_moved,
            },
        );
    });
    Ok(record)
}

/// Dynamic host descriptor slots of one recorded draw's table, kept with what
/// they show until the host list's submission is done.
pub(crate) struct Table {
    heap: usize,
    host_id: u64,
    first: u32,
    n: u32,
    _kept: Vec<ID3D12Resource>,
}

// SAFETY: `ID3D12Resource` COM pointers are safe to hold and release from any
// thread; `heap` + `host_id` are checked against the live heaps inside
// `release_dynamic_for`.
unsafe impl Send for Table {}
// SAFETY: fields are immutable after construction.
unsafe impl Sync for Table {}

impl Drop for Table {
    fn drop(&mut self) {
        crate::descriptor::release_dynamic_for(self.heap, self.host_id, self.first, self.n);
    }
}

/// Tables kept alive by a `draw::State` until its host list's submission completes.
#[derive(Default)]
pub(crate) struct Held(Vec<Arc<Table>>);

impl Held {
    pub(crate) fn push(&mut self, table: Arc<Table>) {
        self.0.push(table);
    }

    pub(crate) fn done(&mut self) {
        self.0.clear();
    }
}

/// A recorded draw's table made by V31's mesh recorder (`crate::v31_mesh`),
/// as this recorder makes its own.
impl Table {
    pub(crate) fn new(heap: usize, host_id: u64, first: u32, n: u32) -> Self {
        Table {
            heap,
            host_id,
            first,
            n,
            _kept: Vec::new(),
        }
    }

    pub(crate) fn keep(&mut self, kept: ID3D12Resource) {
        self._kept.push(kept);
    }
}

pub(crate) fn record_of(view: &DirectView) -> Result<crate::descriptor::View, Refusal> {
    let [tag, i, generation] = view.words;
    if tag != crate::descriptor::VIEW_TAG {
        return Err(no("a record is not a view"));
    }
    crate::descriptor::view_at(i, generation).ok_or(no("a view is gone"))
}

/// The address and size of the constant view these record words name.
pub fn constant_of(words: &[u32; 3]) -> Option<(u64, u32)> {
    let [tag, i, generation] = *words;
    if tag != crate::descriptor::VIEW_TAG {
        return None;
    }
    match crate::descriptor::view_at(i, generation)? {
        crate::descriptor::View::Constant(address, size) if address != 0 && size != 0 => {
            Some((address, size))
        }
        _ => None,
    }
}

thread_local! {
    /// Whether the current call's draw was recorded on a host list.
    static LANDED: Cell<bool> = const { Cell::new(false) };
    /// Whether the current call cleared its target to [`POISON`] (compare only).
    static POISONED: Cell<bool> = const { Cell::new(false) };
}

/// Clears [`landed`] and [`poisoned`] at the start of a call, so a call that
/// fails before [`draw`] never reads the previous call's marks.
pub fn clear_marks() {
    LANDED.with(|l| l.set(false));
    POISONED.with(|p| p.set(false));
}

/// Sets this thread's marks as a previous call would leave them. Tests only: // porto: larp#98 test-only seed of the marks (review at eba58ac)
/// larp-hle's tests seed a stale mark to check that a call clears it. // porto: larp#98 test-only seed of the marks (review at eba58ac)
#[cfg(any(test, feature = "test-util"))] // porto: larp#98 compiled only for tests (review at 457c7fb9)
#[doc(hidden)] // porto: larp#98 test-only seed of the marks (review at eba58ac)
pub fn set_marks(landed: bool, poisoned: bool) { // porto: larp#98 test-only seed of the marks (review at eba58ac)
    LANDED.with(|l| l.set(landed)); // porto: larp#98 test-only seed of the marks (review at eba58ac)
    POISONED.with(|p| p.set(poisoned)); // porto: larp#98 test-only seed of the marks (review at eba58ac)
} // porto: larp#98 test-only seed of the marks (review at eba58ac)

/// Whether the last [`draw`] on this thread cleared its target to the poison
/// colour (under V21b's comparator): the target no longer holds larp's output.
pub fn poisoned() -> bool {
    POISONED.with(Cell::get)
}

/// Whether the last [`draw`] on this thread recorded its draw on a host list.
pub fn landed() -> bool {
    LANDED.with(Cell::get)
}

/// An `Ok` whose draw never [`landed`] becomes [`Refusal::Lost`].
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

/// Records `d` directly onto the open `HostList` behind `d.list`.
pub fn draw(d: &Direct) -> Result<(), Refusal> {
    clear_marks();
    crate::list::with_recording(d.list as This, |list, state| {
        state.draw_v21d_direct(list, d)
    })
    .unwrap_or(Err(no("list closed")))
}

/// The viewport and the scissor rect of `d`.
fn viewport_of(d: &Direct) -> (D3D12_VIEWPORT, RECT) {
    let [x, y, w, h, min, max] = d.viewport;
    let [left, top, right, bottom] = d.scissor;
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

impl crate::draw::State {
    pub(crate) fn draw_v21d_direct(&mut self, list: &HostList, d: &Direct) -> Result<(), Refusal> {
        let controls = controls();
        let views = d.views();
        if d.len == 0 || views.iter().any(|v| u32::from(v.at) >= d.len) {
            return Err(no("layout"));
        }
        if d.constants.len != 0 && u32::from(d.constants.at) >= d.len {
            return Err(no("layout"));
        }
        if self.v21d_quad_mask() {
            return Err(no("quad mask set"));
        }
        if crate::hudless::wanted() {
            return Err(no("hudless wanted"));
        }
        let views_heap_this = d.heaps.views as This;
        let samplers_heap_this = d.heaps.samplers as This;
        // V37 (`LARP_V37_SHAPE_CACHE`, off): a shape seen with the same heap
        // list skips the heaps' liveness look-ups; a new one reads the
        // published list, not the lock. `wrong-output` bypasses the cache.
        let v37 = shape_cache_on() && {
            let takes = v37d_takes(controls);
            if !takes {
                V37D.note(V37Count::Bypassed);
            }
            takes
        };
        let v37_host = if v37 {
            crate::pipeline::host_pipeline(d.pipeline as This)
        } else {
            None
        };
        let shape = v37_host.map(|host| v37d_shape(d, host));
        let live = |heap: This| match &shape {
            Some((key, _)) => crate::descriptor::is_live_in_epoch(key.epoch, heap as usize),
            None => crate::descriptor::is_live_shader_heap(heap as usize),
        };
        if shape.as_ref().is_none_or(|(_, hit)| hit.is_none())
            && (!live(views_heap_this) || !live(samplers_heap_this))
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
        let compare = crate::v21b::on() && crate::v21b::active_run().is_some();
        let target = crate::descriptor::rtv_record(d.target).ok_or(no("target has no view"))?;
        let records = if v37 {
            views.iter().map(v37d_record_of).collect::<Result<Vec<_>, _>>()?
        } else {
            views.iter().map(record_of).collect::<Result<Vec<_>, _>>()?
        };

        PIPES.with_borrow_mut(|pipes| {
            let found = match (v37, v37_host, &shape) {
                (false, _, _) => Pipe::find(pipes, d.pipeline as usize, d.root_index),
                (true, Some(host), Some((key, hit))) => match hit {
                    Some(i) => Lookup::Is(*i),
                    None => {
                        let found =
                            Pipe::find_by_host(pipes, d.pipeline as usize, d.root_index, host);
                        if let Lookup::Is(i) = found {
                            V37D_SHAPES.with_borrow_mut(|s| s.put(*key, i));
                        }
                        found
                    }
                },
                // V37 keys on the host pipeline: none ready yet.
                (true, _, _) => Lookup::Making,
            };
            let pipe = match found {
                Lookup::Is(i) => &pipes[i],
                Lookup::Making => return Err(no("pipeline making")),
                Lookup::Odd(why) => return Err(no(why)),
            };
            if compare {
                if let Some(why) = pipe.compare_refusal {
                    return Err(no(why));
                }
                let own = records.iter().any(|r| {
                    matches!(r, crate::descriptor::View::Shader(resource, _) if *resource == target.resource as usize)
                });
                if own {
                    return Err(no("compare: reads its own target"));
                }
            }
            let shifts_gpu = if pipe.spec.stages.iter().any(|s| s.shifts_param.is_some()) {
                Some(host_views.shifts_gpu().ok_or(no("host heap has no shifts table"))?)
            } else {
                None
            };

            // The state, through larp's setters.
            let (viewport, scissor) = viewport_of(d);
            self.v21d_set_state(
                list,
                u32::from(d.topology),
                viewport,
                scissor,
                d.blend_factor,
                d.stencil_ref,
                d.depth_bounds,
                d.target,
            );

            // The table: dynamic slots of the host heap, views made held, the
            // constants raw in the list's scratch memory.
            let n = d.len;
            let first = host_views
                .dynamic(n)
                .ok_or(no("no dynamic descriptor slots are free"))?;
            let mut table = Table {
                heap: heap_key,
                host_id: host_views.id(),
                first,
                n,
                _kept: Vec::new(),
            };
            let named = |k: u32| {
                views.iter().any(|v| u32::from(v.at) == k)
                    || (d.constants.len != 0 && u32::from(d.constants.at) == k)
            };
            for k in (0..n).filter(|&k| !named(k)) {
                host_views.make_null(first + k);
            }
            for (view, record) in views.iter().zip(&records) {
                let slot = first + u32::from(view.at);
                if controls.wrong_output {
                    host_views.make_null_for(slot, record);
                } else if let Some(kept) = host_views.make_held(slot, record) {
                    table._kept.push(kept);
                }
            }
            if d.constants.len != 0 {
                let (buffer, offset, _gpu, data) = list
                    .scratch_view(CONSTANT_BYTES as u64)
                    .ok_or(no("no scratch memory for constants"))?;
                // SAFETY: `data` is `CONSTANT_BYTES` bytes of the list's upload
                // memory, held until its reset.
                unsafe {
                    std::ptr::copy_nonoverlapping(d.constants.bytes.as_ptr(), data, CONSTANT_BYTES)
                };
                if !host_views.raw_at(
                    first + u32::from(d.constants.at),
                    &buffer,
                    offset,
                    CONSTANT_BYTES as u64,
                ) {
                    return Err(no("constant view could not be made"));
                }
            }
            let table = Arc::new(table);

            let list_len = (d.len as usize).max(pipe.spec.reach);
            let null_slot = host_views.title_null();
            let mut list_words = vec![null_slot; list_len];
            for view in views {
                list_words[view.at as usize] = first + u32::from(view.at);
            }
            if d.constants.len != 0 {
                list_words[d.constants.at as usize] = first + u32::from(d.constants.at);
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
                [d.heaps.views as usize, d.heaps.samplers as usize],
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
            let targets = self.v21d_targets_used(list);
            if compare {
                POISONED.with(|p| p.set(true));
                poison(list, &target);
            }
            // SAFETY: an open list with everything set above.
            unsafe { l.DrawInstanced(d.vertices, d.instances, d.first_vertex, 0) };
            list.v21d_draws.record();
            LANDED.with(|c| c.set(true));
            if compare {
                crate::v21b_readback::capture_after(list, Vec::new, &targets, None, crate::v21b::Call::Draw);
            }
            Ok(())
        })
    }
}

/// Clears the target to [`POISON`] before a compared recorded draw.
fn poison(list: &HostList, target: &crate::descriptor::RtvRecord) {
    let (Some(host), Some(texture)) = (
        crate::host::host(),
        crate::resource::host_resource(target.resource),
    ) else {
        return;
    };
    let rtv = host.rtv(0, Some(texture), target.desc().as_ref());
    // SAFETY: an open list; the view was just made; the target is noted as
    // rendered to (`targets_used`), as for the draw.
    unsafe { list.list.ClearRenderTargetView(rtv, &POISON, None) };
}

#[derive(Default)]
struct Stats {
    recorded: u64,
    fallback: u64,
    lost: u64,
    after_callback: u64,
    refused: BTreeMap<&'static str, u64>,
    direct_ns: Vec<u64>,
    original_ns: Vec<u64>,
}

static STATS: Mutex<Stats> = Mutex::new(Stats {
    recorded: 0,
    fallback: 0,
    lost: 0,
    after_callback: 0,
    refused: BTreeMap::new(),
    direct_ns: Vec::new(),
    original_ns: Vec::new(),
});

pub fn note_recorded(elapsed_ns: u64) {
    let mut s = STATS.lock().unwrap_or_else(|e| e.into_inner());
    s.recorded += 1;
    if s.direct_ns.len() < MAX_SAMPLES {
        s.direct_ns.push(elapsed_ns);
    }
}

pub fn note_original(elapsed_ns: u64) {
    let mut s = STATS.lock().unwrap_or_else(|e| e.into_inner());
    if s.original_ns.len() < MAX_SAMPLES {
        s.original_ns.push(elapsed_ns);
    }
}

/// Counts a call not recorded: [`Refusal::Lost`] as `lost`, any other as
/// `fallback` under its name; `after_callback` when the engine's callback
/// had already run.
pub fn note_refused(why: Refusal, after_callback: bool) {
    let mut s = STATS.lock().unwrap_or_else(|e| e.into_inner());
    if why == Refusal::Lost {
        s.lost += 1;
        return;
    }
    s.fallback += 1;
    s.after_callback += u64::from(after_callback);
    *s.refused.entry(why.name()).or_default() += 1;
}

/// Adds `n` recorded draws whose list never reached the card to `lost`.
pub fn note_lost(n: u64) {
    if n != 0 {
        STATS.lock().unwrap_or_else(|e| e.into_inner()).lost += n;
    }
}

/// A host list's account of recorded draws, as V21c's `Dispatches`: a draw
/// recorded onto a list never handed to the card reports as `lost`.
pub(crate) struct Draws {
    recorded: AtomicU64,
    submitted: AtomicU64,
}

impl Draws {
    pub(crate) const fn new() -> Self {
        Draws {
            recorded: AtomicU64::new(0),
            submitted: AtomicU64::new(0),
        }
    }

    pub(crate) fn record(&self) {
        self.recorded.fetch_add(1, Ordering::Relaxed);
        crate::native_share::count!("V21d"); // porto: V41 native share's N (LARP_V41_NATIVE_ROW), moesuito-dev/porto#744.
    }

    pub(crate) fn submit(&self) {
        self.submitted
            .store(self.recorded.load(Ordering::Relaxed), Ordering::Relaxed);
    }

    pub(crate) fn take_and_report(&self) {
        let lost = self
            .recorded
            .swap(0, Ordering::Relaxed)
            .saturating_sub(self.submitted.swap(0, Ordering::Relaxed));
        note_lost(lost);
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
        if guard.recorded == 0
            && guard.fallback == 0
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
        "V21d direct: mode={mode} recorded={} fallback={} (after callback {}) lost={} \
         direct_us(n={}, mean={:.2}, median={:.2}, p95={:.2}) \
         original_us(n={}, mean={:.2}, median={:.2}, p95={:.2}) refused={:?}{}",
        s.recorded,
        s.fallback,
        s.after_callback,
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
        V37D.take_part(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clear_marks_drops_the_last_calls_marks() {
        LANDED.with(|l| l.set(true));
        POISONED.with(|p| p.set(true));
        clear_marks();
        assert!(!landed());
        assert!(!poisoned());
    }

    #[test]
    fn a_cached_pipeline_is_kept_only_for_the_same_host_object() {
        assert_eq!(still_current(0x1000, Some(0x1000)), Hit::Current);
        // Released and made again at the same title address: another host object.
        assert_eq!(still_current(0x1000, Some(0x2000)), Hit::Stale);
        // The new one still being made: the old entry is not used meanwhile.
        assert_eq!(still_current(0x1000, None), Hit::Stale);
    }

    fn stage(words: Vec<(RootType, u8, u32)>, tables: Vec<TableParts>) -> StageParts {
        StageParts {
            quad: false,
            replaced: false,
            extra: false,
            user_data: (!words.is_empty()).then_some((4, 2)),
            words,
            root_srvs: vec![(SLOT_TABLES, 1)],
            root_cbvs: 0,
            root_uavs: 0,
            lists: true,
            memory: false,
            structures: false,
            walks_listed: false,
            heap_structures: false,
            has_half_views: false,
            tables,
        }
    }

    fn table(named_len: usize) -> TableParts {
        TableParts {
            slot: 3,
            indexed_empty: true,
            half_dwords_empty: true,
            named_len,
            views_and_constants: true,
        }
    }

    /// V6's shape: a vertex stage that reads nothing, a pixel stage reading
    /// table 3.
    fn good() -> GfxParts {
        let mut vs = stage(Vec::new(), Vec::new());
        vs.root_srvs.clear();
        GfxParts {
            compute: false,
            mesh: false,
            rects: false,
            quad_stage: false,
            slots: 0,
            is_builder_or_skipped: false,
            stages: vec![vs, stage(vec![(RootType::Table, 3, 1)], vec![table(3)])],
        }
    }

    #[test]
    fn v6s_pipeline_is_taken() {
        let spec = GfxSpec::check(&good(), 3).expect("taken");
        assert_eq!(spec.reach, 3);
        assert_eq!(spec.stages[0], StageSpec::default());
        assert_eq!(spec.stages[1].user, Some((4, 2, 1)));
        assert_eq!(spec.stages[1].tables_param, Some(1));
        assert_eq!(spec.stages[1].shifts_param, None);
        // Both stages may read it.
        let mut both = good();
        both.stages[0] = both.stages[1].clone();
        assert!(GfxSpec::check(&both, 3).is_ok());
    }

    #[test]
    fn odd_pipelines_are_refused() {
        let cases: Vec<(Box<dyn Fn(&mut GfxParts)>, &str)> = vec![
            (
                Box::new(|p| p.compute = true),
                "not a vertex and pixel pipeline",
            ),
            (
                Box::new(|p| p.mesh = true),
                "not a vertex and pixel pipeline",
            ),
            (Box::new(|p| p.rects = true), "rectangle or quad pipeline"),
            (
                Box::new(|p| p.quad_stage = true),
                "rectangle or quad pipeline",
            ),
            (Box::new(|p| p.slots = 1), "pipeline reads vertex buffers"),
            (
                Box::new(|p| p.is_builder_or_skipped = true),
                "builder or skipped pipeline",
            ),
            (
                Box::new(|p| {
                    p.stages.pop();
                }),
                "not a vertex and pixel pipeline",
            ),
            (
                Box::new(|p| p.stages[1].quad = true),
                "rectangle or quad pipeline",
            ),
            (Box::new(|p| p.stages[1].replaced = true), "replaced shader"),
            (Box::new(|p| p.stages[1].extra = true), "larp's own shader"),
            (
                Box::new(|p| p.stages[1].root_cbvs = 1),
                "shader has root CBVs or root UAVs",
            ),
            (
                Box::new(|p| p.stages[1].memory = true),
                "shader uses memory or ray-tracing structures",
            ),
            (
                Box::new(|p| p.stages[1].has_half_views = true),
                "shader uses half-view twins",
            ),
            (
                Box::new(|p| p.stages[1].tables[0].slot = 2),
                "shader table plan is of another shape",
            ),
            (
                Box::new(|p| p.stages[1].tables[0].views_and_constants = false),
                "shader table plan is of another shape",
            ),
            (
                Box::new(|p| p.stages[1].words[0].0 = RootType::Constants),
                "user-data word does not name the table",
            ),
            (
                Box::new(|p| p.stages[1].words.push((RootType::Table, 3, 0))),
                "shader does not read exactly one user-data word",
            ),
            (
                Box::new(|p| p.stages[1].user_data = None),
                "shader has no user-data constant parameter",
            ),
            (
                Box::new(|p| p.stages[1].user_data = Some((4, 1))),
                "user-data constants do not fit",
            ),
            (
                Box::new(|p| p.stages[0].user_data = Some((0, 1))),
                "shader reads user data that is not the table",
            ),
            (
                Box::new(|p| p.stages[1].root_srvs.push((200, 7))),
                "shader has unsupported root SRVs",
            ),
            (
                Box::new(|p| p.stages[1].root_srvs.push((SLOT_TABLES, 7))),
                "duplicate list root SRV",
            ),
            (
                Box::new(|p| p.stages[1].lists = false),
                "shader does not read its table through SLOT_TABLES",
            ),
            (
                Box::new(|p| p.stages[1].root_srvs.clear()),
                "shader does not read its table through SLOT_TABLES",
            ),
            (
                Box::new(|p| {
                    p.stages[1].words.clear();
                    p.stages[1].user_data = None;
                    p.stages[1].tables.clear();
                }),
                "no stage reads the table",
            ),
        ];
        for (change, why) in cases {
            let mut p = good();
            change(&mut p);
            assert_eq!(GfxSpec::check(&p, 3), Err(why), "{why}");
        }
        assert_eq!(
            GfxSpec::check(&good(), 2),
            Err("shader table plan is of another shape")
        );
    }

    #[test]
    fn the_blend_state_is_read_from_the_pipelines_text() {
        let text = "depth false write 0 func 1; stencil false read 0xff write 0xff front [a] back [b]; cull 1 front-ccw false; blend false src 2 dst 1 op 1 mask 0xf";
        assert_eq!(blend_of(text), Some((false, 0xf)));
        assert_eq!(
            blend_of(&text.replace("blend false", "blend true")),
            Some((true, 0xf))
        );
        assert_eq!(
            blend_of(&text.replace("mask 0xf", "mask 0x7")),
            Some((false, 7))
        );
        assert_eq!(blend_of("other"), None);
    }

    #[test]
    fn mode_and_control_parsers_default_off_and_reject_unknown() {
        assert_eq!(parse_mode(None), None);
        assert_eq!(parse_mode(Some(OsStr::new(""))), None);
        assert_eq!(parse_mode(Some(OsStr::new("0"))), None);
        assert_eq!(parse_mode(Some(OsStr::new("Direct"))), Some(Mode::Direct));
        assert_eq!(parse_mode(Some(OsStr::new("time"))), Some(Mode::Time));
        assert_eq!(parse_mode(Some(OsStr::new("yes"))), None);
        assert_eq!(parse_controls(None), Controls::default());
        assert!(parse_controls(Some(OsStr::new(" wrong-output ,x"))).wrong_output);
    }

    #[test]
    fn an_ok_without_a_landed_draw_is_lost() {
        assert_eq!(checked_with(Ok(()), false), Err(Refusal::Lost));
        assert_eq!(checked_with(Ok(()), true), Ok(()));
        assert_eq!(checked_with(Err(no("x")), true), Err(no("x")));
    }

    #[test]
    fn recorded_draws_never_submitted_are_lost_and_the_line_says_so() {
        let _ = take_report_line();
        let draws = Draws::new();
        draws.record();
        draws.record();
        draws.submit();
        draws.record();
        draws.take_and_report();
        draws.take_and_report();
        note_refused(no("pipeline making"), true);
        note_recorded(2_000);
        let line = take_report_line().expect("a line");
        assert!(
            line.contains("recorded=1 fallback=1 (after callback 1) lost=1"),
            "{line}"
        );
        assert!(line.contains("\"pipeline making\": 1"), "{line}");
        assert_eq!(take_report_line(), None);
    }

    #[test]
    fn v37_v21d_wrong_output_bypasses_the_cache() {
        assert!(v37d_takes(Controls::default()));
        assert!(!v37d_takes(Controls { wrong_output: true }));
    }

    #[test]
    fn v37_v21d_a_table_entry_moved_looks_its_record_up_again() {
        use crate::descriptor::{V37Stands, View};
        let mut memos = RecordMemos::default();
        let word = 7u64 << 32 | 3;
        memos.insert(
            word,
            RecordMemo {
                record: View::Constant(0x1000, 256),
                stands: V37Stands::WhileNoEntryMoves,
                moved: 5,
            },
        );
        assert!(matches!(v37d_kept(&mut memos, word, 5), Ok(View::Constant(0x1000, 256))));
        // A table entry's generation moved: the record may name no view now.
        assert_eq!(v37d_kept(&mut memos, word, 6).err(), Some(ViewMiss::Moved));
        // ... and it is let go.
        assert_eq!(v37d_kept(&mut memos, word, 6).err(), Some(ViewMiss::New));
    }

    #[test]
    fn v37_v21d_a_constant_or_placed_record_stands_whatever_moves() {
        use crate::descriptor::{V37Stands, View};
        let mut memos = RecordMemos::default();
        memos.insert(
            1,
            RecordMemo {
                record: View::Constant(0x2000, 64),
                stands: V37Stands::Always,
                moved: 0,
            },
        );
        assert!(v37d_kept(&mut memos, 1, 99).is_ok());
        assert_eq!(v37d_kept(&mut memos, 2, 99).err(), Some(ViewMiss::New));
    }

    #[test]
    fn v37_v21d_a_pipeline_remade_at_the_same_address_is_rebuilt_in_place() {
        use crate::v21c_direct::{Pick, pick};
        // V21d's kept pipelines: (title address, table, host pipeline).
        let seen = [(0x10, 0, 0xa), (0x20, 1, 0xb)];
        assert_eq!(pick(seen.into_iter(), 0x20, 1, Some(0xb)), Pick::Is(1));
        // The title released 0x20's pipeline and made another at its address:
        // the entry at 1 is rebuilt there, never returned as it was.
        assert_eq!(pick(seen.into_iter(), 0x20, 1, Some(0xc)), Pick::Stale(1));
        assert_eq!(pick(seen.into_iter(), 0x30, 0, Some(0xd)), Pick::New);
    }

    #[test]
    fn v37_v21d_counts_are_its_own() {
        let counts = V37Counts::new();
        counts.note(V37Count::ShapeHit);
        counts.note(V37Count::ShapeHit);
        counts.note(V37Count::ViewMoved);
        let n = counts.take();
        assert_eq!(n[V37Count::ShapeHit as usize], 2);
        assert_eq!(n[V37Count::ViewMoved as usize], 1);
        let line = crate::v21c_direct::format_v37_part(&n);
        assert!(line.contains("shape(hit=2 new=0 heaps=0 remade=0)"), "{line}");
        assert!(line.contains("moved=1"), "{line}");
        assert_eq!(counts.take(), [0; crate::v21c_direct::V37_COUNTS]);
    }

    #[test]
    fn v37_v21d_a_seen_shape_hits_and_a_new_heap_list_misses() {
        let counts = V37Counts::new();
        let mut shapes = Shapes::new();
        let key = ShapeKey {
            title: 0x10,
            pso: 0xa,
            table: 2,
            views_heap: 0x100,
            samplers_heap: 0x200,
            len: 8,
            epoch: 0x3000,
        };
        assert_eq!(v37_look(&mut shapes, &counts, &key), None);
        shapes.put(key, 4);
        assert_eq!(v37_look(&mut shapes, &counts, &key), Some(4));
        let made = ShapeKey { epoch: 0x4000, ..key };
        assert_eq!(v37_look(&mut shapes, &counts, &made), None);
        let n = counts.take();
        assert_eq!(
            (n[V37Count::ShapeNew as usize], n[V37Count::ShapeHit as usize], n[V37Count::ShapeHeaps as usize]),
            (1, 1, 1)
        );
    }

    #[test]
    fn the_summary_takes_mean_median_and_p95() {
        let mut s = [4_000u64, 1_000, 3_000, 2_000];
        assert_eq!(summarize_us(&mut s), (4, 2.5, 2.5, 3.0));
    }
}
