//! The decoder of the compute state (piece P03, part of N2; porto#472).
//!
//! Both compute-state flushes — `gfx_compute_flush_state` on the graphics context and
//! `gfx_compute_flush_state_alt` on the async compute context (E2d §1) — read the bound compute
//! program through `[context+0x10]`. From the program they take the pipeline state at
//! `[program+0x120]`, with no key or cache lookup, and the root signature at `[program+0x118]`,
//! and then the four table groups, the root SRVs, the root UAVs and the root constants (E2d §3,
//! §5). From porto `docs/re/E02d-compute-flush.md`; offsets are those of build 1.0.2.1, kept as
//! data in [`Layout`].
//!
//! The two contexts differ in the fields above their holder: the async compute context's sit
//! `0x480` below the graphics context's — the table-override handles and the root constants — and
//! the fields below it — the flat slot arrays, the root SRV and the root UAV arrays — keep the
//! same offset (E2d §3). The cached table handles are the exception: the graphics compute flush
//! keeps its own at `ctx+0x479e0`, while the async one shares the graphics draw's slot at
//! `ctx+0x31d00` (`ctx+0x32180` in the draw), so it is not the `0x480` shift (E2d §3). A
//! [`Layout`] keeps every offset as data and is marked with the context it belongs to ([`Graphics`]
//! or [`Async`]), so the two are different types and cannot be mixed. This is not
//! `crate::root_bindings::Layout`, which models the graphics draw's own root bindings, read at
//! other offsets: the draw's root SRVs sit at `ctx+0xda40`, its constants at `ctx+0x47a48` and its
//! table cache at `ctx+0x32180`, while a compute flush reads `ctx+0xdac0`, `ctx+0x475a0` and
//! `ctx+0x479e0`.
//!
//! A program whose kind — bits `56..57` of `[program+0x50]` — is `2` keeps no plain compute
//! pipeline at `[program+0x120]`: its build and release treat `[program+0x120..0x138]` as four
//! objects, and the graphics-side flush skips the PSO for it (E2d §5, §8). Such a program is an
//! [`Error::ProgramKind`], so its dispatch stays on the fallback.
//!
//! The table and root-view shapes ([`Table`], [`Slot`], [`Holds`], [`RootView`],
//! [`RootConstants`], [`Flat`]) are the graphics root-bindings piece's, reused here because a
//! compute flush builds the same tables from the same flat slot arrays, only at the compute
//! context's offsets. The context window holds the context's own bytes; the bound program, its
//! table layout records and the view objects a slot names lie outside it and come through
//! [`Fetch`]. A field past the window, a program that was not fetched, or a layout this decoder
//! does not understand is an [`Error`], never a default: the dispatch stays on the fallback.
//!
//! A root signature different from the one the context last bound — the cache at `context+0x32150`
//! (graphics) or `+0x31cd0` (async) — makes the flush OR `0x70` into the dirty word's byte 4 (bits
//! `36..38`), so every root binding goes out (E2d §3 step 3).
//!
//! The flat slot arrays, their inline counts, the null descriptors, the layout record's format and
//! the caps are V5's (`crates/victory-loader/src/v5_context.rs`) and the V6 note's
//! (`docs/re/V6-recording-note.md` §4.2), as in the graphics root-bindings piece: V5's `FLAT`,
//! `MAX_ROOT_VIEWS` and `MAX_CONSTANTS`.

use std::marker::PhantomData;

use porto_types::GameAddress;

use crate::input_assembly::{Fetch, Unfetched, Window, fetch};
use crate::reader::ShortRead;
use crate::root_bindings::{
    Flat, RootConstants, RootView, Slot, SlotKind, Table, TableSource, holds,
};

/// The per-stage table bits (E2d §2, mask `0x1011`), shifted by the group.
pub const STAGE_BITS: u64 = 0x1011;
/// Bit 17: re-bind each group's cached table when its own bits are clear (E2d §2; the graphics
/// draw's half uses bit 16).
pub const REBIND_DIRTY: u64 = 1 << 17;
/// Bit 36: the root SRVs (`+0xdac0`, `0x158`).
pub const ROOT_SRV_DIRTY: u64 = 1 << 36;
/// Bit 37: the root UAVs (`+0xdb00`, `0x168`).
pub const ROOT_UAV_DIRTY: u64 = 1 << 37;
/// Bit 38: the root 32-bit constants (`+0x47120` / `+0x475a0`, `0x138`).
pub const ROOT_CONSTANTS_DIRTY: u64 = 1 << 38;

/// The descriptor-table groups a program has (E2d §3).
pub const STAGES: usize = 4;

/// The root views of each kind a compute context has room for (E2d §8: four addresses at
/// `+0xdac0..0xdadf` / `+0xdb00..0xdb1f`; V5's `MAX_ROOT_VIEWS`).
const MAX_ROOT_VIEWS: u8 = 4;
/// The root 32-bit constants a compute context has room for (V5's `MAX_CONSTANTS`).
const MAX_CONSTANTS: u8 = 64;

/// Bits `56..57` of `[program+0x50]`: the program kind (E2d §5).
const KIND_SHIFT: u32 = 56;
const KIND_BITS: u64 = 0x3;
/// Kind `2`: no plain compute pipeline at `[program+0x120]` (E2d §5, §8).
const KIND_UNPLAIN: u64 = 2;

/// The context a compute-state flush runs on (E2d §1). It marks a [`Layout`], so the graphics
/// context's layout and the async compute context's are different types and cannot be mixed.
pub trait Context {}

/// The graphics context, whose compute state `gfx_compute_flush_state` reads (E2d §1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Graphics {}

/// The async compute context, whose compute state `gfx_compute_flush_state_alt` reads (E2d §1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Async {}

impl Context for Graphics {}
impl Context for Async {}

