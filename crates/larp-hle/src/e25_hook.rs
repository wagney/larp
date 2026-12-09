//! E25's candidate counters (`LARP_E25_PROBE=1`; moesuito-dev/porto#679):
//! one entry hook on each of the title's wrappers around the command list's
//! draw and dispatch calls (`larp_gpu::e25::WRAPPERS`, candidate
//! `list-wrapper`). Each hook counts the entry and runs the wrapper
//! unchanged; `larp_gpu::e25` sets the counts against its per-kind totals in
//! the same window.
//!
//! A wrapper is armed only when the 32 bytes at its entry hash to the
//! reference build's window in [`PLACES`] (copied from `porto-hooks`' table,
//! which this crate may not depend on: it stays unwired until N2, ADR 0048). Its prologue
//! (whole instructions, register pushes only in that build) is then read
//! from the image and moved into the hook's thunk by `callhook::hook_entry`,
//! so no byte of the title is written here. A wrapper that does not match is
//! left alone, and the window line shows it `unarmed`.

use std::sync::atomic::{AtomicUsize, Ordering}; // porto: E28 return-stub address (LARP_E28_PROBE, off), moesuito-dev/porto#713.

use larp_gpu::e25::{self, WRAPPERS};
use larp_gpu::e28; // porto: E28 seam-reach timers (LARP_E28_PROBE, off), moesuito-dev/porto#713.
use larp_gpu::e29; // porto: E29 context read and shape census (LARP_E29_CENSUS, off), moesuito-dev/porto#717.
use larp_loader::callhook::{self, Regs};

/// Each wrapper's prologue length in the reference build: the whole
/// instructions moved into the thunk (at least 5 bytes, the jump's size).
const PROLOGUE: [(&str, usize); 16] = [
    ("gfx_draw", 6),
    ("gfx_draw_indexed", 6),
    ("gfx_draw_indexed_alt", 6),
    ("gfx_dispatch", 6),
    ("gfx_compute_dispatch", 6),
    ("gfx_dispatch_mesh", 5),
    ("gfx_execute_indirect", 6),
    ("gfx_execute_indirect_v2", 5),
    ("gfx_execute_indirect_v3", 6),
    ("gfx_execute_indirect_v4", 5),
    ("gfx_execute_indirect_v5", 6),
    ("gfx_execute_indirect_v6", 6),
    ("gfx_execute_indirect_v7", 6),
    ("gfx_execute_indirect_v8", 6),
    ("gfx_execute_indirect_v9", 6),
    ("gfx_execute_indirect_v10", 6),
];

