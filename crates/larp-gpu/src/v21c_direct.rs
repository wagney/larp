//! V21c direct compute-pass recorder (moesuito-dev/porto#616): records a
//! single-table compute pass straight onto larp's `HostList` and `draw::State`
//! behind `LARP_V21C_PASS` (`direct` by default; `0` turns it off), without the title's
//! `gfx_dispatch` or larp's general `State::bind` path.
//!
//! Derived from `victory-native`'s V5 direct recorder (`crates/victory-gpu/src/draw/v5_direct.rs`
//! and `crates/victory-core/src/v5_dispatch.rs`), adapted to larp's synchronous
//! per-list recording (`list::try_with_state` -> `State::dispatch_v21c_direct`),
//! `HostHeap`, `Shadow`, and `SLOT_TABLES` / `SLOT_STRIDES` / `SLOT_SHIFTS`.
//!
//! **Invariance before fallback:** every fallible check (pipeline shape, view
//! records, host buffer copies, dynamic descriptor slots, scratch table list)
//! runs before any D3D12 command is emitted onto `list.list`, so any refusal
//! falls back cleanly to the title's `gfx_dispatch` with zero commands lost.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use larp_shader::emit::{SLOT_SHIFTS, SLOT_TABLES};
use larp_shader::RootType;
use windows::core::Interface;
use windows::Win32::Graphics::Direct3D12::{
    ID3D12PipelineState, ID3D12Resource, ID3D12RootSignature, D3D12_HEAP_FLAG_NONE,
    D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_UPLOAD, D3D12_RANGE, D3D12_RESOURCE_DESC,
    D3D12_RESOURCE_DIMENSION_BUFFER, D3D12_RESOURCE_STATE_GENERIC_READ,
    D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC};

use crate::askwhy::{Ask, Who};
use crate::descriptor::host::HostHeap;
use crate::host::HostList;
use crate::object::This;
use crate::pipeline::host::{HostPipeline, Stage};
use crate::pipeline::Translated;
use crate::shadow::Shadow;
use crate::v21c_reader::{Direct, DirectRefusal, DirectView, DIRECT_VIEWS};

/// Switch enabling the V21c recorder (`direct`) or baseline call-site timing (`time`).
pub const SWITCH: &str = "LARP_V21C_PASS";

/// Optional comma-separated control flags (`wrong-output`, `new-tables`).
pub const CONTROL_SWITCH: &str = "LARP_V21C_CONTROL";

/// Maximum user-data dwords the direct recorder copies to root constants.
pub const MOST_DWORDS: usize = 16;

/// Maximum cached descriptor tables kept across dispatches.
pub const MOST_TABLES: usize = 64;

/// Cap per-window latency sample buffers so memory stays bounded on long runs.
const MAX_SAMPLES: usize = 100_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Record admitted compute passes directly onto `HostList` and skip `original`.
    Direct,
    /// Run `original` unchanged while timing it at the V21c call site.
    Time,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Controls {
    /// Give every UAV view in a table a null view, so the pass writes no output (deliberate-error control).
    pub wrong_output: bool,
    /// Bypass the descriptor table cache and allocate fresh slots on every call.
    pub new_tables: bool,
}

/// The switch's mode: on by default (`direct`) since the class C A/B of
/// 2026-12-08. Unset or empty is `direct`; `0`, `off` or `false` turns it off
/// (`porto_v16::parse_default_on_flag`); `direct`, `1`, `on` or `true` is
/// `direct`; `time` is `time`; anything else is off, with a warning.
pub fn parse_mode(value: Option<&OsStr>) -> Option<Mode> {
    let Some(value) = value else {
        return Some(Mode::Direct);
    };
    let Some(raw) = value.to_str().map(str::trim) else {
        tracing::warn!("V21c direct: ignoring a non-UTF-8 {SWITCH}; off");
        return None;
    };
    if !porto_v16::parse_default_on_flag(Some(raw)) {
        return None;
    }
    if raw.is_empty()
        || raw == "1"
        || raw.eq_ignore_ascii_case("on")
        || raw.eq_ignore_ascii_case("true")
        || raw.eq_ignore_ascii_case("direct")
    {
        Some(Mode::Direct)
    } else if raw.eq_ignore_ascii_case("time") {
        Some(Mode::Time)
    } else {
        tracing::warn!("V21c direct: ignoring unknown {SWITCH}={raw:?} (expected direct or time)");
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
        } else if part.eq_ignore_ascii_case("new-tables") {
            controls.new_tables = true;
        } else {
            tracing::warn!("V21c direct: ignoring unknown {CONTROL_SWITCH} flag {part:?}");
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

#[inline]
pub fn controls() -> Controls {
    static CONTROLS: OnceLock<Controls> = OnceLock::new();
    *CONTROLS.get_or_init(|| parse_controls(std::env::var_os(CONTROL_SWITCH).as_deref()))
}

/// Plain-value extract of a `TablePlan` for device-free validation tests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableCheck {
    pub slot: u8,
    pub indexed_empty: bool,
    pub has_cbv: bool,
    pub half_dwords_empty: bool,
    pub named_len: usize,
}

/// Plain-value extract of a `HostPipeline` for device-free validation tests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PipeParts {
    pub compute: bool,
    pub stages: usize,
    pub quad: bool,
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
    pub tables: Vec<TableCheck>,
    pub is_builder_or_skipped: bool,
}

/// Validated root parameter layout of a direct-recordable compute pipeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PipeSpec {
    pub param: u32,
    pub dwords: usize,
    pub place: usize,
    pub tables_param: u32,
    pub shifts_param: Option<u32>,
    pub reach: usize,
}

impl PipeSpec {
    pub fn check(parts: &PipeParts, table: u32) -> Result<Self, &'static str> {
        if parts.is_builder_or_skipped {
            return Err("builder or skipped pipeline");
        }
        if parts.stages != 1 {
            return Err("pipeline has more than one stage");
        }
        if !parts.compute {
            return Err("pipeline is not compute");
        }
        if parts.quad {
            return Err("pipeline uses quad mask variant");
        }
        if parts.root_cbvs != 0 || parts.root_uavs != 0 {
            return Err("shader has root CBVs or root UAVs");
        }
        if parts.memory || parts.structures || parts.walks_listed || parts.heap_structures {
            return Err("shader uses memory or ray-tracing structures");
        }
        if parts.has_half_views {
            return Err("shader uses half-view twins");
        }

        let Some((param, dwords)) = parts.user_data else {
            return Err("shader has no user-data constant parameter");
        };
        let dwords = dwords as usize;
        if dwords == 0 || dwords > MOST_DWORDS {
            return Err("user-data constants do not fit");
        }
        if parts.words.len() != 1 {
            return Err("shader does not read exactly one user-data word");
        }
        let (root_type, slot, index) = parts.words[0];
        if root_type != RootType::Table || u32::from(slot) != table {
            return Err("user-data word does not name the candidate table");
        }
        let place = index as usize;
        if place >= dwords {
            return Err("user-data dword lies past parameter size");
        }

        let mut reach = 0usize;
        for tp in &parts.tables {
            if u32::from(tp.slot) != table
                || !tp.indexed_empty
                || tp.has_cbv
                || !tp.half_dwords_empty
            {
                return Err("shader table plan is of another shape");
            }
            reach = reach.max(tp.named_len);
        }

        let mut tables_param = None;
        let mut shifts_param = None;
        for &(srv_slot, srv_param) in &parts.root_srvs {
            if srv_slot == SLOT_TABLES {
                if tables_param.replace(srv_param).is_some() {
                    return Err("duplicate SLOT_TABLES root SRV");
                }
            } else if srv_slot == SLOT_SHIFTS {
                if shifts_param.replace(srv_param).is_some() {
                    return Err("duplicate SLOT_SHIFTS root SRV");
                }
            } else {
                return Err("shader has unsupported root SRVs");
            }
        }

        let Some(tables_param) = tables_param.filter(|_| parts.lists) else {
            return Err("shader does not read its view table through SLOT_TABLES");
        };

        Ok(Self {
            param,
            dwords,
            place,
            tables_param,
            shifts_param,
            reach,
        })
    }
}

struct Pipe {
    title: usize,
    table: u32,
    spec: PipeSpec,
    pso: ID3D12PipelineState,
    root: ID3D12RootSignature,
    stores: bool,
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

fn translated_of(s: &Stage) -> Option<&Translated> {
    if s.quad {
        s.shader.quad_translated()
    } else {
        s.shader.translated()
    }
}

fn parts_of(host: &HostPipeline, title: usize) -> PipeParts {
    let builder_or_skipped =
        crate::pipeline::is_builder(title as This) || crate::pipeline::is_skipped(title as This);
    let Some(stage) = host.stages.first() else {
        return PipeParts {
            compute: host.compute,
            stages: host.stages.len(),
            quad: false,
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
            is_builder_or_skipped: builder_or_skipped,
        };
    };
    let t = translated_of(stage);
    PipeParts {
        compute: host.compute,
        stages: host.stages.len(),
        quad: stage.quad,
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
            .map(|tp| TableCheck {
                slot: tp.slot,
                indexed_empty: tp.indexed.is_empty(),
                has_cbv: tp
                    .used
                    .iter()
                    .any(|u| u.kind == larp_shader::ResourceType::Cbv),
                half_dwords_empty: tp.half_dwords.is_empty(),
                named_len: tp.named.len(),
            })
            .collect(),
        is_builder_or_skipped: builder_or_skipped,
    }
}

/// What the cache says about a call, decided from identities alone (no D3D12 object), so a
/// test can give it any case.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Pick {
    /// The entry at this index is the host's pipeline: use it.
    Is(usize),
    /// The entry at this index is for the same title address and table, but the host holds
    /// another pipeline state there now (the title released the pipeline and made another at
    /// its address): the entry is to be rebuilt in place.
    Stale(usize),
    /// No entry for this title address and table: build one and add it.
    New,
    /// The host has no pipeline for the title address yet: still being made.
    Making,
}