/// Where the fields are: in the context, and in the bound compute program. Marked with the context
/// it belongs to, so the two layouts are not interchangeable: [`decode`] takes a `Layout<C>`, and
/// the two constants can never be passed for one another. The marker keeps the two layouts apart,
/// not the bytes they are applied to — [`decode`] takes an untyped [`Window`], so the caller
/// pairs a context's bytes with the layout for that same context.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout<C: Context> {
    /// The context's bytes a decode needs, `[start, end)`: every field below that is in the
    /// context lies in it.
    pub window: (usize, usize),
    /// `context+0x10`: the bound compute program pointer (`u64`).
    pub program: usize,
    /// `context+0x32160` / `+0x31ce0`, per group: the table override GPU handles (`4 × u64`).
    /// When set, a handle is used as it is, with no allocation or fill.
    pub table_override: usize,
    /// `context+0x479e0` / `+0x31d00`, per group: the cached table GPU handles (`4 × u64`).
    pub table_cache: usize,
    /// `context+0x32150` / `+0x31cd0`: the last root signature the flush bound with `0x108`. A
    /// `[program+0x118]` that differs from it sets bits `36..38` (E2d §3 step 3).
    pub root_signature_cache: usize,
    /// `context+0xdac0`: the root SRV addresses.
    pub root_srv: usize,
    /// `context+0xdb00`: the root UAV addresses.
    pub root_uav: usize,
    /// `context+0x475a0` / `+0x47120`: the root 32-bit constants. The cap ([`MAX_CONSTANTS`]) and
    /// the window both bound them, and a `constants_count` past either is an [`Error`], never a
    /// default.
    pub constants: usize,
    /// The flat SRV slot array (E2b §5, read by `desc_fill_table_compute`).
    pub srv: Flat,
    /// The flat UAV slot array (E2b §5: group 2, `ctx+0x39c0`, 880 × 8 B; no inline counts).
    pub uav: Flat,
    /// The flat CBV slot array.
    pub cbv: Flat,
    /// In the program: the word whose bits `56..57` are the kind (`u64`).
    pub kind: usize,
    /// In the program: the first byte of the record the rest of the fields are relative to.
    pub record: usize,
    /// How many bytes the record spans.
    pub record_len: usize,
    /// In the program: the per-group table layout pointers (`4 × u64`).
    pub table_layout: usize,
    /// In the program: the per-group root parameter indices (`4 × u8`, `0xff` unused).
    pub table_index: usize,
    /// In the program: the base root index of the root constants (`u8`).
    pub constants_index: usize,
    /// In the program: the dword count of the root constants (`u8`, `0` none).
    pub constants_count: usize,
    /// In the program: the base root index of the root SRVs (`u8`).
    pub srv_index: usize,
    /// In the program: the count of root SRVs (`u8`).
    pub srv_count: usize,
    /// In the program: the base root index of the root UAVs (`u8`).
    pub uav_index: usize,
    /// In the program: the count of root UAVs (`u8`).
    pub uav_count: usize,
    /// In the program: the `ID3D12RootSignature*` (`u64`).
    pub root_signature: usize,
    /// In the program: the `ID3D12PipelineState*` (`u64`), read directly.
    pub pso: usize,
    /// In a table layout record: the descriptor count (`u16`).
    pub layout_len: usize,
    /// In it: the SRV entry count (`u8`).
    pub layout_srvs: usize,
    /// In it: the UAV entry count (`u8`).
    pub layout_uavs: usize,
    /// In it: the CBV entry count (`u8`).
    pub layout_cbvs: usize,
    /// In it: where the entries begin (`u32` each).
    pub layout_entries: usize,
    marker: PhantomData<C>,
}

/// The graphics context's compute state, `gfx_compute_flush_state` (build 1.0.2.1; E2d §1, §3).
pub const GRAPHICS: Layout<Graphics> = Layout {
    window: (0x10, 0x47a00),
    program: 0x10,
    table_override: 0x32160,
    table_cache: 0x479e0,
    root_signature_cache: 0x32150,
    root_srv: 0xdac0,
    root_uav: 0xdb00,
    constants: 0x475a0,
    srv: Flat {
        objects: 0x40,
        count: 1840,
        inline: Some(0x6200),
        handle: 0x18,
        null: 0x75e_7540,
    },
    uav: Flat {
        objects: 0x39c0,
        count: 880,
        inline: None,
        handle: 0x18,
        null: 0x75e_7570,
    },
    cbv: Flat {
        objects: 0x5540,
        count: 408,
        inline: Some(0x70c0),
        handle: 0x38,
        null: 0x75e_7598,
    },
    kind: 0x50,
    record: 0xe8,
    record_len: 0x40,
    table_layout: 0xe8,
    table_index: 0x108,
    constants_index: 0x10e,
    constants_count: 0x10f,
    srv_index: 0x110,
    srv_count: 0x111,
    uav_index: 0x112,
    uav_count: 0x113,
    root_signature: 0x118,
    pso: 0x120,
    layout_len: 0x08,
    layout_srvs: 0x0b,
    layout_uavs: 0x0d,
    layout_cbvs: 0x0f,
    layout_entries: 0x18,
    marker: PhantomData,
};

/// The async compute context's compute state, `gfx_compute_flush_state_alt` (build 1.0.2.1; E2d
/// §1, §3). Above the holder it is [`GRAPHICS`] `0x480` lower; below it the two match. The window
/// ends [`MAX_CONSTANTS`] dwords past the constants, so the cap — not the window — is what bounds
/// a long constants list (E2d §3 step 8).
pub const ASYNC: Layout<Async> = Layout {
    window: (0x10, 0x47220),
    program: 0x10,
    table_override: 0x31ce0,
    table_cache: 0x31d00,
    root_signature_cache: 0x31cd0,
    root_srv: 0xdac0,
    root_uav: 0xdb00,
    constants: 0x47120,
    srv: Flat {
        objects: 0x40,
        count: 1840,
        inline: Some(0x6200),
        handle: 0x18,
        null: 0x75e_7540,
    },
    uav: Flat {
        objects: 0x39c0,
        count: 880,
        inline: None,
        handle: 0x18,
        null: 0x75e_7570,
    },
    cbv: Flat {
        objects: 0x5540,
        count: 408,
        inline: Some(0x70c0),
        handle: 0x38,
        null: 0x75e_7598,
    },
    kind: 0x50,
    record: 0xe8,
    record_len: 0x40,
    table_layout: 0xe8,
    table_index: 0x108,
    constants_index: 0x10e,
    constants_count: 0x10f,
    srv_index: 0x110,
    srv_count: 0x111,
    uav_index: 0x112,
    uav_count: 0x113,
    root_signature: 0x118,
    pso: 0x120,
    layout_len: 0x08,
    layout_srvs: 0x0b,
    layout_uavs: 0x0d,
    layout_cbvs: 0x0f,
    layout_entries: 0x18,
    marker: PhantomData,
};

