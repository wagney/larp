//! The decoder of the root bindings (piece P03, part of N2; porto#472).
//!
//! What `gfx_flush_root_params` binds after the pipeline state: the program's root block and the
//! three kinds of root binding — the descriptor tables, the root views and the root constants.
//! From porto `docs/re/E02b-pipeline-state-and-root.md` §4 (level A for the whole root block) and
//! §5 (the flat descriptor-slot arrays). Offsets are those of build 1.0.2.1, kept as data in
//! [`Layout`].
//!
//! Every table is decoded against the flush's dirty word as **new** (the engine allocates one and
//! fills it, so its slots are here), **kept** (the cached handle at `ctx+0x32180+s*8` is bound as
//! it is; bit 16 re-binds it) or **ready** (a context override handle at `ctx+0x32160+s*8`), the
//! same three-way shape `TableSource` gives V5's payload. A table that is not new carries no
//! slots: it is bound whole.
//!
//! The context window holds the context's own bytes; the bound shader program, its table layout
//! records and the view objects a slot names lie outside it and come through [`Fetch`]. A field
//! past the window, a program or object that was not fetched, or a layout this decoder does not
//! understand is an [`Error`], never a default: the flush stays on the fallback.
//!
//! Where a value is not in E2b it is V5's (`crates/victory-loader/src/v5_context.rs`) and the V6
//! note (`docs/re/V6-recording-note.md` §4.2): the layout record's format (the entry counts at
//! `+0x0b`/`+0x0d`/`+0x0f`, the entries at `+0x18`, `entry & 0x7ff` for the source slot and
//! `(entry >> 16) & 0x3ff` for the destination, and the dimension bits), the null descriptor
//! tables, and reading inline data from the bound pointer. The CBV array at `ctx+0x5540` holds
//! 8-byte record pointers (E2b §5) and the descriptor is at `rec+0x38`, so its stride matches the
//! SRV and UAV arrays'.

use porto_types::GameAddress;

use crate::input_assembly::{Fetch, Unfetched, Window, fetch};
use crate::reader::ShortRead;

/// The per-stage dirty bits: SRV, UAV and CBV, shifted by the stage (E2b §4, mask `0x1011`).
pub const STAGE_BITS: u64 = 0x1011;
/// Bit 16: re-bind the cached stage tables whose own bits are clear (E2b §4).
pub const REBIND_DIRTY: u64 = 1 << 16;
/// Bit 36: the root SRVs (`ctx+0xda40`).
pub const ROOT_SRV_DIRTY: u64 = 1 << 36;
/// Bit 37: the root UAVs (`ctx+0xda80`).
pub const ROOT_UAV_DIRTY: u64 = 1 << 37;
/// Bit 38: the root 32-bit constants (`ctx+0x47a48`).
pub const ROOT_CONSTANTS_DIRTY: u64 = 1 << 38;

/// The descriptor-table stages a program has (E2b §4).
pub const STAGES: usize = 4;

/// The root views of each kind a context has room for (E2d §8; V5's `MAX_ROOT_VIEWS`).
const MAX_ROOT_VIEWS: u8 = 4;
/// The root 32-bit constants a draw context has room for (E2b §4: a 64 B buffer at `ctx+0x47a48`).
const MAX_DRAW_CONSTANTS: u8 = 16;

/// One kind of flat descriptor slot in the context (E2b §5; V5's `FLAT`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Flat {
    /// `ctx+…`: the bound view objects' pointers, eight bytes each.
    pub objects: usize,
    /// How many of them.
    pub count: u32,
    /// `ctx+…`: the pending inline byte counts, a `u16` each, non-zero when data is waiting. The
    /// data itself is read from the bound pointer (V5, V6 §4.2). `None` for a kind whose array has
    /// no inline counts (the UAVs).
    pub inline: Option<usize>,
    /// In a bound view object: its descriptor's address (`u64`).
    pub handle: usize,
    /// From the executable's base: its null descriptors' addresses, by dimension (V5, V6 §4.2).
    pub null: u64,
}