/// `seen` is each cached entry's `(title address, table, pipeline state address)`, in index
/// order; `host_pso` is the pipeline state the host holds for the title now. Never allocates.
pub(crate) fn pick(
    seen: impl Iterator<Item = (usize, u32, usize)>,
    title: usize,
    table: u32,
    host_pso: Option<usize>,
) -> Pick {
    let Some(host_pso) = host_pso else {
        return Pick::Making;
    };
    match seen
        .enumerate()
        .find(|&(_, (t, b, _))| t == title && b == table)
    {
        Some((i, (_, _, pso))) if pso == host_pso => Pick::Is(i),
        Some((i, _)) => Pick::Stale(i),
        None => Pick::New,
    }
}

impl Pipe {
    /// The entry for the host's pipeline at the title address `title`, for `table`.
    fn make(host: &HostPipeline, title: usize, table: u32) -> Result<Pipe, &'static str> {
        let parts = parts_of(host, title);
        let spec = PipeSpec::check(&parts, table)?;
        let stores = host
            .stages
            .first()
            .and_then(translated_of)
            .is_some_and(|t| t.stores);
        Ok(Pipe {
            title,
            table,
            spec,
            pso: host.pso.clone(),
            root: host.root.clone(),
            stores,
            name: host.name.clone(),
        })
    }

    fn find(pipes: &mut Vec<Pipe>, title: usize, table: u32) -> Lookup {
        // The cache is keyed by the title's address and the table, but a title pipeline
        // released and another made at the same address is another host pipeline. larp's own
        // path (`State::bind`) tells them apart by host object, so the recorder does too: a
        // hit is used only while its pipeline state is the one the host holds now. A stale
        // entry is rebuilt in place, so the indices of the other entries never move.
        let host = crate::pipeline::host_pipeline(title as This);
        let picked = pick(
            pipes
                .iter()
                .map(|p| (p.title, p.table, p.pso.as_raw() as usize)),
            title,
            table,
            host.map(|h| h.pso.as_raw() as usize),
        );
        match (picked, host) {
            (Pick::Is(i), _) => Lookup::Is(i),
            (Pick::Stale(i), Some(host)) => match Self::make(host, title, table) {
                Ok(pipe) => {
                    pipes[i] = pipe;
                    Lookup::Is(i)
                }
                Err(why) => Lookup::Odd(why),
            },
            (Pick::New, Some(host)) => match Self::make(host, title, table) {
                Ok(pipe) => {
                    pipes.push(pipe);
                    Lookup::Is(pipes.len() - 1)
                }
                Err(why) => Lookup::Odd(why),
            },
            _ => Lookup::Making,
        }
    }

    /// V37: [`Pipe::find`] with the host pipeline the shape already looked up,
    /// so it is not looked up twice. The decision is [`pick`]'s (larp#95): a
    /// stale entry is rebuilt in place, as `find` does, and the shapes that
    /// named it are dropped, since they kept its index for the old pipeline.
    fn find_by_host(
        pipes: &mut Vec<Pipe>,
        title: usize,
        table: u32,
        host: &HostPipeline,
    ) -> Lookup {
        let picked = pick(
            pipes
                .iter()
                .map(|p| (p.title, p.table, p.pso.as_raw() as usize)),
            title,
            table,
            Some(host.pso.as_raw() as usize),
        );
        match picked {
            Pick::Is(i) => Lookup::Is(i),
            Pick::Stale(i) => match Self::make(host, title, table) {
                Ok(pipe) => {
                    pipes[i] = pipe;
                    note_v37(V37Count::PipeRemade);
                    SHAPES.with_borrow_mut(|s| s.drop_pipe(i));
                    Lookup::Is(i)
                }
                Err(why) => Lookup::Odd(why),
            },
            Pick::New => match Self::make(host, title, table) {
                Ok(pipe) => {
                    pipes.push(pipe);
                    Lookup::Is(pipes.len() - 1)
                }
                Err(why) => Lookup::Odd(why),
            },
            // `host` is given, so `pick` never answers `Making` here.
            Pick::Making => Lookup::Making,
        }
    }
}

// --- V37: the shape cache (`LARP_V37_SHAPE_CACHE`, off), moesuito-dev/porto#726 ---

/// Switch: a call whose shape the recorder has seen skips the checks and
/// look-ups that depend only on that shape (V37). Off by default.
pub const SHAPE_SWITCH: &str = "LARP_V37_SHAPE_CACHE";

/// Most shapes kept per thread.
const MOST_SHAPES: usize = 64;

/// Most resolved views kept per thread; past it, they are all let go.
pub(crate) const MOST_VIEWS: usize = 1024;

/// `1`, `on` or `true` (trimmed, any case) turns the shape cache on; anything
/// else, or unset, leaves it off.
pub fn parse_shape_switch(value: Option<&str>) -> bool {
    value.map(str::trim).is_some_and(|v| {
        v == "1" || v.eq_ignore_ascii_case("on") || v.eq_ignore_ascii_case("true")
    })
}

pub fn shape_cache_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_shape_switch(std::env::var(SHAPE_SWITCH).ok().as_deref());
        if on {
            tracing::info!(
                "V37 shape cache: on ({SHAPE_SWITCH}=1): V21c's and V21d's recorders keep, per thread, what a call's shape resolves to (the pipeline, the heaps' liveness) and each view's record (in V21c, with its host copy), and check only what can change them"
            );
        }
        on
    })
}

/// Whether a call goes through the shape cache: the `new-tables` and
/// `wrong-output` controls bypass it.
fn v37_takes(controls: Controls) -> bool {
    !(controls.new_tables || controls.wrong_output)
}

/// What a call's shape is: the title pipeline and its host pipeline (by
/// object), the table's root index, the two heaps, the table's length, and
/// the shader heaps' list as published (`descriptor::shader_heaps_epoch`):
/// a new list at every heap made or dropped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ShapeKey {
    pub(crate) title: usize,
    pub(crate) pso: usize,
    pub(crate) table: u32,
    pub(crate) views_heap: usize,
    pub(crate) samplers_heap: usize,
    pub(crate) len: u32,
    pub(crate) epoch: usize,
}

impl ShapeKey {
    /// The same call shape, whatever the host pipeline and the heap list.
    fn same_call(&self, other: &ShapeKey) -> bool {
        self.title == other.title
            && self.table == other.table
            && self.views_heap == other.views_heap
            && self.samplers_heap == other.samplers_heap
            && self.len == other.len
    }
}

/// Why a shape was not found: never seen, seen with another heap list
/// (a heap made or dropped since), or seen with another host pipeline (the
/// title pipeline remade at its address).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ShapeMiss {
    New,
    Heaps,
    Remade,
}

/// The shapes seen on this thread, newest first, each with its pipeline's
/// place in its recorder's `PIPES` (V21c and V21d each keep their own).
pub(crate) struct Shapes(Vec<(ShapeKey, usize)>);

impl Shapes {
    pub(crate) const fn new() -> Self {
        Self(Vec::new())
    }

    fn get(&mut self, key: &ShapeKey) -> Result<usize, ShapeMiss> {
        if let Some(at) = self.0.iter().position(|(k, _)| k == key) {
            if at != 0 {
                let e = self.0.remove(at);
                self.0.insert(0, e);
            }
            return Ok(self.0[0].1);
        }
        let mut miss = ShapeMiss::New;
        for (k, _) in self.0.iter().filter(|(k, _)| k.same_call(key)) {
            if k.pso == key.pso {
                return Err(ShapeMiss::Heaps);
            }
            miss = ShapeMiss::Remade;
        }
        Err(miss)
    }

    pub(crate) fn put(&mut self, key: ShapeKey, pipe: usize) {
        self.0.retain(|(k, _)| !(k.same_call(&key) && k.pso == key.pso));
        if self.0.len() >= MOST_SHAPES {
            self.0.pop();
        }
        self.0.insert(0, (key, pipe));
    }

    /// Lets go of the shapes that named the pipeline at `pipe`.
    pub(crate) fn drop_pipe(&mut self, pipe: usize) {
        self.0.retain(|&(_, p)| p != pipe);
    }
}

thread_local! {
    static SHAPES: RefCell<Shapes> = const { RefCell::new(Shapes::new()) };
}

/// One call's shape: its key, and its pipeline's place if it was seen.
struct V37Shape {
    key: ShapeKey,
    hit: Option<usize>,
}

