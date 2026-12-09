//! V21c's context reader (porto#616): reads the graphics context on the title's
//! thread before `gfx_dispatch` runs, for both the counters-only probe
//! ([`read`] / [`read_with`], head-only) and the direct compute-pass recorder
//! ([`read_direct`] / [`read_direct_with`], [`queued_barriers`], [`BarrierFlush`]).
//!
//! A port of victory-native's reader (`crates/victory-loader/src/v5_context.rs`
//! and `v5_context/live.rs`). Every read is fallible: a null, out-of-range, or
//! unreadable address returns [`ReadFailure`] or [`DirectRefusal`] without
//! faulting or panicking. Process reads go through `ReadProcessMemory`, and
//! descriptor record reads verify readability before reading through
//! `descriptor::read_record`'s seqlock.

use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows_sys::Win32::System::Threading::GetCurrentProcess;

// Offsets are build 1.0.2.1's, as victory-native recorded them. The evidence
// level is victory-native's; it was not re-checked in this port.

/// The graphics context's list pointer. victory-native v4_oracle.rs:253.
const CTX_LIST: u64 = 0x127c8;
/// The graphics context's program pointer. victory-native v4_oracle.rs:254.
const CTX_PROGRAM: u64 = 0x10;
/// The graphics context's dirty word. victory-native v4_oracle.rs:262.
const CTX_DIRTY: u64 = 0x12528;
/// The pending dirty word. victory-native v5_context.rs:63.
const CTX_PENDING: u64 = 0x20;
/// The dirty bits that merge from the pending word to the compute half.
/// victory-native v5_context.rs:64.
const MERGE_TO_COMPUTE: u64 = 0x0372_0002_f0ff;
/// The callback before a dispatch. victory-native v5_context.rs:66.
const CTX_CALLBACK: u64 = 0x122c0;
/// The dirty bits (40 and 41) that ask for the callback. victory-native
/// v5_context.rs:67.
const CALLBACK_BITS: u64 = 0x300_0000_0000;
/// The graphics context's cached root signature. victory-native v4_oracle.rs `GFX.root_sig_cache`.
const CTX_ROOT_SIG_CACHE: u64 = 0x32150;
/// The graphics context's table override pointers (4 groups). victory-native v4_oracle.rs `GFX.table_override`.
const CTX_TABLE_OVERRIDE: u64 = 0x32160;
/// The graphics context's cached table handles (4 groups). victory-native v4_oracle.rs `GFX.table_cache`.
const CTX_TABLE_CACHE: u64 = 0x479e0;
/// Dirty bits set when the root signature changes (`0x70 << 32`).
const ROOT_SIG_DIRTY_BITS: u64 = 0x70 << 32;

/// The program record's block is read as one window at `program + 0x108`, 0x20
/// bytes. victory-native v5_context/live.rs:138.
const PROGRAM_WINDOW: u64 = 0x108;
const PROGRAM_WINDOW_LEN: usize = 0x20;
/// Full program block read for direct recording: `+0xe8..+0x128` (layout pointers
/// + table indices + counts + root sig + PSO). victory-native v5_context.rs:49.
const PROGRAM_FULL_BASE: u64 = 0xe8;
const PROGRAM_FULL_LEN: usize = 0x128 - 0xe8;
const PROGRAM_TABLE_GROUPS: usize = 4;
const PROGRAM_TABLE_INDEX_AT: usize = 0x108 - 0xe8;
const PROGRAM_CONST_COUNT_AT: usize = 0x10f - 0xe8;
const PROGRAM_SRV_COUNT_AT: usize = 0x111 - 0xe8;
const PROGRAM_UAV_COUNT_AT: usize = 0x113 - 0xe8;
/// The root signature, in the program record. Absolute: the block at 0xe8
/// (victory-native v5_context.rs:49) plus `ROOT_SIG` 0x30 (v5_context.rs:57).
const PROGRAM_ROOT_SIG: u64 = 0x118;
/// The pipeline, in the program record. Absolute: the block at 0xe8 plus `PSO`
/// 0x38 (victory-native v5_context.rs:58).
const PROGRAM_PSO: u64 = 0x120;
/// The program record's kind word. The kind's bits 56..58 must not be 2
/// (victory-native v5_context/live.rs:150, `program::KIND` at `+0x50`).
const PROGRAM_KIND: u64 = 0x50;

/// The view heap object's pointer, in the title image. victory-native
/// v5_context/live.rs:98.
const IMAGE_VIEW_HEAP: u64 = 0x75e_7390;
/// The sampler heap object's pointer, in the title image. victory-native
/// v5_context/live.rs:99.
const IMAGE_SAMPLER_HEAP: u64 = 0x75e_73d8;

/// The context's holder and queued barrier group count. victory-native
/// v5_context/live.rs:103-104.
pub const HOLDER_OFFSET: u64 = 0x12780;
pub const BARRIER_COUNT_OFFSET: u64 = HOLDER_OFFSET + 0x1b1a0;

/// The engine's barrier flush (`gfx_flush_pending_barriers`), build 1.0.2.1.
/// victory-native v2_hooks.rs:22.
pub const BARRIER_FLUSH_RVA: u32 = 0x4e34010;
pub const BARRIER_FLUSH_WINDOW: usize = 32;
pub const BARRIER_FLUSH_BLAKE3: &str =
    "8b4d1bd8c684e29f82bbf103cc8b7accc1c0fcd08bc4639b2aed25bd398d9ad5";

/// Maximum views a direct compute dispatch carries (victory-native `DIRECT_VIEWS`).
pub const DIRECT_VIEWS: usize = 8;

/// Flat slot arrays in the graphics context (victory-native v5_context.rs `FLAT`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum FlatKind {
    ShaderResource,
    Unordered,
    Constant,
}

struct Flat {
    kind: FlatKind,
    count_at: usize,
    objects: u64,
    len: u32,
    inline: Option<u64>,
    handle_at: u64,
}

const FLAT: [Flat; 3] = [
    Flat {
        kind: FlatKind::ShaderResource,
        count_at: 0x0b,
        objects: 0x40,
        len: 1840,
        inline: Some(0x6200),
        handle_at: 0x18,
    },
    Flat {
        kind: FlatKind::Unordered,
        count_at: 0x0d,
        objects: 0x39c0,
        len: 880,
        inline: None,
        handle_at: 0x18,
    },
    Flat {
        kind: FlatKind::Constant,
        count_at: 0x0f,
        objects: 0x5540,
        len: 408,
        inline: Some(0x70c0),
        handle_at: 0x38,
    },
];

