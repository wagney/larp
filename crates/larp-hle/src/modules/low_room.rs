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

/// The room asked for, in bytes; 0: off. Capped at 4096 MiB, the whole
/// space under 4 GiB, so a larger value cannot overflow the product.
fn wanted() -> usize {
    static WANTED: OnceLock<usize> = OnceLock::new();
    *WANTED.get_or_init(|| {
        std::env::var(SWITCH)
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .unwrap_or(0)
            .min(4096)
            * MIB
    })
}

/// The 64 KiB-aligned part of a free region at `at`, `size` bytes long and
/// clamped under 4 GiB: (base, size). Reservations start and end on the
/// allocation granularity, so this is what [`hold`] can take.
fn usable(at: usize, size: usize) -> (usize, usize) {
    const GRAIN: usize = 0x1_0000;
    let end = at.saturating_add(size).min(LOW_END + 1) & !(GRAIN - 1);
    let base = at.saturating_add(GRAIN - 1) & !(GRAIN - 1);
    (base, end.saturating_sub(base))
}

/// Whether the room is held in this run.
pub fn on() -> bool {
    wanted() != 0
}

/// The largest free run under 4 GiB that a reservation can take, its
/// 64 KiB-aligned part: (base, size).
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
        if info.State == MEM_FREE {
            let run = usable(at, info.RegionSize);
            if run.1 > best.1 {
                best = run;
            }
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
/// Takes the recovery's lock, so it cannot interleave with a [`recover`].
pub fn hold() {
    if !on() {
        return;
    }
    let _turn = RECOVERY.lock().unwrap_or_else(|e| e.into_inner());
    hold_locked();
}

/// [`hold`], with the recovery's lock already taken.
fn hold_locked() {
    let wanted = wanted();
    if wanted == 0 {
        return;
    }
    let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
    if held.is_some() {
        return;
    }
    let (base, free) = largest();
    let size = free.min(wanted) & !0xffff;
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
    // `highest` is inclusive (`address_range` gives `u32::MAX`), as
    // `MEM_ADDRESS_REQUIREMENTS::HighestEndingAddress` is; `tests/low_room.rs`
    // goes through `XMemVirtualAlloc`, so a change of that convention fails
    // there rather than turning this off unseen.
    if highest > LOW_END {
        return std::ptr::null_mut();
    }
    // SAFETY: no arguments; read before anything below changes it.
    let mut error = unsafe { GetLastError() };
    let mut at = std::ptr::null_mut();
    // Only a request that found no room: a bad parameter or the commit
    // limit is the title's own error, and giving the room up would not help.
    if on() && no_room(error) {
        let _turn = RECOVERY.lock().unwrap_or_else(|e| e.into_inner());
        give_up();
        at = place();
        if at.is_null() {
            // SAFETY: no arguments; the second placing's error, before `hold`.
            error = unsafe { GetLastError() };
        }
        hold_locked();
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

/// Whether a failed placement found no room (`ERROR_NOT_ENOUGH_MEMORY`, what
/// `VirtualAlloc2` gives when no run under its bound is large enough).
fn no_room(error: u32) -> bool {
    error == windows_sys::Win32::Foundation::ERROR_NOT_ENOUGH_MEMORY
}

#[cfg(test)]
mod tests {
    use super::{LOW_END, no_room, usable};

    #[test]
    fn a_run_counts_only_its_aligned_part() {
        // 96 KiB starting 4 KiB past a 64 KiB line: one whole 64 KiB block.
        assert_eq!(usable(0x1_1000, 0x1_8000), (0x2_0000, 0));
        assert_eq!(usable(0x1_1000, 0x2_8000), (0x2_0000, 0x1_0000));
        // Already aligned: all of it.
        assert_eq!(usable(0x10_0000, 0x40_0000), (0x10_0000, 0x40_0000));
        // A run that crosses 4 GiB counts only up to it.
        assert_eq!(usable(0xfff0_0000, 0x100_0000), (0xfff0_0000, 0x10_0000));
        assert_eq!(usable(LOW_END + 1, 0x1000_0000).1, 0);
    }

    #[test]
    fn only_no_room_gives_the_room_up() {
        assert!(no_room(8)); // ERROR_NOT_ENOUGH_MEMORY
        assert!(!no_room(87)); // ERROR_INVALID_PARAMETER
        assert!(!no_room(1455)); // ERROR_COMMITMENT_LIMIT
    }
}
