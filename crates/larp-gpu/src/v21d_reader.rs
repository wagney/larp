//! V21d direct graphics-pass reader (moesuito-dev/porto#621): the title's half
//! of V6's `direct` on larp. It reads, from the engine's graphics context,
//! the full-screen draw at V6's call site (`crate::v21d::CALL_SITE_RVA`) into a
//! [`Direct`], for `crate::v21d_direct` to record on larp's host list in place
//! of the title's flush.
//!
//! Ported from `victory-native`'s V6 (`victory-loader/src/v6_context.rs`,
//! `v6_context/direct.rs`, `v6_context/site.rs`; `victory-core/src/v6_direct.rs`),
//! on V21c's memory access ([`crate::v21c_reader::Memory`]). The context
//! offsets are V4's measured groups of the graphics flush, the table layout
//! record and the flat slots V6's note §4.2, the callback its §5.4 (reference
//! build 1.0.2.1; the call site's bytes are hash-checked before any hook).
//!
//! **Two steps, around the engine's pre-draw callback.** [`before_callback`]
//! refuses what does not depend on the tables (list, program, pipeline,
//! target, geometry, topology, an unknown callback, root constants or root
//! views). [`Site::callback`] then runs the engine's callback as the draw
//! would (it can make more of the context dirty and write flat slots), and
//! [`read_direct`] reads the tables with the dirty word the flush would get.
//! A refusal after the callback is allowed: the original then finds the
//! callback with nothing to do (V6 note §5.4, A).
//!
//! **What the skipped draw leaves behind.** The dirty bits stay as they were,
//! so the engine's next draw sets all of it again; larp's recorder sets the
//! draw's state through larp's own `draw::State` setters, so larp's view of the
//! host list stays true (`crate::v21d_direct`).

use crate::v21c_reader::{BarrierFlush, DirectView, Heaps, Memory};

/// The pending dirty word, and the part of it that reaches the graphics half.
const PENDING: u64 = 0x20;
const MERGE_TO_GRAPHICS: u64 = 0x03ff_fffd_ffff;
/// The graphics dirty word, the compute half after it, and the part of the
/// pending word that reaches the compute half.
const MASK: u64 = 0x12520;
const MASK_COMPUTE: u64 = MASK + 8;
const MERGE_TO_COMPUTE: u64 = 0x0372_0002_f0ff;
/// The callback before a draw, the dirty bits that ask for it, and the only
/// one this context is ever given (an RVA; V6 note §5.4).
const CALLBACK: u64 = 0x122c0;
const CALLBACK_BITS: u64 = 0x300_0000_0000;
pub const KNOWN_CALLBACK: u64 = 0x4e3_0830;
/// The callback's argument, the word that keeps it from splitting the list,
/// and what is added to it while the callback runs.
const ARGUMENT: u64 = 0x122c8;
const GUARD: u64 = 0x12198;
const GUARDED: u32 = 0x0400_0000;
/// The byte the draw sets after its flush.
const FLUSHED: u64 = 0x121a4;

/// The command list (`GFX.list`).
const LIST: u64 = 0x127c8;
/// The program, its ready-made pipeline's entry, and the input layout.
const PROGRAM: u64 = 0x12328;
const OVERRIDE: u64 = 0x12330;
const INPUT_LAYOUT: u64 = 0x12320;
/// The entry's built flag (top bit) and its pipeline.
const ENTRY_BUILT: u64 = 0x1d;
const ENTRY_PIPELINE: u64 = 0x38;
/// Not zero: a ready-made pipeline is used only once its built flag is set.
const WAIT_FOR_BUILT: u64 = 0x126e2;
/// The program's root signature.
const PROGRAM_ROOT_SIGNATURE: u64 = 0x80;
/// The program's table layouts (one per group), root indices and counts.
const PROGRAM_TABLE_LAYOUT: u64 = 0x30;
const PROGRAM_TABLE_INDEX: u64 = 0x50;
const PROGRAM_CONST_COUNT: usize = 0x57 - 0x50;
const PROGRAM_SRV_COUNT: usize = 0x59 - 0x50;
const PROGRAM_UAV_COUNT: usize = 0x5b - 0x50;
/// V36: the program block's words the reader takes (the table layouts at // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
/// `+0x30..` to the root signature at `+0x80`), one checked read. // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
const PROGRAM_WINDOW_AT: u64 = PROGRAM_TABLE_LAYOUT; // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
const PROGRAM_WINDOW: usize = (PROGRAM_ROOT_SIGNATURE + 8 - PROGRAM_WINDOW_AT) as usize; // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
/// V36: the pipeline entry's built byte to its pipeline word, one checked read. // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
const ENTRY_WINDOW: usize = (ENTRY_PIPELINE + 8 - ENTRY_BUILT) as usize; // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
/// V36: the target view's resource word to its handle word, one checked read. // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
const VIEW_WINDOW_AT: u64 = VIEW_RESOURCE; // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
const VIEW_WINDOW: usize = (VIEW_HANDLE + 8 - VIEW_WINDOW_AT) as usize; // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
/// The program block read as one window, when the reader takes windows. // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
type Block = Option<[u8; PROGRAM_WINDOW]>; // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
/// Table groups the program has root indices for.
const TABLE_GROUPS: usize = 4;
/// The targets: the views array, the depth view, the count, a view's
/// descriptor handle, resource and format, and the first target's size.
const VIEWS: u64 = 0x12640;
const DEPTH_VIEW: u64 = 0x12680;
const TARGET_COUNT: u64 = 0x1268c;
const VIEW_HANDLE: u64 = 0x20;
const VIEW_RESOURCE: u64 = 0x08;
const VIEW_FORMAT: u64 = 0x13;
const TARGET_SIZE: u64 = 0x126e4;
/// Geometry: vertex buffers bound, and the topology byte.
const VB_COUNT: u64 = 0x12530;
const TOPOLOGY: u64 = 0x1237d;
/// The title's quad sample mask (the `u64` the flush sends as the list's
/// slot 142 under its pipeline bit; vn V4 pipeline-state group). All ones:
/// no mask, every sample of the quad drawn.
const QUAD_MASK: u64 = 0x12360;
/// Viewport (6 `f32`) and scissor (4 `i32`).
const VIEWPORT: u64 = 0x12338;
const SCISSOR: u64 = 0x12350;
/// The dynamic output state the flush sets (E2e).
const BLEND_FACTOR: u64 = 0x12310;
const STENCIL_REF: u64 = 0x12368;
const DEPTH_BOUNDS: u64 = 0x12370;
/// Where the flush takes a group's table from: its override and its cache,
/// and the dirty bits of a group.
const TABLE_OVERRIDE: u64 = 0x32160;
const TABLE_CACHE: u64 = 0x32180;
const STAGE_BITS: u64 = 0x1011;
/// The title's shader-visible heaps (image globals, as V21c's reader).
const IMAGE_VIEW_HEAP: u64 = 0x75e_7390;
const IMAGE_SAMPLER_HEAP: u64 = 0x75e_73d8;
/// The layout record's number of unordered access views.
const UNORDERED_COUNT: usize = 0x0d;
/// The console topologies with no PC equivalent (V6's candidate filter).
const CONSOLE_TOPOLOGIES: [u8; 3] = [6, 0x11, 0x13];

