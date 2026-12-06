//! Porto (moesuito-dev/porto#597): a copy of the bytes at a faulting
//! instruction that never faults, for larp's `emulate_amd_only`
//! (`crates/larp-loader/src/crash.rs`), behind `LARP_AMD_ONLY_COPY` (off
//! unless `1`).
//!
//! `emulate_amd_only` runs inside the vectored exception handler, for every
//! illegal instruction. It reads 3 bytes at `Rip` before it knows which
//! instruction it is, and its `sse4a` reads up to 7. A shorter instruction
//! (a 2-byte `ud2`) that ends within 2 bytes of a page end, with the next
//! page not mapped, makes that read fault inside the handler, and the report
//! then names the handler instead of the instruction.
//!
//! With the switch on, `emulate_amd_only` reads a [`Code`] instead: the
//! bytes in `Rip`'s page directly (the processor just fetched the
//! instruction from there), and any past the page's end only through
//! `ReadProcessMemory`, which reports an unmapped page instead of faulting.
//! An `extrq` or `insertq` that the copy cuts short is not emulated
//! ([`Code::cuts_sse4a`]). Off, larp's path runs unchanged.

use std::sync::OnceLock;

/// The switch: `1` turns the copy on.
pub const SWITCH: &str = "LARP_AMD_ONLY_COPY";

fn switched_on(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim() == "1")
}

/// Whether `LARP_AMD_ONLY_COPY=1`, read once.
pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| switched_on(std::env::var(SWITCH).ok().as_deref()))
}

/// How many bytes a [`Code`] holds: more than the longest x86 instruction
/// (15), and every form `emulate_amd_only` decodes, the `clwb` write-back
/// loop included (at most 15 bytes).
pub const LEN: usize = 32;

const PAGE: usize = 0x1000;

/// Up to [`LEN`] bytes at an instruction's address, none read where a read
/// could fault.
pub struct Code {
    bytes: [u8; LEN],
    /// How many of `bytes` were read; the rest are zero.
    len: usize,
}

impl Code {
    /// The bytes at `at`: those in `at`'s page directly; those past it only
    /// if `ReadProcessMemory` can read all of them, else none.
    ///
    /// # Safety
    /// `at`'s page is readable: `at` is the address of an instruction the
    /// processor just fetched.
    pub unsafe fn at(at: usize) -> Self {
        let mut bytes = [0u8; LEN];
        let mut len = (PAGE - (at & (PAGE - 1))).min(LEN);
        // SAFETY: `len` bytes from `at` stay inside `at`'s page, which the
        // caller says is readable; `bytes` holds `LEN >= len` bytes.
        unsafe { std::ptr::copy_nonoverlapping(at as *const u8, bytes.as_mut_ptr(), len) };
        if len < LEN && read_memory(at + len, &mut bytes[len..]) {
            len = LEN;
        }
        Code { bytes, len }
    }

    /// The copy's first byte. All [`LEN`] bytes are readable from it; those
    /// at [`len`](Self::len) and after are zero.
    pub fn as_ptr(&self) -> *const u8 {
        self.bytes.as_ptr()
    }

    /// How many bytes were read.
    pub fn len(&self) -> usize {
        self.len
    }

    /// Whether no byte was read (never, for a `Code` made by [`Code::at`]:
    /// `at`'s own page has at least one).
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The bytes read.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }

    /// Whether the copy starts with an `extrq` or `insertq` register form
    /// that runs past the bytes read. Its zero fill would then be taken for
    /// the immediates; the caller does not emulate it.
    pub fn cuts_sse4a(&self) -> bool {
        sse4a_len(self.bytes()).is_some_and(|len| len > self.len)
    }
}

/// The length of an SSE4a register form (`extrq`/`insertq`: a `66` or `f2`
/// prefix, an optional REX, `0f 78` with two immediates or `0f 79`, ModRM
/// mode 3), as larp's `sse4a` in `crash.rs` decodes it; `None` when `code`
/// is not one, or ends before its ModRM byte.
fn sse4a_len(code: &[u8]) -> Option<usize> {
    let prefix = *code.first()?;
    let at = if code.get(1)? & 0xf0 == 0x40 { 2 } else { 1 };
    if !matches!(prefix, 0x66 | 0xf2) || *code.get(at)? != 0x0f {
        return None;
    }
    let opcode = *code.get(at + 1)?;
    if !matches!(opcode, 0x78 | 0x79) || code.get(at + 2)? >> 6 != 3 {
        return None;
    }
    Some(if opcode == 0x78 { at + 5 } else { at + 3 })
}