/// Where the fields are: in the context, and in the bound shader program.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    /// The context's bytes a decode needs, `[start, end)`: every field below that is in the
    /// context lies in it.
    pub window: (usize, usize),
    /// `ctx+0x12328`: the bound shader program pointer (`u64`).
    pub program: usize,
    /// `ctx+0x32160`: the per-stage table override GPU handles (`4 × u64`).
    pub table_override: usize,
    /// `ctx+0x32180`: the per-stage cached table GPU handles (`4 × u64`).
    pub table_cache: usize,
    /// `ctx+0xda40`: the root SRV addresses.
    pub root_srv: usize,
    /// `ctx+0xda80`: the root UAV addresses.
    pub root_uav: usize,
    /// `ctx+0x47a48`: the root 32-bit constants. The window bounds them: it ends at `+0x47a88`,
    /// so it holds sixteen dwords, and a `constants_count` past the window is an [`Error::Short`],
    /// never a default.
    pub constants: usize,
    /// The flat SRV slot array (E2b §5).
    pub srv: Flat,
    /// The flat UAV slot array (E2b §5: group 2, `ctx+0x39c0`, 880 × 8 B; no inline counts).
    pub uav: Flat,
    /// The flat CBV slot array.
    pub cbv: Flat,
    /// In the program: the first byte of its root block, the offset the rest are relative to.
    pub root_block: usize,
    /// How many bytes the root block spans.
    pub root_block_len: usize,
    /// In the program: the per-stage table layout pointers (`4 × u64`).
    pub table_layout: usize,
    /// In the program: the per-stage root parameter indices (`4 × u8`, `0xff` unused).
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
}

/// Build 1.0.2.1 (E2b §4, §5).
pub const BUILD_1_0_2_1: Layout = Layout {
    window: (0x40, 0x47a88),
    program: 0x12328,
    table_override: 0x32160,
    table_cache: 0x32180,
    root_srv: 0xda40,
    root_uav: 0xda80,
    constants: 0x47a48,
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
    root_block: 0x30,
    root_block_len: 0x2c,
    table_layout: 0x30,
    table_index: 0x50,
    constants_index: 0x56,
    constants_count: 0x57,
    srv_index: 0x58,
    srv_count: 0x59,
    uav_index: 0x5a,
    uav_count: 0x5b,
    layout_len: 0x08,
    layout_srvs: 0x0b,
    layout_uavs: 0x0d,
    layout_cbvs: 0x0f,
    layout_entries: 0x18,
};

/// One descriptor, as the engine copies it into its tables.
pub type Record = [u8; 32];

/// One descriptor table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Table {
    /// The engine's stage, 0 to 3.
    pub group: u8,
    /// The root parameter it is bound at.
    pub root_index: u8,
    /// Its length in descriptors, read from the layout record. Filled only for
    /// [`TableSource::New`]; a kept table's length is not read here.
    pub len: u16,
    pub source: TableSource,
    /// Empty unless the source is [`TableSource::New`].
    pub slots: Vec<Slot>,
}

/// Where the flush would take a table from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TableSource {
    /// It allocates one and fills it with `slots`.
    New,
    /// The cached handle at `ctx+0x32180+s*8`, bound as it is. It is re-bound only under the
    /// re-bind bit — 16 (graphics) or 17 (compute, E2d §3 step 5); with that bit clear the flush
    /// sends nothing for the stage.
    Kept(u64),
    /// A ready handle the context names at `ctx+0x32160+s*8`, bound as it is.
    Override(u64),
}

/// What a descriptor in a table is (E2b §4). The layout record lists them in the order SRV, UAV,
/// CBV (V6 §4.2, V5's `FLAT`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlotKind {
    ShaderResource,
    /// An unordered access view (group 2, `ctx+0x39c0`, 880 × 8 B; E2b §5).
    Unordered,
    Constant,
}