/// Our own bound, not victory-native's: a pointer at or above the user-mode
/// address limit (2^47 on x64) cannot be a title address, so it is refused before
/// any read.
const USER_LIMIT: u64 = 0x8000_0000_0000;

/// Title memory. `false`: not readable, or only part of it is.
pub trait Memory {
    fn read(&self, at: u64, out: &mut [u8]) -> bool;

    /// Reads the first three words (`[tag, index, generation]`) of a descriptor
    /// record at `handle`. Process memory probes readability first and then uses
    /// `descriptor::read_record` so concurrent striped writes cannot tear.
    fn read_descriptor_words3(&self, handle: u64) -> Option<[u32; 3]> {
        let mut b = [0u8; 12];
        if !self.read(handle, &mut b) {
            return None;
        }
        Some([
            u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            u32::from_le_bytes([b[4], b[5], b[6], b[7]]),
            u32::from_le_bytes([b[8], b[9], b[10], b[11]]),
        ])
    }
}

/// The title's memory, read by the kernel (`ReadProcessMemory` of our process).
/// A bad range is a `false` return, not a fault.
pub struct Process;

impl Memory for Process {
    fn read(&self, at: u64, out: &mut [u8]) -> bool {
        let Some(end) = at.checked_add(out.len() as u64) else {
            return false;
        };
        if end > USER_LIMIT {
            return false;
        }
        let Ok(addr) = usize::try_from(at) else {
            return false;
        };
        let mut done = 0usize;
        // SAFETY: `out` is our mapped memory of `out.len()` bytes, and the kernel
        // checks the source range, reporting an unmapped one as a failure.
        let ok = unsafe {
            ReadProcessMemory(
                GetCurrentProcess(),
                addr as *const _,
                out.as_mut_ptr().cast(),
                out.len(),
                &mut done,
            )
        };
        ok != 0 && done == out.len()
    }

    fn read_descriptor_words3(&self, handle: u64) -> Option<[u32; 3]> {
        let mut probe = [0u8; 16];
        let probe_len = if handle.is_multiple_of(16) { 16 } else { 12 };
        if !self.read(handle, &mut probe[..probe_len]) {
            return None;
        }
        Some(crate::descriptor::read_record::<3>(handle))
    }
}

/// The head of the graphics context, as read before the original runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Head {
    pub list: u64,
    /// The dirty word, with the pending word's compute bits merged in.
    pub dirty: u64,
    /// The callback word. Read only when the dirty bits ask for it; a non-zero
    /// one is [`ReadFailure::Callback`], so an `Ok` head always has 0 here.
    pub callback: u64,
    pub program: u64,
    pub pipeline: u64,
    pub root_signature: u64,
    /// The two shader-visible heap objects' pointers, from the title image.
    pub view_heap: u64,
    pub sampler_heap: u64,
}

/// Why a head could not be read. Each variant is one failing check, with the
/// stable name [`ReadFailure::name`] gives it (the probe's counter key).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadFailure {
    /// The context pointer is null.
    ContextNull,
    /// A pointer read from the title, or a context pointer, is out of range.
    OutOfRange,
    /// The image base is null, so the image globals cannot be read.
    ImageBase,
    /// The list word could not be read.
    ListRead,
    /// The list word is null (victory-native `Failure::NoList`).
    ListNull,
    /// The dirty word could not be read.
    DirtyRead,
    /// The pending word could not be read.
    PendingRead,
    /// The callback word could not be read, where the dirty bits ask for it.
    CallbackRead,
    /// A callback is set where the dirty bits ask for one (`Failure::Callback`).
    Callback,
    /// The program pointer could not be read.
    ProgramRead,
    /// The program pointer is null (`Failure::NoProgram`).
    ProgramNull,
    /// The program record's block window could not be read in full.
    ProgramBlockRead,
    /// The pipeline is null (`Failure::NoPipeline`).
    PipelineNull,
    /// The root signature is null (`Failure::NoRootSignature`).
    RootSignatureNull,
    /// The program's kind word could not be read.
    ProgramKindRead,
    /// The program's kind bits (56..58) are 2 (`Failure::ProgramKind`).
    ProgramKind,
    /// A heap global could not be read.
    HeapGlobalRead,
    /// A heap object pointer is null (`Failure::NoHeaps`).
    HeapGlobal,
}

impl ReadFailure {
    /// The stable name of the failing check, used as the counter's key.
    pub fn name(&self) -> &'static str {
        match self {
            Self::ContextNull => "ContextNull",
            Self::OutOfRange => "OutOfRange",
            Self::ImageBase => "ImageBase",
            Self::ListRead => "ListRead",
            Self::ListNull => "ListNull",
            Self::DirtyRead => "DirtyRead",
            Self::PendingRead => "PendingRead",
            Self::CallbackRead => "CallbackRead",
            Self::Callback => "Callback",
            Self::ProgramRead => "ProgramRead",
            Self::ProgramNull => "ProgramNull",
            Self::ProgramBlockRead => "ProgramBlockRead",
            Self::PipelineNull => "PipelineNull",
            Self::RootSignatureNull => "RootSignatureNull",
            Self::ProgramKindRead => "ProgramKindRead",
            Self::ProgramKind => "ProgramKind",
            Self::HeapGlobalRead => "HeapGlobalRead",
            Self::HeapGlobal => "HeapGlobal",
        }
    }
}

/// Reads the head of the graphics context `ctx` of the title image at
/// `image_base`, from the title's own memory. Call it before the original
/// `gfx_dispatch`, on the title's thread.
pub fn read(ctx: u64, image_base: usize) -> Result<Head, ReadFailure> {
    read_with(&Process, ctx, image_base)
}

