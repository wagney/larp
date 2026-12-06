//! V21d probe's hook (porto#621, `LARP_V21D_PROBE`, off by default): the one
//! `call` at V6's draw call site redirected through [`callhook`] to a routine
//! that hands the call's arguments to `larp_gpu::v21d::on_call`, then the
//! title's call runs as before. The counting and the checks are in
//! `larp_gpu::v21d`.

use larp_gpu::v21d;
use larp_loader::callhook::{self, Regs};

/// Places the hook when the switch is on and the bytes around the site are
/// the reference build's (`v21d::arm`). Otherwise changes nothing.
///
/// # Safety
/// `base` is the mapped title image and no title thread runs yet.
pub unsafe fn install(base: usize) {
    if !v21d::on() {
        return;
    }
    let window = v21d::window_at(base);
    if !v21d::arm(window.as_ref().map(|w| &w[..])) {
        return;
    }
    let site = base + v21d::CALL_SITE_RVA as usize;
    let target = base + v21d::THUNK_RVA as usize;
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
