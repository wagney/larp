//! AMD Anti-Lag 2 (`LARP_V23_ANTILAG2`, off by default; moesuito-dev/porto#631).
//!
//! The AMD driver's latency mode, Reflex's counterpart on AMD cards: the
//! driver delays the title's update thread just before a frame's
//! simulation reads its input, until the card can take that frame, so the
//! input is read as late as it can be. It needs one call there, and one
//! mark where the frame's rendering has been submitted (used with frame
//! generation, harmless without it). larp gives both at the points it
//! already gives Reflex's (`crate::reflex`): the call before the title's
//! game tick ([`before_input`], from `reflex::tick_begin`), the mark at the
//! title's present ([`end_of_frame`], from `reflex::present_begin`).
//!
//! The interface is the driver's (`IAmdExtAntiLagApi` through
//! `AmdExtD3DCreateInterface` in `amdxc64.dll`), reached as AMD's Anti-Lag 2
//! SDK (`ffx_antilag2_dx12.h`, MIT) reaches it. Without an AMD driver, or
//! with the switch unset, nothing is done: both entries return at their
//! first test.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock, PoisonError};

use windows::core::{GUID, HRESULT, Interface};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};

/// The switch (`docs/fork/switches/LARP_V23_ANTILAG2.md`).
pub const SWITCH: &str = "LARP_V23_ANTILAG2";

/// `IAmdExtAntiLagApi`.
const ANTI_LAG: GUID = GUID::from_u128(0x44085fbe_e839_40c5_bf38_0ebc5ab4d0a6);

/// The SDK's `APIData_v1`: the mode and the frame-rate limit.
#[repr(C)]
struct StateV1 {
    size: u32,
    version: u32,
    /// 1: on, 2: off.
    mode: u32,
    control: *const u8,
    control_length: u32,
    max_fps: u32,
}
const _: () = assert!(size_of::<StateV1>() == 32);

/// The SDK's `APIData_v2`: frame generation's signals.
#[repr(C)]
struct StateV2 {
    size: u32,
    version: u32,
    flags: u32,
    frame: u64,
    reserved: [u64; 19],
}
const _: () = assert!(size_of::<StateV2>() == 176);

/// `APIData_v2::Flags::signalEndOfFrameIdx`.
const END_OF_FRAME: u32 = 1 << 5;

type Create = unsafe extern "C" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT;
type UpdateState = unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT;
type Release = unsafe extern "system" fn(*mut c_void) -> u32;

/// The driver's object, when the mode runs.
struct AntiLag {
    api: *mut c_void,
}
// SAFETY: a driver object, reached from two threads at the two points the
// SDK names, as the SDK itself reaches it: the update thread (the delay,
// before the game tick) and the present thread (the end-of-frame mark).
// The driver takes those two calls concurrently. A third caller (another
// pacing or capture path) must not be added without serialising it.
unsafe impl Send for AntiLag {}
unsafe impl Sync for AntiLag {}

impl AntiLag {
    fn update(&self, state: *mut c_void) -> HRESULT {
        // SAFETY: entry 3 of `IAmdExtAntiLagApi` (`UpdateAntiLagState`)
        // on the live object, with null or one of the SDK's structures.
        unsafe {
            let entry = *(*(self.api as *const *const *const c_void)).add(3);
            std::mem::transmute::<*const c_void, UpdateState>(entry)(self.api, state)
        }
    }
}

impl Drop for AntiLag {
    fn drop(&mut self) {
        // SAFETY: entry 2 of `IUnknown` (`Release`) on the object
        // `AmdExtD3DCreateInterface` gave, released once.
        unsafe {
            let entry = *(*(self.api as *const *const *const c_void)).add(2);
            std::mem::transmute::<*const c_void, Release>(entry)(self.api);
        }
    }
}

static DELAYS: AtomicU64 = AtomicU64::new(0);

/// Upstream's own Anti-Lag 2 (larp v1.1.11-amd's `antilag`, its F10 option),
/// by its environment variable. Both on would make two Anti-Lag 2 contexts on
/// one device, which nothing here or in the SDK says works; V23 then stays
/// off. On this base upstream's module is not here yet, so only the variable
/// is read. Once the base is v1.1.11-amd this should become
/// `crate::antilag::wanted()`, read at each tick, which also sees the
/// settings file and the menu.
pub const UPSTREAM_SWITCH: &str = "LARP_ANTILAG2";