/// Views a [`Direct`] carries.
pub const VIEWS_MOST: usize = 8;
/// Bytes of the one constant buffer a [`Direct`] carries by value.
pub const CONSTANT_BYTES: usize = 256;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    ShaderResource,
    Constant,
}

/// One kind's flat slots in the context (V6 note §4.2).
struct Flat {
    kind: Kind,
    /// The layout record's byte with the number of its entries.
    count_at: usize,
    /// The array of bound objects, its length, its pending inline byte counts.
    objects: u64,
    len: u32,
    inline: u64,
    /// Where a bound object keeps its descriptor's address.
    handle_at: u64,
    /// Where the image keeps the null descriptors' addresses.
    null: u64,
}

const SHADER_RESOURCES: Flat = Flat {
    kind: Kind::ShaderResource,
    count_at: 0x0b,
    objects: 0x40,
    len: 1840,
    inline: 0x6200,
    handle_at: 0x18,
    null: 0x75e_7540,
};
const CONSTANTS: Flat = Flat {
    kind: Kind::Constant,
    count_at: 0x0f,
    objects: 0x5540,
    len: 408,
    inline: 0x70c0,
    handle_at: 0x38,
    null: 0x75e_7598,
};

/// Why a draw is not recorded: its reason, stable for the report line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// Refused, with its reason; the original runs.
    Why(&'static str),
    /// The recorder answered Ok, but its draw never reached a host list
    /// (`v21d_direct::checked`): counted as lost, the original runs.
    Lost,
}

impl Refusal {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Why(why) => why,
            Self::Lost => "lost",
        }
    }
}

type R<T> = Result<T, Refusal>;

const fn no(why: &'static str) -> Refusal {
    Refusal::Why(why)
}

/// The table's one constant buffer, by value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Constants {
    /// Its place in the table.
    pub at: u16,
    /// Bytes, at most [`CONSTANT_BYTES`]; 0: the table has none.
    pub len: u32,
    pub bytes: [u8; CONSTANT_BYTES],
}

impl Default for Constants {
    fn default() -> Self {
        Self {
            at: 0,
            len: 0,
            bytes: [0; CONSTANT_BYTES],
        }
    }
}

/// The draw at V6's call site, read whole after the engine's callback (plain
/// values; no D3D12 type crosses the hook).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Direct {
    pub list: u64,
    pub program: u64,
    pub pipeline: u64,
    pub heaps: Heaps,
    /// The colour target's descriptor handle (the title's view record), its
    /// resource and format, and the first target's size.
    pub target: u64,
    pub target_resource: u64,
    pub target_format: u8,
    pub target_size: [u32; 2],
    pub vertices: u32,
    pub instances: u32,
    pub first_vertex: u32,
    /// The engine's topology value, as the flush sends it to the title's API.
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
}

impl Direct {
    /// The table's shader resource views.
    pub fn views(&self) -> &[DirectView] {
        &self.views[..(self.count as usize).min(VIEWS_MOST)]
    }
}

/// The address and size of the constant buffer view whose record starts
/// with these words, or `None`. Only larp's descriptor code knows how a
/// record names a view, so the recorder gives this.
pub type ConstantOf<'a> = &'a dyn Fn(&[u32; 3]) -> Option<(u64, u32)>;

/// The draw's arguments.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Counts {
    pub vertices: u32,
    pub instances: u32,
    pub first_vertex: u32,
}

/// The rect the flush sends, from the scissor `(x, y, width, height)` and the
/// viewport's first four floats (V4's `clamped_rect`).
pub fn clamped_rect(scissor: [i32; 4], viewport: [f32; 4]) -> [i32; 4] {
    fn cvtt(f: f32) -> i32 {
        if f.is_nan() || f >= 2_147_483_648.0 || f < -2_147_483_648.0 {
            i32::MIN
        } else {
            f as i32
        }
    }
    fn edge(e: i32, low: i32, high: i32) -> i32 {
        if low > e { low } else { e.min(high) }
    }
    let [x, y, w, h] = scissor;
    let [vx, vy, vw, vh] = viewport;
    let (min_x, min_y) = (cvtt(vx), cvtt(vy));
    let (max_x, max_y) = (cvtt(vx + vw), cvtt(vy + vh));
    [
        edge(x, min_x, max_x),
        edge(y, min_y, max_y),
        edge(x.wrapping_add(w), min_x, max_x),
        edge(y.wrapping_add(h), min_y, max_y),
    ]
}

fn le_words<const N: usize>(b: &[u8]) -> [u32; N] {
    std::array::from_fn(|i| {
        u32::from_le_bytes([b[i * 4], b[i * 4 + 1], b[i * 4 + 2], b[i * 4 + 3]])
    })
}

fn floats<const N: usize>(b: &[u8]) -> [f32; N] {
    le_words::<N>(b).map(f32::from_bits)
}

struct Reader<'a> {
    memory: &'a dyn Memory,
    base: u64,
    ctx: u64,
    /// V36: adjacent fields off the context read as one window each. // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    windows: bool, // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
}