/// One descriptor of a table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Slot {
    /// Its place in the table, in descriptors from the table's start.
    pub at: u16,
    pub kind: SlotKind,
    /// The context's flat slot it comes from.
    pub from: u16,
    pub holds: Holds,
}

/// What a slot holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Holds {
    /// A view: its descriptor.
    View(Record),
    /// Nothing is bound: the engine's null descriptor for the kind and dimension.
    Null(Record),
    /// Data the title wrote on the CPU and no view has yet; the flush turns it into a view.
    Inline(Vec<u8>),
}

/// One root view (E2b §4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RootView {
    pub root_index: u8,
    /// The address, as the game gives it to the platform.
    pub address: u64,
}

/// The root constants: all of them, from destination offset 0 (E2b §4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RootConstants {
    pub root_index: u8,
    pub values: Vec<u32>,
}

/// The root bindings a flush would send.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bindings {
    pub tables: Vec<Table>,
    pub root_srvs: Vec<RootView>,
    pub root_uavs: Vec<RootView>,
    pub constants: Option<RootConstants>,
}

/// Why the root bindings are left to the fallback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// A field past the window, or past the bytes fetched.
    Short(ShortRead),
    Unfetched(Unfetched),
    /// The context has no bound shader program (`ctx+0x12328` is null).
    NoProgram,
    /// A table's layout pointer is null, or a layout entry is out of its bounds.
    Layout,
    /// A layout names a flat slot the context does not have.
    SlotRange,
    /// A root-view or root-constants count is past the context's cap (E2d §8: four views of each
    /// kind; E2b §4: a 64 B constants buffer at `ctx+0x47a48`).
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

/// The root bindings a context would bind, entered with the low dirty word `dirty`, in an
/// executable loaded at `image`. `dirty` is the word after `gfx_flush_state` has taken the PSO
/// path: when it does, it ORs `0x70_0001_0000` into the low word, which is bits 16 and 36..38 (E2b
/// §3); a caller that skipped that path exposes none of them. `context` holds [`Layout::window`]
/// of the context; `game` gives the bound program, its layout records and the view objects.
pub fn decode(
    context: &Window,
    game: &dyn Fetch,
    layout: &Layout,
    image: GameAddress,
    dirty: u64,
) -> Result<Bindings, Error> {
    let program = context.u64(layout.program)?;
    if program == 0 {
        return Err(Error::NoProgram);
    }
    let block = fetch(
        game,
        GameAddress(
            program
                .checked_add(layout.root_block as u64)
                .ok_or(Error::Address)?,
        ),
        layout.root_block_len,
    )?;
    let record = Window {
        start: layout.root_block,
        reader: block,
    };

    let mut tables = Vec::new();
    for stage in 0..STAGES {
        if let Some(table) = table(context, game, layout, image, &record, stage, dirty)? {
            tables.push(table);
        }
    }

    let root_srvs = if dirty & ROOT_SRV_DIRTY != 0 {
        let base = record.u8(layout.srv_index)?;
        let count = record.u8(layout.srv_count)?;
        if count > MAX_ROOT_VIEWS {
            return Err(Error::RootRange);
        }
        let mut views = Vec::with_capacity(usize::from(count));
        for i in 0..count {
            views.push(RootView {
                root_index: base.checked_add(i).ok_or(Error::Address)?,
                address: context.u64(layout.root_srv + usize::from(i) * 8)?,
            });
        }
        views
    } else {
        Vec::new()
    };
    let root_uavs = if dirty & ROOT_UAV_DIRTY != 0 {
        let base = record.u8(layout.uav_index)?;
        let count = record.u8(layout.uav_count)?;
        if count > MAX_ROOT_VIEWS {
            return Err(Error::RootRange);
        }
        let mut views = Vec::with_capacity(usize::from(count));
        for i in 0..count {
            views.push(RootView {
                root_index: base.checked_add(i).ok_or(Error::Address)?,
                address: context.u64(layout.root_uav + usize::from(i) * 8)?,
            });
        }
        views
    } else {
        Vec::new()
    };
    let constants = if dirty & ROOT_CONSTANTS_DIRTY != 0 {
        let count = record.u8(layout.constants_count)?;
        if count == 0 {
            None
        } else if count > MAX_DRAW_CONSTANTS {
            return Err(Error::RootRange);
        } else {
            let mut values = Vec::with_capacity(usize::from(count));
            for i in 0..count {
                values.push(context.u32(layout.constants + usize::from(i) * 4)?);
            }
            Some(RootConstants {
                root_index: record.u8(layout.constants_index)?,
                values,
            })
        }
    } else {
        None
    };

    Ok(Bindings {
        tables,
        root_srvs,
        root_uavs,
        constants,
    })
}