fn v37_shape(d: &Direct, host: &HostPipeline) -> V37Shape {
    let key = ShapeKey {
        title: d.pipeline as usize,
        pso: host.pso.as_raw() as usize,
        table: d.root_index,
        views_heap: d.heaps.views as usize,
        samplers_heap: d.heaps.samplers as usize,
        len: d.len,
        epoch: crate::descriptor::shader_heaps_epoch(),
    };
    let hit = SHAPES.with_borrow_mut(|s| v37_look(s, &V37, &key));
    V37Shape { key, hit }
}

/// `key` in `shapes`, the look-up counted in `counts`: its pipeline's place
/// on a hit.
pub(crate) fn v37_look(shapes: &mut Shapes, counts: &V37Counts, key: &ShapeKey) -> Option<usize> {
    match shapes.get(key) {
        Ok(i) => {
            counts.note(V37Count::ShapeHit);
            Some(i)
        }
        Err(ShapeMiss::New) => {
            counts.note(V37Count::ShapeNew);
            None
        }
        Err(ShapeMiss::Heaps) => {
            counts.note(V37Count::ShapeHeaps);
            None
        }
        Err(ShapeMiss::Remade) => {
            counts.note(V37Count::ShapeRemade);
            None
        }
    }
}

/// A view's record and host copy as resolved, with what says they still
/// stand: the count of table entries moved (`descriptor::v37_moved`) and of
/// host copies changed (`descriptor::stage::seq`) when they were resolved,
/// and the title memory whose copies decide the answer.
struct ViewMemo {
    copy: Copy3,
    stands: crate::descriptor::V37Stands,
    moved: u64,
    stamp: u64,
    watch: (u64, u64),
}

/// Why a kept view was looked up again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ViewMiss {
    /// Never resolved on this thread (or let go).
    New,
    /// A table entry's generation moved since: the record may name no view now.
    Moved,
    /// A host copy changed since, over the memory that decides the answer.
    Copy,
}

/// Whether a kept view still answers. `met` is asked only when a host copy
/// changed since: whether a change met the memory that decides it.
pub(crate) fn memo_stands(
    stands: crate::descriptor::V37Stands,
    kept_moved: u64,
    now_moved: u64,
    kept_stamp: u64,
    now_seq: u64,
    met: impl FnOnce() -> bool,
) -> Result<(), ViewMiss> {
    if stands == crate::descriptor::V37Stands::WhileNoEntryMoves && kept_moved != now_moved {
        return Err(ViewMiss::Moved);
    }
    if kept_stamp != now_seq && met() {
        return Err(ViewMiss::Copy);
    }
    Ok(())
}

type ViewMemos = std::collections::HashMap<
    u64,
    ViewMemo,
    std::hash::BuildHasherDefault<crate::descriptor::stage::KeyHasher>,
>;

thread_local! {
    static VIEW_MEMOS: RefCell<ViewMemos> = RefCell::new(ViewMemos::default());
}

/// [`copy_of`] through the kept views: a view seen before is not looked up
/// again while its record and its host copy stand.
fn v37_copy_of(view: &DirectView) -> Result<Copy3, DirectRefusal> {
    let [tag, i, generation] = view.words;
    let stands = crate::descriptor::v37_stands(generation);
    if tag != crate::descriptor::VIEW_TAG || stands == crate::descriptor::V37Stands::NotKept {
        note_v37(V37Count::ViewNotKept);
        return copy_of(view);
    }
    let word = u64::from(generation) << 32 | u64::from(i);
    // Read before any look-up: a change during one shows at the next call.
    let now_moved = crate::descriptor::v37_moved();
    let now_seq = crate::descriptor::stage::seq();
    let kept = VIEW_MEMOS.with_borrow_mut(|memos| {
        let Some(memo) = memos.get_mut(&word) else {
            return Err(ViewMiss::New);
        };
        match memo_stands(memo.stands, memo.moved, now_moved, memo.stamp, now_seq, || {
            crate::descriptor::stage::met_since(memo.stamp, memo.watch)
        }) {
            Ok(()) => {
                // Nothing met it up to `now_seq`: it stands as of then.
                memo.stamp = now_seq;
                Ok(memo.copy.clone())
            }
            Err(why) => {
                memos.remove(&word);
                Err(why)
            }
        }
    });
    match kept {
        Ok(copy) => {
            note_v37(V37Count::ViewHit);
            return Ok(copy);
        }
        Err(ViewMiss::New) => note_v37(V37Count::ViewNew),
        Err(ViewMiss::Moved) => note_v37(V37Count::ViewMoved),
        Err(ViewMiss::Copy) => note_v37(V37Count::ViewCopy),
    }
    let record = record_of(view)?;
    let no_buffer = DirectRefusal::RecordFailed("a view is of no buffer the host has");
    let (found, watch) = crate::descriptor::host::buffer_copy_watched(&record).ok_or(no_buffer)?;
    let ((found, address, len), _) = found.ok_or(no_buffer)?;
    let copy = (found.shared(), address, len);
    VIEW_MEMOS.with_borrow_mut(|memos| {
        if memos.len() >= MOST_VIEWS {
            memos.clear();
        }
        memos.insert(
            word,
            ViewMemo {
                copy: copy.clone(),
                stands,
                moved: now_moved,
                stamp: now_seq,
                watch,
            },
        );
    });
    Ok(copy)
}

/// V37's counts, per report window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum V37Count {
    ShapeHit,
    ShapeNew,
    ShapeHeaps,
    ShapeRemade,
    PipeRemade,
    ViewHit,
    ViewNew,
    ViewMoved,
    ViewCopy,
    ViewNotKept,
    Bypassed,
}

pub(crate) const V37_COUNTS: usize = 11;

/// One recorder's V37 counts: V21c's and V21d's are kept apart, each on its
/// own report line.
pub(crate) struct V37Counts([AtomicU64; V37_COUNTS]);

impl V37Counts {
    pub(crate) const fn new() -> Self {
        Self([const { AtomicU64::new(0) }; V37_COUNTS])
    }

    pub(crate) fn note(&self, c: V37Count) {
        self.0[c as usize].fetch_add(1, Ordering::Relaxed);
    }

    /// The window's counts, taken.
    pub(crate) fn take(&self) -> [u64; V37_COUNTS] {
        std::array::from_fn(|i| self.0[i].swap(0, Ordering::Relaxed))
    }

    /// The window's counts as a report part, taken: empty when the switch is off.
    pub(crate) fn take_part(&self) -> String {
        if !shape_cache_on() {
            return String::new();
        }
        format_v37_part(&self.take())
    }
}

/// V21c's V37 counts.
static V37: V37Counts = V37Counts::new();

fn note_v37(c: V37Count) {
    V37.note(c);
}

pub(crate) fn format_v37_part(n: &[u64; V37_COUNTS]) -> String {
    use V37Count as C;
    format!(
        " v37 shape(hit={} new={} heaps={} remade={}) pipe_remade={} views(hit={} new={} moved={} copy={} not_kept={}) bypassed={}",
        n[C::ShapeHit as usize],
        n[C::ShapeNew as usize],
        n[C::ShapeHeaps as usize],
        n[C::ShapeRemade as usize],
        n[C::PipeRemade as usize],
        n[C::ViewHit as usize],
        n[C::ViewNew as usize],
        n[C::ViewMoved as usize],
        n[C::ViewCopy as usize],
        n[C::ViewNotKept as usize],
        n[C::Bypassed as usize],
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Key {
    heap: (usize, u64),
    len: u32,
    views: [(DirectView, u64); DIRECT_VIEWS],
}

impl Key {
    fn same_views(&self, other: &Key) -> bool {
        self.heap == other.heap
            && self.len == other.len
            && self.views.iter().zip(&other.views).all(|(a, b)| a.0 == b.0)
    }
}

struct Tables<T>(Vec<(Key, Arc<T>)>);

impl<T> Tables<T> {
    const fn new() -> Self {
        Self(Vec::new())
    }

    fn get(&self, key: &Key) -> Option<Arc<T>> {
        self.0
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, table)| table.clone())
    }

    fn put(&mut self, key: Key, table: Arc<T>) {
        self.0.retain(|(k, _)| !k.same_views(&key));
        if self.0.len() >= MOST_TABLES {
            self.0.remove(0);
        }
        self.0.push((key, table));
    }
}

/// Dynamic host descriptor slots held for a cached direct-dispatch table.
pub(crate) struct Table {
    heap: usize,
    host_id: u64,
    first: u32,
    n: u32,
    _shifts: Option<ID3D12Resource>,
    _buffers: [Option<Arc<Shadow>>; DIRECT_VIEWS],
    _kept: [Option<ID3D12Resource>; DIRECT_VIEWS],
}

// SAFETY: `ID3D12Resource` COM pointers and `Arc<Shadow>` are safe to hold and
// release from any thread; `heap` + `host_id` are verified against `SHADER_HEAPS`
// inside `release_dynamic_for`.
unsafe impl Send for Table {}
// SAFETY: fields are immutable after construction and never mutated through `&Table`.
unsafe impl Sync for Table {}

impl Drop for Table {
    fn drop(&mut self) {
        crate::descriptor::release_dynamic_for(self.heap, self.host_id, self.first, self.n);
    }
}

