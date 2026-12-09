//! V36: the recorders' context read by plain loads at the call site
//! (`LARP_V36_PLAIN_READ`, off), moesuito-dev/porto#725.
//!
//! [`AtCall`] reads two kinds of range with plain loads and sends every other
//! read (the program block, the table layout, the slot objects, the descriptor
//! records) to the checked path, as before:
//! - the context, `[ctx, ctx + CTX_SPAN)`;
//! - the image's two heap globals.
//!
//! The premises, each in porto-re `notes/V36-plain-read-fields.md`:
//! - **The context object is at least [`CTX_SPAN`] long.** The title's own
//!   dispatch path reads that object up to its last table-cache word, at
//!   `CTX_SPAN - 8`, so the object extends that far. `ctx` is the live context
//!   the title passes at V21c's call site, on that call's thread, and the
//!   reader runs before the call returns. The premise is about the object's
//!   size, not about a read that follows: on a recorded call the title's
//!   dispatch function does not run at all.
//! - **V21d's context is the same object.** The draw at V21d's call site gets
//!   the thread's current context from the same thread-local slot V21c's call
//!   site loads it from (porto-re note, V21d's section), so the same span holds
//!   (`crate::v21d_reader::read_at_call`).
//! - **The heap globals are in the image's data**, mapped while the image is.
//!
//! The program block is not a plain range: its pointer has no such guarantee
//! here (a stale pointer must stay a refusal, not a fault), so it keeps the
//! checked path.
//!
//! A plain load that faults is a crash, not a refusal, so the ranges are the
//! review's object: [`CTX_SPAN`] and the two globals, nothing else.

use std::sync::OnceLock;

use crate::v21c_reader::Memory;

/// The switch: `1` turns the plain read on; anything else leaves the readers
/// unchanged.
pub const SWITCH: &str = "LARP_V36_PLAIN_READ";

/// The context object's length the plain range relies on: the title's
/// dispatch path reads it up to the last table-cache word, at `CTX_SPAN - 8`.
pub const CTX_SPAN: u64 = 0x47a00;

/// Our own bound, as the reader's: no title address is at or above it.
const USER_LIMIT: u64 = 0x8000_0000_0000;

/// Below this no address is mapped (the null page region): a global given as
/// 0, or anything near it, is never a plain range.
const LOWEST_GLOBAL: u64 = 0x1_0000;

fn switch_is_on(v: Option<&str>) -> bool {
    v.is_some_and(|v| v.trim() == "1")
}

/// Whether `LARP_V36_PLAIN_READ=1`; logs its state once.
pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = switch_is_on(std::env::var(SWITCH).ok().as_deref());
        if on {
            tracing::info!(
                "V36 plain read: on ({SWITCH}=1): V21c's and V21d's readers load the context directly at their call sites"
            );
        } else {
            tracing::info!("V36 plain read: off ({SWITCH} is not 1)");
        }
        on
    })
}

/// Reads with no check at all. Private: only [`AtCall::over_process`] may
/// point it at the ranges its caller vouches for.
struct Raw;

impl Memory for Raw {
    fn read(&self, at: u64, out: &mut [u8]) -> bool {
        // SAFETY: only reached through `AtCall`, for a range inside the live
        // context object or one of the image's globals, as `over_process`'s
        // caller vouches; normal memory, never overlapping `out`.
        unsafe {
            std::ptr::copy_nonoverlapping(at as usize as *const u8, out.as_mut_ptr(), out.len())
        };
        true
    }
}

static RAW: Raw = Raw;

/// The memory a reader sees at the call site: plain loads inside the context
/// span and the two globals, the checked path everywhere else.
pub struct AtCall<'a> {
    ctx: u64,
    globals: [u64; 2],
    plain: &'a dyn Memory,
    checked: &'a dyn Memory,
}

impl<'a> AtCall<'a> {
    /// The ranges for `ctx` and the image's two heap globals. `None` for a null
    /// context or one whose span crosses the user-mode limit. Reads nothing.
    pub fn with(
        ctx: u64,
        globals: [u64; 2],
        plain: &'a dyn Memory,
        checked: &'a dyn Memory,
    ) -> Option<Self> {
        if ctx == 0 || ctx.checked_add(CTX_SPAN)? > USER_LIMIT {
            return None;
        }
        Some(Self {
            ctx,
            globals,
            plain,
            checked,
        })
    }

    /// Whether `[at, at + len)` is read with a plain load.
    pub fn covers(&self, at: u64, len: u64) -> bool {
        let Some(end) = at.checked_add(len) else {
            return false;
        };
        let in_ctx = at >= self.ctx && end <= self.ctx + CTX_SPAN;
        let a_global = len == 8 && at >= LOWEST_GLOBAL && self.globals.contains(&at);
        in_ctx || a_global
    }
}

