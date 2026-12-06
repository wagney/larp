//! `LARP_LOW_ROOM_MB` on (moesuito-dev/larp#3): with the low 4 GiB full
//! but for the held room, 32-bit `XMemVirtualAlloc` requests get the room,
//! from two threads at once too. One test per binary: the switch is read
//! once per process, and the test fills the process's low address space.

use std::ffi::c_void;
use std::sync::{Arc, Barrier};

use larp_hle::modules::{low_room, xmem};
use windows_sys::Win32::System::Memory::{
    MEM_FREE, MEM_RELEASE, MEM_RESERVE, MEMORY_BASIC_INFORMATION, PAGE_NOACCESS, PAGE_READWRITE,
    VirtualAlloc, VirtualFree, VirtualQuery,
};

const MIB: usize = 1 << 20;
/// XMem's 32-bit address flag (`ADDRESS_32BIT` in `xmem.rs`).
const ADDRESS_32BIT: u64 = 4;

/// Reserves every free run under 4 GiB; returns the reservations.
fn fill_low_space() -> Vec<usize> {
    let mut taken = Vec::new();
    let mut at = 0x1_0000usize;
    while at < low_room::LOW_END {
        let mut info = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: a query of our own address space.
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
            let base = (at + 0xffff) & !0xffff;
            let end = (at + info.RegionSize).min(low_room::LOW_END + 1);
            if end > base + 0xffff {
                // SAFETY: a reservation of a free run of our own process.
                let r = unsafe {
                    VirtualAlloc(
                        base as *const c_void,
                        (end - base) & !0xffff,
                        MEM_RESERVE,
                        PAGE_NOACCESS,
                    )
                };
                if !r.is_null() {
                    taken.push(r as usize);
                }
            }
        }
        at += info.RegionSize;
    }
    taken
}

fn alloc_32bit(size: usize) -> usize {
    xmem::XMemVirtualAlloc(
        std::ptr::null_mut(),
        size,
        MEM_RESERVE,
        ADDRESS_32BIT,
        PAGE_READWRITE,
    ) as usize
}

#[test]
fn the_room_serves_32_bit_requests_from_two_threads() {
    // SAFETY: the only test of this binary, before any thread reads it.
    unsafe { std::env::set_var(low_room::SWITCH, "64") };
    low_room::hold();
    let filled = fill_low_space();
    assert!(
        low_room::largest_free() < 0x1_0000,
        "the low space is full but for the room"
    );

    // One request: it fails at first, gets the room, and lands under 4 GiB
    // (the 32-bit bound `XMemVirtualAlloc` passes on reaches the recovery).
    let one = alloc_32bit(8 * MIB);
    assert_ne!(one, 0, "a 32-bit request gets the held room");
    assert!(one + 8 * MIB - 1 <= low_room::LOW_END);

    // Two at once, together 48 of the 56 MiB held again: the second one's
    // recovery gives up the room the first one held again, so both must
    // succeed.
    let barrier = Arc::new(Barrier::new(2));
    let threads: Vec<_> = (0..2)
        .map(|_| {
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                alloc_32bit(24 * MIB)
            })
        })
        .collect();
    let got: Vec<usize> = threads.into_iter().map(|t| t.join().unwrap()).collect();
    assert!(
        got.iter()
            .all(|&at| at != 0 && at + 24 * MIB - 1 <= low_room::LOW_END),
        "both requests placed: {got:x?}"
    );
    assert_ne!(got[0], got[1]);

    for at in filled.into_iter().chain([one]).chain(got) {
        // SAFETY: reservations this test made, released whole.
        unsafe { VirtualFree(at as *mut c_void, 0, MEM_RELEASE) };
    }
}