/// The compute program record (E2d §5): what both compute-state flushes read through the context's
/// `+0x10` pointer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Program {
    /// `[program+0x120]`: the `ID3D12PipelineState*` for `0xc8`, read directly, with no key.
    pub pso: GameAddress,
    /// `[program+0x118]`: the `ID3D12RootSignature*` for `0x108`.
    pub root_signature: GameAddress,
    /// `[program+0xe8+s*8]`: the per-group table layout pointers.
    pub layouts: [GameAddress; STAGES],
    /// `[program+0x108+s]`: the per-group root indices; `0xff` is an unused group.
    pub root_index: [u8; STAGES],
    /// `[program+0x10e]` / `[program+0x10f]`: the root-constants root index and dword count.
    pub constants: (u8, u8),
    /// `[program+0x110]` / `[program+0x111]`: the root-SRV base root index and count.
    pub srvs: (u8, u8),
    /// `[program+0x112]` / `[program+0x113]`: the root-UAV base root index and count.
    pub uavs: (u8, u8),
}

/// The compute state a dispatch sends (E2d §3): the program's pipeline state and root signature,
/// the tables the flush builds, and the root views and constants it binds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct State {
    pub program: Program,
    pub tables: Vec<Table>,
    pub root_srvs: Vec<RootView>,
    pub root_uavs: Vec<RootView>,
    pub constants: Option<RootConstants>,
}

/// Why a compute state is left to the fallback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// A field past the window, or past the bytes fetched.
    Short(ShortRead),
    Unfetched(Unfetched),
    /// The context has no bound compute program (`context+0x10` is null).
    NoProgram,
    /// The program's kind has no plain compute pipeline (kind `2`).
    ProgramKind,
    /// The program has no pipeline state (`[program+0x120]` is null): the title builds it in a job
    /// after the program is published, so null means "not built yet" (V5's `Failure::NoPipeline`).
    NoPipeline,
    /// The program has no root signature (`[program+0x118]` is null; V5's
    /// `Failure::NoRootSignature`).
    NoRootSignature,
    /// A table's layout pointer is null, or a layout entry is out of its bounds.
    Layout,
    /// A layout names a flat slot the context does not have.
    SlotRange,
    /// A root-view or root-constants count is past the context's cap (E2d §8: four views of each
    /// kind; V5's `MAX_CONSTANTS`).
    RootRange,
    /// Inline data is pending and names no source.
    Inline,
    /// A bound view has no descriptor.
    NoDescriptor,
    /// A game address or root index it computed overflowed.
    Address,
}

impl From<ShortRead> for Error {
    fn from(e: ShortRead) -> Self {
        Error::Short(e)
    }
}

impl From<Unfetched> for Error {
    fn from(e: Unfetched) -> Self {
        Error::Unfetched(e)
    }
}

impl From<crate::root_bindings::Error> for Error {
    fn from(e: crate::root_bindings::Error) -> Self {
        use crate::root_bindings::Error as Root;
        match e {
            Root::Short(e) => Error::Short(e),
            Root::Unfetched(e) => Error::Unfetched(e),
            Root::NoProgram => Error::NoProgram,
            Root::Layout => Error::Layout,
            Root::SlotRange => Error::SlotRange,
            Root::RootRange => Error::RootRange,
            Root::Inline => Error::Inline,
            Root::NoDescriptor => Error::NoDescriptor,
            Root::Address => Error::Address,
        }
    }
}

/// The compute state a context would bind, entered with the context's dirty word `dirty`, in an
/// executable loaded at `image`. `context` holds [`Layout::window`] of the context; `game` gives
/// the bound program, its layout records and the view objects.
pub fn decode<C: Context>(
    context: &Window,
    game: &dyn Fetch,
    layout: &Layout<C>,
    image: GameAddress,
    dirty: u64,
) -> Result<State, Error> {
    let program = context.u64(layout.program)?;
    if program == 0 {
        return Err(Error::NoProgram);
    }
    let kind = fetch(
        game,
        GameAddress(
            program
                .checked_add(layout.kind as u64)
                .ok_or(Error::Address)?,
        ),
        8,
    )?
    .u64(0)?;
    if (kind >> KIND_SHIFT) & KIND_BITS == KIND_UNPLAIN {
        return Err(Error::ProgramKind);
    }
    let block = fetch(
        game,
        GameAddress(
            program
                .checked_add(layout.record as u64)
                .ok_or(Error::Address)?,
        ),
        layout.record_len,
    )?;
    let record = Window {
        start: layout.record,
        reader: block,
    };

    let mut layouts = [GameAddress(0); STAGES];
    let mut root_index = [0xff; STAGES];
    for stage in 0..STAGES {
        layouts[stage] = GameAddress(record.u64(layout.table_layout + stage * 8)?);
        root_index[stage] = record.u8(layout.table_index + stage)?;
    }
    let program = Program {
        pso: GameAddress(record.u64(layout.pso)?),
        root_signature: GameAddress(record.u64(layout.root_signature)?),
        layouts,
        root_index,
        constants: (
            record.u8(layout.constants_index)?,
            record.u8(layout.constants_count)?,
        ),
        srvs: (record.u8(layout.srv_index)?, record.u8(layout.srv_count)?),
        uavs: (record.u8(layout.uav_index)?, record.u8(layout.uav_count)?),
    };
    if program.pso.0 == 0 {
        return Err(Error::NoPipeline);
    }
    if program.root_signature.0 == 0 {
        return Err(Error::NoRootSignature);
    }
    // Step 3 (E2d §3, A): a root signature the context has not bound makes the flush set bits
    // 36..38, so every root binding goes out even with none of them in the entering word.
    let dirty = if program.root_signature.0 != context.u64(layout.root_signature_cache)? {
        dirty | (0x70u64 << 32)
    } else {
        dirty
    };

    let mut tables = Vec::new();
    for stage in 0..STAGES {
        if program.root_index[stage] == 0xff {
            continue;
        }
        if let Some(table) = table(context, game, layout, image, &program, stage, dirty)? {
            tables.push(table);
        }
    }

    let root_srvs = root_views(
        context,
        layout.root_srv,
        program.srvs,
        dirty & ROOT_SRV_DIRTY != 0,
    )?;
    let root_uavs = root_views(
        context,
        layout.root_uav,
        program.uavs,
        dirty & ROOT_UAV_DIRTY != 0,
    )?;
    let constants = if dirty & ROOT_CONSTANTS_DIRTY != 0 {
        let count = program.constants.1;
        if count == 0 {
            None
        } else if count > MAX_CONSTANTS {
            return Err(Error::RootRange);
        } else {
            let mut values = Vec::with_capacity(usize::from(count));
            for i in 0..count {
                let at = layout
                    .constants
                    .checked_add(usize::from(i) * 4)
                    .ok_or(Error::Address)?;
                values.push(context.u32(at)?);
            }
            Some(RootConstants {
                root_index: program.constants.0,
                values,
            })
        }
    } else {
        None
    };

    Ok(State {
        program,
        tables,
        root_srvs,
        root_uavs,
        constants,
    })
}

