//! V21c counters-only probe (porto#616): a read-only patch of the title's call
//! to `gfx_dispatch` (`larp_hle::v21c::CALL_SITE_RVA`, a call to
//! `larp_hle::v21c::DISPATCH_RVA`).
//!
//! Behind `LARP_V21C_PROBE=1`. With the switch off, [`install`] returns before
//! it reads a byte. With it on, the patched call goes to the hook, which counts
//! the call and then calls the title's own `gfx_dispatch` with the same four
//! arguments, returning its result: it changes nothing the game draws. The
//! call is patched only when the bytes around it match the build the probe was
//! written for.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use larp_hle::v21c;

/// Seconds per counting window. The clock starts at the first Present after the
/// first call through the site, so boot and menu are excluded by construction
/// for the call count; the judged window is the first whole window that starts
/// after the street screenshot (done by procedure).
const WINDOW_SECS: u64 = 120;

/// The title's `gfx_dispatch` entry, `base + DISPATCH_RVA`, stored by
/// [`install`] before the call is patched.
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);

/// The title image's base, stored by [`install`] before the call is patched. The
/// context reader needs it for the image globals.
static IMAGE_BASE: AtomicUsize = AtomicUsize::new(0);

/// The title's `gfx_dispatch(ctx, x, y, z) -> u64`.
type Dispatch = extern "system" fn(u64, u64, u64, u64) -> u64;

extern "system" fn hook(ctx: u64, x: u64, y: u64, z: u64) -> u64 {
    v21c::note_site([x, y, z]);
    if v21c::on() {
        // Before the original, which consumes what it reads. A failed read only
        // counts under its check's name; the call goes on the same way.
        let base = IMAGE_BASE.load(Ordering::Acquire);
        match v21c::reader::read(ctx, base) {
            Ok(_) => v21c::note_context_read(Ok(())),
            Err(f) => v21c::note_context_read(Err(f.name())),
        }
    }
    // SAFETY: `ORIGINAL` holds the entry's address, stored before the call was
    // patched to reach this hook.
    let original: Dispatch =
        unsafe { std::mem::transmute::<usize, Dispatch>(ORIGINAL.load(Ordering::Acquire)) };
    v21c::site_enter();
    let result = original(ctx, x, y, z);
    v21c::site_leave();
    result
}

/// Patches the title's call to `gfx_dispatch` so it reaches the probe's hook,
/// if the probe is on and the call is the build the probe was written for.
/// Otherwise it logs why and changes nothing.
///
/// # Safety
/// `base` is the mapped title image, `image_len` bytes long, and no title
/// thread runs yet (the write over the call is not atomic).
pub unsafe fn install(base: usize, image_len: usize) {
    if !v21c::on() {
        tracing::info!("V21c probe: off (LARP_V21C_PROBE is not 1)");
        return;
    }
    // SAFETY: the mapped image, as this function's contract.
    if !unsafe { v21c::arm(base, image_len) } {
        tracing::info!("V21c probe: armed=no");
        return;
    }
    IMAGE_BASE.store(base, Ordering::Release);
    ORIGINAL.store(base + v21c::DISPATCH_RVA as usize, Ordering::Release);
    let site = base + v21c::CALL_SITE_RVA as usize;
    let old = v21c::expected_call_bytes();
    // SAFETY: `site` is the mapped call that `arm` just matched to `old`; the
    // hook has the entry's signature and lives for the process; no title
    // thread runs yet.
    if let Err(e) = unsafe { larp_loader::call_site(site, &old, hook as *const () as usize) } {
        tracing::warn!("V21c probe: call-site patch failed ({e}); not armed");
        tracing::info!("V21c probe: armed=no");
        return;
    }
    tracing::info!("{}", v21c::armed_line(site));
    if let Err(e) = std::thread::Builder::new()
        .name("v21c-report".into())
        .spawn(report)
    {
        tracing::warn!("V21c probe: reporter thread not started ({e})");
    }
}

/// Logs one line per [`WINDOW_SECS`], each window with its own counts.
///
/// Waits until the clock is open (the first Present after the first call
/// through the site). Then, once per [`WINDOW_SECS`], it asks the next Present
/// to close the window, and logs only the window that Present closed, so the
/// calls and the frames belong to the same Presents. The clock starts at the
/// first Present after the first call through the site, so boot and menu are
/// excluded by construction for the call count; the judged window is the first
/// whole window that starts after the street screenshot (done by procedure). A
/// final partial window is not printed by this probe (no shutdown hook).
fn report() {
    while !v21c::clock_open() {
        std::thread::sleep(Duration::from_millis(250));
    }
    let mut window = 0u64;
    loop {
        std::thread::sleep(Duration::from_secs(WINDOW_SECS));
        v21c::request_close();
        let closed = loop {
            if let Some(closed) = v21c::take_closed() {
                break closed;
            }
            std::thread::sleep(Duration::from_millis(250));
        };
        window += 1;
        tracing::info!("{}", v21c::report_line(window, &closed));
    }
}