/// Reads `out.len()` bytes at `at` from this process, or reports that it
/// could not: an unmapped or unreadable page gives `false`, never a fault.
fn read_memory(at: usize, out: &mut [u8]) -> bool {
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut read = 0usize;
    // SAFETY: `out` is writable for `out.len()` bytes; the system checks
    // the source range and fails the call when it cannot read it.
    let ok = unsafe {
        ReadProcessMemory(
            GetCurrentProcess(),
            at as *const _,
            out.as_mut_ptr().cast(),
            out.len(),
            &mut read,
        )
    };
    ok != 0 && read == out.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, PAGE_READWRITE, VirtualAlloc,
        VirtualFree, VirtualProtect,
    };

    /// Two pages filled with `int3`, `code` placed so that its first
    /// `in_first` bytes end the first page and the rest start the second;
    /// the second page is made no-access unless `next_readable`. Returns
    /// the copy made at `code`'s address.
    fn copy_near_page_end(code: &[u8], in_first: usize, next_readable: bool) -> Code {
        // SAFETY: a fresh allocation of two pages, written only inside them,
        // freed before returning.
        unsafe {
            let base = VirtualAlloc(
                std::ptr::null(),
                2 * PAGE,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_READWRITE,
            ) as *mut u8;
            assert!(!base.is_null());
            base.write_bytes(0xcc, 2 * PAGE);
            let at = base.add(PAGE - in_first);
            let room = if next_readable { code.len() } else { in_first };
            std::ptr::copy_nonoverlapping(code.as_ptr(), at, room.min(code.len()));
            if !next_readable {
                let mut old = 0;
                let done = VirtualProtect(base.add(PAGE).cast(), PAGE, PAGE_NOACCESS, &mut old);
                assert_ne!(done, 0);
            }
            let copy = Code::at(at as usize);
            VirtualFree(base.cast(), 0, MEM_RELEASE);
            copy
        }
    }

    #[test]
    fn the_switch_is_on_only_for_1() {
        assert!(switched_on(Some("1")));
        assert!(switched_on(Some(" 1 ")));
        assert!(!switched_on(None));
        assert!(!switched_on(Some("0")));
        assert!(!switched_on(Some("")));
    }

    #[test]
    fn a_copy_stops_at_an_unreadable_page() {
        // ud2 (0f 0b) as the page's last two bytes: the read that faulted.
        let copy = copy_near_page_end(&[0x0f, 0x0b], 2, false);
        assert_eq!(copy.bytes(), [0x0f, 0x0b]);
        // SAFETY: `as_ptr` gives `LEN` readable bytes.
        let all = unsafe { std::slice::from_raw_parts(copy.as_ptr(), LEN) };
        assert!(all[2..].iter().all(|&b| b == 0));
    }

    #[test]
    fn a_copy_reads_on_into_a_readable_page() {
        let insertq = [0xf2, 0x0f, 0x78, 0xc1, 0x08, 0x10];
        let copy = copy_near_page_end(&insertq, 3, true);
        assert_eq!(copy.len(), LEN);
        assert_eq!(&copy.bytes()[..6], insertq);
        assert!(copy.bytes()[6..].iter().all(|&b| b == 0xcc));
        assert!(!copy.cuts_sse4a());
    }

    #[test]
    fn a_copy_inside_a_page_is_whole() {
        let copy = copy_near_page_end(&[0x0f, 0x01, 0xfc], 100, false);
        assert_eq!(copy.len(), LEN);
        assert_eq!(&copy.bytes()[..3], [0x0f, 0x01, 0xfc]);
    }

    #[test]
    fn an_sse4a_form_cut_short_is_known() {
        let insertq = [0xf2, 0x0f, 0x78, 0xc1, 0x08, 0x10];
        // Cut after its ModRM byte, before a no-access page: the immediates
        // would read as zero (robertoeb's case on victory-native#339).
        assert!(copy_near_page_end(&insertq, 4, false).cuts_sse4a());
        assert!(copy_near_page_end(&insertq, 5, false).cuts_sse4a());
        // Whole as the page's last bytes.
        assert!(!copy_near_page_end(&insertq, 6, false).cuts_sse4a());
        // Cut before the ModRM byte: not a form it can name, and larp's
        // `sse4a` rejects the zero fill there anyway.
        assert!(!copy_near_page_end(&insertq, 3, false).cuts_sse4a());
        // extrq with a REX prefix, cut at 6 of its 7 bytes.
        let extrq = [0x66, 0x41, 0x0f, 0x78, 0xc0, 0x08, 0x10];
        assert!(copy_near_page_end(&extrq, 6, false).cuts_sse4a());
        assert!(!copy_near_page_end(&extrq, 7, false).cuts_sse4a());
        // The register form without immediates (insertq xmm0, xmm1: f2 0f 79 c1).
        assert!(!copy_near_page_end(&[0xf2, 0x0f, 0x79, 0xc1], 4, false).cuts_sse4a());
    }

    #[test]
    fn sse4a_lengths() {
        assert_eq!(sse4a_len(&[0xf2, 0x0f, 0x78, 0xc1]), Some(6));
        assert_eq!(sse4a_len(&[0x66, 0x0f, 0x79, 0xc1]), Some(4));
        assert_eq!(sse4a_len(&[0x66, 0x45, 0x0f, 0x78, 0xc0]), Some(7));
        // A memory operand, another prefix or opcode, or too few bytes.
        assert_eq!(sse4a_len(&[0xf2, 0x0f, 0x78, 0x01]), None);
        assert_eq!(sse4a_len(&[0xf3, 0x0f, 0x78, 0xc1]), None);
        assert_eq!(sse4a_len(&[0xf2, 0x0f, 0x7a, 0xc1]), None);
        assert_eq!(sse4a_len(&[0xf2, 0x0f, 0x78]), None);
        assert_eq!(sse4a_len(&[]), None);
    }
}