impl Reader<'_> {
    /// V36: `W` bytes at `at` in one read when the reader takes windows; else none. // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    fn window<const W: usize>(&self, at: u64) -> R<Option<[u8; W]>> { // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        if self.windows { self.bytes(at).map(Some) } else { Ok(None) } // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    } // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    /// V36: the `N` bytes at `at`, from `window` (read at `window_at`) when // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    /// there is one, else read as before. // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    fn taken<const N: usize, const W: usize>(&self, window: &Option<[u8; W]>, window_at: u64, at: u64) -> R<[u8; N]> { // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        let Some(w) = window else { return self.bytes(at) }; // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        let i = at.checked_sub(window_at).map(|i| i as usize).filter(|i| i + N <= W).ok_or(no("unreadable"))?; // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        let mut b = [0; N]; // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        b.copy_from_slice(&w[i..i + N]); // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        Ok(b) // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    } // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    fn bytes<const N: usize>(&self, at: u64) -> R<[u8; N]> {
        let mut b = [0; N];
        self.memory
            .read(at, &mut b)
            .then_some(b)
            .ok_or(no("unreadable"))
    }
    fn u64(&self, at: u64) -> R<u64> {
        self.bytes(at).map(u64::from_le_bytes)
    }
    fn field<const N: usize>(&self, at: u64) -> R<[u8; N]> {
        self.bytes(self.ctx + at)
    }
    fn word(&self, at: u64) -> R<u64> {
        self.field(at).map(u64::from_le_bytes)
    }

    /// The list, the program and its pipeline, one colour target and no
    /// depth, no geometry, and a topology the PC has.
    fn head(&self) -> R<Head> {
        let list = self.word(LIST)?;
        if list == 0 {
            return Err(no("no list"));
        }
        let program = self.word(PROGRAM)?;
        if program < 0x1_0000 {
            return Err(no("no program"));
        }
        let entry = self.word(OVERRIDE)?;
        if entry == 0 {
            return Err(no("no ready-made pipeline"));
        }
        let entry_w = self.window::<ENTRY_WINDOW>(entry + ENTRY_BUILT)?; // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        let [built] = self.taken(&entry_w, entry + ENTRY_BUILT, entry + ENTRY_BUILT)?; // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        let built = built & 0x80 != 0; // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        let pipeline = u64::from_le_bytes(self.taken(&entry_w, entry + ENTRY_BUILT, entry + ENTRY_PIPELINE)?); // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        if pipeline == 0 || (!built && self.field::<1>(WAIT_FOR_BUILT)? != [0]) {
            return Err(no("pipeline pending"));
        }
        let block: Block = self.window(program + PROGRAM_WINDOW_AT)?; // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        if u64::from_le_bytes(self.taken(&block, program + PROGRAM_WINDOW_AT, program + PROGRAM_ROOT_SIGNATURE)?) == 0 { // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
            return Err(no("no root signature"));
        }
        let view = self.word(VIEWS)?;
        let count = u32::from_le_bytes(self.field(TARGET_COUNT)?);
        if count != 1 || view == 0 || self.word(DEPTH_VIEW)? != 0 {
            return Err(no("targets"));
        }
        let view_w = self.window::<VIEW_WINDOW>(view + VIEW_WINDOW_AT)?; // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        let target = u64::from_le_bytes(self.taken(&view_w, view + VIEW_WINDOW_AT, view + VIEW_HANDLE)?); // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        if target == 0 {
            return Err(no("targets"));
        }
        let target_resource = u64::from_le_bytes(self.taken(&view_w, view + VIEW_WINDOW_AT, view + VIEW_RESOURCE)?); // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        let [target_format] = self.taken(&view_w, view + VIEW_WINDOW_AT, view + VIEW_FORMAT)?; // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        let target_size = le_words::<2>(&self.field::<8>(TARGET_SIZE)?);
        if self.field::<4>(VB_COUNT)? != [0; 4] || self.word(INPUT_LAYOUT)? != 0 {
            return Err(no("geometry"));
        }
        let topology = self.field::<1>(TOPOLOGY)?[0];
        if CONSOLE_TOPOLOGIES.contains(&topology) {
            return Err(no("topology"));
        }
        // The flush would send a mask other than all ones, and larp would draw
        // its quad-mask variant: not this recorder's shape.
        if self.word(QUAD_MASK)? != u64::MAX {
            return Err(no("quad mask"));
        }
        Ok(Head {
            list,
            program,
            block, // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
            pipeline,
            target,
            target_resource,
            target_format,
            target_size,
            topology,
        })
    }

    /// The callback at the call: refused when it is due and not the known one.
    fn at_call(&self) -> R<bool> {
        let dirty = self.word(MASK)? | (self.word(PENDING)? & MERGE_TO_GRAPHICS);
        let callback = self.word(CALLBACK)?;
        let pending = dirty & CALLBACK_BITS != 0 && callback != 0;
        if pending && callback != self.base.wrapping_add(KNOWN_CALLBACK) {
            return Err(no("unknown callback"));
        }
        Ok(pending)
    }

    /// The program's root indices; refused with root constants or root views.
    fn root(&self, program: u64, block: &Block) -> R<[u8; 12]> { // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        let root: [u8; 12] = self.taken(block, program + PROGRAM_WINDOW_AT, program + PROGRAM_TABLE_INDEX)?; // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        if [PROGRAM_CONST_COUNT, PROGRAM_SRV_COUNT, PROGRAM_UAV_COUNT]
            .iter()
            .any(|&at| root[at] != 0)
        {
            return Err(no("root arguments"));
        }
        Ok(root)
    }

    /// Whether the flush would make the table of `group` anew (not keep its
    /// cached one nor take an override).
    fn is_new(&self, group: usize, dirty: u64) -> R<bool> {
        let cached = self.word(TABLE_CACHE + group as u64 * 8)?;
        if (dirty >> group) & STAGE_BITS == 0 && cached != 0 {
            return Ok(false);
        }
        Ok(self.word(TABLE_OVERRIDE + group as u64 * 8)? == 0)
    }

    /// Flat slot `from`'s bound object and its pending inline byte count.
    fn bound(&self, f: &Flat, from: u32) -> R<(u64, u16)> {
        let from = u64::from(from);
        let object = self.u64(self.ctx + f.objects + from * 8)?;
        let inline = u16::from_le_bytes(self.bytes(self.ctx + f.inline + from * 2)?);
        Ok((object, inline))
    }

    /// The descriptor the flush copies for a slot: the bound object's, or with
    /// none the image's null descriptor for the layout entry `e`.
    fn handle(&self, f: &Flat, e: u32, object: u64) -> R<u64> {
        let handle = if object != 0 {
            self.u64(object + f.handle_at)?
        } else {
            let dimension = match f.kind {
                Kind::Constant => 0,
                _ if e & 0x8000 != 0 => 4,
                _ => (e >> 12) & 3,
            };
            self.u64(self.base + f.null + u64::from(dimension) * 8)?
        };
        if handle == 0 {
            return Err(no("no descriptor"));
        }
        Ok(handle)
    }

    fn record(&self, handle: u64) -> R<[u32; 3]> {
        self.memory
            .read_descriptor_words3(handle)
            .ok_or(no("unreadable descriptor"))
    }

    /// The slots of the table of `group` the flush would make, into `d`.
    fn table_into(&self, d: &mut Direct, group: usize, constant_of: ConstantOf, block: &Block) -> R<()> { // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        let at = d.program + PROGRAM_TABLE_LAYOUT + group as u64 * 8; // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        let layout = u64::from_le_bytes(self.taken(block, d.program + PROGRAM_WINDOW_AT, at)?); // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        if layout == 0 {
            return Err(no("layout"));
        }
        let head: [u8; 0x18] = self.bytes(layout)?;
        d.len = u32::from(u16::from_le_bytes([head[8], head[9]]));
        if d.len == 0 {
            return Err(no("table"));
        }
        if head[UNORDERED_COUNT] != 0 {
            return Err(no("unordered views"));
        }
        let mut entry = layout + 0x18;
        for f in [&SHADER_RESOURCES, &CONSTANTS] {
            for _ in 0..head[f.count_at] {
                let e = u32::from_le_bytes(self.bytes(entry)?);
                entry += 4;
                let (from, at) = (e & 0x7ff, (e >> 16) & 0x3ff);
                if at >= d.len {
                    return Err(no("layout"));
                }
                if from >= f.len {
                    return Err(no("slot range"));
                }
                let (object, inline) = self.bound(f, from)?;
                if f.kind == Kind::Constant {
                    self.constants_into(d, f, e, at, object, inline, constant_of)?;
                    continue;
                }
                if inline != 0 {
                    return Err(no("inline view"));
                }
                let words = self.record(self.handle(f, e, object)?)?;
                let view = d
                    .views
                    .get_mut(d.count as usize)
                    .ok_or(no("too many views"))?;
                *view = DirectView {
                    at: at as u16,
                    unordered: 0,
                    words,
                };
                d.count += 1;
            }
        }
        Ok(())
    }

    /// The table's one constant buffer, by value: its pending inline bytes,
    /// or the bytes its view names.
    #[allow(clippy::too_many_arguments)]
    fn constants_into(
        &self,
        d: &mut Direct,
        f: &Flat,
        e: u32,
        at: u32,
        object: u64,
        inline: u16,
        constant_of: ConstantOf,
    ) -> R<()> {
        if d.constants.len != 0 {
            return Err(no("two constant buffers"));
        }
        let (from, len) = if inline != 0 {
            if object == 0 {
                return Err(no("inline constants without bytes"));
            }
            (object, u32::from(inline))
        } else {
            if object == 0 {
                return Err(no("null constant buffer"));
            }
            let words = self.record(self.handle(f, e, object)?)?;
            constant_of(&words).ok_or(no("constant view unknown"))?
        };
        if len == 0 || len as usize > CONSTANT_BYTES {
            return Err(no("constants do not fit"));
        }
        let mut bytes = [0u8; CONSTANT_BYTES];
        if !self.memory.read(from, &mut bytes[..len as usize]) {
            return Err(no("constants unreadable"));
        }
        d.constants = Constants {
            at: at as u16,
            len,
            bytes,
        };
        Ok(())
    }
}