/// The table of one stage, if the flush binds one.
fn table(
    context: &Window,
    game: &dyn Fetch,
    layout: &Layout,
    image: GameAddress,
    record: &Window,
    stage: usize,
    dirty: u64,
) -> Result<Option<Table>, Error> {
    let root_index = record.u8(layout.table_index + stage)?;
    if root_index == 0xff {
        return Ok(None);
    }
    let cached = context.u64(layout.table_cache + stage * 8)?;
    let source = if (dirty >> stage) & STAGE_BITS == 0 && cached != 0 {
        // Clean stage with a cached handle: the flush re-binds it only under the re-bind bit (E2b
        // §4); with the bit clear it sends nothing for this stage.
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
        root_index,
        len: 0,
        source,
        slots: Vec::new(),
    };
    if source != TableSource::New {
        return Ok(Some(table));
    }
    let pointer = record.u64(layout.table_layout + stage * 8)?;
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

/// What the flush would copy into the table for the flat slot `from`, by the layout's entry. The
/// compute-state decoder builds the same tables and shares this (`crate::compute_state`).
pub(crate) fn holds(
    context: &Window,
    game: &dyn Fetch,
    image: GameAddress,
    flat: &Flat,
    kind: SlotKind,
    from: u32,
    entry: u32,
) -> Result<Holds, Error> {
    let from = from as usize;
    let object = context.u64(flat.objects + from * 8)?;
    // A kind whose array has no inline counts (the UAVs) never takes the inline path (V5's `FLAT`).
    if let Some(inline) = flat.inline {
        let pending = context.u16(inline + from * 2)?;
        if pending != 0 {
            if object == 0 {
                return Err(Error::Inline);
            }
            let reader = fetch(game, GameAddress(object), usize::from(pending))?;
            let mut bytes = Vec::with_capacity(usize::from(pending));
            for i in 0..usize::from(pending) {
                bytes.push(reader.u8(i)?);
            }
            return Ok(Holds::Inline(bytes));
        }
    }
    let (address, null) = if object != 0 {
        let at = GameAddress(
            object
                .checked_add(flat.handle as u64)
                .ok_or(Error::Address)?,
        );
        (fetch(game, at, 8)?.u64(0)?, false)
    } else {
        let dimension = match kind {
            SlotKind::Constant => 0,
            _ if entry & 0x8000 != 0 => 4,
            _ => (entry >> 12) & 3,
        };
        let at = image
            .0
            .checked_add(flat.null)
            .and_then(|at| at.checked_add(u64::from(dimension) * 8))
            .ok_or(Error::Address)?;
        (fetch(game, GameAddress(at), 8)?.u64(0)?, true)
    };
    if address == 0 {
        return Err(Error::NoDescriptor);
    }
    let record = fetch(game, GameAddress(address), 32)?.bytes::<32>(0)?;
    Ok(if null {
        Holds::Null(record)
    } else {
        Holds::View(record)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input_assembly::tests::{Context, Fake};

    const L: Layout = BUILD_1_0_2_1;
    const PROGRAM: u64 = 0x30_0010;
    const LAYOUT: u64 = 0x40_0000;
    const SRV_OBJECT: u64 = 0x50_0000;
    const UAV_OBJECT: u64 = 0x51_0000;
    const CBV_OBJECT: u64 = 0x52_0000;
    const RECORD: u64 = 0x60_0000;
    const IMAGE: u64 = 0x1_4000_0000;
    const ALL_TABLES: u64 = 0xf_ffff;

    /// A context and its program: stage 0 is a new table with a three-descriptor layout (one SRV
    /// at 0, one UAV at 1, one CBV at 2), all three views bound and their descriptors readable.
    fn scene() -> (Context, Fake) {
        let mut c = Context(vec![0; L.window.1]);
        c.put(L.program, &PROGRAM.to_le_bytes());
        let mut f = Fake::default();
        f.region(PROGRAM + L.root_block as u64, L.root_block_len);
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

    fn run(c: &Context, f: &Fake, dirty: u64) -> Result<Bindings, Error> {
        decode(&c.window(L.window), f, &L, GameAddress(IMAGE), dirty)
    }

    #[test]
    fn every_field_is_in_the_window() {
        let (start, end) = L.window;
        for (at, size) in [
            (L.program, 8),
            (L.table_override, 4 * 8),
            (L.table_cache, 4 * 8),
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
        const {
            assert!(
                L.table_index + STAGES <= L.root_block + L.root_block_len,
                "the root block"
            )
        };
        for at in [L.table_layout, L.table_index] {
            assert!(
                (L.root_block..L.root_block + L.root_block_len).contains(&at),
                "{at:#x}"
            );
        }
    }

    #[test]
    fn a_new_table_carries_its_slots() {
        let (c, f) = scene();
        let bindings = run(&c, &f, 0).unwrap();
        assert_eq!(bindings.tables.len(), 1);
        let table = &bindings.tables[0];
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
        // With the re-bind bit clear the stage sends nothing, cached handle or not.
        let quiet = run(&c, &f, 0).unwrap();
        assert!(quiet.tables.is_empty());
        // The re-bind bit binds the cached handle as it is, with no slots.
        let bindings = run(&c, &f, REBIND_DIRTY).unwrap();
        assert_eq!(bindings.tables[0].source, TableSource::Kept(0xabc0));
        assert!(bindings.tables[0].slots.is_empty());
        // Its own stage bit forces a new table even though a handle is cached.
        let forced = run(&c, &f, 1).unwrap();
        assert_eq!(forced.tables[0].source, TableSource::New);
    }

    #[test]
    fn a_ready_table_takes_the_override_handle() {
        let (mut c, f) = scene();
        c.put(L.table_override, &0x7700u64.to_le_bytes());
        let bindings = run(&c, &f, 1).unwrap();
        assert_eq!(bindings.tables[0].source, TableSource::Override(0x7700));
        assert!(bindings.tables[0].slots.is_empty());
    }

    #[test]
    fn an_inline_slot_carries_its_bytes() {
        let (mut c, mut f) = scene();
        c.put(L.srv.inline.unwrap(), &4u16.to_le_bytes());
        f.put(SRV_OBJECT, &[1, 2, 3, 4]);
        let bindings = run(&c, &f, 0).unwrap();
        assert_eq!(
            bindings.tables[0].slots[0].holds,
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
        let bindings = run(&c, &f, ROOT_SRV_DIRTY | ROOT_UAV_DIRTY).unwrap();
        assert_eq!(
            bindings.root_srvs,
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
            bindings.root_uavs,
            [RootView {
                root_index: 6,
                address: 0x3000
            }]
        );
        // Without their bits nothing goes out.
        let bindings = run(&c, &f, 0).unwrap();
        assert!(bindings.root_srvs.is_empty() && bindings.root_uavs.is_empty());
    }

    #[test]
    fn root_constants_carry_their_dwords() {
        let (mut c, mut f) = scene();
        f.put(PROGRAM + L.constants_index as u64, &[1, 2]);
        c.put(L.constants, &7u32.to_le_bytes());
        c.put(L.constants + 4, &8u32.to_le_bytes());
        let bindings = run(&c, &f, ROOT_CONSTANTS_DIRTY).unwrap();
        assert_eq!(
            bindings.constants,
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
        let c = Context(vec![0; L.window.1]);
        let f = Fake::default();
        assert_eq!(run(&c, &f, ALL_TABLES), Err(Error::NoProgram));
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
        let at = GameAddress(0xdead_0000 + L.root_block as u64);
        assert_eq!(
            run(&c, &f, 0),
            Err(Error::Unfetched(Unfetched {
                at,
                len: L.root_block_len,
            }))
        );
    }

    #[test]
    fn a_window_too_short_is_an_error() {
        let (c, mut f) = scene();
        let image = GameAddress(IMAGE);
        let (start, end) = L.window;
        // The window starts one past the first flat slot, which then wraps.
        let late = c.window((start + 1, end));
        assert!(matches!(
            decode(&late, &f, &L, image, 0),
            Err(Error::Short(_))
        ));
        // A full set of root constants reaches the window's last byte; a window one byte short
        // cuts the last dword.
        f.put(PROGRAM + L.constants_count as u64, &[16]);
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
            |l: &mut Layout| l.program += 1,
            |l: &mut Layout| l.root_srv += 1,
            |l: &mut Layout| l.root_uav += 1,
            |l: &mut Layout| l.constants += 1,
            |l: &mut Layout| l.constants_index += 1,
            |l: &mut Layout| l.constants_count += 1,
            |l: &mut Layout| l.srv_index += 1,
            |l: &mut Layout| l.srv_count += 1,
            |l: &mut Layout| l.uav_index += 1,
            |l: &mut Layout| l.uav_count += 1,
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
            |l: &mut Layout| l.table_cache += 1,
            |l: &mut Layout| l.table_index += 1,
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
            |l: &mut Layout| l.table_layout += 1,
            |l: &mut Layout| l.layout_len += 1,
            |l: &mut Layout| l.layout_srvs += 1,
            |l: &mut Layout| l.layout_uavs += 1,
            |l: &mut Layout| l.layout_cbvs += 1,
            |l: &mut Layout| l.layout_entries += 1,
            |l: &mut Layout| l.srv.objects += 1,
            |l: &mut Layout| l.uav.objects += 1,
            |l: &mut Layout| l.cbv.objects += 1,
            |l: &mut Layout| l.srv.handle += 1,
            |l: &mut Layout| l.uav.handle += 1,
            |l: &mut Layout| l.cbv.handle += 1,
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
    fn the_build_layout_pins_every_offset_to_the_study() {
        // E2b §4, §5 (the root block); V5's `FLAT` and V6 §4.2 (the flat arrays).
        assert_eq!(L.window, (0x40, 0x47a88));
        assert_eq!(L.program, 0x12328);
        assert_eq!(L.table_override, 0x32160);
        assert_eq!(L.table_cache, 0x32180);
        assert_eq!(L.root_srv, 0xda40);
        assert_eq!(L.root_uav, 0xda80);
        assert_eq!(L.constants, 0x47a48);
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
        assert_eq!(L.root_block, 0x30);
        assert_eq!(L.root_block_len, 0x2c);
        assert_eq!(L.table_layout, 0x30);
        assert_eq!(L.table_index, 0x50);
        assert_eq!(L.constants_index, 0x56);
        assert_eq!(L.constants_count, 0x57);
        assert_eq!(L.srv_index, 0x58);
        assert_eq!(L.srv_count, 0x59);
        assert_eq!(L.uav_index, 0x5a);
        assert_eq!(L.uav_count, 0x5b);
        assert_eq!(L.layout_len, 0x08);
        assert_eq!(L.layout_srvs, 0x0b);
        assert_eq!(L.layout_uavs, 0x0d);
        assert_eq!(L.layout_cbvs, 0x0f);
        assert_eq!(L.layout_entries, 0x18);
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
        f.put(PROGRAM + L.constants_count as u64, &[17]);
        assert_eq!(run(&c, &f, ROOT_CONSTANTS_DIRTY), Err(Error::RootRange));
    }
}