fn wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let ours = on(std::env::var(SWITCH).ok().as_deref());
        let theirs = upstream_on(std::env::var(UPSTREAM_SWITCH).ok().as_deref());
        if ours && theirs {
            tracing::warn!(
                "Anti-Lag 2 ({SWITCH}): off, because {UPSTREAM_SWITCH} is on too; one Anti-Lag 2 context per device"
            );
        }
        runs(ours, theirs)
    })
}

/// The switch's value read: on only for `1`, as the fork's other switches.
fn on(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim() == "1")
}

/// Upstream's value read as its settings read it: `1` or `on`.
fn upstream_on(value: Option<&str>) -> bool {
    value.is_some_and(|v| {
        let v = v.trim();
        v == "1" || v.eq_ignore_ascii_case("on")
    })
}

/// V23 runs when it is asked for and upstream's is not.
fn runs(ours: bool, theirs: bool) -> bool {
    ours && !theirs
}

/// Whether frames are being generated, by the same test upstream's Anti-Lag 2
/// yields by: larp's own generation took a count at a present, or
/// Streamline's DLSS-G owns the generation and a count is asked for.
fn generating() -> bool {
    crate::dlssfg::generated_each() != 0
        || (crate::slfg::live() && crate::dlssfg::asked_count() != 0)
}

const MODE_ON: u32 = 1;
const MODE_OFF: u32 = 2;

/// Whether the driver was last told on. `make` leaves it on; it is told off
/// while frames are generated, and on again when they stop. Changed only on
/// the update thread ([`before_input`]); the present thread reads it.
static GIVEN_ON: AtomicBool = AtomicBool::new(true);

/// One tick's calls, from whether the driver is on and whether frames are
/// generated: the mode to give, if it changes, and whether to ask for the
/// delay. While frames are generated the driver is told off once and nothing
/// more is asked (upstream's choice: the generated frames pace the queue,
/// and the SDK's own frame-generation marks are not given here).
fn tick(given_on: bool, generating: bool) -> (Option<u32>, bool) {
    match (given_on, generating) {
        (true, true) => (Some(MODE_OFF), false),
        (false, true) => (None, false),
        (false, false) => (Some(MODE_ON), true),
        (true, false) => (None, true),
    }
}

/// How many times the driver's interface is looked for, on an AMD host, before
/// "no Anti-Lag 2" is kept for the run: the first calls can come before the
/// driver has loaded `amdxc64.dll`. Two calls a frame, so some seconds.
const TRIES: u32 = 600;
static TRIED: AtomicU32 = AtomicU32::new(0);

/// The mode, made at the first call after the host device exists; `None`
/// when the switch is unset or the driver has no Anti-Lag 2.
fn anti_lag() -> Option<&'static AntiLag> {
    if !wanted() {
        return None;
    }
    static MADE: OnceLock<Option<AntiLag>> = OnceLock::new();
    static MAKING: Mutex<()> = Mutex::new(());
    if let Some(made) = MADE.get() {
        return made.as_ref();
    }
    let host = crate::host::host()?;
    let _one = MAKING.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(made) = MADE.get() {
        return made.as_ref();
    }
    // Only on an AMD host adapter: with an AMD integrated card next to
    // another vendor's, `amdxc64.dll` can be loaded while the host device is
    // not AMD's.
    if !host.is_amd() {
        tracing::warn!("Anti-Lag 2 ({SWITCH}): the host card is not AMD's; nothing is done");
        let _ = MADE.set(None);
        return None;
    }
    match make(host.device.as_raw()) {
        Some(anti_lag) => {
            tracing::info!("Anti-Lag 2 ({SWITCH}): on, through the AMD driver");
            let _ = MADE.set(Some(anti_lag));
            MADE.get()?.as_ref()
        }
        None => {
            // Not kept yet: the driver's module may not be loaded so early.
            if TRIED.fetch_add(1, Relaxed) + 1 >= TRIES {
                tracing::warn!(
                    "Anti-Lag 2 ({SWITCH}): the driver has no Anti-Lag 2 after {TRIES} tries (too old a driver); nothing is done"
                );
                let _ = MADE.set(None);
            }
            None
        }
    }
}

fn mode(anti_lag: &AntiLag, mode: u32) -> HRESULT {
    let mut state = StateV1 {
        size: 32,
        version: 1,
        mode,
        control: std::ptr::null(),
        control_length: 0,
        max_fps: 0,
    };
    anti_lag.update((&raw mut state).cast())
}