/// The root views of a kind, from the array at `at`, when their bit `wanted` is set (E2d §3,
/// steps 6 and 7).
fn root_views(
    context: &Window,
    at: usize,
    (base, count): (u8, u8),
    wanted: bool,
) -> Result<Vec<RootView>, Error> {
    if !wanted {
        return Ok(Vec::new());
    }
    if count > MAX_ROOT_VIEWS {
        return Err(Error::RootRange);
    }
    let mut views = Vec::with_capacity(usize::from(count));
    for i in 0..count {
        let offset = at.checked_add(usize::from(i) * 8).ok_or(Error::Address)?;
        views.push(RootView {
            root_index: base.checked_add(i).ok_or(Error::Address)?,
            address: context.u64(offset)?,
        });
    }
    Ok(views)
}

/// The table of one group, if the flush binds one (E2d §3, step 5; the source shape is E2b §4).
fn table<C: Context>(
    context: &Window,
    game: &dyn Fetch,
    layout: &Layout<C>,
    image: GameAddress,
    program: &Program,
    stage: usize,
    dirty: u64,
) -> Result<Option<Table>, Error> {
    let cached = context.u64(layout.table_cache + stage * 8)?;
    let source = if (dirty >> stage) & STAGE_BITS == 0 && cached != 0 {
        // Clean group with a cached handle: re-bound only under the re-bind bit (E2d §2, §3 step
        // 5); with the bit clear the flush sends nothing for this group.
        if dirty & REBIND_DIRTY == 0 {
            return Ok(None);
        }
        TableSource::Kept(cached)
    } else {
        match context.u64(layout.table_override + stage * 8)? {
            0 => TableSource::New,
            handle => TableSource::Override(handle),
        }
    };
    let mut table = Table {
        group: stage as u8,
        root_index: program.root_index[stage],
        len: 0,
        source,
        slots: Vec::new(),
    };
    if source != TableSource::New {
        return Ok(Some(table));
    }
    let pointer = program.layouts[stage].0;
    if pointer == 0 {
        return Err(Error::Layout);
    }
    let head = fetch(game, GameAddress(pointer), layout.layout_entries)?;
    table.len = head.u16(layout.layout_len)?;
    if table.len == 0 {
        return Ok(None);
    }
    let srv_count = head.u8(layout.layout_srvs)?;
    let uav_count = head.u8(layout.layout_uavs)?;
    let cbv_count = head.u8(layout.layout_cbvs)?;
    let entries = fetch(
        game,
        GameAddress(
            pointer
                .checked_add(layout.layout_entries as u64)
                .ok_or(Error::Address)?,
        ),
        (usize::from(srv_count) + usize::from(uav_count) + usize::from(cbv_count)) * 4,
    )?;
    let mut at = 0;
    for (flat, kind, count) in [
        (&layout.srv, SlotKind::ShaderResource, srv_count),
        (&layout.uav, SlotKind::Unordered, uav_count),
        (&layout.cbv, SlotKind::Constant, cbv_count),
    ] {
        for _ in 0..count {
            let entry = entries.u32(at)?;
            at += 4;
            let from = entry & 0x7ff;
            let into = (entry >> 16) & 0x3ff;
            if into >= u32::from(table.len) {
                return Err(Error::Layout);
            }
            if from >= flat.count {
                return Err(Error::SlotRange);
            }
            table.slots.push(Slot {
                at: into as u16,
                kind,
                from: from as u16,
                holds: holds(context, game, image, flat, kind, from, entry)?,
            });
        }
    }
    Ok(Some(table))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input_assembly::tests::{Context, Fake};
    use crate::root_bindings::Holds;

    const L: Layout<Async> = ASYNC;
    const G: Layout<Graphics> = GRAPHICS;
    const PROGRAM: u64 = 0x30_0000;
    const LAYOUT: u64 = 0x40_0000;
    const SRV_OBJECT: u64 = 0x50_0000;
    const UAV_OBJECT: u64 = 0x51_0000;
    const CBV_OBJECT: u64 = 0x52_0000;
    const RECORD: u64 = 0x60_0000;
    const IMAGE: u64 = 0x1_4000_0000;
    const PSO: u64 = 0x9_0000;
    const ROOT_SIG: u64 = 0x5_0000;
    const ALL: u64 = 0xf_ffff;

    /// A context and its program: a plain program (kind 0) whose group 0 is a new table with a
    /// three-descriptor layout (one SRV at 0, one UAV at 1, one CBV at 2), all three views bound
    /// and their descriptors readable. The context's cached root signature matches the program's,
    /// so the entering dirty word goes out unchanged (E2d §3 step 3).
    fn scene() -> (Context, Fake) {
        let mut c = Context(vec![0; G.window.1]);
        c.put(L.program, &PROGRAM.to_le_bytes());
        c.put(L.root_signature_cache, &ROOT_SIG.to_le_bytes());
        c.put(G.root_signature_cache, &ROOT_SIG.to_le_bytes());
        let mut f = Fake::default();
        f.region(PROGRAM, 0x180);
        f.put(PROGRAM + L.pso as u64, &PSO.to_le_bytes());
        f.put(PROGRAM + L.root_signature as u64, &ROOT_SIG.to_le_bytes());
        f.put(PROGRAM + L.table_layout as u64, &LAYOUT.to_le_bytes());
        f.put(PROGRAM + L.table_index as u64, &[0, 0xff, 0xff, 0xff]);
        f.region(LAYOUT, 0x100);
        f.put(LAYOUT + L.layout_len as u64, &3u16.to_le_bytes());
        f.put(LAYOUT + L.layout_srvs as u64, &[1]);
        f.put(LAYOUT + L.layout_uavs as u64, &[1]);
        f.put(LAYOUT + L.layout_cbvs as u64, &[1]);
        // The entries in the order SRV, UAV, CBV: each from flat slot 0, into table positions 0,
        // 1 and 2.
        f.put(LAYOUT + L.layout_entries as u64, &0u32.to_le_bytes());
        f.put(
            LAYOUT + L.layout_entries as u64 + 4,
            &(1u32 << 16).to_le_bytes(),
        );
        f.put(
            LAYOUT + L.layout_entries as u64 + 8,
            &(2u32 << 16).to_le_bytes(),
        );
        c.put(L.srv.objects, &SRV_OBJECT.to_le_bytes());
        c.put(L.uav.objects, &UAV_OBJECT.to_le_bytes());
        c.put(L.cbv.objects, &CBV_OBJECT.to_le_bytes());
        f.region(SRV_OBJECT, 0x100);
        f.put(SRV_OBJECT + L.srv.handle as u64, &RECORD.to_le_bytes());
        f.region(UAV_OBJECT, 0x100);
        f.put(
            UAV_OBJECT + L.uav.handle as u64,
            &(RECORD + 0x200).to_le_bytes(),
        );
        f.region(CBV_OBJECT, 0x100);
        f.put(
            CBV_OBJECT + L.cbv.handle as u64,
            &(RECORD + 0x100).to_le_bytes(),
        );
        f.region(RECORD, 0x300);
        f.put(RECORD, &[0xa1; 32]);
        f.put(RECORD + 0x100, &[0xb2; 32]);
        f.put(RECORD + 0x200, &[0xc3; 32]);
        (c, f)
    }

    fn run(c: &Context, f: &Fake, dirty: u64) -> Result<State, Error> {
        decode(&c.window(L.window), f, &L, GameAddress(IMAGE), dirty)
    }

    #[test]
    fn every_field_is_in_the_window() {
        let (start, end) = L.window;
        for (at, size) in [
            (L.program, 8),
            (L.table_override, 4 * 8),
            (L.table_cache, 4 * 8),
            (L.root_signature_cache, 8),
            (L.root_srv, 8),
            (L.root_uav, 8),
            (L.constants, 64),
            (L.srv.objects, 8),
            (L.srv.inline.unwrap(), 2),
            (L.uav.objects, 8),
            (L.cbv.objects, 8),
            (L.cbv.inline.unwrap(), 2),
        ] {
            assert!(start <= at && at + size <= end, "{at:#x}");
        }
        const { assert!(L.pso + 8 <= L.record + L.record_len, "the program record") };
        for at in [
            L.table_layout,
            L.table_index,
            L.constants_index,
            L.constants_count,
            L.srv_index,
            L.srv_count,
            L.uav_index,
            L.uav_count,
            L.root_signature,
            L.pso,
        ] {
            assert!((L.record..L.record + L.record_len).contains(&at), "{at:#x}");
        }
    }

    #[test]
    fn the_pipeline_and_the_signature_come_from_the_program() {
        let (c, f) = scene();
        let state = run(&c, &f, 0).unwrap();
        assert_eq!(state.program.pso, GameAddress(PSO));
        assert_eq!(state.program.root_signature, GameAddress(ROOT_SIG));
    }

    #[test]
    fn a_program_of_kind_two_is_an_error() {
        for (kind, plain) in [(0u64, true), (1, true), (2, false), (3, true)] {
            let (c, mut f) = scene();
            f.put(PROGRAM + L.kind as u64, &(kind << KIND_SHIFT).to_le_bytes());
            let result = run(&c, &f, 0);
            assert_eq!(result.is_ok(), plain, "kind {kind}: {:?}", result.err());
            if !plain {
                assert_eq!(result, Err(Error::ProgramKind));
            }
        }
        // The gate reads `[program+0x50]` (`kind`): a word of kind `2` there is an error, and a
        // decode one byte past the offset reads the plain word instead, so the offset itself is
        // pinned and not only the gate's value.
        let (c, mut f) = scene();
        f.put(
            PROGRAM + L.kind as u64,
            &(KIND_UNPLAIN << KIND_SHIFT).to_le_bytes(),
        );
        assert_eq!(run(&c, &f, 0), Err(Error::ProgramKind));
        let mut shifted = L;
        shifted.kind += 1;
        assert!(
            decode(
                &c.window(shifted.window),
                &f,
                &shifted,
                GameAddress(IMAGE),
                0
            )
            .is_ok()
        );
    }

    #[test]
    fn a_new_table_carries_its_slots() {
        let (c, f) = scene();
        let state = run(&c, &f, 0).unwrap();
        assert_eq!(state.tables.len(), 1);
        let table = &state.tables[0];
        assert_eq!(table.source, TableSource::New);
        assert_eq!((table.group, table.root_index, table.len), (0, 0, 3));
        assert_eq!(
            table.slots,
            [
                Slot {
                    at: 0,
                    kind: SlotKind::ShaderResource,
                    from: 0,
                    holds: Holds::View([0xa1; 32]),
                },
                Slot {
                    at: 1,
                    kind: SlotKind::Unordered,
                    from: 0,
                    holds: Holds::View([0xc3; 32]),
                },
                Slot {
                    at: 2,
                    kind: SlotKind::Constant,
                    from: 0,
                    holds: Holds::View([0xb2; 32]),
                },
            ]
        );
    }

    #[test]
    fn a_kept_table_binds_the_cached_handle() {
        let (mut c, f) = scene();
        c.put(L.table_cache, &0xabc0u64.to_le_bytes());
        // With the re-bind bit clear the group sends nothing, cached handle or not.
        let quiet = run(&c, &f, 0).unwrap();
        assert!(quiet.tables.is_empty());
        // The re-bind bit binds the cached handle as it is, with no slots.
        let kept = run(&c, &f, REBIND_DIRTY).unwrap();
        assert_eq!(kept.tables[0].source, TableSource::Kept(0xabc0));
        assert!(kept.tables[0].slots.is_empty());
        // Its own group bit forces a new table even though a handle is cached.
        let forced = run(&c, &f, 1).unwrap();
        assert_eq!(forced.tables[0].source, TableSource::New);
    }

    #[test]
    fn a_ready_table_takes_the_override_handle() {
        let (mut c, f) = scene();
        c.put(L.table_override, &0x7700u64.to_le_bytes());
        let state = run(&c, &f, 1).unwrap();
        assert_eq!(state.tables[0].source, TableSource::Override(0x7700));
        assert!(state.tables[0].slots.is_empty());
    }

    #[test]
    fn an_inline_slot_carries_its_bytes() {
        let (mut c, mut f) = scene();
        c.put(L.srv.inline.unwrap(), &4u16.to_le_bytes());
        f.put(SRV_OBJECT, &[1, 2, 3, 4]);
        let state = run(&c, &f, 0).unwrap();
        assert_eq!(
            state.tables[0].slots[0].holds,
            Holds::Inline(vec![1, 2, 3, 4])
        );
    }

    #[test]
    fn root_views_come_out_under_their_bits() {
        let (mut c, mut f) = scene();
        f.put(PROGRAM + L.srv_index as u64, &[4, 2]);
        f.put(PROGRAM + L.uav_index as u64, &[6, 1]);
        c.put(L.root_srv, &0x1000u64.to_le_bytes());
        c.put(L.root_srv + 8, &0x2000u64.to_le_bytes());
        c.put(L.root_uav, &0x3000u64.to_le_bytes());
        let state = run(&c, &f, ROOT_SRV_DIRTY | ROOT_UAV_DIRTY).unwrap();
        assert_eq!(
            state.root_srvs,
            [
                RootView {
                    root_index: 4,
                    address: 0x1000
                },
                RootView {
                    root_index: 5,
                    address: 0x2000
                },
            ]
        );
        assert_eq!(
            state.root_uavs,
            [RootView {
                root_index: 6,
                address: 0x3000
            }]
        );
        // Without their bits nothing goes out.
        let state = run(&c, &f, 0).unwrap();
        assert!(state.root_srvs.is_empty() && state.root_uavs.is_empty());
    }

    #[test]
    fn root_constants_carry_their_dwords() {
        let (mut c, mut f) = scene();
        f.put(PROGRAM + L.constants_index as u64, &[1, 2]);
        c.put(L.constants, &7u32.to_le_bytes());
        c.put(L.constants + 4, &8u32.to_le_bytes());
        let state = run(&c, &f, ROOT_CONSTANTS_DIRTY).unwrap();
        assert_eq!(
            state.constants,
            Some(RootConstants {
                root_index: 1,
                values: vec![7, 8]
            })
        );
        // A count of 0 sends none.
        let (c, mut f) = scene();
        f.put(PROGRAM + L.constants_count as u64, &[0]);
        assert_eq!(run(&c, &f, ROOT_CONSTANTS_DIRTY).unwrap().constants, None);
    }

    #[test]
    fn without_a_program_there_is_nothing() {
        let c = Context(vec![0; G.window.1]);
        let f = Fake::default();
        assert_eq!(run(&c, &f, ALL), Err(Error::NoProgram));
    }

    #[test]
    fn a_layout_with_no_descriptors_sends_no_table() {
        let (c, mut f) = scene();
        f.put(LAYOUT + L.layout_len as u64, &0u16.to_le_bytes());
        assert_eq!(run(&c, &f, 0).unwrap().tables, []);
    }

    #[test]
    fn a_layout_out_of_bounds_is_an_error() {
        let (c, mut f) = scene();
        f.put(
            LAYOUT + L.layout_entries as u64 + 4,
            &(3u32 << 16).to_le_bytes(),
        );
        assert_eq!(run(&c, &f, 0), Err(Error::Layout));
        let (c, mut f) = scene();
        f.put(PROGRAM + L.table_layout as u64, &0u64.to_le_bytes());
        assert_eq!(run(&c, &f, 0), Err(Error::Layout));
    }

    #[test]
    fn a_flat_slot_out_of_range_is_an_error() {
        let (c, mut f) = scene();
        f.put(LAYOUT + L.layout_entries as u64, &0x7ffu32.to_le_bytes());
        assert_eq!(run(&c, &f, 0), Err(Error::SlotRange));
    }

    #[test]
    fn inline_data_with_no_source_is_an_error() {
        let (mut c, f) = scene();
        c.put(L.srv.objects, &0u64.to_le_bytes());
        c.put(L.srv.inline.unwrap(), &4u16.to_le_bytes());
        assert_eq!(run(&c, &f, 0), Err(Error::Inline));
    }

    #[test]
    fn a_bound_view_with_no_descriptor_is_an_error() {
        let (c, mut f) = scene();
        f.put(SRV_OBJECT + L.srv.handle as u64, &0u64.to_le_bytes());
        assert_eq!(run(&c, &f, 0), Err(Error::NoDescriptor));
    }

    #[test]
    fn a_program_that_was_not_fetched_is_an_error() {
        let (mut c, f) = scene();
        c.put(L.program, &0xdead_0000u64.to_le_bytes());
        let at = GameAddress(0xdead_0000 + L.kind as u64);
        assert_eq!(
            run(&c, &f, 0),
            Err(Error::Unfetched(Unfetched { at, len: 8 }))
        );
    }

    #[test]
    fn a_window_too_short_is_an_error() {
        let (c, mut f) = scene();
        let image = GameAddress(IMAGE);
        let (start, end) = L.window;
        // The window starts one past the program pointer, which then wraps.
        let late = c.window((start + 1, end));
        assert!(matches!(
            decode(&late, &f, &L, image, 0),
            Err(Error::Short(_))
        ));
        // The window ends `MAX_CONSTANTS` dwords past the constants: a full set reaches its last
        // byte and a window one byte short cuts the last dword.
        f.put(PROGRAM + L.constants_count as u64, &[MAX_CONSTANTS]);
        let short = c.window((start, end - 1));
        assert!(matches!(
            decode(&short, &f, &L, image, ROOT_CONSTANTS_DIRTY),
            Err(Error::Short(_))
        ));
    }

    /// A context whose every table, root view and constant offset is read, to catch a decode that
    /// ignores one.
    fn full() -> (Context, Fake) {
        let (mut c, mut f) = scene();
        f.put(PROGRAM + L.constants_index as u64, &[1, 2]);
        f.put(PROGRAM + L.srv_index as u64, &[3, 4]);
        f.put(PROGRAM + L.uav_index as u64, &[5, 2]);
        for i in 0..4u64 {
            c.put(L.root_srv + i as usize * 8, &(0x1000 + i).to_le_bytes());
        }
        for i in 0..2u64 {
            c.put(L.root_uav + i as usize * 8, &(0x3000 + i).to_le_bytes());
        }
        for i in 0..2u64 {
            c.put(L.constants + i as usize * 4, &(7 + i as u32).to_le_bytes());
        }
        (c, f)
    }

    #[test]
    fn every_root_offset_is_read() {
        let (c, f) = full();
        let dirty = ROOT_SRV_DIRTY | ROOT_UAV_DIRTY | ROOT_CONSTANTS_DIRTY;
        let base = run(&c, &f, dirty).unwrap();
        for shift in [
            |l: &mut Layout<Async>| l.program += 1,
            |l: &mut Layout<Async>| l.root_srv += 1,
            |l: &mut Layout<Async>| l.root_uav += 1,
            |l: &mut Layout<Async>| l.constants += 1,
            |l: &mut Layout<Async>| l.constants_index += 1,
            |l: &mut Layout<Async>| l.constants_count += 1,
            |l: &mut Layout<Async>| l.srv_index += 1,
            |l: &mut Layout<Async>| l.srv_count += 1,
            |l: &mut Layout<Async>| l.uav_index += 1,
            |l: &mut Layout<Async>| l.uav_count += 1,
            |l: &mut Layout<Async>| l.pso += 1,
            |l: &mut Layout<Async>| l.root_signature += 1,
        ] {
            let mut l = L;
            shift(&mut l);
            assert_ne!(
                decode(&c.window(l.window), &f, &l, GameAddress(IMAGE), dirty),
                Ok(base.clone()),
                "{l:?}"
            );
        }
    }

    #[test]
    fn every_table_offset_is_read() {
        // A cached handle under the re-bind bit makes a kept table: the cache and the root index
        // are read, the override is not.
        let (mut c, f) = scene();
        c.put(L.table_cache, &0xabc0u64.to_le_bytes());
        let base = run(&c, &f, REBIND_DIRTY).unwrap();
        for shift in [
            |l: &mut Layout<Async>| l.table_cache += 1,
            |l: &mut Layout<Async>| l.table_index += 1,
        ] {
            let mut l = L;
            shift(&mut l);
            assert_ne!(
                decode(
                    &c.window(l.window),
                    &f,
                    &l,
                    GameAddress(IMAGE),
                    REBIND_DIRTY
                ),
                Ok(base.clone()),
                "{l:?}"
            );
        }
        // A ready table takes the override handle, so the override offset is read.
        let (mut c, f) = scene();
        c.put(L.table_override, &0x7700u64.to_le_bytes());
        let base = run(&c, &f, 1).unwrap();
        let mut l = L;
        l.table_override += 1;
        assert_ne!(
            decode(&c.window(l.window), &f, &l, GameAddress(IMAGE), 1),
            Ok(base),
            "{l:?}"
        );
        // A new table reads its layout record and the flat slots its layout names.
        for shift in [
            |l: &mut Layout<Async>| l.table_layout += 1,
            |l: &mut Layout<Async>| l.layout_len += 1,
            |l: &mut Layout<Async>| l.layout_srvs += 1,
            |l: &mut Layout<Async>| l.layout_uavs += 1,
            |l: &mut Layout<Async>| l.layout_cbvs += 1,
            |l: &mut Layout<Async>| l.layout_entries += 1,
            |l: &mut Layout<Async>| l.srv.objects += 1,
            |l: &mut Layout<Async>| l.uav.objects += 1,
            |l: &mut Layout<Async>| l.cbv.objects += 1,
            |l: &mut Layout<Async>| l.srv.handle += 1,
            |l: &mut Layout<Async>| l.uav.handle += 1,
            |l: &mut Layout<Async>| l.cbv.handle += 1,
        ] {
            let (c, f) = scene();
            let base = run(&c, &f, 0).unwrap();
            let mut l = L;
            shift(&mut l);
            assert_ne!(
                decode(&c.window(l.window), &f, &l, GameAddress(IMAGE), 0),
                Ok(base),
                "{l:?}"
            );
        }
    }

    #[test]
    fn the_async_layout_is_not_the_graphics_one() {
        // E2d §3: the async compute context's fields above its holder sit `0x480` below the
        // graphics one's, and the fields below it keep the same offset. The two are different
        // types, so one cannot be passed where the other is wanted.
        assert_eq!(G.constants - L.constants, 0x480);
        assert_eq!(G.table_override - L.table_override, 0x480);
        assert_eq!((G.root_srv, G.root_uav), (L.root_srv, L.root_uav));
        // The async cache sits `0x480` below the graphics draw's own cache (`ctx+0x32180`), which
        // is the same slot in the compute holder. The graphics compute flush keeps a *separate*
        // one at `ctx+0x479e0` (E2d §3; the doc leaves that separation unaccounted for).
        assert_eq!(L.table_cache + 0x480, 0x32180);
        assert_ne!(G.table_cache, L.table_cache);
        assert_ne!(G.table_cache, 0x32180);
        assert_ne!(G.window, L.window);
    }

    #[test]
    fn the_two_contexts_read_their_own_offsets() {
        // The same bytes, decoded as the async context and as the graphics one, take the root
        // constants from their own offsets: 0x47120 and 0x475a0.
        let (mut c, mut f) = scene();
        f.put(PROGRAM + L.constants_index as u64, &[1, 1]);
        c.put(L.constants, &7u32.to_le_bytes());
        c.put(G.constants, &9u32.to_le_bytes());
        let image = GameAddress(IMAGE);
        let asynchronous =
            decode(&c.window(L.window), &f, &L, image, ROOT_CONSTANTS_DIRTY).unwrap();
        assert_eq!(asynchronous.constants.unwrap().values, [7]);
        let graphics = decode(&c.window(G.window), &f, &G, image, ROOT_CONSTANTS_DIRTY).unwrap();
        assert_eq!(graphics.constants.unwrap().values, [9]);
    }

    #[test]
    fn the_build_layout_pins_every_offset_to_the_study() {
        // E2d §3, §5 (the two compute flushes); V5's `FLAT` and §8 (the flat arrays and the caps).
        // The context fields, per layout.
        assert_eq!(G.window, (0x10, 0x47a00));
        assert_eq!(G.program, 0x10);
        assert_eq!(G.table_override, 0x32160);
        assert_eq!(G.table_cache, 0x479e0);
        assert_eq!(G.root_signature_cache, 0x32150);
        assert_eq!(G.root_srv, 0xdac0);
        assert_eq!(G.root_uav, 0xdb00);
        assert_eq!(G.constants, 0x475a0);
        assert_eq!(L.window, (0x10, 0x47220));
        assert_eq!(L.program, 0x10);
        assert_eq!(L.table_override, 0x31ce0);
        assert_eq!(L.table_cache, 0x31d00);
        assert_eq!(L.root_signature_cache, 0x31cd0);
        assert_eq!(L.root_srv, 0xdac0);
        assert_eq!(L.root_uav, 0xdb00);
        assert_eq!(L.constants, 0x47120);
        // The program record (E2d §5): in the program, at the same offset in both layouts.
        assert_eq!((G.kind, L.kind), (0x50, 0x50));
        assert_eq!((G.record, L.record), (0xe8, 0xe8));
        assert_eq!((G.record_len, L.record_len), (0x40, 0x40));
        assert_eq!((G.table_layout, L.table_layout), (0xe8, 0xe8));
        assert_eq!((G.table_index, L.table_index), (0x108, 0x108));
        assert_eq!((G.constants_index, L.constants_index), (0x10e, 0x10e));
        assert_eq!((G.constants_count, L.constants_count), (0x10f, 0x10f));
        assert_eq!((G.srv_index, L.srv_index), (0x110, 0x110));
        assert_eq!((G.srv_count, L.srv_count), (0x111, 0x111));
        assert_eq!((G.uav_index, L.uav_index), (0x112, 0x112));
        assert_eq!((G.uav_count, L.uav_count), (0x113, 0x113));
        assert_eq!((G.root_signature, L.root_signature), (0x118, 0x118));
        assert_eq!((G.pso, L.pso), (0x120, 0x120));
        // The table layout record (E2b §5, V6 §4.2): in the program, the same offset in both.
        assert_eq!((G.layout_len, L.layout_len), (0x08, 0x08));
        assert_eq!((G.layout_srvs, L.layout_srvs), (0x0b, 0x0b));
        assert_eq!((G.layout_uavs, L.layout_uavs), (0x0d, 0x0d));
        assert_eq!((G.layout_cbvs, L.layout_cbvs), (0x0f, 0x0f));
        assert_eq!((G.layout_entries, L.layout_entries), (0x18, 0x18));
        // The async context's fields above the holder sit `0x480` below the graphics one's; the
        // fields below it keep the same offset (E2d §3).
        assert_eq!(G.constants - L.constants, 0x480);
        assert_eq!(G.table_override - L.table_override, 0x480);
        assert_eq!(G.root_signature_cache - L.root_signature_cache, 0x480);
        // The window ends `MAX_CONSTANTS` dwords past the constants, so the cap — not the window
        // — is what bounds a long constants list (E2d §3 step 8).
        assert_eq!(L.constants + usize::from(MAX_CONSTANTS) * 4, L.window.1);
        // The flat arrays are V5's `FLAT`, shared with the graphics root bindings; [`ASYNC`]'s are
        // literal and [`GRAPHICS`]'s match them.
        assert_eq!(G.srv, L.srv);
        assert_eq!(G.uav, L.uav);
        assert_eq!(G.cbv, L.cbv);
        assert_eq!(
            L.srv,
            Flat {
                objects: 0x40,
                count: 1840,
                inline: Some(0x6200),
                handle: 0x18,
                null: 0x75e_7540,
            }
        );
        assert_eq!(
            L.uav,
            Flat {
                objects: 0x39c0,
                count: 880,
                inline: None,
                handle: 0x18,
                null: 0x75e_7570,
            }
        );
        assert_eq!(
            L.cbv,
            Flat {
                objects: 0x5540,
                count: 408,
                inline: Some(0x70c0),
                handle: 0x38,
                null: 0x75e_7598,
            }
        );
    }

    #[test]
    fn a_new_root_signature_rebinds_the_roots() {
        // A signature different from the context's cache ORs `0x70` into byte 4 (E2d §3 step 3),
        // so the root views and constants go out even with none of their bits in the entering
        // word.
        let (mut c, mut f) = scene();
        f.put(PROGRAM + L.srv_index as u64, &[4, 1]);
        f.put(PROGRAM + L.constants_index as u64, &[1, 1]);
        c.put(L.root_srv, &0x1000u64.to_le_bytes());
        c.put(L.constants, &7u32.to_le_bytes());
        // The cache still matches the program's signature: nothing goes out.
        let quiet = run(&c, &f, 0).unwrap();
        assert!(quiet.root_srvs.is_empty() && quiet.constants.is_none());
        // A different signature makes the flush set bits 36..38: both go out.
        c.put(L.root_signature_cache, &0u64.to_le_bytes());
        let rebound = run(&c, &f, 0).unwrap();
        assert_eq!(rebound.root_srvs[0].address, 0x1000);
        assert_eq!(rebound.constants.unwrap().values, [7]);
    }

    #[test]
    fn a_root_view_count_past_the_cap_is_an_error() {
        let (c, mut f) = scene();
        f.put(PROGRAM + L.srv_index as u64, &[0, 5]);
        assert_eq!(run(&c, &f, ROOT_SRV_DIRTY), Err(Error::RootRange));
        let (c, mut f) = scene();
        f.put(PROGRAM + L.uav_index as u64, &[0, 5]);
        assert_eq!(run(&c, &f, ROOT_UAV_DIRTY), Err(Error::RootRange));
    }

    #[test]
    fn a_constant_count_past_the_cap_is_an_error() {
        let (c, mut f) = scene();
        f.put(PROGRAM + L.constants_count as u64, &[65]);
        assert_eq!(run(&c, &f, ROOT_CONSTANTS_DIRTY), Err(Error::RootRange));
    }

    #[test]
    fn a_null_pipeline_is_an_error() {
        let (c, mut f) = scene();
        f.put(PROGRAM + L.pso as u64, &0u64.to_le_bytes());
        assert_eq!(run(&c, &f, 0), Err(Error::NoPipeline));
    }

    #[test]
    fn a_null_root_signature_is_an_error() {
        let (c, mut f) = scene();
        f.put(PROGRAM + L.root_signature as u64, &0u64.to_le_bytes());
        assert_eq!(run(&c, &f, 0), Err(Error::NoRootSignature));
    }
}