static TABLES: Mutex<Tables<Table>> = Mutex::new(Tables::new());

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

type Copy3 = (Arc<Shadow>, u64, u64);

fn record_of(view: &DirectView) -> Result<crate::descriptor::View, DirectRefusal> {
    let [tag, i, generation] = view.words;
    if tag != crate::descriptor::VIEW_TAG {
        return Err(DirectRefusal::RecordFailed("a record is not a view"));
    }
    crate::descriptor::view_at(i, generation).ok_or(DirectRefusal::RecordFailed("a view is gone"))
}

fn copy_of(view: &DirectView) -> Result<Copy3, DirectRefusal> {
    let record = record_of(view)?;
    let (found, addr, len) = crate::descriptor::host::buffer_copy(&record).ok_or(
        DirectRefusal::RecordFailed("a view is of no buffer the host has"),
    )?;
    Ok((found.shared(), addr, len))
}

/// Whether slot `i` gets a null view for the `wrong-output` control: every UAV
/// does, so the pass writes none of its outputs. (Orchestrator takeover,
/// porto#614: it redirected a multi-UAV pass's UAVs to the first one, which
/// writes the first output with values that can match it, e.g. a pass that
/// clears two buffers to the same value; a null view writes nothing, and with
/// V21b's poison before the recorded run the comparator must see it.)
fn should_write_null_for_wrong_output(views: &[DirectView], i: usize, wrong_output: bool) -> bool {
    wrong_output && views[i].unordered != 0
}

impl Table {
    fn make(
        host: &HostHeap,
        key: &Key,
        views: &[DirectView],
        copies: &[Option<Copy3>; DIRECT_VIEWS],
        wrong_output: bool,
    ) -> Result<Table, DirectRefusal> {
        let n = key.len;
        let first = host.dynamic(n).ok_or(DirectRefusal::RecordFailed(
            "no dynamic descriptor slots are free",
        ))?;
        let mut table = Table {
            heap: key.heap.0,
            host_id: key.heap.1,
            first,
            n,
            _shifts: host.shifts_buffer().cloned(),
            _buffers: copies.each_ref().map(|c| c.as_ref().map(|c| c.0.clone())),
            _kept: Default::default(),
        };
        for k in (0..n).filter(|&k| !views.iter().any(|v| u32::from(v.at) == k)) {
            host.make_null(first + k);
        }
        for (i, view) in views.iter().enumerate() {
            let slot = first + u32::from(view.at);
            let record = record_of(view)?;
            if should_write_null_for_wrong_output(views, i, wrong_output) {
                host.make_null_for(slot, &record);
                table._kept[i] = None;
            } else {
                let kept = host
                    .make_held(slot, &record)
                    .ok_or(DirectRefusal::RecordFailed(
                        "host buffer view could not be made",
                    ))?;
                table._kept[i] = Some(kept);
            }
        }
        let unchanged =
            |(view, id): &(DirectView, u64)| copy_of(view).is_ok_and(|c| c.0.id() == *id);
        if key.views[..views.len()].iter().all(unchanged) {
            Ok(table)
        } else {
            Err(DirectRefusal::RecordFailed(
                "a buffer was remade under its view",
            ))
        }
    }
}

fn direct_table(
    host: &HostHeap,
    key: &Key,
    views: &[DirectView],
    copies: &[Option<Copy3>; DIRECT_VIEWS],
    controls: Controls,
) -> Result<Arc<Table>, DirectRefusal> {
    let cache = !(controls.new_tables || controls.wrong_output);
    if cache {
        let guard = TABLES.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = guard.get(key) {
            return Ok(hit);
        }
    }
    let table = Arc::new(Table::make(
        host,
        key,
        views,
        copies,
        controls.wrong_output,
    )?);
    if cache {
        TABLES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .put(*key, table.clone());
    }
    Ok(table)
}

thread_local! {
    /// Whether the current call's `Dispatch` was recorded on a host list: reset
    /// by [`dispatch`], set right after the `Dispatch` call (orchestrator
    /// takeover, porto#614).
    static LANDED: Cell<bool> = const { Cell::new(false) };
}

/// Whether the last [`dispatch`] on this thread recorded its `Dispatch` on a
/// host list.
pub fn landed() -> bool {
    LANDED.with(Cell::get)
}

/// The recorder's answer for one call, checked against whether its `Dispatch`
/// [`landed`]: an `Ok` whose `Dispatch` never reached a host list becomes
/// [`DirectRefusal::Lost`]. The hook then counts it as `lost` and runs larp's
/// path, so the frame keeps the call.
pub fn checked(result: Result<(), DirectRefusal>) -> Result<(), DirectRefusal> {
    checked_with(result, landed())
}

/// [`checked`] with `landed` given, for the tests.
pub fn checked_with(
    result: Result<(), DirectRefusal>,
    landed: bool,
) -> Result<(), DirectRefusal> {
    match result {
        Ok(()) if !landed => Err(DirectRefusal::Lost),
        other => other,
    }
}

/// Records `d` directly onto the open `HostList` behind `d.list`.
pub fn dispatch(d: &Direct) -> Result<(), DirectRefusal> {
    LANDED.with(|l| l.set(false));
    crate::list::with_recording(d.list as This, |list, state| {
        state.dispatch_v21c_direct(list, d)
    })
    .unwrap_or(Err(DirectRefusal::ListClosed))
}