/// [`read`] over any memory. The checks, in victory-native's order.
pub fn read_with(mem: &dyn Memory, ctx: u64, image_base: usize) -> Result<Head, ReadFailure> {
    if ctx == 0 {
        return Err(ReadFailure::ContextNull);
    }
    in_user(ctx)?;

    let list = word(mem, ctx + CTX_LIST, ReadFailure::ListRead)?;
    if list == 0 {
        return Err(ReadFailure::ListNull);
    }
    in_user(list)?;

    let mut dirty = word(mem, ctx + CTX_DIRTY, ReadFailure::DirtyRead)?;
    // At the call, the pending word's compute bits join the dirty word.
    dirty |= word(mem, ctx + CTX_PENDING, ReadFailure::PendingRead)? & MERGE_TO_COMPUTE;
    let mut callback = 0;
    if dirty & CALLBACK_BITS != 0 {
        callback = word(mem, ctx + CTX_CALLBACK, ReadFailure::CallbackRead)?;
        if callback != 0 {
            return Err(ReadFailure::Callback);
        }
    }

    let program = word(mem, ctx + CTX_PROGRAM, ReadFailure::ProgramRead)?;
    if program == 0 {
        return Err(ReadFailure::ProgramNull);
    }
    in_user(program)?;
    let mut window = [0u8; PROGRAM_WINDOW_LEN];
    if !mem.read(program + PROGRAM_WINDOW, &mut window) {
        return Err(ReadFailure::ProgramBlockRead);
    }
    let pipeline = field(&window, PROGRAM_PSO);
    let root_signature = field(&window, PROGRAM_ROOT_SIG);
    if pipeline == 0 {
        return Err(ReadFailure::PipelineNull);
    }
    if root_signature == 0 {
        return Err(ReadFailure::RootSignatureNull);
    }
    in_user(pipeline)?;
    in_user(root_signature)?;
    let kind = word(mem, program + PROGRAM_KIND, ReadFailure::ProgramKindRead)?;
    if (kind >> 56) & 3 == 2 {
        return Err(ReadFailure::ProgramKind);
    }

    if image_base == 0 {
        return Err(ReadFailure::ImageBase);
    }
    let base = image_base as u64;
    in_user(base)?;
    let view_heap = word(mem, base + IMAGE_VIEW_HEAP, ReadFailure::HeapGlobalRead)?;
    let sampler_heap = word(mem, base + IMAGE_SAMPLER_HEAP, ReadFailure::HeapGlobalRead)?;
    if view_heap == 0 || sampler_heap == 0 {
        return Err(ReadFailure::HeapGlobal);
    }
    in_user(view_heap)?;
    in_user(sampler_heap)?;

    Ok(Head {
        list,
        dirty,
        callback,
        program,
        pipeline,
        root_signature,
        view_heap,
        sampler_heap,
    })
}

/// A pointer must be below the user-mode limit.
fn in_user(v: u64) -> Result<(), ReadFailure> {
    if v < USER_LIMIT {
        Ok(())
    } else {
        Err(ReadFailure::OutOfRange)
    }
}

/// One 8-byte word of title memory, or `fail` if it cannot be read in full.
fn word(mem: &dyn Memory, at: u64, fail: ReadFailure) -> Result<u64, ReadFailure> {
    let mut b = [0u8; 8];
    if mem.read(at, &mut b) {
        Ok(u64::from_le_bytes(b))
    } else {
        Err(fail)
    }
}

/// The word at absolute program offset `at`, out of the window that starts at
/// [`PROGRAM_WINDOW`]. An index outside the window reads as 0.
fn field(window: &[u8], at: u64) -> u64 {
    let Some(i) = at
        .checked_sub(PROGRAM_WINDOW)
        .and_then(|i| usize::try_from(i).ok())
    else {
        return 0;
    };
    match window.get(i..i + 8) {
        Some(b) => {
            let mut w = [0u8; 8];
            w.copy_from_slice(b);
            u64::from_le_bytes(w)
        }
        None => 0,
    }
}

/// The two shader-visible descriptor heaps bound on the title's context.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Heaps {
    pub views: u64,
    pub samplers: u64,
}

/// One descriptor table entry read from the title's context for direct recording.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DirectView {
    pub at: u16,
    pub unordered: u16,
    /// First three 32-bit words of the record (`[tag, index, generation]`).
    pub words: [u32; 3],
}

/// Full compute-dispatch payload read from the title's context at `gfx_dispatch`
/// (pure Rust; no D3D12 types cross the hook boundary).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Direct {
    pub list: u64,
    pub pipeline: u64,
    pub heaps: Heaps,
    pub groups: [u32; 3],
    pub root_index: u32,
    pub len: u32,
    pub count: u32,
    pub views: [DirectView; DIRECT_VIEWS],
}

/// Why a dispatch could not be admitted or recorded directly; falls back to the
/// title's own `gfx_dispatch`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectRefusal {
    Reader(ReadFailure),
    Clean,
    Shape,
    Layout,
    SlotRange,
    NoDescriptor,
    InlineData,
    ConstantView,
    NullView,
    TooManyViews,
    NoBarrierFlush,
    BarrierCountRead,
    ListClosed,
    PipelineMaking,
    PipelineOdd(&'static str),
    RecordFailed(&'static str),
    Unreadable(&'static str),
    /// The recorder answered Ok, but its Dispatch never reached a host list
    /// (direct::checked): the call would be lost with larp's path skipped, so
    /// it is counted as lost and larp's path runs it.
    Lost,
}

impl From<ReadFailure> for DirectRefusal {
    fn from(f: ReadFailure) -> Self {
        Self::Reader(f)
    }
}

impl DirectRefusal {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Reader(f) => f.name(),
            Self::Clean => "Clean",
            Self::Shape => "Shape",
            Self::Layout => "Layout",
            Self::SlotRange => "SlotRange",
            Self::NoDescriptor => "NoDescriptor",
            Self::InlineData => "InlineData",
            Self::ConstantView => "ConstantView",
            Self::NullView => "NullView",
            Self::TooManyViews => "TooManyViews",
            Self::NoBarrierFlush => "NoBarrierFlush",
            Self::BarrierCountRead => "BarrierCountRead",
            Self::ListClosed => "ListClosed",
            Self::PipelineMaking => "PipelineMaking",
            Self::PipelineOdd(why) => why,
            Self::RecordFailed(why) => why,
            Self::Unreadable(why) => why,
            Self::Lost => "Lost",
        }
    }
}

fn read_u64(mem: &dyn Memory, at: u64, what: &'static str) -> Result<u64, DirectRefusal> {
    let mut b = [0u8; 8];
    if mem.read(at, &mut b) {
        Ok(u64::from_le_bytes(b))
    } else {
        Err(DirectRefusal::Unreadable(what))
    }
}

fn read_u16(mem: &dyn Memory, at: u64, what: &'static str) -> Result<u16, DirectRefusal> {
    let mut b = [0u8; 2];
    if mem.read(at, &mut b) {
        Ok(u16::from_le_bytes(b))
    } else {
        Err(DirectRefusal::Unreadable(what))
    }
}

fn u64_at(slice: &[u8], off: usize) -> u64 {
    let mut w = [0u8; 8];
    w.copy_from_slice(&slice[off..off + 8]);
    u64::from_le_bytes(w)
}