fn make(device: *mut c_void) -> Option<AntiLag> {
    let name: Vec<u16> = "amdxc64.dll".encode_utf16().chain([0]).collect();
    // SAFETY: a module the AMD driver has loaded, by name.
    let module = unsafe { GetModuleHandleW(name.as_ptr()) };
    if module.is_null() {
        return None;
    }
    // SAFETY: an export of that module, by name.
    let create = unsafe { GetProcAddress(module, c"AmdExtD3DCreateInterface".as_ptr().cast()) }?;
    // SAFETY: the export's signature (AMD's extension headers).
    let create: Create = unsafe { std::mem::transmute(create) };
    let mut api = std::ptr::null_mut();
    // SAFETY: the host device, the interface's id and room for it.
    let made = unsafe { create(device, &ANTI_LAG, &mut api) };
    if made.is_err() || api.is_null() {
        return None;
    }
    // Released on drop when the setup below fails. Once kept, it lives as
    // long as the process and is not released.
    let anti_lag = AntiLag { api };
    // As the SDK's `Initialize` and then `Update(enable, 0)`: off once,
    // then on with no frame-rate limit (larp keeps its own).
    for m in [MODE_OFF, MODE_ON] {
        if mode(&anti_lag, m).is_err() {
            return None;
        }
    }
    Some(anti_lag)
}

/// Just before the title's game tick reads its input: the driver's delay,
/// or, while frames are generated, nothing (told off once).
#[inline]
pub(crate) fn before_input() {
    let Some(anti_lag) = anti_lag() else { return };
    let given_on = GIVEN_ON.load(Relaxed);
    let (change, delay) = tick(given_on, generating());
    if let Some(m) = change {
        let _ = mode(anti_lag, m);
        GIVEN_ON.store(m == MODE_ON, Relaxed);
        if m == MODE_OFF {
            tracing::info!("Anti-Lag 2 ({SWITCH}): off while frames are generated");
        } else {
            tracing::info!("Anti-Lag 2 ({SWITCH}): on again, no frame is generated");
        }
    }
    if delay {
        let _zone = larp_tracy::zone!("Anti-Lag 2: the driver's delay before the game tick");
        if anti_lag.update(std::ptr::null_mut()).is_ok() && DELAYS.fetch_add(1, Relaxed) + 1 == 600
        {
            tracing::info!("Anti-Lag 2 ({SWITCH}): 600 delays asked of the driver");
        }
    }
}

/// At the title's present, its frame's rendering submitted: the SDK's
/// `MarkEndOfFrameRendering`. Not while the driver is told off.
#[inline]
pub(crate) fn end_of_frame() {
    if let Some(anti_lag) = anti_lag()
        && GIVEN_ON.load(Relaxed)
    {
        let mut state = StateV2 {
            size: 176,
            version: 2,
            flags: END_OF_FRAME,
            // 0, as the SDK's own `MarkEndOfFrameRendering` sends it.
            frame: 0,
            reserved: [0; 19],
        };
        let _ = anti_lag.update((&raw mut state).cast());
    }
}

#[cfg(test)]
mod tests {
    use super::{MODE_OFF, MODE_ON, on, runs, tick, upstream_on};

    #[test]
    fn only_1_turns_it_on() {
        assert!(on(Some("1")));
        assert!(on(Some(" 1 ")));
        for off in [
            None,
            Some(""),
            Some("0"),
            Some("false"),
            Some("off"),
            Some("yes"),
            Some("2"),
        ] {
            assert!(!on(off), "{off:?}");
        }
    }

    #[test]
    fn upstreams_value_is_read_as_its_settings_read_it() {
        for yes in ["1", "on", "ON", " on "] {
            assert!(upstream_on(Some(yes)), "{yes:?}");
        }
        for no in [None, Some(""), Some("0"), Some("off"), Some("boost")] {
            assert!(!upstream_on(no), "{no:?}");
        }
    }

    #[test]
    fn v23_stays_off_while_upstreams_is_on() {
        assert!(runs(true, false));
        assert!(!runs(true, true));
        assert!(!runs(false, true));
        assert!(!runs(false, false));
    }

    #[test]
    fn generated_frames_turn_it_off_once_and_back_on_once() {
        // On, frames start being generated: told off, no delay.
        assert_eq!(tick(true, true), (Some(MODE_OFF), false));
        // Off and still generated: nothing at all.
        assert_eq!(tick(false, true), (None, false));
        // Generation stops: told on, and this tick's delay.
        assert_eq!(tick(false, false), (Some(MODE_ON), true));
        // On, nothing generated: only the delay, every tick.
        assert_eq!(tick(true, false), (None, true));
    }
}