impl AtCall<'static> {
    /// The call-site memory with plain loads over the process.
    ///
    /// # Safety
    /// `ctx` is the live context object the title passes to its dispatch
    /// function at V21c's call site, used on that call's thread before the call
    /// returns. The object is at least [`CTX_SPAN`] long (the title's own
    /// dispatch path reads it that far; porto-re
    /// `notes/V36-plain-read-fields.md`), so the whole span is mapped.
    /// `globals` are the image's view and sampler heap globals, in its mapped
    /// data, or 0.
    pub unsafe fn over_process(ctx: u64, globals: [u64; 2]) -> Option<Self> {
        Self::with(ctx, globals, &RAW, &crate::v21c_reader::Process)
    }
}

impl Memory for AtCall<'_> {
    fn read(&self, at: u64, out: &mut [u8]) -> bool {
        if self.covers(at, out.len() as u64) {
            self.plain.read(at, out)
        } else {
            self.checked.read(at, out)
        }
    }

    fn read_descriptor_words3(&self, handle: u64) -> Option<[u32; 3]> {
        // Descriptor records are never in the plain ranges.
        self.checked.read_descriptor_words3(handle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// Memory that answers from a closure and records what it was asked.
    struct Logged<'a> {
        reads: RefCell<Vec<(u64, usize)>>,
        inner: &'a dyn Fn(u64, &mut [u8]) -> bool,
    }

    impl Memory for Logged<'_> {
        fn read(&self, at: u64, out: &mut [u8]) -> bool {
            self.reads.borrow_mut().push((at, out.len()));
            (self.inner)(at, out)
        }
    }

    const CTX: u64 = 0x1_0000_0000;
    const PROGRAM: u64 = 0x2_0000_0000;

    fn zero(_: u64, out: &mut [u8]) -> bool {
        out.fill(0);
        true
    }

    fn logged() -> Logged<'static> {
        Logged {
            reads: RefCell::default(),
            inner: &zero,
        }
    }

    #[test]
    fn the_switch_is_only_one() {
        assert!(switch_is_on(Some("1")));
        assert!(switch_is_on(Some(" 1 ")));
        for v in [None, Some(""), Some("0"), Some("true"), Some("2")] {
            assert!(!switch_is_on(v));
        }
    }

    #[test]
    fn the_plain_ranges_are_the_context_and_two_globals() {
        let (plain, checked) = (logged(), logged());
        let m = AtCall::with(CTX, [0x1_0010, 0x1_0020], &plain, &checked).expect("a context");
        assert!(m.covers(CTX, 8));
        assert!(m.covers(CTX + CTX_SPAN - 8, 8));
        assert!(!m.covers(CTX + CTX_SPAN - 4, 8));
        assert!(!m.covers(CTX - 8, 8));
        // The program block is never a plain range.
        assert!(!m.covers(PROGRAM + 0xe8, 0x40));
        assert!(!m.covers(PROGRAM + 0x50, 8));
        assert!(m.covers(0x1_0010, 8) && m.covers(0x1_0020, 8));
        assert!(!m.covers(0x1_0010, 4) && !m.covers(0x1_0018, 8));
        assert!(!m.covers(u64::MAX - 2, 8));
    }

    #[test]
    fn with_reads_nothing() {
        let (plain, checked) = (logged(), logged());
        AtCall::with(CTX, [0, 0], &plain, &checked).expect("a context");
        assert!(plain.reads.borrow().is_empty() && checked.reads.borrow().is_empty());
    }

    #[test]
    fn reads_go_plain_inside_and_checked_outside() {
        let (plain, checked) = (logged(), logged());
        let m = AtCall::with(CTX, [0, 0], &plain, &checked).expect("a context");
        let mut b = [0u8; 8];
        assert!(m.read(CTX + 0x127c8, &mut b));
        assert!(m.read(PROGRAM + 0x118, &mut b));
        assert!(m.read(0x9_0000_0000, &mut b));
        assert!(m.read_descriptor_words3(CTX + 0x40).is_some());
        assert_eq!(*plain.reads.borrow(), vec![(CTX + 0x127c8, 8)]);
        assert_eq!(
            *checked.reads.borrow(),
            vec![(PROGRAM + 0x118, 8), (0x9_0000_0000, 8), (CTX + 0x40, 12)]
        );
    }

    #[test]
    fn no_context_or_a_bad_span_has_no_plain_ranges() {
        let plain = logged();
        assert!(AtCall::with(0, [0, 0], &plain, &plain).is_none());
        assert!(AtCall::with(USER_LIMIT - 0x100, [0, 0], &plain, &plain).is_none());
    }

    #[test]
    fn a_global_given_as_zero_is_not_plain() {
        let plain = logged();
        let m = AtCall::with(CTX, [0, 0], &plain, &plain).expect("a context");
        assert!(!m.covers(0, 8));
    }

    #[test]
    fn raw_reads_our_own_memory() {
        let words: [u64; 2] = [0x1122_3344_5566_7788, 0x99aa_bbcc_ddee_ff00];
        let mut out = [0u8; 12];
        assert!(Raw.read(words.as_ptr() as u64 + 2, &mut out));
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        assert_eq!(&out[..], &bytes[2..14]);
    }
}