impl crate::draw::State {
    pub(crate) fn dispatch_v21c_direct(
        &mut self,
        list: &HostList,
        d: &Direct,
    ) -> Result<(), DirectRefusal> {
        let controls = controls();
        let views = d
            .views
            .get(..d.count as usize)
            .ok_or(DirectRefusal::TooManyViews)?;
        if d.len == 0 {
            return Err(DirectRefusal::Layout);
        }
        for view in views {
            if u32::from(view.at) >= d.len {
                return Err(DirectRefusal::Layout);
            }
        }

        let views_heap_this = d.heaps.views as This;
        let samplers_heap_this = d.heaps.samplers as This;
        if views_heap_this.is_null() || samplers_heap_this.is_null() {
            return Err(DirectRefusal::RecordFailed(
                "a descriptor heap pointer is null",
            ));
        }
        // V37 (`LARP_V37_SHAPE_CACHE`, off): a shape seen with the same heap
        // list skips the heaps' liveness look-ups; a new one reads the
        // published list, not the lock. The controls bypass the cache.
        let v37 = shape_cache_on() && {
            let takes = v37_takes(controls);
            if !takes {
                note_v37(V37Count::Bypassed);
            }
            takes
        };
        let v37_host = if v37 {
            crate::pipeline::host_pipeline(d.pipeline as This)
        } else {
            None
        };
        let shape = v37_host.map(|host| v37_shape(d, host));
        let live = |heap: This| match &shape {
            Some(s) => crate::descriptor::is_live_in_epoch(s.key.epoch, heap as usize),
            None => crate::descriptor::is_live_shader_heap(heap as usize),
        };
        if shape.as_ref().is_none_or(|s| s.hit.is_none())
            && (!live(views_heap_this) || !live(samplers_heap_this))
        {
            return Err(DirectRefusal::RecordFailed(
                "a descriptor heap is not a live shader heap",
            ));
        }
        let views_heap = crate::descriptor::heap(views_heap_this);
        let samplers_heap = crate::descriptor::heap(samplers_heap_this);
        if views_heap.samplers() || !samplers_heap.samplers() {
            return Err(DirectRefusal::RecordFailed("descriptor heap kind mismatch"));
        }
        let host_views = views_heap
            .host()
            .ok_or(DirectRefusal::RecordFailed("view heap has no host heap"))?;
        let host_samplers = samplers_heap
            .host()
            .ok_or(DirectRefusal::RecordFailed("sampler heap has no host heap"))?;
        let heap_key = std::ptr::from_ref(views_heap) as usize;

        // 1. Validate pipeline & resolve all fallible resources BEFORE touching `list.list`.
        PIPES.with_borrow_mut(|pipes| {
            let found = match (v37, v37_host, &shape) {
                (false, _, _) => Pipe::find(pipes, d.pipeline as usize, d.root_index),
                (true, Some(host), Some(s)) => match s.hit {
                    Some(i) => Lookup::Is(i),
                    None => {
                        let found =
                            Pipe::find_by_host(pipes, d.pipeline as usize, d.root_index, host);
                        if let Lookup::Is(i) = found {
                            SHAPES.with_borrow_mut(|c| c.put(s.key, i));
                        }
                        found
                    }
                },
                // V37 keys on the host pipeline: none ready yet.
                (true, _, _) => Lookup::Making,
            };
            let pipe = match found {
                Lookup::Is(i) => &pipes[i],
                Lookup::Making => return Err(DirectRefusal::PipelineMaking),
                Lookup::Odd(why) => return Err(DirectRefusal::PipelineOdd(why)),
            };

            let mut copies: [Option<Copy3>; DIRECT_VIEWS] = Default::default();
            let mut key = Key {
                heap: (heap_key, host_views.id()),
                len: d.len,
                views: Default::default(),
            };
            for (i, view) in views.iter().enumerate() {
                let copy = if v37 { v37_copy_of(view)? } else { copy_of(view)? };
                key.views[i] = (*view, copy.0.id());
                copies[i] = Some(copy);
            }

            let shifts_gpu = match pipe.spec.shifts_param {
                Some(param) => Some((
                    param,
                    host_views
                        .shifts_gpu()
                        .ok_or(DirectRefusal::RecordFailed("host heap has no shifts table"))?,
                )),
                None => None,
            };

            let table = direct_table(host_views, &key, views, &copies, controls)?;

            let list_len = (d.len as usize).max(pipe.spec.reach);
            let null_slot = host_views.title_null();
            let mut stack_words = [null_slot; 32];
            let mut heap_words = Vec::new();
            let list_words: &mut [u32] = if list_len <= stack_words.len() {
                &mut stack_words[..list_len]
            } else {
                heap_words.resize(list_len, null_slot);
                &mut heap_words[..]
            };
            for view in views {
                list_words[view.at as usize] = table.first + u32::from(view.at);
            }
            let (table_gpu_ptr, table_offset) = self
                .v21c_put_list(list, heap_key, host_views, list_words)
                .ok_or(DirectRefusal::RecordFailed(
                    "no scratch memory for table list",
                ))?;
            let list_word = (table_offset * 8) as u32;

            // 2. All fallible checks succeeded: record upkeep and D3D12 commands onto `list.list`.
            for ((copy, address, len), view) in copies.iter().flatten().zip(views) {
                let who = if view.unordered != 0 {
                    Who::TableUav
                } else {
                    Who::TableSrv
                };
                copy.refresh(list, *address, *len, Ask::sized(who, *len));
                if view.unordered != 0 && pipe.stores {
                    copy.gpu_writes(list, *address, *len);
                }
            }

            crate::cardzones::mark(list, pipe.pso.as_raw() as u64, || {
                std::borrow::Cow::Owned(pipe.name.clone())
            });

            self.v21c_prepare_bind(
                list,
                [d.heaps.views as usize, d.heaps.samplers as usize],
                [
                    Some(host_views.heap.clone()),
                    Some(host_samplers.heap.clone()),
                ],
                &pipe.pso,
                &pipe.root,
                &pipe.name,
            );

            let gpu_handle = windows::Win32::Graphics::Direct3D12::D3D12_GPU_DESCRIPTOR_HANDLE {
                ptr: table_gpu_ptr,
            };
            // SAFETY: `list` is an open host list with descriptor heaps and compute
            // root signature set by `v21c_prepare_bind`.
            unsafe {
                list.list
                    .SetComputeRootDescriptorTable(pipe.spec.tables_param, gpu_handle);
            }
            if let Some((param, gpu)) = shifts_gpu {
                // SAFETY: `list` is an open host list with compute root signature set;
                // `table` keeps `_shifts` alive for the list's lifetime.
                unsafe { list.list.SetComputeRootShaderResourceView(param, gpu) };
            }

            let mut words = [0u32; MOST_DWORDS];
            words[pipe.spec.place] = list_word;
            self.v21c_hold_table(table);

            // V21b's comparator, when this is its second run: the outputs are
            // poisoned first, so a recorded pass that does not write them cannot
            // pass for one that does (the first run, larp's path, already wrote
            // the right bytes into the same buffers).
            let compare = crate::v21b::on() && crate::v21b::active_run().is_some();
            if compare {
                let started = Instant::now();
                for ((copy, address, len), view) in copies.iter().flatten().zip(views) {
                    if view.unordered != 0 {
                        poison(list, copy, *address, *len);
                    }
                }
                note_compare(started);
            }

            let [x, y, z] = d.groups;
            // SAFETY: `list` is an open host list with descriptor heaps, compute root
            // signature, pipeline state, and infrastructure SRVs bound above; `words`
            // covers `pipe.spec.dwords` dwords.
            unsafe {
                list.list.SetComputeRoot32BitConstants(
                    pipe.spec.param,
                    pipe.spec.dwords as u32,
                    words.as_ptr().cast(),
                    0,
                );
                list.list.Dispatch(x, y, z);
            }
            // +1 on the host list's dispatch account: reported as `lost` by
            // `clear`/`drop` if the list is never submitted (porto#616, the
            // real lost counter).
            list.v21c_dispatches.record();
            LANDED.with(|l| l.set(true));
            if compare {
                let started = Instant::now();
                // The views as the title's table holds them, in slot order, as
                // larp's path hands them to the capture: the real outputs, not
                // what a control bound in their place.
                let mut records: Vec<(u16, crate::descriptor::View)> = views
                    .iter()
                    .filter_map(|v| record_of(v).ok().map(|r| (v.at, r)))
                    .collect();
                records.sort_by_key(|(at, _)| *at);
                crate::v21b_readback::capture_after(
                    list,
                    || records.into_iter().map(|(_, r)| r).collect(),
                    &[],
                    None,
                    crate::v21b::Call::Dispatch,
                );
                note_compare(started);
            }
            Ok(())
        })
    }
}

/// The byte V21b's compare writes over a recorded pass's outputs before it runs.
const POISON_BYTE: u8 = 0xA5;

/// The most bytes poisoned per output: V21b's readback cap
/// (`v21b_readback::V21B_MAX_READBACK_BYTES`), so every byte it compares is poisoned.
const POISON_MOST: u64 = 4 * 1024 * 1024;

/// An upload buffer of [`POISON_MOST`] poison bytes, made once, on the first
/// compared call, and kept for the process (lists in flight copy from it).
struct PoisonSource(ID3D12Resource);

// SAFETY: D3D12 resources are free-threaded; the buffer is written once, before
// it is shared, and only read (as a copy source) afterwards.
unsafe impl Send for PoisonSource {}
// SAFETY: as above.
unsafe impl Sync for PoisonSource {}

fn poison_source() -> Option<&'static ID3D12Resource> {
    static SOURCE: OnceLock<Option<PoisonSource>> = OnceLock::new();
    SOURCE
        .get_or_init(|| {
            let host = crate::host::host()?;
            let heap = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_UPLOAD,
                ..Default::default()
            };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: POISON_MOST,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_UNKNOWN,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            };
            let mut out: Option<ID3D12Resource> = None;
            // SAFETY: a plain committed upload buffer on the live host device.
            unsafe {
                host.device
                    .CreateCommittedResource(
                        &heap,
                        D3D12_HEAP_FLAG_NONE,
                        &desc,
                        D3D12_RESOURCE_STATE_GENERIC_READ,
                        None,
                        &mut out,
                    )
                    .ok()?;
            }
            let buffer = out?;
            let mut data = std::ptr::null_mut();
            // SAFETY: an upload buffer, mapped whole for writing, then unmapped.
            unsafe {
                buffer.Map(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }), Some(&mut data)).ok()?;
                if data.is_null() {
                    return None;
                }
                std::ptr::write_bytes(data.cast::<u8>(), POISON_BYTE, POISON_MOST as usize);
                buffer.Unmap(0, None);
            }
            Some(PoisonSource(buffer))
        })
        .as_ref()
        .map(|s| &s.0)
}

/// Records a copy of poison bytes over the output `address..address + len` of
/// `copy` on `list`, between the waits larp's own copies use.
fn poison(list: &HostList, copy: &Shadow, address: u64, len: u64) {
    let Some(source) = poison_source() else {
        tracing::warn!("V21c direct: no poison buffer; the compare's outputs are not poisoned");
        return;
    };
    let Some(offset) = copy.offset_in(address) else {
        return;
    };
    let len = len.min(POISON_MOST).min(copy.left(address));
    if len == 0 {
        return;
    }
    crate::barriers::wait(list, crate::barriers::Wait::CopyBefore);
    // SAFETY: an open host list; live buffers; `offset + len` is inside `copy`
    // (`left`) and `len` inside the source (`POISON_MOST`).
    unsafe { list.list.CopyBufferRegion(&copy.buffer, offset, source, 0, len) };
    crate::barriers::wait(list, crate::barriers::Wait::CopyAfter);
}

thread_local! {
    /// Nanoseconds the comparator's own work (poison, capture) took inside the
    /// current recorded call, so the recorder's cost per call leaves it out.
    static COMPARE_NS: Cell<u64> = const { Cell::new(0) };
}

fn note_compare(started: Instant) {
    let ns = started.elapsed().as_nanos() as u64;
    COMPARE_NS.with(|c| c.set(c.get().saturating_add(ns)));
}

/// Takes (and zeroes) this thread's comparator time since the last take.
pub fn take_compare_ns() -> u64 {
    COMPARE_NS.with(|c| c.replace(0))
}

#[derive(Default)]
struct Stats {
    recorded: u64,
    fallback: u64,
    lost: u64,
    refused: BTreeMap<&'static str, u64>,
    direct_ns: Vec<u64>,
    original_ns: Vec<u64>,
}

static STATS: Mutex<Stats> = Mutex::new(Stats {
    recorded: 0,
    fallback: 0,
    lost: 0,
    refused: BTreeMap::new(),
    direct_ns: Vec::new(),
    original_ns: Vec::new(),
});

static HAS_ACTIVITY: AtomicBool = AtomicBool::new(false);

