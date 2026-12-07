//! V21d probe's hook (porto#621, `LARP_V21D_PROBE`, off by default) and shared
//! V21b Site V6 comparator hook (porto#620, `LARP_V21B_COMPARE`, off by default;
//! single patch per `AGENTS.md` rule 10).
//!
//! When only `LARP_V21D_PROBE=1` is set, the one `call` at V6's draw call site
//! is redirected through [`callhook`] to `before_draw` and the title's call
//! runs as before. When `LARP_V21B_COMPARE=1` is set, the same call site is
//! patched once via `larp_loader::call_site` so `hook_v6` runs the draw twice
//! bracketed by `v21b::enter_run(Site::V6, PassRun::{First, Second})` (and still
//! forwards to `v21d::on_call` if `LARP_V21D_PROBE=1` is also set).

use std::sync::atomic::{AtomicUsize, Ordering};

use larp_gpu::v21b::{self, PassRun, Site};
use larp_gpu::v21d;
use larp_loader::callhook::{self, Regs};

static ORIGINAL_V6: AtomicUsize = AtomicUsize::new(0);

/// Three-argument draw thunk matching V6's call site (`rcx` context, `edx`
/// vertices, `r8d` first vertex; same arity as `before_draw` and `larp_gpu::v21d`).
type DrawThunk = extern "system" fn(u64, u32, u32) -> u64;

const fn expected_v6_call_bytes() -> [u8; 5] {
    let rel = (v21d::THUNK_RVA as i32)
        .wrapping_sub(v21d::CALL_SITE_RVA.wrapping_add(5) as i32)
        .to_le_bytes();
    [0xE8, rel[0], rel[1], rel[2], rel[3]]
}

extern "system" fn hook_v6(ctx: u64, vertices: u32, start_vertex: u32) -> u64 {
    if v21d::on() {
        v21d::on_call(ctx as usize, vertices, start_vertex);
    }
    // SAFETY: `ORIGINAL_V6` holds `base + THUNK_RVA`, stored before patching.
    let original: DrawThunk =
        unsafe { std::mem::transmute::<usize, DrawThunk>(ORIGINAL_V6.load(Ordering::Acquire)) };
    if v21b::is_armed(Site::V6) {
        v21b::note_hook_call(Site::V6);
        let seq = v21b::next_call_seq(Site::V6);
        v21b::enter_run(Site::V6, PassRun::First, seq);
        let _first = original(ctx, vertices, start_vertex);
        v21b::leave_run();
        v21b::enter_run(Site::V6, PassRun::Second, seq);
        let second = original(ctx, vertices, start_vertex);
        v21b::leave_run();
        second
    } else {
        original(ctx, vertices, start_vertex)
    }
}

/// Places the hook when `LARP_V21D_PROBE=1` and/or `LARP_V21B_COMPARE=1` is on
/// and the bytes around the site are the reference build's (`v21d::arm`).
/// Otherwise changes nothing.
///
/// # Safety
/// `base` is the mapped title image and no title thread runs yet.
pub unsafe fn install(base: usize) {
    let v21d_on = v21d::on();
    let v21b_on = v21b::on();
    if !v21d_on && !v21b_on {
        return;
    }
    let window = v21d::window_at(base);
    // When V21d is on, delegate to `v21d::arm` so its own probe status logging
    // is unchanged; when only V21b is on, verify the exact same site window via
    // `v21d::check_window` without requiring `LARP_V21D_PROBE=1`.
    let site_ok = if v21d_on {
        v21d::arm(window.as_ref().map(|w| &w[..]))
    } else {
        window.as_ref().is_some_and(|w| {
            v21d::check_window(w, v21d::CALL_SITE_RVA, v21d::WINDOW_HASH, v21d::THUNK_RVA)
                == v21d::Site::Unchanged
        })
    };
    if !site_ok {
        if v21b_on {
            tracing::info!("v21b compare: site=v6 armed=no (site bytes did not match)");
        }
        return;
    }
    let site = base + v21d::CALL_SITE_RVA as usize;
    let target = base + v21d::THUNK_RVA as usize;
    if v21b_on && v21b::arm(Site::V6) {
        ORIGINAL_V6.store(target, Ordering::Release);
        let old = expected_v6_call_bytes();
        // SAFETY: `site` matched the reference build's call bytes; single patch
        // installed before any title thread runs.
        match unsafe { larp_loader::call_site(site, &old, hook_v6 as *const () as usize) } {
            Ok(()) => {
                v21b::set_armed(Site::V6, true);
                tracing::info!(
                    site = "v6",
                    rva = format_args!("+{:#x}", v21d::CALL_SITE_RVA),
                    "v21b compare: armed at shared V21d call site"
                );
                if v21d_on {
                    tracing::info!(
                        "V21d probe: sharing V21b hook at +{:#x}",
                        v21d::CALL_SITE_RVA
                    );
                }
            }
            Err(e) => tracing::warn!(error = %e, "v21b compare: site=v6 hook not placed"),
        }
        return;
    }
    // SAFETY: the caller's promise; `redirect_call` checks the call's target.
    match unsafe { callhook::redirect_call(site, target, before_draw) } {
        Ok(()) => tracing::info!("V21d probe: hook placed at +{:#x}", v21d::CALL_SITE_RVA),
        Err(e) => tracing::warn!(error = %e, "V21d probe: hook not placed"),
    }
}

/// Before the title's call: `rcx` the context, `edx` the vertices, `r8d` the
/// first vertex (the three-argument draw thunk's arguments, as V6 reads them).
unsafe extern "C" fn before_draw(regs: *mut Regs) {
    // SAFETY: the thunk passes its saved registers.
    let regs = unsafe { &*regs };
    v21d::on_call(regs.rcx as usize, regs.rdx as u32, regs.r8 as u32);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v6_expected_call_bytes_reach_thunk() {
        let b = expected_v6_call_bytes();
        assert_eq!(b[0], 0xE8);
        let rel = i32::from_le_bytes([b[1], b[2], b[3], b[4]]);
        assert_eq!(
            i64::from(v21d::CALL_SITE_RVA) + 5 + i64::from(rel),
            i64::from(v21d::THUNK_RVA)
        );
    }
}