/// Each wrapper's place in the reference build, its entry window's length
/// and the hash that window must have: the rows of `porto-hooks`' `TARGETS`
/// and `WINDOWS` for these 16 names, copied as they are.
const PLACES: [(&str, u32, u32, &str); 16] = [
    (
        "gfx_draw",
        0xbfa70,
        32,
        "459e5f1074c5f524867b8c290b94048e9a90e46037be2bcc3ae6b3f36ff647ab",
    ),
    (
        "gfx_draw_indexed",
        0x248ce00,
        32,
        "6bd711d4b348df6056a17b3119a2825fc2314e7930f3ab85055dedb6e4f32b4a",
    ),
    (
        "gfx_draw_indexed_alt",
        0x274750,
        32,
        "87746426832cf511e1bc8d670c70272fff4a764f10e699ec2d7a577ad23817f6",
    ),
    (
        "gfx_dispatch",
        0x56a20,
        32,
        "b1365e9044f5519cae50aa2117d539db6023e7afbf69870d631260974b96ccdf",
    ),
    (
        "gfx_compute_dispatch",
        0x13e340,
        32,
        "86484873292d33478e9db34c2ef762d5c451ff4a95dd30a5b351b6155de8a01e",
    ),
    (
        "gfx_dispatch_mesh",
        0x555e640,
        32,
        "24f65ac7a809e07532ce11895383bfbf788e68b5d2f999302c2f8f74f31651d7",
    ),
    (
        "gfx_execute_indirect",
        0x248ca90,
        32,
        "3a5da1a8239aed9a5590feb2e5ce22557646954a27685c083f0ba2f4538aa783",
    ),
    (
        "gfx_execute_indirect_v2",
        0x94360,
        32,
        "98dc87670e8b31a252e2243ffe757830e4bfe2f50df76be3aab6ea18fe428ab1",
    ),
    (
        "gfx_execute_indirect_v3",
        0x248cbe0,
        32,
        "cc3c00ee3b0dc98453b4d8e00202abbd5c6d6c528c1c31dbc7c79974f002b38c",
    ),
    (
        "gfx_execute_indirect_v4",
        0x248cd20,
        32,
        "08f0316155297043dafa6166d01580e36df01d54b7f08c632e08a69deba6ee88",
    ),
    (
        "gfx_execute_indirect_v5",
        0x248d000,
        32,
        "15cad36664658bd922e5e33ac57b96040ad777ab067d00ef5526b9675c1a1dad",
    ),
    (
        "gfx_execute_indirect_v6",
        0x248d1b0,
        32,
        "be773b5f9952b3fbf7acf3c2015f5cd5ff7f974c884f595a30b07afd620f9411",
    ),
    (
        "gfx_execute_indirect_v7",
        0x248d350,
        32,
        "15cad36664658bd922e5e33ac57b96040ad777ab067d00ef5526b9675c1a1dad",
    ),
    (
        "gfx_execute_indirect_v8",
        0x248d500,
        32,
        "be773b5f9952b3fbf7acf3c2015f5cd5ff7f974c884f595a30b07afd620f9411",
    ),
    (
        "gfx_execute_indirect_v9",
        0x4e33e10,
        32,
        "15cad36664658bd922e5e33ac57b96040ad777ab067d00ef5526b9675c1a1dad",
    ),
    (
        "gfx_execute_indirect_v10",
        0x555e800,
        32,
        "be773b5f9952b3fbf7acf3c2015f5cd5ff7f974c884f595a30b07afd620f9411",
    ),
];

/// Where wrapper `name` is and the hash its entry window must have.
pub(crate) fn place_of(name: &str) -> Option<(u32, u32, &'static str)> { // porto: V35 reuses E25's wrapper place table, moesuito-dev/porto#716.
    let &(_, rva, len, hex) = PLACES.iter().find(|p| p.0 == name)?;
    Some((rva, len, hex))
}

/// Prologue byte length for wrapper `name` in the reference build.
pub(crate) fn prologue_len(name: &str) -> Option<usize> { // porto: V35 reuses E25's prologue table, moesuito-dev/porto#716.
    PROLOGUE.iter().find(|p| p.0 == name).map(|&(_, n)| n)
}

/// Return stub address for E28's sampled entry-to-return timing (0 when off).
static E28_AFTER_STUB: AtomicUsize = AtomicUsize::new(0); // porto: E28 (LARP_E28_PROBE, off), moesuito-dev/porto#713.

unsafe extern "C" fn e28_after(_rax: u64, slot: *mut u64) { // porto: E28
    // SAFETY: `callhook::after_stub` passes a valid writable return-address slot.
    unsafe { *slot = e28::on_wrapper_return() }; // porto: E28
} // porto: E28

unsafe extern "C" fn entered<const I: usize>(regs: *mut Regs) {
    e25::note_wrapper(I);
    if e29::on() { // porto: E29 (LARP_E29_CENSUS, off), moesuito-dev/porto#717.
        // SAFETY: `callhook::hook_entry` passes a valid `Regs` pointer and `rcx` is the live context.
        let r = unsafe { &*regs }; // porto: E29
        unsafe { e29::on_wrapper_enter(I, r.rcx, r.rdx, r.r8, r.r9) }; // porto: E29
    } // porto: E29
    let stub = E28_AFTER_STUB.load(Ordering::Acquire); // porto: E28 (LARP_E28_PROBE, off), moesuito-dev/porto#713.
    if stub != 0 { // porto: E28
        // SAFETY: `callhook::hook_entry` passes a valid mutable `Regs` pointer.
        let r = unsafe { &mut *regs }; // porto: E28
        if let Some(next) = e28::on_wrapper_enter(I, r.ret, stub) { // porto: E28
            r.ret = next; // porto: E28
        } // porto: E28
    } // porto: E28
}

