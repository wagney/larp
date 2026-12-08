//! V31 counters-only probe hook (porto#681): detours the title's plain
//! `gfx_dispatch` entry (`larp_hle::v21c::DISPATCH_RVA`) when
//! `LARP_V31_PROBE=1` so dispatches made inside render phase 78 are counted,
//! timed, and attributed to their caller RVA, context, and recording thread.
//!
//! Off by default: when `LARP_V31_PROBE` is not `1`, [`install`] logs the
//! off-path line once and returns without touching title memory.
//!
//! Mutually exclusive with `LARP_E25_PROBE=1`: E25 also hooks `gfx_dispatch`'s
//! entry, so when `LARP_E25_PROBE=1` is set, V31 leaves `gfx_dispatch` to E25.

use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use larp_hle::{v21c, v31};

/// 32-byte entry window length and BLAKE3 digest of `gfx_dispatch`
/// (`title+0x56a20`) in reference build 1.0.2.1 (matching `e25_hook.rs`).
const DISPATCH_ENTRY_LEN: usize = 32;
const DISPATCH_ENTRY_BLAKE3: &str =
    "b1365e9044f5519cae50aa2117d539db6023e7afbf69870d631260974b96ccdf";

/// Trampoline to the original `gfx_dispatch(ctx, x, y, z) -> u64`, preserving
/// full 64-bit register widths (`u64`) just like `v21c_hook`.
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);

/// Mapped title image base and length, for computing caller RVAs safely.
static IMAGE_BASE: AtomicUsize = AtomicUsize::new(0);
static IMAGE_LEN: AtomicUsize = AtomicUsize::new(0);

#[link(name = "kernel32")]
unsafe extern "system" {
    fn RtlCaptureStackBackTrace(
        frames_to_skip: u32,
        frames_to_capture: u32,
        back_trace: *mut *mut c_void,
        back_trace_hash: *mut u32,
    ) -> u16;
    fn GetCurrentThreadId() -> u32;
}

/// Detour for the title's `gfx_dispatch(ctx, x, y, z) -> u64`.
///
/// Outside phase 78, forwards all four 64-bit arguments unchanged after a
/// single thread-local check. Inside phase 78, records caller RVA (captured
/// directly in this frame so `frames_to_skip = 1` skips only `v31_dispatch`),
/// context, thread ID, read-only context head check (`v21c::reader::read`),
/// and net wall-clock time of the original call (with probe bookkeeping
/// overhead subtracted from both `dispatch_cpu_ns` and `phase_cpu_ns`).
extern "system" fn v31_dispatch(ctx: u64, x: u64, y: u64, z: u64) -> u64 {
    // SAFETY: populated by `larp_loader::detour_found` before any title thread runs.
    let original: extern "system" fn(u64, u64, u64, u64) -> u64 =
        unsafe { std::mem::transmute(ORIGINAL.load(Ordering::Acquire)) };

    if !v31::in_phase_78() {
        return original(ctx, x, y, z);
    }

    let pre_t0 = Instant::now();
    let base = IMAGE_BASE.load(Ordering::Relaxed);
    let len = IMAGE_LEN.load(Ordering::Relaxed);
    let mut frame: *mut c_void = std::ptr::null_mut();
    // SAFETY: `frame` is a valid 1-slot buffer; `back_trace_hash` may be null.
    // Captured directly in `v31_dispatch` (no helper call frame), so skipping
    // 1 frame lands on the title caller.
    let captured = unsafe { RtlCaptureStackBackTrace(1, 1, &mut frame, std::ptr::null_mut()) };
    let caller_rva = if captured > 0 {
        let addr = frame as usize;
        if addr >= base && addr.saturating_sub(base) < len {
            (addr - base) as u32
        } else {
            0
        }
    } else {
        0
    };
    // SAFETY: `GetCurrentThreadId` has no preconditions.
    let thread_id = unsafe { GetCurrentThreadId() };
    let reader_result = match v21c::reader::read(ctx, base) {
        Ok(_) => Ok(()),
        Err(f) => Err(f.name()),
    };
    let _ = v31::take_dispatch_overhead_ns();
    let pre_ns = pre_t0.elapsed().as_nanos() as u64;

    let started = Instant::now();
    let result = original(ctx, x, y, z);
    let raw_dispatch_ns = started.elapsed().as_nanos() as u64;

    let post_t0 = Instant::now();
    let inside_overhead_ns = v31::take_dispatch_overhead_ns();
    let net_dispatch_ns = raw_dispatch_ns.saturating_sub(inside_overhead_ns);
    v31::note_dispatch_call(caller_rva, ctx, thread_id, reader_result, net_dispatch_ns);
    let post_ns = post_t0.elapsed().as_nanos() as u64;

    v31::add_phase_overhead_ns(
        pre_ns
            .saturating_add(inside_overhead_ns)
            .saturating_add(post_ns),
    );
    result
}

