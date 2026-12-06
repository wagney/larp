//! V21c's context reader (porto#616): the head of the graphics context that the
//! probe's stop rule needs, read on the title's thread before the title's own
//! `gfx_dispatch` runs.
//!
//! A port of victory-native's reader (`crates/victory-loader/src/v5_context.rs`
//! and `v5_context/live.rs`), limited to the head: the list, the program and its
//! pipeline, root signature and the kind word (victory's reader takes the kind
//! from another record when the pipeline matches its cache; that cache comparison
//! is not ported, so the kind here is always the program's own), the dirty and
//! callback words that say whether a
//! flush would stop on this call, and the two shader-visible heap pointers. It
//! does not read the tables, the root views or the constants: the stop rule does
//! not need them.
//!
//! Every read is fallible. A null, out-of-range or unreadable address is a
//! [`ReadFailure`], never a fault and never a panic. Reads go through the kernel
//! (`ReadProcessMemory` of our own process), so a bad title address comes back as
//! a failed read.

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

/// The program record's block is read as one window at `program + 0x108`, 0x20
/// bytes. victory-native v5_context/live.rs:138.
const PROGRAM_WINDOW: u64 = 0x108;
const PROGRAM_WINDOW_LEN: usize = 0x20;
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

/// Our own bound, not victory-native's: a pointer at or above the user-mode
/// address limit (2^47 on x64) cannot be a title address, so it is refused before
/// any read.
const USER_LIMIT: u64 = 0x8000_0000_0000;

/// Title memory. `false`: not readable, or only part of it is.
pub trait Memory {
    fn read(&self, at: u64, out: &mut [u8]) -> bool;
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
}