pub fn note_recorded(elapsed_ns: u64) {
    HAS_ACTIVITY.store(true, Ordering::Relaxed);
    let mut s = STATS.lock().unwrap_or_else(|e| e.into_inner());
    s.recorded += 1;
    if s.direct_ns.len() < MAX_SAMPLES {
        s.direct_ns.push(elapsed_ns);
    }
}

pub fn note_original(elapsed_ns: u64) {
    HAS_ACTIVITY.store(true, Ordering::Relaxed);
    let mut s = STATS.lock().unwrap_or_else(|e| e.into_inner());
    if s.original_ns.len() < MAX_SAMPLES {
        s.original_ns.push(elapsed_ns);
    }
}

/// Counts a call the recorder did not record: [`DirectRefusal::Lost`] as
/// `lost`, any other refusal as `fallback` under its name.
pub fn note_refused(why: DirectRefusal) {
    HAS_ACTIVITY.store(true, Ordering::Relaxed);
    let mut s = STATS.lock().unwrap_or_else(|e| e.into_inner());
    if why == DirectRefusal::Lost {
        s.lost += 1;
        return;
    }
    s.fallback += 1;
    *s.refused.entry(why.name()).or_default() += 1;
}

/// Adds `n` V21c dispatches that were recorded onto a host list whose
/// recording never reached the GPU to the window's `lost` counter. The
/// single-event [`DirectRefusal::Lost`] path ([`note_refused`]) is unchanged.
pub fn note_lost(n: u64) {
    if n == 0 {
        return;
    }
    HAS_ACTIVITY.store(true, Ordering::Relaxed);
    STATS.lock().unwrap_or_else(|e| e.into_inner()).lost += n;
}

pub fn has_activity() -> bool {
    HAS_ACTIVITY.load(Ordering::Relaxed)
}

/// Three-stage dispatch accounting for one host list, so a dispatch recorded
/// onto a list that is never handed to the card reports as `lost`.
///
/// - [`Dispatches::record`]: the recorder emitted a `Dispatch` onto the list.
/// - [`Dispatches::submit`]: `Host::submit` handed the list to the card; every
///   dispatch recorded so far is marked submitted. Called again only after a
///   reset, so a snapshot is enough.
/// - [`Dispatches::take_and_report`]: at `HostList::clear` (reset/release) and
///   at the list's drop, any dispatch recorded but never submitted is reported
///   as `lost` and the counters reset.
///
/// This is the real `lost` counter: a list the title resets without submitting,
/// or a detached list dropped with its queue (a `Held::Run` freed), reports its
/// unsubmitted dispatches, so `lost = 0` is evidence, not a test that cannot
/// fail. The single-writer rule: one list is recorded by one title thread at a
/// time, so `record` and `submit` never race on a list; `Relaxed` atomics hold
/// because a list is read for `take_and_report` only after it is no longer
/// recorded into or submitted.
pub(crate) struct Dispatches {
    recorded: AtomicU64,
    submitted: AtomicU64,
}

impl Dispatches {
    pub(crate) const fn new() -> Self {
        Dispatches {
            recorded: AtomicU64::new(0),
            submitted: AtomicU64::new(0),
        }
    }

    /// +1 for a V21c `Dispatch` recorded onto the list.
    pub(crate) fn record(&self) {
        self.recorded.fetch_add(1, Ordering::Relaxed);
        crate::native_share::count!("V21c"); // porto: V41 native share's N (LARP_V41_NATIVE_ROW), moesuito-dev/porto#744.
    }

    /// Marks every dispatch recorded so far as handed to the card. A list is
    /// submitted at most once per reset (a submitted-again list is not run), so
    /// copying the current `recorded` is enough.
    pub(crate) fn submit(&self) {
        self.submitted.store(self.recorded.load(Ordering::Relaxed), Ordering::Relaxed);
    }