/// Installs the V31 `gfx_dispatch` entry detour when `LARP_V31_PROBE=1` (and
/// `LARP_E25_PROBE` is not `1`).
///
/// # Safety
/// Must be called on the mapped title image `[base, base + image_len)` before
/// any title thread starts executing.
pub unsafe fn install(base: usize, image_len: usize) {
    if !v31::announce() {
        return;
    }
    let e25_on = std::env::var("LARP_E25_PROBE")
        .ok()
        .is_some_and(|v| v.trim() == "1");
    if e25_on {
        tracing::info!("V31 probe: not armed, E25's hook holds gfx_dispatch");
        return;
    }

    let rva_u32 = v21c::DISPATCH_RVA;
    let rva = rva_u32 as usize;
    if rva.saturating_add(DISPATCH_ENTRY_LEN) > image_len {
        tracing::warn!(
            rva = format_args!("{rva:#x}"),
            image_len,
            "v31 probe: gfx_dispatch entry window is outside the title image; not armed"
        );
        return;
    }

    // Resolve the exact function end from the image's PE `.pdata` table so
    // `detour_found` decodes only this single function (`[target, end)`).
    // SAFETY: `base` is the mapped title PE image.
    let end_rva = unsafe { larp_loader::function_ends(base, &[rva_u32]) }
        .into_iter()
        .next()
        .flatten();
    let Some(end_rva) = end_rva else {
        tracing::warn!(
            rva = format_args!("{rva:#x}"),
            "v31 probe: title+{rva:#x} has no PE function end; not armed"
        );
        return;
    };
    let target = base + rva;
    let end = base + end_rva as usize;
    if end <= target || end - target < DISPATCH_ENTRY_LEN || end_rva as usize > image_len {
        tracing::warn!(
            rva = format_args!("{rva:#x}"),
            end_rva = format_args!("{end_rva:#x}"),
            "v31 probe: gfx_dispatch function bounds are invalid; not armed"
        );
        return;
    }

    // Verify the 32-byte entry window matches reference build 1.0.2.1 before patching.
    // SAFETY: `[target, target + DISPATCH_ENTRY_LEN)` lies inside `[target, end)`
    // within the mapped title image, and no title thread is running yet.
    let entry_window = unsafe { std::slice::from_raw_parts(target as *const u8, DISPATCH_ENTRY_LEN) };
    let actual_hash = blake3::hash(entry_window).to_hex();
    if actual_hash.as_str() != DISPATCH_ENTRY_BLAKE3 {
        tracing::warn!(
            target = format_args!("title+{rva:#x}"),
            actual_hash = %actual_hash,
            "v31 probe: gfx_dispatch entry bytes do not match reference build 1.0.2.1; not armed"
        );
        return;
    }

    IMAGE_BASE.store(base, Ordering::Relaxed);
    IMAGE_LEN.store(image_len, Ordering::Relaxed);

    // SAFETY: `[target, end)` is the single `gfx_dispatch` function from PE
    // `.pdata`, its 32-byte entry hash matched reference build 1.0.2.1, and no
    // title thread is executing yet.
    match unsafe {
        larp_loader::detour_found(target, end, v31_dispatch as *const () as usize, &ORIGINAL)
    } {
        Ok(()) => {
            tracing::info!(
                target = format_args!("title+{rva:#x}"),
                end = format_args!("title+{end_rva:#x}"),
                entry_blake3 = DISPATCH_ENTRY_BLAKE3,
                phase = v31::PHASE_ID,
                "v31 probe: entry bytes match reference build; armed gfx_dispatch detour for phase-{}",
                v31::PHASE_ID
            );
        }
        Err(e) => {
            tracing::warn!(
                target = format_args!("title+{rva:#x}"),
                error = %e,
                "v31 probe: gfx_dispatch entry detour not placed"
            );
        }
    }
}