struct Head {
    list: u64,
    program: u64,
    block: Block, // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    pipeline: u64,
    target: u64,
    target_resource: u64,
    target_format: u8,
    target_size: [u32; 2],
    topology: u8,
}

/// Before the callback: refuses what does not need the tables. Says whether
/// the callback is due.
pub fn before_callback(memory: &dyn Memory, base: u64, ctx: u64) -> R<bool> {
    let r = Reader { memory, base, ctx, windows: false }; // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    let head = r.head()?;
    let pending = r.at_call()?;
    r.root(head.program, &head.block)?; // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    Ok(pending)
}

/// After the callback: the draw of `counts` whole, with `dirty` the word the
/// flush would get. Only one table, made anew by the flush, of shader resource
/// views and at most one constant buffer.
pub fn read_direct(
    memory: &dyn Memory,
    base: u64,
    ctx: u64,
    counts: Counts,
    dirty: u64,
    constant_of: ConstantOf,
) -> R<Direct> {
    read_direct_in(Reader { memory, base, ctx, windows: false }, counts, dirty, constant_of) // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
} // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725

/// V36: [`read_direct`] with the program block, the pipeline entry and the // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
/// target view each read as one window. With the switch on this is the only // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
/// read of the head, after the engine's callback (nothing is read before it but // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
/// what [`Site::callback`] loads). // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
pub fn read_direct_once( // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    memory: &dyn Memory, // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    base: u64, // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    ctx: u64, // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    counts: Counts, // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    dirty: u64, // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    constant_of: ConstantOf, // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
) -> R<Direct> { // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    read_direct_in(Reader { memory, base, ctx, windows: true }, counts, dirty, constant_of) // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
} // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725

/// V36: [`read_direct_once`] at V21d's call site, by plain loads inside the // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
/// context span and the two heap globals ([`crate::v36::AtCall`]), the // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
/// checked path for everything else. // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
/// // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
#[doc = "# Safety"] // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
/// In place of the engine's draw at V21d's call site, on the title's thread, // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
/// with the context it passed; `base` is its image's. That context is the // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
/// same thread-local current context V21c's call site passes (both load it // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
/// from the same thread-local slot; porto-re `notes/V36-plain-read-fields.md`, // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
/// V21d's section), so it is at least [`crate::v36::CTX_SPAN`] long. // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
pub unsafe fn read_at_call( // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    base: u64, // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    ctx: u64, // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    counts: Counts, // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    dirty: u64, // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    constant_of: ConstantOf, // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
) -> R<Direct> { // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    // SAFETY: the caller's promise, as `AtCall::over_process` asks. // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    match unsafe { crate::v36::AtCall::over_process(ctx, heap_globals(base)) } { // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        Some(m) => read_direct_once(&m, base, ctx, counts, dirty, constant_of), // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        None => read_direct_once(&crate::v21c_reader::Process, base, ctx, counts, dirty, constant_of), // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    } // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
} // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725

/// The image's view and sampler heap globals, for V36's plain ranges. // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
fn heap_globals(base: u64) -> [u64; 2] { // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    if base == 0 { return [0, 0]; } // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    [base.wrapping_add(IMAGE_VIEW_HEAP), base.wrapping_add(IMAGE_SAMPLER_HEAP)] // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
} // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725

/// The draw read whole from the head on, by `r`. // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
fn read_direct_in(r: Reader, counts: Counts, dirty: u64, constant_of: ConstantOf) -> R<Direct> { // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    let base = r.base; // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    let h = r.head()?;
    let root = r.root(h.program, &h.block)?; // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    let mut one = None;
    for (group, &root_index) in root[..TABLE_GROUPS].iter().enumerate() {
        if root_index != 0xff && one.replace((group, root_index)).is_some() {
            return Err(no("more than one table"));
        }
    }
    let (group, root_index) = one.ok_or(no("no table"))?;
    if !r.is_new(group, dirty)? {
        return Err(no("table not made anew"));
    }
    let heaps = Heaps {
        views: r.u64(base + IMAGE_VIEW_HEAP)?,
        samplers: r.u64(base + IMAGE_SAMPLER_HEAP)?,
    };
    if heaps.views == 0 || heaps.samplers == 0 {
        return Err(no("no heaps"));
    }
    let viewport: [f32; 6] = floats(&r.field::<24>(VIEWPORT)?);
    let [x, y, w, hh, ..] = viewport;
    let scissor = le_words::<4>(&r.field::<16>(SCISSOR)?).map(|v| v as i32);
    let mut d = Direct {
        list: h.list,
        program: h.program,
        pipeline: h.pipeline,
        heaps,
        target: h.target,
        target_resource: h.target_resource,
        target_format: h.target_format,
        target_size: h.target_size,
        vertices: counts.vertices,
        instances: counts.instances,
        first_vertex: counts.first_vertex,
        topology: h.topology,
        viewport,
        scissor: clamped_rect(scissor, [x, y, w, hh]),
        blend_factor: floats(&r.field::<16>(BLEND_FACTOR)?),
        stencil_ref: u32::from_le_bytes(r.field(STENCIL_REF)?),
        depth_bounds: floats(&r.field::<8>(DEPTH_BOUNDS)?),
        root_index: u32::from(root_index),
        len: 0,
        count: 0,
        views: [DirectView::default(); VIEWS_MOST],
        constants: Constants::default(),
    };
    r.table_into(&mut d, group, constant_of, &h.block)?; // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    if d.count == 0 && d.constants.len == 0 {
        return Err(no("empty table"));
    }
    Ok(d)
}