    /// Reports any dispatch recorded but never submitted as `lost`, then
    /// resets both counters. Idempotent: a second call after a reset reports
    /// nothing (the counters are already zero).
    pub(crate) fn take_and_report(&self) {
        let recorded = self.recorded.load(Ordering::Relaxed);
        let submitted = self.submitted.load(Ordering::Relaxed);
        let lost = recorded.saturating_sub(submitted);
        self.recorded.store(0, Ordering::Relaxed);
        self.submitted.store(0, Ordering::Relaxed);
        note_lost(lost);
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct SummaryUs {
    n: usize,
    mean: f64,
    median: f64,
    p95: f64,
}

fn summarize_ns(samples: &mut [u64]) -> SummaryUs {
    if samples.is_empty() {
        return SummaryUs {
            n: 0,
            mean: 0.0,
            median: 0.0,
            p95: 0.0,
        };
    }
    samples.sort_unstable();
    let n = samples.len();
    let sum: u128 = samples.iter().map(|&v| u128::from(v)).sum();
    let mean = (sum as f64 / n as f64) / 1000.0;
    let median = if n % 2 == 1 {
        samples[n / 2] as f64 / 1000.0
    } else {
        ((samples[n / 2 - 1] + samples[n / 2]) as f64 / 2.0) / 1000.0
    };
    let p95_idx = ((n - 1) * 95) / 100;
    let p95 = samples[p95_idx] as f64 / 1000.0;
    SummaryUs {
        n,
        mean,
        median,
        p95,
    }
}

/// Takes the current window's counters and formats a log line if any direct or
/// timed call occurred.
pub fn take_report_line() -> Option<String> {
    let mut s = {
        let mut guard = STATS.lock().unwrap_or_else(|e| e.into_inner());
        if guard.recorded == 0
            && guard.fallback == 0
            && guard.lost == 0
            && guard.direct_ns.is_empty()
            && guard.original_ns.is_empty()
        {
            return None;
        }
        std::mem::take(&mut *guard)
    };
    let d = summarize_ns(&mut s.direct_ns);
    let o = summarize_ns(&mut s.original_ns);
    let mode_str = match mode() {
        Some(Mode::Direct) => "direct",
        Some(Mode::Time) => "time",
        None => "off",
    };
    Some(format!(
        "V21c direct: mode={mode_str} recorded={} fallback={} lost={} \
         direct_us(n={}, mean={:.2}, median={:.2}, p95={:.2}) \
         original_us(n={}, mean={:.2}, median={:.2}, p95={:.2}) refused={:?}{}",
        s.recorded,
        s.fallback,
        s.lost,
        d.n,
        d.mean,
        d.median,
        d.p95,
        o.n,
        o.mean,
        o.median,
        o.p95,
        s.refused,
        V37.take_part(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    // (title address, table, pipeline state address), as the cache holds them.
    const CACHED: [(usize, u32, usize); 3] = [(0x10, 0, 0xa0), (0x20, 0, 0xb0), (0x20, 1, 0xc0)];

    #[test]
    fn a_hit_on_the_hosts_pipeline_state_is_used() {
        assert_eq!(pick(CACHED.into_iter(), 0x20, 0, Some(0xb0)), Pick::Is(1));
        assert_eq!(pick(CACHED.into_iter(), 0x20, 1, Some(0xc0)), Pick::Is(2));
    }

    #[test]
    fn a_hit_on_another_pipeline_state_at_the_same_address_is_stale() {
        // The title released the pipeline at 0x20 and made another there: same title address
        // and table, another host pipeline state. A title-and-table match alone would hit.
        assert_eq!(pick(CACHED.into_iter(), 0x20, 0, Some(0xd0)), Pick::Stale(1));
        assert_eq!(pick(CACHED.into_iter(), 0x10, 0, Some(0xa1)), Pick::Stale(0));
    }

    #[test]
    fn a_stale_entry_does_not_move_the_others() {
        // Stale names the entry to rebuild in place: it answers an index, and removes nothing.
        let mut cached = CACHED;
        let Pick::Stale(at) = pick(cached.into_iter(), 0x20, 0, Some(0xd0)) else {
            panic!("expected a stale entry");
        };
        cached[at].2 = 0xd0;
        assert_eq!(pick(cached.into_iter(), 0x20, 0, Some(0xd0)), Pick::Is(1));
        assert_eq!(pick(cached.into_iter(), 0x20, 1, Some(0xc0)), Pick::Is(2));
        assert_eq!(pick(cached.into_iter(), 0x10, 0, Some(0xa0)), Pick::Is(0));
    }

    #[test]
    fn an_address_or_table_not_cached_is_new() {
        assert_eq!(pick(CACHED.into_iter(), 0x30, 0, Some(0xe0)), Pick::New);
        assert_eq!(pick(CACHED.into_iter(), 0x10, 1, Some(0xa0)), Pick::New);
        assert_eq!(pick(std::iter::empty(), 0x10, 0, Some(0xa0)), Pick::New);
    }

    #[test]
    fn a_pipeline_the_host_has_not_made_is_making() {
        assert_eq!(pick(CACHED.into_iter(), 0x20, 0, None), Pick::Making);
        assert_eq!(pick(CACHED.into_iter(), 0x30, 0, None), Pick::Making);
        assert_eq!(pick(std::iter::empty(), 0x10, 0, None), Pick::Making);
    }

    #[test]
    fn an_ok_without_a_landed_dispatch_is_lost() {
        assert_eq!(checked_with(Ok(()), true), Ok(()));
        assert_eq!(checked_with(Ok(()), false), Err(DirectRefusal::Lost));
        assert_eq!(
            checked_with(Err(DirectRefusal::ListClosed), false),
            Err(DirectRefusal::ListClosed)
        );
        assert_eq!(
            checked_with(Err(DirectRefusal::Layout), true),
            Err(DirectRefusal::Layout)
        );
    }

    #[test]
    fn a_thread_starts_with_nothing_landed() {
        assert!(!std::thread::spawn(landed).join().unwrap());
    }

    #[test]
    fn a_lost_call_shows_on_the_report_line() {
        let _guard = stats_lock();
        let _ = take_report_line();
        note_refused(DirectRefusal::Lost);
        let line = take_report_line().expect("a lost call is activity");
        assert!(line.contains("lost=1"), "{line}");
        assert!(line.contains("recorded=0"), "{line}");
        assert!(line.contains("fallback=0"), "{line}");
    }

    /// Serializes the tests that read or write `STATS`: the global counter is
    /// shared by every test of the process.
    fn stats_lock() -> std::sync::MutexGuard<'static, ()> {
        static STATS_TESTS: std::sync::Mutex<()> = std::sync::Mutex::new(());
        STATS_TESTS.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[test]
    fn a_lost_dispatch_reports_into_the_window() {
        let _guard = stats_lock();
        let _ = take_report_line();
        // Nothing lost is not activity and changes nothing.
        note_lost(0);
        assert_eq!(take_report_line(), None);
        note_lost(7);
        let line = take_report_line().expect("lost dispatches are activity");
        assert!(line.contains("lost=7"), "{line}");
        assert!(line.contains("recorded=0"), "{line}");
        assert!(line.contains("fallback=0"), "{line}");
    }

    /// The three-stage account: record 3, submit 0, take → 3 lost. This is the
    /// "record 3, submit 0, clear, lost = 3" test the follow-up's reviewer
    /// asked for, so a break between recording and reporting fails a test.
    #[test]
    fn recorded_but_never_submitted_dispatches_are_lost() {
        let _guard = stats_lock();
        let _ = take_report_line();
        let d = Dispatches::new();
        d.record();
        d.record();
        d.record();
        d.take_and_report();
        let line = take_report_line().expect("unsubmitted dispatches are activity");
        assert!(line.contains("lost=3"), "{line}");
    }

    /// A list whose dispatches were all submitted reports nothing at clear.
    #[test]
    fn submitted_dispatches_are_not_lost() {
        let _guard = stats_lock();
        let _ = take_report_line();
        let d = Dispatches::new();
        d.record();
        d.record();
        d.submit();
        d.take_and_report();
        assert_eq!(take_report_line(), None);
    }

    /// A take reset is idempotent: a second clear after a reset reports nothing.
    #[test]
    fn take_and_report_is_idempotent() {
        let _guard = stats_lock();
        let _ = take_report_line();
        let d = Dispatches::new();
        d.record();
        d.take_and_report();
        let line = take_report_line().expect("one unsubmitted dispatch is activity");
        assert!(line.contains("lost=1"), "{line}");
        d.take_and_report();
        assert_eq!(take_report_line(), None);
    }

    fn good_parts() -> PipeParts {
        PipeParts {
            compute: true,
            stages: 1,
            quad: false,
            words: vec![(RootType::Table, 0, 1)],
            user_data: Some((0, 4)),
            root_srvs: vec![(SLOT_TABLES, 1), (SLOT_SHIFTS, 3)],
            root_cbvs: 0,
            root_uavs: 0,
            lists: true,
            memory: false,
            structures: false,
            walks_listed: false,
            heap_structures: false,
            has_half_views: false,
            tables: vec![TableCheck {
                slot: 0,
                indexed_empty: true,
                has_cbv: false,
                half_dwords_empty: true,
                named_len: 2,
            }],
            is_builder_or_skipped: false,
        }
    }

    #[test]
    fn mode_defaults_to_direct_and_controls_default_off() {
        // On by default (class C, 2026-12-08): unset and empty are `direct`.
        assert_eq!(parse_mode(None), Some(Mode::Direct));
        assert_eq!(parse_mode(Some(OsStr::new(""))), Some(Mode::Direct));
        assert_eq!(parse_mode(Some(OsStr::new("  "))), Some(Mode::Direct));
        // Only an explicit off turns it off.
        for off in ["0", " 0 ", "off", "OFF", "false", "False"] {
            assert_eq!(parse_mode(Some(OsStr::new(off))), None, "{off:?}");
        }
        // The explicit values keep their meaning.
        for direct in ["direct", "DIRECT", "1", "on", "true"] {
            assert_eq!(
                parse_mode(Some(OsStr::new(direct))),
                Some(Mode::Direct),
                "{direct:?}"
            );
        }
        assert_eq!(parse_mode(Some(OsStr::new("time"))), Some(Mode::Time));
        assert_eq!(parse_mode(Some(OsStr::new("TIME"))), Some(Mode::Time));
        // An unknown value stays off, as before.
        assert_eq!(parse_mode(Some(OsStr::new("invalid"))), None);

        assert_eq!(parse_controls(None), Controls::default());
        assert_eq!(
            parse_controls(Some(OsStr::new("wrong-output, new-tables"))),
            Controls {
                wrong_output: true,
                new_tables: true,
            }
        );
        assert_eq!(
            parse_controls(Some(OsStr::new("unknown"))),
            Controls::default()
        );
    }

    #[test]
    fn pipe_spec_accepts_valid_with_slot_tables_and_optional_shifts() {
        let spec = PipeSpec::check(&good_parts(), 0).expect("valid compute pipe");
        assert_eq!(spec.param, 0);
        assert_eq!(spec.dwords, 4);
        assert_eq!(spec.place, 1);
        assert_eq!(spec.tables_param, 1);
        assert_eq!(spec.shifts_param, Some(3));
        assert_eq!(spec.reach, 2);

        let mut no_shifts = good_parts();
        no_shifts.root_srvs = vec![(SLOT_TABLES, 1)];
        no_shifts.tables[0].named_len = 5;
        let spec2 = PipeSpec::check(&no_shifts, 0).expect("valid without SLOT_SHIFTS");
        assert_eq!(spec2.tables_param, 1);
        assert_eq!(spec2.shifts_param, None);
        assert_eq!(spec2.reach, 5);
    }

    #[test]
    fn pipe_spec_refuses_odd_shapes() {
        let mut p = good_parts();
        p.stages = 2;
        assert!(PipeSpec::check(&p, 0).is_err());

        let mut p = good_parts();
        p.compute = false;
        assert!(PipeSpec::check(&p, 0).is_err());

        let mut p = good_parts();
        p.quad = true;
        assert!(PipeSpec::check(&p, 0).is_err());

        let mut p = good_parts();
        p.is_builder_or_skipped = true;
        assert!(PipeSpec::check(&p, 0).is_err());

        let mut p = good_parts();
        p.root_cbvs = 1;
        assert!(PipeSpec::check(&p, 0).is_err());

        let mut p = good_parts();
        p.root_uavs = 1;
        assert!(PipeSpec::check(&p, 0).is_err());

        let mut p = good_parts();
        p.memory = true;
        assert!(PipeSpec::check(&p, 0).is_err());

        let mut p = good_parts();
        p.structures = true;
        assert!(PipeSpec::check(&p, 0).is_err());

        let mut p = good_parts();
        p.has_half_views = true;
        assert!(PipeSpec::check(&p, 0).is_err());

        let mut p = good_parts();
        p.user_data = Some((0, (MOST_DWORDS + 1) as u32));
        assert!(PipeSpec::check(&p, 0).is_err());

        let mut p = good_parts();
        p.words = vec![(RootType::Table, 1, 0)];
        assert!(PipeSpec::check(&p, 0).is_err());

        let mut p = good_parts();
        p.words = vec![(RootType::Table, 0, 4)];
        assert!(PipeSpec::check(&p, 0).is_err());

        let mut p = good_parts();
        p.tables[0].has_cbv = true;
        assert!(PipeSpec::check(&p, 0).is_err());

        let mut p = good_parts();
        p.tables[0].indexed_empty = false;
        assert!(PipeSpec::check(&p, 0).is_err());

        let mut p = good_parts();
        p.root_srvs.push((larp_shader::emit::SLOT_STRIDES, 2));
        assert!(PipeSpec::check(&p, 0).is_err());

        let mut p = good_parts();
        p.root_srvs.push((0, 9));
        assert!(PipeSpec::check(&p, 0).is_err());

        let mut p = good_parts();
        p.lists = false;
        assert!(PipeSpec::check(&p, 0).is_err());

        let mut p = good_parts();
        p.root_srvs = vec![(SLOT_SHIFTS, 3)];
        assert!(PipeSpec::check(&p, 0).is_err());
    }

    #[test]
    fn tables_cache_hits_evicts_same_views_and_caps_at_most_tables() {
        let mk_key = |view_id: u32, copy_id: u64| {
            let mut views = [(DirectView::default(), 0); DIRECT_VIEWS];
            views[0] = (
                DirectView {
                    at: 0,
                    unordered: 1,
                    words: [1, view_id, 1],
                },
                copy_id,
            );
            Key {
                heap: (0x1000, 1),
                len: 1,
                views,
            }
        };

        let mut cache: Tables<u32> = Tables::new();
        let k1 = mk_key(1, 100);
        let k1_remade = mk_key(1, 200);
        cache.put(k1, Arc::new(10));
        assert_eq!(cache.get(&k1).as_deref(), Some(&10));

        // Same view words with a new buffer copy id evicts the stale table.
        cache.put(k1_remade, Arc::new(20));
        assert!(cache.get(&k1).is_none());
        assert_eq!(cache.get(&k1_remade).as_deref(), Some(&20));

        for i in 2..=(MOST_TABLES as u32 + 5) {
            cache.put(mk_key(i, u64::from(i)), Arc::new(i));
        }
        assert_eq!(cache.0.len(), MOST_TABLES);
        assert!(cache.get(&k1_remade).is_none());
    }

    #[test]
    fn wrong_output_control_nulls_every_uav() {
        let views = [
            DirectView {
                at: 0,
                unordered: 0,
                words: [1, 1, 1],
            },
            DirectView {
                at: 1,
                unordered: 1,
                words: [1, 2, 1],
            },
            DirectView {
                at: 2,
                unordered: 1,
                words: [1, 3, 1],
            },
        ];
        assert!(!should_write_null_for_wrong_output(&views, 0, true));
        assert!(should_write_null_for_wrong_output(&views, 1, true));
        assert!(should_write_null_for_wrong_output(&views, 2, true));
        assert!(!should_write_null_for_wrong_output(&views, 2, false));

        let single_uav = [
            DirectView {
                at: 0,
                unordered: 0,
                words: [1, 1, 1],
            },
            DirectView {
                at: 1,
                unordered: 1,
                words: [1, 2, 1],
            },
        ];
        assert!(!should_write_null_for_wrong_output(&single_uav, 0, true));
        assert!(should_write_null_for_wrong_output(&single_uav, 1, true));
        assert!(!should_write_null_for_wrong_output(&single_uav, 1, false));
    }

    #[test]
    fn summarize_ns_computes_mean_median_and_p95() {
        let mut samples = vec![50_000, 10_000, 30_000, 20_000, 40_000];
        let s = summarize_ns(&mut samples);
        assert_eq!(s.n, 5);
        assert!((s.mean - 30.0).abs() < 1e-6);
        assert!((s.median - 30.0).abs() < 1e-6);
        assert!((s.p95 - 40.0).abs() < 1e-6);

        let empty = summarize_ns(&mut []);
        assert_eq!(empty.n, 0);
        assert_eq!(empty.mean, 0.0);
    }

    // --- V37: the shape cache ---

    fn shape_key() -> ShapeKey {
        ShapeKey {
            title: 0x1000,
            pso: 0x2000,
            table: 3,
            views_heap: 0x3000,
            samplers_heap: 0x4000,
            len: 8,
            epoch: 0x5000,
        }
    }

    #[test]
    fn v37_switch_is_off_unless_set() {
        assert!(!parse_shape_switch(None));
        assert!(!parse_shape_switch(Some("")));
        assert!(!parse_shape_switch(Some("0")));
        assert!(!parse_shape_switch(Some("off")));
        assert!(parse_shape_switch(Some("1")));
        assert!(parse_shape_switch(Some(" On ")));
        assert!(parse_shape_switch(Some("TRUE")));
    }

    #[test]
    fn v37_the_controls_bypass_the_cache() {
        assert!(v37_takes(Controls::default()));
        assert!(!v37_takes(Controls {
            new_tables: true,
            wrong_output: false
        }));
        assert!(!v37_takes(Controls {
            new_tables: false,
            wrong_output: true
        }));
    }

    #[test]
    fn v37_a_seen_shape_hits_and_comes_first() {
        let mut shapes = Shapes::new();
        let a = shape_key();
        let b = ShapeKey { table: 4, ..a };
        assert_eq!(shapes.get(&a), Err(ShapeMiss::New));
        shapes.put(a, 0);
        shapes.put(b, 1);
        assert_eq!(shapes.get(&a), Ok(0));
        assert_eq!(shapes.0[0].0, a);
        assert_eq!(shapes.get(&b), Ok(1));
    }

    #[test]
    fn v37_a_heap_made_or_dropped_misses_the_shape() {
        let mut shapes = Shapes::new();
        let a = shape_key();
        shapes.put(a, 0);
        let after = ShapeKey { epoch: 0x5100, ..a };
        assert_eq!(shapes.get(&after), Err(ShapeMiss::Heaps));
        // The new list replaces the old one's entry.
        shapes.put(after, 0);
        assert_eq!(shapes.0.len(), 1);
        assert_eq!(shapes.get(&a), Err(ShapeMiss::Heaps));
    }

    #[test]
    fn v37_liveness_is_read_in_the_list_the_shape_names() {
        let list: &'static Vec<(u64, u64, usize)> = Box::leak(Box::new(vec![(0, 64, 0x3000)]));
        let epoch = std::ptr::from_ref(list) as usize;
        assert!(crate::descriptor::is_live_in_epoch(epoch, 0x3000));
        assert!(!crate::descriptor::is_live_in_epoch(epoch, 0x4000));
        assert!(!crate::descriptor::is_live_in_epoch(0, 0x3000));
    }

    #[test]
    fn v37_a_pipeline_remade_at_the_same_address_is_never_the_old_one() {
        let mut shapes = Shapes::new();
        let a = shape_key();
        shapes.put(a, 0);
        let remade = ShapeKey { pso: 0x2100, ..a };
        assert_eq!(shapes.get(&remade), Err(ShapeMiss::Remade));

        // The kept pipelines: (title pipeline, table, host pipeline). V37's
        // `find_by_host` decides with larp#95's `pick`, given the host's pipeline.
        let seen = [(0x1000, 3, 0x2000), (0x1000, 4, 0x2000)];
        assert_eq!(pick(seen.into_iter(), 0x1000, 3, Some(0x2000)), Pick::Is(0));
        assert_eq!(pick(seen.into_iter(), 0x1000, 3, Some(0x2100)), Pick::Stale(0));
        assert_eq!(pick(seen.into_iter(), 0x1100, 3, Some(0x2000)), Pick::New);

        // Replacing the pipeline lets go of the shapes that named it.
        shapes.put(ShapeKey { table: 4, ..a }, 1);
        shapes.drop_pipe(0);
        assert_eq!(shapes.0.len(), 1);
        assert_eq!(shapes.0[0].1, 1);
    }

    #[test]
    fn v37_shapes_are_capped() {
        let mut shapes = Shapes::new();
        for n in 0..(MOST_SHAPES as u32 + 5) {
            shapes.put(ShapeKey { table: n, ..shape_key() }, n as usize);
        }
        assert_eq!(shapes.0.len(), MOST_SHAPES);
        assert_eq!(
            shapes.get(&ShapeKey {
                table: 0,
                ..shape_key()
            }),
            Err(ShapeMiss::New)
        );
    }

    #[test]
    fn v37_record_kinds_say_how_long_they_stand() {
        use crate::descriptor::{v37_stands, V37Stands};
        assert_eq!(v37_stands(5), V37Stands::WhileNoEntryMoves);
        assert_eq!(v37_stands(1 << 30 | 5), V37Stands::Always);
        assert_eq!(v37_stands(2 << 30 | 5), V37Stands::Always);
        assert_eq!(v37_stands(3 << 30 | 5), V37Stands::NotKept);
    }

    #[test]
    fn v37_a_table_entry_moved_looks_its_view_up_again() {
        use crate::descriptor::V37Stands;
        let never = || -> bool { panic!("no copy changed: not asked") };
        assert_eq!(memo_stands(V37Stands::WhileNoEntryMoves, 4, 4, 9, 9, never), Ok(()));
        assert_eq!(
            memo_stands(V37Stands::WhileNoEntryMoves, 4, 5, 9, 9, never),
            Err(ViewMiss::Moved)
        );
        // A constant or placed view is named whole by its words.
        assert_eq!(memo_stands(V37Stands::Always, 4, 5, 9, 9, never), Ok(()));
    }

    #[test]
    fn v37_a_host_copy_remade_under_a_view_looks_it_up_again() {
        use crate::descriptor::V37Stands;
        assert_eq!(
            memo_stands(V37Stands::Always, 0, 0, 9, 10, || true),
            Err(ViewMiss::Copy)
        );
        // A change elsewhere leaves it standing.
        assert_eq!(memo_stands(V37Stands::Always, 0, 0, 9, 10, || false), Ok(()));
    }

    #[test]
    fn v37_the_report_part_names_every_count() {
        let mut n = [0u64; V37_COUNTS];
        n[V37Count::ShapeHit as usize] = 7;
        n[V37Count::ViewCopy as usize] = 2;
        n[V37Count::Bypassed as usize] = 1;
        let line = format_v37_part(&n);
        assert!(line.contains("shape(hit=7 new=0 heaps=0 remade=0)"));
        assert!(line.contains("copy=2"));
        assert!(line.ends_with("bypassed=1"));
        assert_eq!(V37Count::Bypassed as usize, V37_COUNTS - 1);
    }
}