/// Reads the full direct compute-dispatch payload from `ctx` before the title's
/// `gfx_dispatch` runs.
pub fn read_direct(ctx: u64, image_base: usize, groups: [u32; 3]) -> Result<Direct, DirectRefusal> {
    if crate::v36::on() { // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        // SAFETY: `ctx` is the live context at V21c's call site, on the title's // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        // thread, before the call returns; the object is at least `CTX_SPAN` long // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        // (`crate::v36`). The globals are the image's, or 0 for no image. // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        if let Some(m) = unsafe { crate::v36::AtCall::over_process(ctx, heap_globals(image_base)) } { // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
            return read_direct_with(&m, ctx, image_base, groups); // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        } // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    } // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    read_direct_with(&Process, ctx, image_base, groups)
}

/// The image's view and sampler heap globals, for V36's plain ranges. // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
fn heap_globals(image_base: usize) -> [u64; 2] { // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    let base = image_base as u64; // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    if base == 0 { return [0, 0]; } // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    [base.wrapping_add(IMAGE_VIEW_HEAP), base.wrapping_add(IMAGE_SAMPLER_HEAP)] // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
} // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725

/// [`read_direct`] over any memory.
pub fn read_direct_with(
    mem: &dyn Memory,
    ctx: u64,
    image_base: usize,
    groups: [u32; 3],
) -> Result<Direct, DirectRefusal> {
    if ctx == 0 {
        return Err(ReadFailure::ContextNull.into());
    }
    in_user(ctx)?;

    let list = word(mem, ctx + CTX_LIST, ReadFailure::ListRead)?;
    if list == 0 {
        return Err(ReadFailure::ListNull.into());
    }
    in_user(list)?;

    let mut dirty = word(mem, ctx + CTX_DIRTY, ReadFailure::DirtyRead)?;
    dirty |= word(mem, ctx + CTX_PENDING, ReadFailure::PendingRead)? & MERGE_TO_COMPUTE;
    if dirty & CALLBACK_BITS != 0 {
        let callback = word(mem, ctx + CTX_CALLBACK, ReadFailure::CallbackRead)?;
        if callback != 0 {
            return Err(ReadFailure::Callback.into());
        }
    }

    let program = word(mem, ctx + CTX_PROGRAM, ReadFailure::ProgramRead)?;
    if program == 0 {
        return Err(ReadFailure::ProgramNull.into());
    }
    in_user(program)?;

    let mut prog = [0u8; PROGRAM_FULL_LEN];
    if !mem.read(program + PROGRAM_FULL_BASE, &mut prog) {
        return Err(ReadFailure::ProgramBlockRead.into());
    }
    let pipeline = u64_at(&prog, (PROGRAM_PSO - PROGRAM_FULL_BASE) as usize);
    let root_signature = u64_at(&prog, (PROGRAM_ROOT_SIG - PROGRAM_FULL_BASE) as usize);
    if pipeline == 0 {
        return Err(ReadFailure::PipelineNull.into());
    }
    if root_signature == 0 {
        return Err(ReadFailure::RootSignatureNull.into());
    }
    in_user(pipeline)?;
    in_user(root_signature)?;

    let kind = word(mem, program + PROGRAM_KIND, ReadFailure::ProgramKindRead)?;
    if (kind >> 56) & 3 == 2 {
        return Err(ReadFailure::ProgramKind.into());
    }

    if image_base == 0 {
        return Err(ReadFailure::ImageBase.into());
    }
    let base = image_base as u64;
    in_user(base)?;
    let view_heap = word(mem, base + IMAGE_VIEW_HEAP, ReadFailure::HeapGlobalRead)?;
    let sampler_heap = word(mem, base + IMAGE_SAMPLER_HEAP, ReadFailure::HeapGlobalRead)?;
    if view_heap == 0 || sampler_heap == 0 {
        return Err(ReadFailure::HeapGlobal.into());
    }
    in_user(view_heap)?;
    in_user(sampler_heap)?;

    if dirty == 0 {
        return Err(DirectRefusal::Clean);
    }

    if prog[PROGRAM_CONST_COUNT_AT] != 0
        || prog[PROGRAM_SRV_COUNT_AT] != 0
        || prog[PROGRAM_UAV_COUNT_AT] != 0
    {
        return Err(DirectRefusal::Shape);
    }

    let mut bits = dirty;
    let cached_sig = read_u64(mem, ctx + CTX_ROOT_SIG_CACHE, "root_sig_cache")?;
    if cached_sig != root_signature {
        bits |= ROOT_SIG_DIRTY_BITS;
    }

    // Find the single table group the engine would fill from the flat slots.
    let mut new_group: Option<(usize, u8)> = None;
    for group in 0..PROGRAM_TABLE_GROUPS {
        let root_index = prog[PROGRAM_TABLE_INDEX_AT + group];
        if root_index == 0xff {
            continue;
        }
        let off = (group as u64) * 8;
        let cached = read_u64(mem, ctx + CTX_TABLE_CACHE + off, "table_cache")?;
        let over = read_u64(mem, ctx + CTX_TABLE_OVERRIDE + off, "table_override")?;
        let dirty_or_empty = ((bits >> group) & 0x1011) != 0 || cached == 0;
        if dirty_or_empty && over == 0 && new_group.replace((group, root_index)).is_some() {
            return Err(DirectRefusal::Shape);
        }
    }
    let (group, root_index) = new_group.ok_or(DirectRefusal::Shape)?;

    let layout = u64_at(&prog, group * 8);
    if layout == 0 {
        return Err(DirectRefusal::Layout);
    }
    in_user(layout)?;

    let mut layout_head = [0u8; 8];
    if !mem.read(layout + 8, &mut layout_head) {
        return Err(DirectRefusal::Unreadable("layout_head"));
    }
    let len = u32::from(u16::from_le_bytes([layout_head[0], layout_head[1]]));
    let counts = FLAT
        .each_ref()
        .map(|f| usize::from(layout_head[f.count_at - 8]));
    let total: usize = counts.iter().sum();
    if total > DIRECT_VIEWS {
        return Err(DirectRefusal::TooManyViews);
    }

    let mut entries_bytes = [0u8; DIRECT_VIEWS * 4];
    if total > 0 && !mem.read(layout + 0x18, &mut entries_bytes[..total * 4]) {
        return Err(DirectRefusal::Unreadable("layout_entries"));
    }

    let mut direct = Direct {
        list,
        pipeline,
        heaps: Heaps {
            views: view_heap,
            samplers: sampler_heap,
        },
        groups,
        root_index: u32::from(root_index),
        len,
        count: 0,
        views: [DirectView::default(); DIRECT_VIEWS],
    };

    let mut cursor = 0usize;
    for (f, count) in FLAT.iter().zip(counts) {
        for _ in 0..count {
            let e = u32::from_le_bytes([
                entries_bytes[cursor],
                entries_bytes[cursor + 1],
                entries_bytes[cursor + 2],
                entries_bytes[cursor + 3],
            ]);
            cursor += 4;
            let (from, at) = (e & 0x7ff, (e >> 16) & 0x3ff);
            if at >= direct.len {
                return Err(DirectRefusal::Layout);
            }
            if from >= f.len {
                return Err(DirectRefusal::SlotRange);
            }
            if let Some(inline) = f.inline {
                let inline_len = read_u16(mem, ctx + inline + u64::from(from) * 2, "inline_len")?;
                if inline_len != 0 {
                    return Err(DirectRefusal::InlineData);
                }
            }
            if f.kind == FlatKind::Constant {
                return Err(DirectRefusal::ConstantView);
            }
            let object = read_u64(mem, ctx + f.objects + u64::from(from) * 8, "slot_object")?;
            if object == 0 {
                return Err(DirectRefusal::NullView);
            }
            in_user(object)?;
            let handle = read_u64(mem, object + f.handle_at, "object_handle")?;
            if handle == 0 {
                return Err(DirectRefusal::NoDescriptor);
            }
            in_user(handle)?;
            let words = mem
                .read_descriptor_words3(handle)
                .ok_or(DirectRefusal::Unreadable("view_record"))?;
            let slot = direct
                .views
                .get_mut(direct.count as usize)
                .ok_or(DirectRefusal::TooManyViews)?;
            *slot = DirectView {
                at: at as u16,
                unordered: u16::from(f.kind == FlatKind::Unordered),
                words,
            };
            direct.count += 1;
        }
    }

    Ok(direct)
}

/// Number of barrier groups queued on `ctx`'s holder.
pub fn queued_barriers(ctx: u64) -> Option<u32> {
    if crate::v36::on() { // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        // SAFETY: as in `read_direct`: the count is inside the context span. // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        if let Some(m) = unsafe { crate::v36::AtCall::over_process(ctx, [0, 0]) } { // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
            return queued_barriers_with(&m, ctx); // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        } // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    } // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    queued_barriers_with(&Process, ctx)
}

/// [`queued_barriers`] over any memory.
pub fn queued_barriers_with(mem: &dyn Memory, ctx: u64) -> Option<u32> {
    if ctx == 0 || ctx >= USER_LIMIT {
        return None;
    }
    let mut b = [0u8; 4];
    mem.read(ctx + BARRIER_COUNT_OFFSET, &mut b)
        .then(|| u32::from_le_bytes(b))
}

/// The engine's `gfx_flush_pending_barriers` entry, verified by BLAKE3 window hash.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BarrierFlush(usize);

impl BarrierFlush {
    /// Returns `Some` only if the 32 bytes at `BARRIER_FLUSH_RVA` match the known
    /// build 1.0.2.1 window hash.
    ///
    /// # Safety
    /// `base` is the mapped title image of `image_len` bytes, which remains mapped.
    pub unsafe fn find(base: usize, image_len: usize) -> Option<Self> {
        let rva = BARRIER_FLUSH_RVA as usize;
        if rva.checked_add(BARRIER_FLUSH_WINDOW)? > image_len {
            return None;
        }
        // SAFETY: `rva + BARRIER_FLUSH_WINDOW <= image_len` in the mapped image.
        let window =
            unsafe { std::slice::from_raw_parts((base + rva) as *const u8, BARRIER_FLUSH_WINDOW) };
        (blake3::hash(window).to_hex().as_str() == BARRIER_FLUSH_BLAKE3).then_some(Self(base + rva))
    }

    /// Raw entry address (for atomic storage across install/hook).
    pub fn as_raw(self) -> usize {
        self.0
    }

    /// Reconstructs from a stored [`BarrierFlush::as_raw`] address.
    ///
    /// # Safety
    /// `addr` must have been returned by [`BarrierFlush::find`] for the active image.
    pub unsafe fn from_raw(addr: usize) -> Self {
        Self(addr)
    }

    /// Flushes queued pending barriers on `ctx`'s holder.
    ///
    /// # Safety
    /// Must be called on the title thread that owns `ctx`, when `ctx` has a live
    /// command list and `self` points to `gfx_flush_pending_barriers`.
    pub unsafe fn flush(self, ctx: u64) {
        // SAFETY: `self.0` is the verified `gfx_flush_pending_barriers(holder)` entry.
        let flush_fn: unsafe extern "system" fn(u64) =
            unsafe { std::mem::transmute::<usize, unsafe extern "system" fn(u64)>(self.0) };
        // SAFETY: caller guarantees `ctx` owns the holder on this thread.
        unsafe { flush_fn(ctx + HOLDER_OFFSET) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    const CTX: u64 = 0x1_0000_0000;
    const PROGRAM: u64 = 0x2_0000_0000;
    const LIST: u64 = 0x3_0000_0000;
    const PIPE: u64 = 0x4_0000_0000;
    const ROOT: u64 = 0x5_0000_0000;
    const VIEW: u64 = 0x6_0000_0000;
    const SAMP: u64 = 0x7_0000_0000;
    const IMAGE: usize = 0x1_4000_0000;

    /// Synthetic memory: only the bytes a test sets are readable.
    #[derive(Default)]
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
        fn forget(&mut self, at: u64, len: u64) {
            for i in 0..len {
                self.0.remove(&(at + i));
            }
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

    /// A head that reads cleanly: every word the reader touches is set.
    fn good() -> Sparse {
        let mut m = Sparse::default();
        m.put(CTX + CTX_LIST, LIST);
        m.put(CTX + CTX_DIRTY, 0);
        m.put(CTX + CTX_PENDING, 0);
        m.put(CTX + CTX_PROGRAM, PROGRAM);
        m.bytes(PROGRAM + PROGRAM_WINDOW, &[0; PROGRAM_WINDOW_LEN]);
        m.put(PROGRAM + PROGRAM_PSO, PIPE);
        m.put(PROGRAM + PROGRAM_ROOT_SIG, ROOT);
        m.put(PROGRAM + PROGRAM_KIND, 0);
        m.put(IMAGE as u64 + IMAGE_VIEW_HEAP, VIEW);
        m.put(IMAGE as u64 + IMAGE_SAMPLER_HEAP, SAMP);
        m
    }

    fn fail(m: &Sparse, ctx: u64, image: usize) -> ReadFailure {
        read_with(m, ctx, image).expect_err("the head should not read")
    }

    #[test]
    fn a_clean_head_reads() {
        let head = read_with(&good(), CTX, IMAGE).expect("clean head");
        assert_eq!(head.list, LIST);
        assert_eq!(head.dirty, 0);
        assert_eq!(head.callback, 0);
        assert_eq!(head.program, PROGRAM);
        assert_eq!(head.pipeline, PIPE);
        assert_eq!(head.root_signature, ROOT);
        assert_eq!(head.view_heap, VIEW);
        assert_eq!(head.sampler_heap, SAMP);
    }

    #[test]
    fn null_context_fails() {
        assert_eq!(fail(&good(), 0, IMAGE), ReadFailure::ContextNull);
    }

    #[test]
    fn out_of_range_context_fails() {
        assert_eq!(fail(&good(), USER_LIMIT, IMAGE), ReadFailure::OutOfRange);
    }

    #[test]
    fn unreadable_list_fails() {
        let mut m = good();
        m.forget(CTX + CTX_LIST, 8);
        assert_eq!(fail(&m, CTX, IMAGE), ReadFailure::ListRead);
    }

    #[test]
    fn null_list_fails() {
        let mut m = good();
        m.put(CTX + CTX_LIST, 0);
        assert_eq!(fail(&m, CTX, IMAGE), ReadFailure::ListNull);
    }

    #[test]
    fn out_of_range_list_fails() {
        let mut m = good();
        m.put(CTX + CTX_LIST, USER_LIMIT);
        assert_eq!(fail(&m, CTX, IMAGE), ReadFailure::OutOfRange);
    }

    #[test]
    fn program_kind_two_fails() {
        let mut m = good();
        m.put(PROGRAM + PROGRAM_KIND, 2u64 << 56);
        assert_eq!(fail(&m, CTX, IMAGE), ReadFailure::ProgramKind);
    }

    #[test]
    fn program_kind_other_bits_read() {
        // Bits 56..58 are the check; 1 and 3 there, and any low bits, pass.
        let mut m = good();
        m.put(PROGRAM + PROGRAM_KIND, (1u64 << 56) | 0xffff);
        assert!(read_with(&m, CTX, IMAGE).is_ok());
        m.put(PROGRAM + PROGRAM_KIND, 3u64 << 56);
        assert!(read_with(&m, CTX, IMAGE).is_ok());
    }

    #[test]
    fn unreadable_program_kind_fails() {
        let mut m = good();
        m.forget(PROGRAM + PROGRAM_KIND, 8);
        assert_eq!(fail(&m, CTX, IMAGE), ReadFailure::ProgramKindRead);
    }

    #[test]
    fn program_kind_names_are_stable() {
        assert_eq!(ReadFailure::ProgramKind.name(), "ProgramKind");
        assert_eq!(ReadFailure::ProgramKindRead.name(), "ProgramKindRead");
    }

    #[test]
    fn unreadable_dirty_and_pending_fail() {
        let mut m = good();
        m.forget(CTX + CTX_DIRTY, 8);
        assert_eq!(fail(&m, CTX, IMAGE), ReadFailure::DirtyRead);
        let mut m = good();
        m.forget(CTX + CTX_PENDING, 8);
        assert_eq!(fail(&m, CTX, IMAGE), ReadFailure::PendingRead);
    }

    #[test]
    fn callback_bits_with_a_callback_fail() {
        let mut m = good();
        m.put(CTX + CTX_DIRTY, 1 << 40);
        m.put(CTX + CTX_CALLBACK, 0x1234);
        assert_eq!(fail(&m, CTX, IMAGE), ReadFailure::Callback);
    }

    #[test]
    fn callback_bits_with_an_unreadable_callback_fail() {
        let mut m = good();
        m.put(CTX + CTX_DIRTY, 1 << 41);
        assert_eq!(fail(&m, CTX, IMAGE), ReadFailure::CallbackRead);
    }

    #[test]
    fn pending_compute_bits_merge_into_the_dirty_word() {
        // Bit 40 is in the merge mask, so a pending bit 40 asks for the callback
        // even though the dirty word itself is zero.
        let mut m = good();
        m.put(CTX + CTX_PENDING, 1 << 40);
        m.put(CTX + CTX_CALLBACK, 1);
        assert_eq!(fail(&m, CTX, IMAGE), ReadFailure::Callback);
    }

    #[test]
    fn a_null_callback_without_bits_is_not_read() {
        // Without the dirty bits the callback word is not read at all, so an
        // unreadable one does not fail the head.
        let mut m = good();
        m.forget(CTX + CTX_CALLBACK, 8);
        assert!(read_with(&m, CTX, IMAGE).is_ok());
    }

    #[test]
    fn null_program_fails() {
        let mut m = good();
        m.put(CTX + CTX_PROGRAM, 0);
        assert_eq!(fail(&m, CTX, IMAGE), ReadFailure::ProgramNull);
    }

    #[test]
    fn unreadable_program_fails() {
        let mut m = good();
        m.forget(CTX + CTX_PROGRAM, 8);
        assert_eq!(fail(&m, CTX, IMAGE), ReadFailure::ProgramRead);
    }

    #[test]
    fn out_of_range_program_fails() {
        let mut m = good();
        m.put(CTX + CTX_PROGRAM, USER_LIMIT + 8);
        assert_eq!(fail(&m, CTX, IMAGE), ReadFailure::OutOfRange);
    }

    #[test]
    fn short_program_window_is_a_short_read() {
        // The window is 0x20 bytes. Losing one byte in the middle is a short read.
        let mut m = good();
        m.forget(PROGRAM + PROGRAM_WINDOW + 0x10, 1);
        assert_eq!(fail(&m, CTX, IMAGE), ReadFailure::ProgramBlockRead);
    }

    #[test]
    fn null_pipeline_and_null_root_signature_fail() {
        let mut m = good();
        m.put(PROGRAM + PROGRAM_PSO, 0);
        assert_eq!(fail(&m, CTX, IMAGE), ReadFailure::PipelineNull);
        let mut m = good();
        m.put(PROGRAM + PROGRAM_ROOT_SIG, 0);
        assert_eq!(fail(&m, CTX, IMAGE), ReadFailure::RootSignatureNull);
    }

    #[test]
    fn null_heap_pointer_fails() {
        let mut m = good();
        m.put(IMAGE as u64 + IMAGE_VIEW_HEAP, 0);
        assert_eq!(fail(&m, CTX, IMAGE), ReadFailure::HeapGlobal);
        let mut m = good();
        m.put(IMAGE as u64 + IMAGE_SAMPLER_HEAP, 0);
        assert_eq!(fail(&m, CTX, IMAGE), ReadFailure::HeapGlobal);
    }

    #[test]
    fn unreadable_heap_global_fails() {
        let mut m = good();
        m.forget(IMAGE as u64 + IMAGE_SAMPLER_HEAP, 8);
        assert_eq!(fail(&m, CTX, IMAGE), ReadFailure::HeapGlobalRead);
    }

    #[test]
    fn null_image_base_fails() {
        assert_eq!(fail(&good(), CTX, 0), ReadFailure::ImageBase);
    }

    #[test]
    fn process_refuses_a_range_past_the_user_limit_without_reading() {
        let mut b = [0u8; 8];
        assert!(!Process.read(USER_LIMIT, &mut b));
        assert!(!Process.read(u64::MAX - 2, &mut b));
    }

    #[test]
    fn failure_names_are_the_variant_names() {
        use ReadFailure::*;
        let all = [
            ContextNull,
            OutOfRange,
            ImageBase,
            ListRead,
            ListNull,
            DirtyRead,
            PendingRead,
            CallbackRead,
            Callback,
            ProgramRead,
            ProgramNull,
            ProgramBlockRead,
            PipelineNull,
            RootSignatureNull,
            HeapGlobalRead,
            HeapGlobal,
        ];
        let mut names = std::collections::BTreeSet::new();
        for f in all {
            assert_eq!(f.name(), format!("{f:?}"));
            names.insert(f.name());
        }
        assert_eq!(names.len(), all.len(), "names are unique");
    }

    const LAYOUT: u64 = 0x8_0000_0000;
    const OBJ0: u64 = 0x9_0000_0000;
    const OBJ1: u64 = 0x9_1000_0000;
    const HANDLE0: u64 = 0xa_0000_0000;
    const HANDLE1: u64 = 0xa_1000_0000;

    fn good_direct() -> Sparse {
        let mut m = good();
        m.put(CTX + CTX_DIRTY, 1);
        m.put(CTX + CTX_ROOT_SIG_CACHE, ROOT);
        m.bytes(PROGRAM + PROGRAM_FULL_BASE, &[0; PROGRAM_FULL_LEN]);
        m.put(PROGRAM + PROGRAM_PSO, PIPE);
        m.put(PROGRAM + PROGRAM_ROOT_SIG, ROOT);
        // 4 table indices, 0xff unused; group 0 at root index 0.
        m.bytes(
            PROGRAM + PROGRAM_FULL_BASE + PROGRAM_TABLE_INDEX_AT as u64,
            &[0, 0xff, 0xff, 0xff],
        );
        m.put(PROGRAM + PROGRAM_FULL_BASE, LAYOUT);
        m.put(CTX + CTX_TABLE_CACHE, 0);
        m.put(CTX + CTX_TABLE_OVERRIDE, 0);

        // Layout: len = 2, 0 SRVs, 2 UAVs, 0 CBVs.
        let mut head = [0u8; 8];
        head[0..2].copy_from_slice(&2u16.to_le_bytes());
        head[0x0d - 8] = 2;
        m.bytes(LAYOUT + 8, &head);

        let uav_flat = &FLAT[1];
        let e0: u32 = 1 | (0 << 16);
        let e1: u32 = 2 | (1 << 16);
        m.bytes(LAYOUT + 0x18, &e0.to_le_bytes());
        m.bytes(LAYOUT + 0x1c, &e1.to_le_bytes());

        m.put(CTX + uav_flat.objects + 1 * 8, OBJ0);
        m.put(CTX + uav_flat.objects + 2 * 8, OBJ1);
        m.put(OBJ0 + uav_flat.handle_at, HANDLE0);
        m.put(OBJ1 + uav_flat.handle_at, HANDLE1);
        m.bytes(HANDLE0, &1u32.to_le_bytes());
        m.bytes(HANDLE0 + 4, &10u32.to_le_bytes());
        m.bytes(HANDLE0 + 8, &20u32.to_le_bytes());
        m.bytes(HANDLE1, &1u32.to_le_bytes());
        m.bytes(HANDLE1 + 4, &30u32.to_le_bytes());
        m.bytes(HANDLE1 + 8, &40u32.to_le_bytes());
        m
    }

    #[test] // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    fn v36_plain_ranges_read_the_same_direct() { // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        /// Sparse memory that records each read. // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        struct Logged<'a>(&'a Sparse, std::cell::RefCell<Vec<(u64, usize)>>); // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        impl Memory for Logged<'_> { // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
            fn read(&self, at: u64, out: &mut [u8]) -> bool { // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
                self.1.borrow_mut().push((at, out.len())); // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
                self.0.read(at, out) // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
            } // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        } // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        let globals = [IMAGE as u64 + IMAGE_VIEW_HEAP, IMAGE as u64 + IMAGE_SAMPLER_HEAP]; // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        let uav = &FLAT[1]; // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        let run = |m: &Sparse| { // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
            let plain = Logged(m, Default::default()); // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
            let checked = Logged(m, Default::default()); // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
            let at_call = crate::v36::AtCall::with(CTX, globals, &plain, &checked).expect("a context"); // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
            plain.1.borrow_mut().clear(); // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
            assert_eq!(read_direct_with(&at_call, CTX, IMAGE, [1, 1, 1]), read_direct_with(m, CTX, IMAGE, [1, 1, 1])); // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
            (plain.1.take(), checked.1.take()) // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        }; // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        // The context words and the globals go plain. // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        let (plain, checked) = run(&good_direct()); // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        assert_eq!(plain, vec![ // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
            (CTX + CTX_LIST, 8), (CTX + CTX_DIRTY, 8), (CTX + CTX_PENDING, 8), (CTX + CTX_PROGRAM, 8), // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
            (globals[0], 8), (globals[1], 8), // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
            (CTX + CTX_ROOT_SIG_CACHE, 8), (CTX + CTX_TABLE_CACHE, 8), (CTX + CTX_TABLE_OVERRIDE, 8), // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
            (CTX + uav.objects + 8, 8), (CTX + uav.objects + 16, 8), // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        ]); // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        // The program block, the layout, the object handles and the descriptor records stay checked. // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        assert_eq!(checked, vec![ // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
            (PROGRAM + PROGRAM_FULL_BASE, PROGRAM_FULL_LEN), (PROGRAM + PROGRAM_KIND, 8), // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
            (LAYOUT + 8, 8), (LAYOUT + 0x18, 8), // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
            (OBJ0 + uav.handle_at, 8), (HANDLE0, 12), (OBJ1 + uav.handle_at, 8), (HANDLE1, 12), // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        ]); // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        // A program pointer to unmapped memory is a refusal, as with the switch off. // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        let mut stale = good_direct(); // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        stale.forget(PROGRAM + PROGRAM_FULL_BASE, PROGRAM_FULL_LEN as u64); // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        let (plain, checked) = run(&stale); // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        assert!(plain.iter().all(|&(at, _)| (CTX..CTX + crate::v36::CTX_SPAN).contains(&at))); // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
        assert_eq!(checked, vec![(PROGRAM + PROGRAM_FULL_BASE, PROGRAM_FULL_LEN)]); // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725
    } // porto: V36 (LARP_V36_PLAIN_READ, off), moesuito-dev/porto#725

    #[test]
    fn direct_reader_reads_two_uavs() {
        let d = read_direct_with(&good_direct(), CTX, IMAGE, [1, 1, 1]).expect("direct read");
        assert_eq!(d.list, LIST);
        assert_eq!(d.pipeline, PIPE);
        assert_eq!(
            d.heaps,
            Heaps {
                views: VIEW,
                samplers: SAMP
            }
        );
        assert_eq!(d.root_index, 0);
        assert_eq!(d.len, 2);
        assert_eq!(d.count, 2);
        assert_eq!(
            d.views[0],
            DirectView {
                at: 0,
                unordered: 1,
                words: [1, 10, 20]
            }
        );
        assert_eq!(
            d.views[1],
            DirectView {
                at: 1,
                unordered: 1,
                words: [1, 30, 40]
            }
        );
    }

    #[test]
    fn direct_reader_refuses_clean_and_odd_shapes() {
        let mut m = good_direct();
        m.put(CTX + CTX_DIRTY, 0);
        assert_eq!(
            read_direct_with(&m, CTX, IMAGE, [1, 1, 1]),
            Err(DirectRefusal::Clean)
        );

        let mut m = good_direct();
        m.bytes(
            PROGRAM + PROGRAM_FULL_BASE + PROGRAM_CONST_COUNT_AT as u64,
            &[1],
        );
        assert_eq!(
            read_direct_with(&m, CTX, IMAGE, [1, 1, 1]),
            Err(DirectRefusal::Shape)
        );

        let mut m = good_direct();
        m.bytes(
            PROGRAM + PROGRAM_FULL_BASE + PROGRAM_TABLE_INDEX_AT as u64,
            &[0xff, 0xff, 0xff, 0xff],
        );
        assert_eq!(
            read_direct_with(&m, CTX, IMAGE, [1, 1, 1]),
            Err(DirectRefusal::Shape)
        );
    }

    #[test]
    fn direct_reader_refuses_bad_layout_slot_inline_cbv_null_and_missing_desc() {
        let mut m = good_direct();
        m.put(PROGRAM + PROGRAM_FULL_BASE, 0);
        assert_eq!(
            read_direct_with(&m, CTX, IMAGE, [1, 1, 1]),
            Err(DirectRefusal::Layout)
        );

        let mut m = good_direct();
        // `at` = 2 >= len (2)
        m.bytes(LAYOUT + 0x18, &(1u32 | (2 << 16)).to_le_bytes());
        assert_eq!(
            read_direct_with(&m, CTX, IMAGE, [1, 1, 1]),
            Err(DirectRefusal::Layout)
        );

        let mut m = good_direct();
        // `from` = 880 >= uav_flat.len
        m.bytes(LAYOUT + 0x18, &(880u32 | (0 << 16)).to_le_bytes());
        assert_eq!(
            read_direct_with(&m, CTX, IMAGE, [1, 1, 1]),
            Err(DirectRefusal::SlotRange)
        );

        let mut m = good_direct();
        m.put(CTX + FLAT[1].objects + 1 * 8, 0);
        assert_eq!(
            read_direct_with(&m, CTX, IMAGE, [1, 1, 1]),
            Err(DirectRefusal::NullView)
        );

        let mut m = good_direct();
        m.put(OBJ0 + FLAT[1].handle_at, 0);
        assert_eq!(
            read_direct_with(&m, CTX, IMAGE, [1, 1, 1]),
            Err(DirectRefusal::NoDescriptor)
        );

        // Inline SRV data refused.
        let mut m = good_direct();
        let mut head = [0u8; 8];
        head[0..2].copy_from_slice(&2u16.to_le_bytes());
        head[0x0b - 8] = 1;
        m.bytes(LAYOUT + 8, &head);
        m.bytes(LAYOUT + 0x18, &(0u32 | (0 << 16)).to_le_bytes());
        m.bytes(CTX + FLAT[0].inline.unwrap(), &16u16.to_le_bytes());
        assert_eq!(
            read_direct_with(&m, CTX, IMAGE, [1, 1, 1]),
            Err(DirectRefusal::InlineData)
        );

        // Constant view refused.
        let mut m = good_direct();
        let mut head = [0u8; 8];
        head[0..2].copy_from_slice(&2u16.to_le_bytes());
        head[0x0f - 8] = 1;
        m.bytes(LAYOUT + 8, &head);
        m.bytes(LAYOUT + 0x18, &(0u32 | (0 << 16)).to_le_bytes());
        m.bytes(CTX + FLAT[2].inline.unwrap(), &0u16.to_le_bytes());
        assert_eq!(
            read_direct_with(&m, CTX, IMAGE, [1, 1, 1]),
            Err(DirectRefusal::ConstantView)
        );

        // More than DIRECT_VIEWS entries refused before reading entries.
        let mut m = good_direct();
        let mut head = [0u8; 8];
        head[0..2].copy_from_slice(&16u16.to_le_bytes());
        head[0x0d - 8] = (DIRECT_VIEWS as u8) + 1;
        m.bytes(LAYOUT + 8, &head);
        assert_eq!(
            read_direct_with(&m, CTX, IMAGE, [1, 1, 1]),
            Err(DirectRefusal::TooManyViews)
        );
    }

    #[test]
    fn queued_barriers_reads_count_and_bounds_checks_ctx() {
        let mut m = Sparse::default();
        m.put(CTX + BARRIER_COUNT_OFFSET, 3);
        assert_eq!(queued_barriers_with(&m, CTX), Some(3));
        assert_eq!(queued_barriers_with(&m, 0), None);
        assert_eq!(queued_barriers_with(&m, USER_LIMIT), None);
    }
}