/// The queued barriers the draw's flush would send, flushed by the title's
/// own function (V21c's), on the title's thread. After it the original finds
/// none queued, so they are sent once either way.
///
/// # Safety
/// On the title's thread that owns `ctx`, with its command list live; `flush`
/// is the verified `BarrierFlush` of this image.
pub unsafe fn flush_barriers(ctx: u64, flush: Option<BarrierFlush>) -> R<()> {
    let queued = crate::v21c_reader::queued_barriers(ctx).ok_or(no("barrier count unreadable"))?;
    if queued == 0 {
        return Ok(());
    }
    let flush = flush.ok_or(no("no barrier flush"))?;
    // SAFETY: the caller's promise.
    unsafe { flush.flush(ctx) };
    Ok(())
}

/// A draw about to be made on this thread (V6's `Site`).
pub struct Site {
    base: u64,
    ctx: u64,
    _thread: std::marker::PhantomData<*const ()>,
}

impl Site {
    /// # Safety
    /// Called in place of the engine's draw, on the title's thread, with the
    /// context the title passed; `base` is its image's. The value does not
    /// outlive the call it was made in.
    pub unsafe fn new(base: u64, ctx: u64) -> Self {
        Site {
            base,
            ctx,
            _thread: std::marker::PhantomData,
        }
    }

    fn at<T>(&self, field: u64) -> *mut T {
        (self.ctx + field) as *mut T
    }

    /// Merges the pending dirty word as the draw does, and runs the engine's
    /// callback if it is due. The dirty word the flush would get. On a refusal
    /// nothing was changed.
    pub fn callback(&self) -> R<u64> {
        use std::sync::atomic::{AtomicU32, Ordering::AcqRel};
        // SAFETY: the draw reads and writes the same fields first, on this
        // thread (`Site::new`).
        unsafe {
            let pending = self.at::<u64>(PENDING).read_unaligned();
            let dirty = self.at::<u64>(MASK).read_unaligned() | (pending & MERGE_TO_GRAPHICS);
            let callback = self.at::<u64>(CALLBACK).read_unaligned();
            let due = dirty & CALLBACK_BITS != 0 && callback != 0;
            let guard = self.at::<*const AtomicU32>(GUARD).read_unaligned();
            if due && (callback != self.base.wrapping_add(KNOWN_CALLBACK) || guard.is_null()) {
                return Err(no("unknown callback"));
            }
            self.at::<u64>(MASK).write_unaligned(dirty);
            let compute = self.at::<u64>(MASK_COMPUTE);
            compute.write_unaligned(compute.read_unaligned() | (pending & MERGE_TO_COMPUTE));
            self.at::<u64>(PENDING).write_unaligned(0);
            if due {
                let run: unsafe extern "system" fn(u64, u64, u64) = std::mem::transmute(callback);
                (*guard).fetch_add(GUARDED, AcqRel);
                run(self.ctx, dirty, self.at::<u64>(ARGUMENT).read_unaligned());
                (*guard).fetch_sub(GUARDED, AcqRel);
            }
            Ok(self.at::<u64>(MASK).read_unaligned() | self.at::<u64>(PENDING).read_unaligned())
        }
    }

