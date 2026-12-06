//! Room under 4 GiB held for the title's 32-bit graphics memory
//! (`LARP_LOW_ROOM_MB`, off by default; moesuito-dev/larp#3).
//!
//! The title asks for 32-bit graphics memory (about 185 MiB at its first
//! graphics setup) after the host's D3D12 device is made, and the host
//! driver can map large files under 4 GiB by then: AMD's shader cache
//! (`%LOCALAPPDATA%\AMD\DxcCache`), once it has grown to about 2 GiB, can
//! leave no 185 MiB run; the title's setup then fails and it stops at its
//! own check.
//!
//! With `LARP_LOW_ROOM_MB` set to a size in MiB, the largest run under
//! 4 GiB, up to that size, is reserved at the start, before the host device
//! is made ([`hold`]). A 32-bit request that does not fit then gets the
//! room ([`recover`]): it is given up, the request is placed again, and
//! what is left is held again for the next one.
//!
//! Unset (or `0`), nothing is held and nothing is placed again: a run takes
//! exactly the path it takes without this module, and a 32-bit request
//! that does not fit is only logged (with the largest free run).

use std::ffi::c_void;
use std::sync::{Mutex, OnceLock};

use windows_sys::Win32::Foundation::{GetLastError, SetLastError};
use windows_sys::Win32::System::Memory::{
    MEM_FREE, MEM_RELEASE, MEM_RESERVE, MEMORY_BASIC_INFORMATION, PAGE_NOACCESS, VirtualAlloc,
    VirtualFree, VirtualQuery,
};

/// The switch (`docs/fork/switches/LARP_LOW_ROOM_MB.md`).
pub const SWITCH: &str = "LARP_LOW_ROOM_MB";

const MIB: usize = 1 << 20;

/// The end of the 32-bit address space, inclusive.
pub const LOW_END: usize = 0xffff_ffff;

/// The held reservation's base, if any.
static HELD: Mutex<Option<usize>> = Mutex::new(None);

/// One recovery at a time: give-up, placing again and holding again.
static RECOVERY: Mutex<()> = Mutex::new(());

/// The room asked for, in bytes; 0: off.
fn wanted() -> usize {
    static WANTED: OnceLock<usize> = OnceLock::new();
    *WANTED.get_or_init(|| {
        std::env::var(SWITCH)
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .unwrap_or(0)
            * MIB
    })
}

/// Whether the room is held in this run.
pub fn on() -> bool {
    wanted() != 0
}

/// The largest free run under 4 GiB: (base, size).
fn largest() -> (usize, usize) {
    let mut at = 0x1_0000usize;
    let mut best = (0, 0);
    // `at` may pass `LOW_END` on the last step (a region that ends at
    // 4 GiB or above); the loop's test is the guard, the clamp below only
    // keeps the reported size under 4 GiB.
    while at < LOW_END {
        let mut info = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: a query of our own address space into `info`.
        let n = unsafe {
            VirtualQuery(
                at as *const c_void,
                &mut info,
                size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        if n == 0 || info.RegionSize == 0 {
            break;
        }
        let size = info.RegionSize.min(LOW_END + 1 - at);
        if info.State == MEM_FREE && size > best.1 {
            best = (at, size);
        }
        at += info.RegionSize;
    }
    best
}

/// The size of the largest free run under 4 GiB.
pub fn largest_free() -> usize {
    largest().1
}

/// Reserves the largest run under 4 GiB, up to `LARP_LOW_ROOM_MB`; does
/// nothing when it is unset or `0`, or when the room is already held.
pub fn hold() {
    let wanted = wanted();
    if wanted == 0 {
        return;
    }
    let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
    if held.is_some() {
        return;
    }
    let (start, free) = largest();
    // Reservations start on the 64 KiB allocation granularity.
    let base = (start + 0xffff) & !0xffff;
    let size = free.saturating_sub(base - start).min(wanted) & !0xffff;
    if size == 0 {
        return;
    }
    // SAFETY: a reservation at a free address of our own process.
    let at = unsafe { VirtualAlloc(base as *const c_void, size, MEM_RESERVE, PAGE_NOACCESS) };
    if at.is_null() {
        // SAFETY: no arguments.
        let error = unsafe { GetLastError() };
        tracing::warn!(
            error,
            base = format_args!("{base:#x}"),
            mb = size / MIB,
            "memory: room under 4 GiB not held"
        );
        return;
    }
    *held = Some(at as usize);
    tracing::info!(
        base = format_args!("{:#x}", at as usize),
        mb = size / MIB,
        "memory: room under 4 GiB held for the title's 32-bit graphics memory ({SWITCH})"
    );
}

/// Releases the held room; whether there was any.
fn give_up() -> bool {
    let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
    let Some(base) = *held else {
        return false;
    };
    // SAFETY: our own reservation, released whole.
    if unsafe { VirtualFree(base as *mut c_void, 0, MEM_RELEASE) } == 0 {
        // SAFETY: no arguments.
        let error = unsafe { GetLastError() };
        tracing::warn!(error, "memory: the room under 4 GiB could not be given up");
        return false;
    }
    *held = None;
    tracing::info!("memory: room under 4 GiB given up to a 32-bit request");
    true
}

/// After a reservation of `size` bytes at most up to `highest` has
/// failed (`place` made it): with the room on and a request under 4 GiB,
/// the room is given up and `place` is called again, then what is left is
/// held again. Returns the new address, or null with the request's own
/// error set again for the caller.
///
/// `place` is called again even when nothing was held: another thread's
/// recovery may have given the room up after this request failed. The
/// whole recovery runs under one lock, taken only after a failure (never
/// on a path that succeeds).
pub fn recover(
    highest: usize,
    size: usize,
    flags: u64,
    place: &mut dyn FnMut() -> *mut c_void,
) -> *mut c_void {
    // `highest` is inclusive (`u32::MAX`) today; an exclusive 4 GiB bound
    // is let through too, so a change of convention cannot turn this off.
    if highest > LOW_END + 1 {
        return std::ptr::null_mut();
    }
    // SAFETY: no arguments; read before anything below changes it.
    let mut error = unsafe { GetLastError() };
    let mut at = std::ptr::null_mut();
    if on() {
        let _turn = RECOVERY.lock().unwrap_or_else(|e| e.into_inner());
        give_up();
        at = place();
        if at.is_null() {
            // SAFETY: no arguments; the second placing's error, before `hold`.
            error = unsafe { GetLastError() };
        }
        hold();
    }
    if at.is_null() {
        tracing::warn!(
            size,
            error,
            flags = format_args!("{flags:#x}"),
            largest_free = largest_free(),
            room = on(),
            "XMemVirtualAlloc: no room under 4 GiB"
        );
        // SAFETY: no pointers; the title reads the request's error.
        unsafe { SetLastError(error) };
    }
    at
}