const BEFORE: [callhook::Before; 16] = [
    entered::<0>,
    entered::<1>,
    entered::<2>,
    entered::<3>,
    entered::<4>,
    entered::<5>,
    entered::<6>,
    entered::<7>,
    entered::<8>,
    entered::<9>,
    entered::<10>,
    entered::<11>,
    entered::<12>,
    entered::<13>,
    entered::<14>,
    entered::<15>,
];

/// Places the wrappers' entry hooks when `LARP_E25_PROBE=1`; otherwise
/// changes nothing.
///
/// # Safety
/// `base` is the mapped title image and no title thread runs yet.
pub unsafe fn install(base: usize) {
    if larp_gpu::v35::on() { // porto: V35 seam dispatcher owns the 16 entries (Rule 10), moesuito-dev/porto#716.
        return; // porto: V35
    } // porto: V35
    let e25_on = e25::on();
    let e28_on = e28::announce(); // porto: E28 (LARP_E28_PROBE, off), moesuito-dev/porto#713.
    let e29_on = e29::announce(); // porto: E29 (LARP_E29_CENSUS, off), moesuito-dev/porto#717.
    if !e25_on && !e28_on && !e29_on {
        return;
    }
    if e28_on { // porto: E28
        match callhook::after_stub(e28_after) { // porto: E28
            Ok(stub) => E28_AFTER_STUB.store(stub, Ordering::Release), // porto: E28
            Err(e) => tracing::warn!(error = %e, "E28 probe: return stub not created; timing disabled"), // porto: E28
        } // porto: E28
    } // porto: E28
    let mut armed = 0;
    for (i, (name, _)) in WRAPPERS.iter().enumerate() {
        let Some((rva, len, hex)) = place_of(name) else {
            tracing::warn!(name, "E25 probe: wrapper not in the place table; unarmed");
            continue;
        };
        let entry = base + rva as usize;
        // SAFETY: the mapped image; the window lies inside the wrapper's
        // function in the reference build, and only the hash is compared.
        let window = unsafe { std::slice::from_raw_parts(entry as *const u8, len as usize) };
        if blake3::hash(window).to_hex().as_str() != hex {
            tracing::warn!(
                name,
                "E25 probe: entry bytes are not the reference build's; unarmed"
            );
            continue;
        }
        let Some(&(_, n)) = PROLOGUE.iter().find(|p| p.0 == *name) else {
            continue;
        };
        let prologue = window[..n].to_vec();
        // SAFETY: the caller's promise; the bytes are the reference build's,
        // whose first `n` bytes are whole register pushes.
        match unsafe { callhook::hook_entry(entry, &prologue, BEFORE[i]) } {
            Ok(()) => {
                e25::wrapper_armed(i);
                armed += 1;
            }
            Err(e) => tracing::warn!(name, error = %e, "E25 probe: entry hook not placed"),
        }
    }
    tracing::info!(
        armed,
        of = WRAPPERS.len(),
        "E25 probe: wrapper entry hooks placed"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_wrapper_has_a_place_and_a_prologue() {
        for (name, _) in WRAPPERS {
            let (_, len, _) = place_of(name).unwrap_or_else(|| panic!("{name}: no place"));
            let (_, n) = PROLOGUE
                .iter()
                .find(|p| p.0 == name)
                .unwrap_or_else(|| panic!("{name}: no prologue"));
            assert!((5..=len as usize).contains(n), "{name}");
        }
    }

    #[test]
    fn the_place_table_follows_the_wrapper_order() {
        for ((a, _), (b, ..)) in WRAPPERS.iter().zip(PLACES.iter()) {
            assert_eq!(a, b);
        }
    }

    #[test]
    fn the_prologue_table_follows_the_wrapper_order() {
        for ((a, _), (b, _)) in WRAPPERS.iter().zip(PROLOGUE.iter()) {
            assert_eq!(a, b);
        }
    }
}