    /// The byte the draw sets after its flush, set once the recorded draw
    /// stands in for the original's.
    pub fn flushed(&self) {
        // SAFETY: as in `callback`.
        unsafe { self.at::<u8>(FLUSHED).write(1) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    const BASE: u64 = 0x1_4000_0000;
    const CTX: u64 = 0x1_0000_0000;
    const PROG: u64 = 0x2_0000_0000;
    const ENTRY: u64 = 0x2_1000_0000;
    const VIEW: u64 = 0x2_2000_0000;
    const LAYOUT: u64 = 0x2_3000_0000;
    const OBJ: u64 = 0x2_4000_0000;
    const DESC: u64 = 0x2_5000_0000;
    const CB: u64 = 0x2_6000_0000;

    #[derive(Default, Clone)]
    struct Sparse(HashMap<u64, u8>);

    impl Sparse {
        fn bytes(&mut self, at: u64, b: &[u8]) {
            for (i, x) in b.iter().enumerate() {
                self.0.insert(at + i as u64, *x);
            }
        }
        fn put(&mut self, at: u64, v: u64) {
            self.bytes(at, &v.to_le_bytes());
        }
        fn put32(&mut self, at: u64, v: u32) {
            self.bytes(at, &v.to_le_bytes());
        }
    }

    impl Memory for Sparse {
        fn read(&self, at: u64, out: &mut [u8]) -> bool {
            for (i, o) in out.iter_mut().enumerate() {
                match self.0.get(&(at + i as u64)) {
                    Some(b) => *o = *b,
                    None => return false,
                }
            }
            true
        }
    }

    const COUNTS: Counts = Counts {
        vertices: 3,
        instances: 1,
        first_vertex: 0,
    };

    fn constant_of(words: &[u32; 3]) -> Option<(u64, u32)> {
        (words[0] == 0xc0).then_some((CB, 64))
    }

    /// V6's shape: one target, a table in group 1 of two views and one
    /// constant buffer view.
    fn good() -> Sparse {
        let mut m = Sparse::default();
        m.put(CTX + LIST, 0x5000);
        m.put(CTX + PROGRAM, PROG);
        m.put(CTX + OVERRIDE, ENTRY);
        m.bytes(ENTRY + ENTRY_BUILT, &[0x80]);
        m.put(ENTRY + ENTRY_PIPELINE, 0x7000);
        m.bytes(CTX + WAIT_FOR_BUILT, &[0]);
        m.put(PROG + PROGRAM_ROOT_SIGNATURE, 0x8000);
        m.put(CTX + VIEWS, VIEW);
        m.put32(CTX + TARGET_COUNT, 1);
        m.put(CTX + DEPTH_VIEW, 0);
        m.put(VIEW + VIEW_HANDLE, 0x9000);
        m.put(VIEW + VIEW_RESOURCE, 0xa000);
        m.bytes(VIEW + VIEW_FORMAT, &[54]);
        m.put32(CTX + TARGET_SIZE, 960);
        m.put32(CTX + TARGET_SIZE + 4, 540);
        m.put32(CTX + VB_COUNT, 0);
        m.put(CTX + INPUT_LAYOUT, 0);
        m.put(CTX + QUAD_MASK, u64::MAX);
        m.bytes(CTX + TOPOLOGY, &[4]);
        m.put(CTX + MASK, 0);
        m.put(CTX + PENDING, 0);
        m.put(CTX + CALLBACK, 0);
        let mut root = [0xffu8; 12];
        root[1] = 3;
        root[PROGRAM_CONST_COUNT] = 0;
        root[PROGRAM_SRV_COUNT] = 0;
        root[PROGRAM_UAV_COUNT] = 0;
        m.bytes(PROG + PROGRAM_TABLE_INDEX, &root);
        m.put(CTX + TABLE_CACHE + 8, 0);
        m.put(CTX + TABLE_OVERRIDE + 8, 0);
        m.put(BASE + IMAGE_VIEW_HEAP, 0xb000);
        m.put(BASE + IMAGE_SAMPLER_HEAP, 0xc000);
        m.bytes(CTX + VIEWPORT, &[0; 24]);
        let vp: Vec<u8> = [0.0f32, 0.0, 960.0, 540.0, 0.0, 1.0]
            .iter()
            .flat_map(|f| f.to_le_bytes())
            .collect();
        m.bytes(CTX + VIEWPORT, &vp);
        let sc: Vec<u8> = [0i32, 0, 4096, 4096]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        m.bytes(CTX + SCISSOR, &sc);
        m.bytes(CTX + BLEND_FACTOR, &[0; 16]);
        m.put32(CTX + STENCIL_REF, 0);
        m.bytes(CTX + DEPTH_BOUNDS, &[0; 8]);
        // The layout: 3 entries, 2 views (slots 5, 6 -> places 0, 1) and a
        // constant buffer (slot 2 -> place 2).
        m.put(PROG + PROGRAM_TABLE_LAYOUT + 8, LAYOUT);
        let mut head = [0u8; 0x18];
        head[8] = 3;
        head[SHADER_RESOURCES.count_at] = 2;
        head[CONSTANTS.count_at] = 1;
        m.bytes(LAYOUT, &head);
        m.put32(LAYOUT + 0x18, 5);
        m.put32(LAYOUT + 0x1c, 6 | 1 << 16);
        m.put32(LAYOUT + 0x20, 2 | 2 << 16);
        for (k, slot) in [5u64, 6].iter().enumerate() {
            let object = OBJ + k as u64 * 0x100;
            m.put(CTX + SHADER_RESOURCES.objects + slot * 8, object);
            m.bytes(CTX + SHADER_RESOURCES.inline + slot * 2, &[0, 0]);
            m.put(object + SHADER_RESOURCES.handle_at, DESC + k as u64 * 0x20);
            m.bytes(
                DESC + k as u64 * 0x20,
                &[0xa0 + k as u8, 0, 0, 0, 7, 0, 0, 0, 1, 0, 0, 0],
            );
        }
        let cobj = OBJ + 0x1000;
        m.put(CTX + CONSTANTS.objects + 2 * 8, cobj);
        m.bytes(CTX + CONSTANTS.inline + 2 * 2, &[0, 0]);
        m.put(cobj + CONSTANTS.handle_at, DESC + 0x100);
        m.bytes(DESC + 0x100, &[0xc0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        m.bytes(CB, &[0x11; 64]);
        m
    }

    fn read(m: &Sparse) -> R<Direct> {
        before_callback(m, BASE, CTX)?;
        read_direct(m, BASE, CTX, COUNTS, 0, &constant_of)
    }

    #[test]
    fn v6s_shape_reads_whole() {
        let d = read(&good()).expect("reads");
        assert_eq!(
            (d.list, d.pipeline, d.target, d.target_format),
            (0x5000, 0x7000, 0x9000, 54)
        );
        assert_eq!(d.target_size, [960, 540]);
        assert_eq!((d.root_index, d.len, d.count), (3, 3, 2));
        assert_eq!(d.views()[0].at, 0);
        assert_eq!(d.views()[1].words[0], 0xa1);
        assert_eq!((d.constants.at, d.constants.len), (2, 64));
        assert_eq!(&d.constants.bytes[..64], &[0x11; 64]);
        assert_eq!(&d.constants.bytes[64..], &[0; 192]);
        assert_eq!(d.scissor, [0, 0, 960, 540]);
        assert_eq!(d.topology, 4);
    }

    #[test]
    fn each_odd_head_is_refused_by_name() {
        let cases: [(&dyn Fn(&mut Sparse), &str); 10] = [
            (&|m| m.put(CTX + LIST, 0), "no list"),
            (&|m| m.put(CTX + PROGRAM, 5), "no program"),
            (&|m| m.put(CTX + OVERRIDE, 0), "no ready-made pipeline"),
            (&|m| m.put(ENTRY + ENTRY_PIPELINE, 0), "pipeline pending"),
            (&|m| m.put32(CTX + TARGET_COUNT, 2), "targets"),
            (&|m| m.put(CTX + DEPTH_VIEW, 1), "targets"),
            (&|m| m.put32(CTX + VB_COUNT, 1), "geometry"),
            (&|m| m.bytes(CTX + TOPOLOGY, &[0x11]), "topology"),
            (&|m| m.put(CTX + QUAD_MASK, 0xffff_0000_ffff), "quad mask"),
            (
                &|m| m.bytes(PROG + PROGRAM_TABLE_INDEX + PROGRAM_SRV_COUNT as u64, &[1]),
                "root arguments",
            ),
        ];
        for (change, why) in cases {
            let mut m = good();
            change(&mut m);
            assert_eq!(read(&m), Err(Refusal::Why(why)), "{why}");
        }
        let mut m = good();
        m.0.remove(&(CTX + LIST));
        assert_eq!(read(&m), Err(Refusal::Why("unreadable")));
    }

    #[test]
    fn an_unbuilt_pipeline_waits_only_when_the_context_asks() {
        let mut m = good();
        m.bytes(ENTRY + ENTRY_BUILT, &[0]);
        assert!(read(&m).is_ok());
        m.bytes(CTX + WAIT_FOR_BUILT, &[1]);
        assert_eq!(read(&m), Err(Refusal::Why("pipeline pending")));
    }

    #[test]
    fn only_the_known_callback_is_taken_when_due() {
        let mut m = good();
        m.put(CTX + PENDING, CALLBACK_BITS);
        m.put(CTX + CALLBACK, 0x1234);
        assert_eq!(
            before_callback(&m, BASE, CTX),
            Err(Refusal::Why("unknown callback"))
        );
        m.put(CTX + CALLBACK, BASE + KNOWN_CALLBACK);
        assert_eq!(before_callback(&m, BASE, CTX), Ok(true));
        m.put(CTX + PENDING, 0);
        assert_eq!(before_callback(&m, BASE, CTX), Ok(false));
    }

    #[test]
    fn tables_the_flush_would_not_make_anew_are_refused() {
        let mut m = good();
        m.put(CTX + TABLE_CACHE + 8, 0xdead);
        assert_eq!(read(&m), Err(Refusal::Why("table not made anew")));
        // Dirty: made anew again.
        assert!(read_direct(&m, BASE, CTX, COUNTS, 1 << 1, &constant_of).is_ok());
        m.put(CTX + TABLE_OVERRIDE + 8, 0xbeef);
        assert_eq!(
            read_direct(&m, BASE, CTX, COUNTS, 1 << 1, &constant_of),
            Err(Refusal::Why("table not made anew"))
        );
        let mut m = good();
        m.bytes(PROG + PROGRAM_TABLE_INDEX + 2, &[4]);
        assert_eq!(read(&m), Err(Refusal::Why("more than one table")));
    }

    #[test]
    fn odd_tables_are_refused() {
        let mut m = good();
        m.bytes(LAYOUT + UNORDERED_COUNT as u64, &[1]);
        assert_eq!(read(&m), Err(Refusal::Why("unordered views")));
        let mut m = good();
        m.put32(LAYOUT + 0x18, 5 | 7 << 16);
        assert_eq!(read(&m), Err(Refusal::Why("layout")));
        let mut m = good();
        m.bytes(CTX + SHADER_RESOURCES.inline + 5 * 2, &[4, 0]);
        assert_eq!(read(&m), Err(Refusal::Why("inline view")));
        let mut m = good();
        m.bytes(DESC + 0x100, &[0xc1]);
        assert_eq!(read(&m), Err(Refusal::Why("constant view unknown")));
        let mut m = good();
        m.put(CTX + CONSTANTS.objects + 2 * 8, 0);
        assert_eq!(read(&m), Err(Refusal::Why("null constant buffer")));
        // Inline constants: the bytes the slot names.
        let mut m = good();
        m.put(CTX + CONSTANTS.objects + 2 * 8, CB);
        m.bytes(CTX + CONSTANTS.inline + 2 * 2, &[16, 0]);
        let d = read(&m).expect("inline constants read");
        assert_eq!(d.constants.len, 16);
        m.bytes(CTX + CONSTANTS.inline + 2 * 2, &[0, 2]);
        assert_eq!(read(&m), Err(Refusal::Why("constants do not fit")));
    }

    #[test]
    fn a_null_view_takes_the_images_null_descriptor() {
        let mut m = good();
        m.put(CTX + SHADER_RESOURCES.objects + 5 * 8, 0);
        m.put(BASE + SHADER_RESOURCES.null + 8, DESC + 0x200);
        m.bytes(DESC + 0x200, &[0xee, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        // Entry 5 has dimension bits 0 -> 0; place it at dimension 1.
        m.put32(LAYOUT + 0x18, 5 | 1 << 12);
        let d = read(&m).expect("reads");
        assert_eq!(d.views()[0].words[0], 0xee);
    }

    #[test]
    fn the_rect_is_clamped_to_the_viewport() {
        assert_eq!(
            clamped_rect([0, 0, 4096, 4096], [0.0, 0.0, 960.0, 540.0]),
            [0, 0, 960, 540]
        );
        assert_eq!(
            clamped_rect([-5, 10, 20, 20], [0.0, 0.0, 960.0, 540.0]),
            [0, 10, 15, 30]
        );
        // A NaN edge converts as the flush's `cvttss2si` does: to `i32::MIN`.
        assert_eq!(
            clamped_rect([0, 0, 1, 1], [f32::NAN, 0.0, 1.0, 1.0])[0],
            i32::MIN
        );
    }

    // The callback, on a context of our own (V6's `site.rs` tests).
    const DUE: u64 = 1 << 40;

    /// Marks a slot dirty when called as the engine's draw calls it.
    ///
    /// # Safety
    /// `ctx` is a live context made by [`context`].
    unsafe extern "system" fn marks(ctx: u64, dirty: u64, argument: u64) {
        // SAFETY: the test's context.
        unsafe {
            let field = |at: u64| (ctx + at) as *mut u64;
            let guard = (*field(GUARD) as *const u32).read();
            if (dirty, argument, guard, *field(PENDING)) == (DUE | 2, 77, GUARDED + 5, 0) {
                *field(PENDING) = 0x1001;
            }
        }
    }

    fn context(pending: u64, dirty: u64) -> Vec<u64> {
        let mut ctx = vec![0u64; 0x12800 / 8];
        ctx[PENDING as usize / 8] = pending;
        ctx[MASK as usize / 8] = dirty;
        ctx[ARGUMENT as usize / 8] = 77;
        ctx
    }

    #[test]
    fn the_callback_runs_under_its_guard_and_its_bits_reach_the_word() {
        let mut guard = 5u32;
        let mut ctx = context(DUE, 2);
        ctx[GUARD as usize / 8] = &raw mut guard as u64;
        ctx[CALLBACK as usize / 8] = marks as *const () as u64;
        let base = (marks as *const () as u64).wrapping_sub(KNOWN_CALLBACK);
        // SAFETY: the test's context, which outlives the site.
        let site = unsafe { Site::new(base, ctx.as_mut_ptr() as u64) };
        assert_eq!(site.callback(), Ok(DUE | 2 | 0x1001));
        assert_eq!(guard, 5);
        assert_eq!(
            (
                ctx[PENDING as usize / 8],
                ctx[MASK as usize / 8],
                ctx[MASK_COMPUTE as usize / 8]
            ),
            (0x1001, DUE | 2, DUE)
        );
        site.flushed();
        assert_eq!(ctx[FLUSHED as usize / 8] >> ((FLUSHED % 8) * 8) & 0xff, 1);
    }

    #[test]
    fn another_callback_is_refused_with_nothing_changed() {
        let guard = 5u32;
        let mut ctx = context(DUE, 2);
        ctx[GUARD as usize / 8] = std::ptr::from_ref(&guard) as u64;
        ctx[CALLBACK as usize / 8] = 0x1234;
        let before = ctx.clone();
        // SAFETY: the test's context, which outlives the site.
        let site = unsafe { Site::new(0, ctx.as_mut_ptr() as u64) };
        assert_eq!(site.callback(), Err(Refusal::Why("unknown callback")));
        assert!(ctx == before);
        ctx[PENDING as usize / 8] = 4;
        assert_eq!(site.callback(), Ok(6));
    }

    /// V36: memory that records each read; `plain` also refuses any read the // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    /// call-site ranges would not cover (a fault, on the real plain path). // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    struct Logged<'a> { // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        m: &'a Sparse, // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        reads: std::cell::RefCell<Vec<(u64, usize)>>, // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        plain: bool, // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    } // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    impl Memory for Logged<'_> { // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        fn read(&self, at: u64, out: &mut [u8]) -> bool { // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
            if self.plain { // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
                let in_ctx = at >= CTX && at + out.len() as u64 <= CTX + crate::v36::CTX_SPAN; // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
                assert!(in_ctx || GLOBALS.contains(&at), "a plain load outside the ranges: {at:#x}"); // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
            } // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
            self.reads.borrow_mut().push((at, out.len())); // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
            self.m.read(at, out) // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        } // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    } // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    const GLOBALS: [u64; 2] = [BASE + IMAGE_VIEW_HEAP, BASE + IMAGE_SAMPLER_HEAP]; // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725

    /// Real memory has every byte of the three windows; the sparse image only // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    /// the fields: the rest reads as zero. // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    fn with_windows(mut m: Sparse) -> Sparse { // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        let program = u64::from_le_bytes(std::array::from_fn(|i| *m.0.get(&(CTX + PROGRAM + i as u64)).unwrap_or(&0))); // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        for (at, len) in [ // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
            (program + PROGRAM_WINDOW_AT, PROGRAM_WINDOW), // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
            (ENTRY + ENTRY_BUILT, ENTRY_WINDOW), // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
            (VIEW + VIEW_WINDOW_AT, VIEW_WINDOW), // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        ] { // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
            for i in 0..len as u64 { // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
                m.0.entry(at + i).or_insert(0); // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
            } // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        } // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        m // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    } // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725

    /// Switch on: the head read once after the callback, the context and the // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    /// globals plain, three windows checked; the same draw as the switch off. // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    fn on(m: &Sparse) -> (R<Direct>, Vec<(u64, usize)>, Vec<(u64, usize)>) { // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        let plain = Logged { m, reads: Default::default(), plain: true }; // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        let checked = Logged { m, reads: Default::default(), plain: false }; // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        let at_call = crate::v36::AtCall::with(CTX, GLOBALS, &plain, &checked).expect("a context"); // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        let d = read_direct_once(&at_call, BASE, CTX, COUNTS, 0, &constant_of); // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        (d, plain.reads.take(), checked.reads.take()) // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    } // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725

    #[test] // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    fn v36_reads_the_same_draw_once_by_plain_loads() { // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        let m = with_windows(good()); // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        let (d, plain, checked) = on(&m); // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        assert_eq!(d, read(&m)); // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        assert!(d.is_ok()); // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        // The head once: the list word once (the switch off reads it twice). // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        assert_eq!(plain.iter().filter(|r| r.0 == CTX + LIST).count(), 1); // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        let off = Logged { m: &m, reads: Default::default(), plain: false }; // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        before_callback(&off, BASE, CTX).expect("before"); // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        read_direct(&off, BASE, CTX, COUNTS, 0, &constant_of).expect("after"); // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        assert_eq!(off.reads.borrow().iter().filter(|r| r.0 == CTX + LIST).count(), 2); // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        // Nothing of the context or the globals is on the checked path. // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        assert!(checked.iter().all(|&(at, _)| !(CTX..CTX + crate::v36::CTX_SPAN).contains(&at) && !GLOBALS.contains(&at))); // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        // The program block, the entry and the view: one read each. // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        assert_eq!(checked[..3], [ // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
            (ENTRY + ENTRY_BUILT, ENTRY_WINDOW), // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
            (PROG + PROGRAM_WINDOW_AT, PROGRAM_WINDOW), // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
            (VIEW + VIEW_WINDOW_AT, VIEW_WINDOW), // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        ]); // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        assert_eq!(checked.iter().filter(|r| (PROG..PROG + 0x1000).contains(&r.0)).count(), 1); // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        // The rest stays checked: the layout head and entries, the slot objects' handles, the records, the constants. // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        assert_eq!(checked[3], (LAYOUT, 0x18)); // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        assert!(checked.contains(&(CB, 64))); // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    } // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725

    #[test] // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    fn v36_refuses_as_the_switch_off_does() { // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        let cases: [&dyn Fn(&mut Sparse); 8] = [ // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
            &|m| m.put(CTX + LIST, 0), // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
            &|m| m.put(CTX + PROGRAM, 5), // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
            &|m| m.put(ENTRY + ENTRY_PIPELINE, 0), // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
            &|m| m.put(PROG + PROGRAM_ROOT_SIGNATURE, 0), // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
            &|m| m.put(VIEW + VIEW_HANDLE, 0), // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
            &|m| m.bytes(CTX + TOPOLOGY, &[0x11]), // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
            &|m| m.bytes(PROG + PROGRAM_TABLE_INDEX + PROGRAM_SRV_COUNT as u64, &[1]), // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
            &|m| m.put(CTX + TABLE_OVERRIDE + 8, 1), // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        ]; // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        for change in cases { // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
            let mut m = good(); // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
            change(&mut m); // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
            let m = with_windows(m); // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
            let (d, ..) = on(&m); // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
            assert!(d.is_err()); // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
            assert_eq!(d, read(&m)); // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        } // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    } // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725

    #[test] // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    fn v36_a_pointer_outside_the_span_stays_checked_and_is_refused() { // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        // A program pointer to unmapped memory: read on the checked path only // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        // (`Logged`'s plain side would panic), and refused. // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        let far = 0x3_0000_0000; // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        let mut m = with_windows(good()); // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        m.put(CTX + PROGRAM, far); // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        let (d, plain, checked) = on(&m); // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        assert_eq!(d, Err(Refusal::Why("unreadable"))); // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        assert!(plain.iter().all(|r| r.0 != far + PROGRAM_WINDOW_AT)); // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        assert_eq!(checked.last(), Some(&(far + PROGRAM_WINDOW_AT, PROGRAM_WINDOW))); // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        // A null or out-of-range context takes no plain range at all. // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        let none = Logged { m: &m, reads: Default::default(), plain: false }; // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        assert!(crate::v36::AtCall::with(0, GLOBALS, &none, &none).is_none()); // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        assert!(crate::v36::AtCall::with(0x7fff_ffff_0000, GLOBALS, &none, &none).is_none()); // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    } // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
}
