//! AMD Anti-Lag 2 (`LARP_V23_ANTILAG2`, off by default; moesuito-dev/porto#631).
//!
//! The AMD driver's latency mode, Reflex's counterpart on AMD cards: the
//! driver delays the title's update thread just before a frame's
//! simulation reads its input, until the card can take that frame, so the
//! input is read as late as it can be. larp gives the SDK's calls at the
//! points it already gives Reflex's (`crate::reflex`) and at the frame
//! generation's own presents:
//!
//! - the delay before the title's game tick ([`before_input`], from
//!   `reflex::tick_begin`): one per real frame, frame generation or not;
//! - the end of the frame's rendering at the title's present
//!   ([`end_of_frame`], from `reflex::present_begin`), before frame
//!   generation's presents (the SDK's `MarkEndOfFrameRendering`);
//! - with V28's switch ([`FG_SWITCH`]), while frames are generated, the type
//!   of each picture just before its swap chain present, interpolated or
//!   real ([`frame_type`], from `crate::dlssfg`'s `Presenting::show`; the
//!   SDK's `SetFrameGenFrameType`).
//!
//! Without V28's switch the driver is told off while frames are generated,
//! as upstream's Anti-Lag 2 does (V28's control arm). With it, Anti-Lag 2
//! stays on under larp's own frame generation (FSR's, and the other
//! generators [`crate::dlssfg`] presents for), as AMD's SDK means it to be
//! used with FSR 3's: AMD's runtime would make the frame-type call
//! itself from its replacement swap chain, but larp shows the pictures
//! itself (`crate::fsrfg`), so it is made here. Under Streamline's DLSS-G,
//! whose swap chain presents where no frame type can be given, the driver
//! is told off while it generates, as upstream's Anti-Lag 2 does.
//!
//! The interface is the driver's (`IAmdExtAntiLagApi` through
//! `AmdExtD3DCreateInterface` in `amdxc64.dll`), reached as AMD's Anti-Lag 2
//! SDK (`ffx_antilag2_dx12.h`, MIT;
//! <https://github.com/GPUOpen-LibrariesAndSDKs/AntiLag2-SDK>) reaches it.
//! Without an AMD driver, or with the switch unset, nothing is done: every
//! entry returns at its first test.

use std::cell::Cell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Condvar, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Dxgi::IDXGISwapChain3;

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

/// `APIData_v2::Flags::signalFgFrameType`: this call gives the type of the
/// picture about to be presented (the SDK's `SetFrameGenFrameType`).
const FRAME_TYPE: u32 = 1 << 2;
/// `APIData_v2::Flags::isInterpolatedFrame`: that picture is a generated one.
const INTERPOLATED: u32 = 1 << 3;
/// `APIData_v2::Flags::signalEndOfFrameIdx`.
const END_OF_FRAME: u32 = 1 << 5;

/// The SDK's `APIData_v2` call with these flags, frame index 0 as the SDK's
/// own helper (`SetFrameGenParamsInternal`) sends it.
fn signal(anti_lag: &AntiLag, flags: u32) -> HRESULT {
    let mut state = StateV2 {
        size: 176,
        version: 2,
        flags,
        frame: 0,
        reserved: [0; 19],
    };
    anti_lag.update((&raw mut state).cast())
}

type Create = unsafe extern "C" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT;
type UpdateState = unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT;
type Release = unsafe extern "system" fn(*mut c_void) -> u32;

/// The driver's object, when the mode runs.
struct AntiLag {
    api: *mut c_void,
}
// SAFETY: a driver object, reached at the points the SDK names, from the
// threads the SDK itself reaches it from with FSR 3's frame generation: the
// update thread (the delay, before the game tick), the title's present
// thread (the end-of-frame mark) and the presentation of the pictures (the
// frame type, one picture at a time: under `crate::dlssfg`'s presenting
// lock, or behind V28's gate when the pacing thread presents without it,
// as from FSR's own presentation thread). The driver takes those calls
// concurrently. Another caller (another pacing or capture path) must not
// be added without serialising it with the one at its point.
unsafe impl Send for AntiLag {}
// SAFETY: as for `Send`.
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

/// Upstream's own Anti-Lag 2 (`crate::antilag`, its F10 option), by its
/// environment variable. Both on would make two Anti-Lag 2 contexts on one
/// device, which nothing here or in the SDK says works; V23 then stays off.
pub const UPSTREAM_SWITCH: &str = "LARP_ANTILAG2";

/// V28's switch (`docs/fork/switches/LARP_V28_ANTILAG2_FG.md`): with V23 on,
/// Anti-Lag 2 stays on under larp's own frame generation and each picture's
/// type is given to the driver. Unset, V23 runs as it did (told off while
/// frames are generated): V28's control arm.
pub const FG_SWITCH: &str = "LARP_V28_ANTILAG2_FG";

/// V23's switch and upstream's variable, read once.
fn asked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let ours = on(std::env::var(SWITCH).ok().as_deref());
        let theirs = upstream_on(std::env::var(UPSTREAM_SWITCH).ok().as_deref());
        if ours && theirs {
            tracing::warn!(
                "Anti-Lag 2 ({SWITCH}): off, because {UPSTREAM_SWITCH} is on too; one Anti-Lag 2 context per device"
            );
        }
        runs(ours, theirs, false)
    })
}

/// Whether upstream's Anti-Lag 2 had V23 yield at the last call.
static YIELDED: AtomicBool = AtomicBool::new(false);

/// V23 runs: asked for, and upstream's not on, by its variable or by what
/// its settings give it now (`settings.ini`, `LARP_ANTILAG2` or the F10
/// menu, through `crate::antilag::set`), read at every call since the menu
/// changes it while the title runs. Upstream's ticks run before V23's
/// (`apps/larp` `hooks::ingame_ticking`): when it goes on, it gives the
/// driver its mode from its own interface and V23 calls nothing; when it
/// goes off, it tells the driver off and V23 tells it on again at the same
/// tick ([`GIVEN_ON`] is cleared at the yield).
fn wanted() -> bool {
    if !asked() {
        return false;
    }
    let theirs = crate::antilag::wanted();
    if YIELDED.swap(theirs, Relaxed) != theirs {
        if theirs {
            GIVEN_ON.store(false, Relaxed);
            tracing::warn!(
                "Anti-Lag 2 ({SWITCH}): off, because upstream's Anti-Lag 2 is on (settings.ini, {UPSTREAM_SWITCH} or F10); one Anti-Lag 2 context per device"
            );
        } else {
            tracing::info!(
                "Anti-Lag 2 ({SWITCH}): upstream's Anti-Lag 2 is off; on again at the next tick"
            );
        }
    }
    runs(true, false, theirs)
}

/// V28's switch, read once.
fn fg_marked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let marked = on(std::env::var(FG_SWITCH).ok().as_deref());
        if marked && on(std::env::var(SWITCH).ok().as_deref()) {
            tracing::info!(
                "Anti-Lag 2 ({FG_SWITCH}): stays on under frame generation, generated frames marked to the driver"
            );
        }
        marked
    })
}

/// V28's probes, for finding which of its calls the driver holds frame
/// generation on (moesuito-dev/larp#48): each leaves one call out while
/// frames are marked. Read once; only `1` turns one on.
const NO_GENERATED_TYPE: &str = "LARP_V28_PROBE_NO_GENERATED_TYPE";
const NO_END_OF_FRAME: &str = "LARP_V28_PROBE_NO_END_OF_FRAME";

fn probe(name: &'static str, cell: &'static OnceLock<bool>) -> bool {
    *cell.get_or_init(|| {
        let set = on(std::env::var(name).ok().as_deref());
        if set {
            tracing::info!("Anti-Lag 2 ({name}): probe on, that call is left out");
        }
        set
    })
}

/// The generated pictures' frame type is not given; the title's own still is.
fn no_generated_type() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    probe(NO_GENERATED_TYPE, &ON)
}

/// The end-of-frame mark is not given while frames are marked.
fn no_end_of_frame() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    probe(NO_END_OF_FRAME, &ON)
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

/// V23 runs when it is asked for and upstream's is not, by its variable
/// (`theirs`) or by its live option (`theirs_live`).
fn runs(ours: bool, theirs: bool, theirs_live: bool) -> bool {
    ours && !theirs && !theirs_live
}

/// What frame generation does, for Anti-Lag 2.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Generation {
    /// No frame is generated.
    Off,
    /// larp's own generation (`crate::dlssfg`: FSR's, or another generator
    /// it presents for) took a count at a present: its pictures are shown
    /// by `crate::dlssfg`, which gives each one's type ([`frame_type`]).
    Marked,
    /// Streamline's DLSS-G owns the generation and a count is asked for:
    /// its swap chain presents, and no picture's type can be given.
    Unmarked,
}

impl Generation {
    fn now(marked: bool) -> Generation {
        Generation::of(
            crate::dlssfg::generated_each() != 0,
            crate::slfg::live() && crate::dlssfg::asked_count() != 0,
        )
        .under(marked)
    }

    /// Without V28 (`marked` false) no picture is typed, so any generation
    /// is one the driver is told off for: V23 as it was.
    fn under(self, marked: bool) -> Generation {
        if !marked && self == Generation::Marked {
            Generation::Unmarked
        } else {
            self
        }
    }

    /// From upstream Anti-Lag 2's two tests (`crate::antilag::fg_enabled`):
    /// larp's own generation first, since its presents are the ones made.
    fn of(own: bool, streamline: bool) -> Generation {
        if own {
            Generation::Marked
        } else if streamline {
            Generation::Unmarked
        } else {
            Generation::Off
        }
    }

    fn code(self) -> u8 {
        self as u8
    }

    fn from_code(code: u8) -> Generation {
        match code {
            1 => Generation::Marked,
            2 => Generation::Unmarked,
            _ => Generation::Off,
        }
    }
}

const MODE_ON: u32 = 1;
const MODE_OFF: u32 = 2;

/// Whether the driver was last told on. `make` leaves it on; it is told off
/// while Streamline's DLSS-G generates, and on again when it stops. Changed
/// only on the update thread ([`before_input`]); the present threads read it.
static GIVEN_ON: AtomicBool = AtomicBool::new(true);

/// What frame generation did at the last tick, for its log at a change
/// ([`Generation::code`]); the update thread's.
static LAST_GENERATION: AtomicU8 = AtomicU8::new(0);

/// One tick's calls, from what the driver was last told (`None`: V23 does
/// not run, the switch unset, upstream's on or no driver) and what frame
/// generation does: the mode to give, if it changes, and whether to ask for
/// the delay.
///
/// - No generation, or larp's own with V28: on, and the delay at every tick, one per
///   real frame. Generated frames are not ticked: the SDK's `Update` is per
///   frame whose input is read, and the generated ones are typed at their
///   presents ([`frame_type`]).
/// - Streamline's DLSS-G, or any generation without V28
///   ([`Generation::under`]): told off once, then nothing (upstream's
///   choice, kept where no picture's type is given).
fn tick(given_on: Option<bool>, generation: Generation) -> (Option<u32>, bool) {
    let Some(given_on) = given_on else {
        return (None, false);
    };
    let unmarked = generation == Generation::Unmarked;
    match (given_on, unmarked) {
        (true, true) => (Some(MODE_OFF), false),
        (false, true) => (None, false),
        (false, false) => (Some(MODE_ON), true),
        (true, false) => (None, true),
    }
}

/// The flags of a picture's type, given just before its present (the SDK's
/// `SetFrameGenFrameType`), or `None` when nothing is to be given: V23 does
/// not run, or the driver is told off.
fn frame_type_flags(given_on: Option<bool>, interpolated: bool) -> Option<u32> {
    given_on?.then_some(if interpolated {
        FRAME_TYPE | INTERPOLATED
    } else {
        FRAME_TYPE
    })
}

/// The end-of-frame mark's flags (the SDK's `MarkEndOfFrameRendering`), or
/// `None` when nothing is to be given.
fn end_of_frame_flags(given_on: Option<bool>) -> Option<u32> {
    given_on?.then_some(END_OF_FRAME)
}

/// The counts of the window since the log's last frame line ([`line`]).
static DELAYED: AtomicU64 = AtomicU64::new(0);
static REAL: AtomicU64 = AtomicU64::new(0);
static GENERATED: AtomicU64 = AtomicU64::new(0);
/// Set once the driver's interface is kept: the window's line is written.
static RUNNING: AtomicBool = AtomicBool::new(false);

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
            RUNNING.store(true, Relaxed);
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
/// one per real frame, frame generation or not; while Streamline's DLSS-G
/// generates, nothing (told off once).
#[inline]
pub(crate) fn before_input() {
    let Some(anti_lag) = anti_lag() else { return };
    let marked = fg_marked() && !GAVE_UP.load(Relaxed);
    let generation = Generation::now(marked);
    let (change, delay) = tick(Some(GIVEN_ON.load(Relaxed)), generation);
    let last = Generation::from_code(LAST_GENERATION.swap(generation.code(), Relaxed));
    if let Some(m) = change {
        let _ = mode(anti_lag, m);
        GIVEN_ON.store(m == MODE_ON, Relaxed);
        match (m == MODE_OFF, marked) {
            // V23's own lines, without V28.
            (true, false) => {
                tracing::info!("Anti-Lag 2 ({SWITCH}): off while frames are generated")
            }
            (false, false) => {
                tracing::info!("Anti-Lag 2 ({SWITCH}): on again, no frame is generated")
            }
            (true, true) => tracing::info!(
                "Anti-Lag 2 ({SWITCH}): off while Streamline's DLSS-G generates (no frame type can be given)"
            ),
            (false, true) => {
                tracing::info!("Anti-Lag 2 ({SWITCH}): on again, Streamline's DLSS-G stopped")
            }
        }
    }
    if marked && last != generation {
        match generation {
            Generation::Marked => tracing::info!(
                "Anti-Lag 2 ({SWITCH}): frame generation on; stays on, the delay per real frame, generated frames marked to the driver"
            ),
            Generation::Off => tracing::info!("Anti-Lag 2 ({SWITCH}): frame generation off"),
            Generation::Unmarked => {}
        }
    }
    if delay {
        let _zone = larp_tracy::zone!("Anti-Lag 2: the driver's delay before the game tick");
        let before = Instant::now();
        let given = anti_lag.update(std::ptr::null_mut()).is_ok();
        if marked && generation == Generation::Marked {
            let took = before.elapsed();
            DELAY_TIMES.add(took);
            watch(&DELAYS_HELD, took, DELAY_HELD, "delays before a game tick");
        }
        if given {
            DELAYED.fetch_add(1, Relaxed);
            if DELAYS.fetch_add(1, Relaxed) + 1 == 600 {
                tracing::info!("Anti-Lag 2 ({SWITCH}): 600 delays asked of the driver");
            }
        }
    }
}

/// At the title's present, its frame's rendering submitted, before frame
/// generation presents anything of it: the SDK's `MarkEndOfFrameRendering`.
/// Not while the driver is told off.
#[inline]
pub(crate) fn end_of_frame() {
    let Some(anti_lag) = anti_lag() else { return };
    if fg_marked() && !GAVE_UP.load(Relaxed) && no_end_of_frame() {
        return;
    }
    if let Some(flags) = end_of_frame_flags(Some(GIVEN_ON.load(Relaxed))) {
        let _ = signal(anti_lag, flags);
    }
}

/// Just before frame generation's swap chain present: whether the picture
/// is a generated one (`interpolated`) or the title's own. The SDK's
/// `SetFrameGenFrameType`, which AMD's runtime would give from its own swap
/// chain (FSR 3.1.1 on); larp presents the pictures itself, so it is given
/// here. Called just before the present: by [`present_deferred`] for the
/// pacing thread's pictures, by [`defer`] for the others.
/// Only with V28's switch ([`FG_SWITCH`]).
#[inline]
pub(crate) fn frame_type(interpolated: bool) {
    if !fg_marked() || GAVE_UP.load(Relaxed) || (interpolated && no_generated_type()) {
        return;
    }
    let Some(anti_lag) = anti_lag() else { return };
    if let Some(flags) = frame_type_flags(Some(GIVEN_ON.load(Relaxed)), interpolated)
        && signal(anti_lag, flags).is_ok()
    {
        if interpolated { &GENERATED } else { &REAL }.fetch_add(1, Relaxed);
    }
}

/// How long a driver call or present took, over the window ([`line`]).
struct Times {
    count: AtomicU64,
    sum_us: AtomicU64,
    max_us: AtomicU64,
}

impl Times {
    const fn new() -> Times {
        Times {
            count: AtomicU64::new(0),
            sum_us: AtomicU64::new(0),
            max_us: AtomicU64::new(0),
        }
    }

    fn add(&self, took: Duration) {
        let us = took.as_micros() as u64;
        self.count.fetch_add(1, Relaxed);
        self.sum_us.fetch_add(us, Relaxed);
        self.max_us.fetch_max(us, Relaxed);
    }

    /// The window's mean and longest, in milliseconds, and starts anew.
    fn take(&self) -> (f64, f64) {
        let count = self.count.swap(0, Relaxed);
        let sum = self.sum_us.swap(0, Relaxed);
        let max = self.max_us.swap(0, Relaxed);
        (sum as f64 / 1e3 / count.max(1) as f64, max as f64 / 1e3)
    }
}

/// The driver's delay before a game tick, while frames are generated and
/// marked.
static DELAY_TIMES: Times = Times::new();
/// The pacing thread's presents of generated pictures and of the title's own.
static GENERATED_PRESENTS: Times = Times::new();
static REAL_PRESENTS: Times = Times::new();

/// V28 gave up marking frame generation to the driver for the rest of the
/// run ([`watch`]): V23 is then told off under generation, as without V28.
static GAVE_UP: AtomicBool = AtomicBool::new(false);

/// How long a present may take before it counts as held: one takes well
/// under a millisecond.
const PRESENT_HELD: Duration = Duration::from_millis(50);
/// How long the delay may take before it counts as held: at most about a
/// frame's time, and the title runs at 30 frames a second or near it.
const DELAY_HELD: Duration = Duration::from_millis(90);
/// How many held calls in a row make V28 give up.
const HELD_IN_A_ROW: u32 = 8;

/// The held calls in a row: the driver's delay, the generated pictures'
/// presents.
static DELAYS_HELD: AtomicU32 = AtomicU32::new(0);
static PRESENTS_HELD: AtomicU32 = AtomicU32::new(0);

/// One more held call in a row (`held`), or the row broken: whether the
/// row is now long enough to give up.
fn held_in_a_row(in_a_row: &AtomicU32, held: bool) -> bool {
    if held {
        in_a_row.fetch_add(1, Relaxed) + 1 >= HELD_IN_A_ROW
    } else {
        in_a_row.store(0, Relaxed);
        false
    }
}

/// The safety net: should the driver hold its calls under frame generation
/// again (what V28's first build met: presents of generated pictures held
/// about 100 ms each, the title at 5 frames a second), V28 stops marking
/// frame generation after [`HELD_IN_A_ROW`] held calls and V23 is told off
/// under generation, as without V28. Logged once.
fn watch(in_a_row: &AtomicU32, took: Duration, held: Duration, what: &str) {
    if held_in_a_row(in_a_row, took >= held) && !GAVE_UP.swap(true, Relaxed) {
        tracing::warn!(
            "Anti-Lag 2 ({FG_SWITCH}): the driver held {HELD_IN_A_ROW} {what} in a row over {} ms (the last {:.1} ms); frame generation is no longer marked, and Anti-Lag 2 is told off while frames are generated, as without {FG_SWITCH}",
            held.as_millis(),
            took.as_secs_f64() * 1e3,
        );
    }
}

/// A present the pacing thread makes after it lets go of
/// `crate::dlssfg`'s presenting lock.
struct Pending {
    swap_chain: IDXGISwapChain3,
    interpolated: bool,
}

/// One present at a time, and in order, while one is made without the lock.
struct Gate {
    busy: Mutex<bool>,
    free: Condvar,
}

impl Gate {
    const fn new() -> Gate {
        Gate {
            busy: Mutex::new(false),
            free: Condvar::new(),
        }
    }

    fn close(&self) {
        *self.busy.lock().unwrap_or_else(PoisonError::into_inner) = true;
    }

    fn open(&self) {
        *self.busy.lock().unwrap_or_else(PoisonError::into_inner) = false;
        self.free.notify_all();
    }

    /// Waits until no present is made without the lock, at most `most`.
    fn wait(&self, most: Duration) {
        let busy = self.busy.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = self
            .free
            .wait_timeout_while(busy, most, |busy| *busy)
            .unwrap_or_else(PoisonError::into_inner);
    }
}

static GATE: Gate = Gate::new();
static PENDING: Mutex<Option<Pending>> = Mutex::new(None);

thread_local! {
    /// The pacing thread is in `Presenting::show` ([`pacer_shows`]).
    static PACER: Cell<bool> = const { Cell::new(false) };
}

/// The longest a present of ours is waited for: past it, the order of two
/// presents is risked rather than the title held.
const GATE_MOST: Duration = Duration::from_millis(250);

/// Whether the pacing thread's presents are made without the lock: with
/// V28 on, V23 running and not given up.
fn deferring() -> bool {
    fg_marked() && RUNNING.load(Relaxed) && !GAVE_UP.load(Relaxed)
}

/// The pacing thread (`crate::dlssfg::pacer`) calls `Presenting::show`.
pub(crate) fn pacer_shows(on: bool) {
    PACER.with(|p| p.set(on));
}

/// At the start of `Presenting::show`, and before the swap chain's buffers
/// are made again: the pacing thread's last present, if it is being made
/// without the lock, is waited for, so that the pictures keep their order
/// and the buffer index is the one after it.
pub(crate) fn before_show() {
    if fg_marked() {
        GATE.wait(GATE_MOST);
    }
}

/// In `Presenting::show`, the picture recorded: `true` when its present is
/// left to [`present_deferred`] (the pacing thread's, with V28), `false`
/// when `show` presents it now, its type given first.
///
/// Why: the driver can hold a present of a generated picture (by up to
/// about 100 ms, the first build of V28 met it on every one). The pacing
/// thread presents under `crate::dlssfg`'s presenting lock, which the
/// title's present takes at every frame, so a held present held the title
/// too: 5 frames a second. AMD's own frame generation swap chain presents
/// on a thread the game never waits on (`FrameInterpolationSwapchainDX12.cpp`,
/// `presenterThread`); so the pacing thread presents without the lock.
pub(crate) fn defer(swap_chain: &IDXGISwapChain3, interpolated: bool) -> bool {
    if !fg_marked() {
        return false;
    }
    if PACER.with(Cell::get) && deferring() {
        GATE.close();
        *PENDING.lock().unwrap_or_else(PoisonError::into_inner) = Some(Pending {
            swap_chain: swap_chain.clone(),
            interpolated,
        });
        return true;
    }
    frame_type(interpolated);
    false
}

/// After the pacing thread's `Presenting::show`: the present [`defer`] left,
/// made with the lock let go (`guard` dropped), then the lock taken again
/// (`relock`). Without one, the guard as it was.
pub(crate) fn present_deferred<G>(guard: G, relock: impl FnOnce() -> G) -> G {
    if !fg_marked() {
        return guard; // off: no lock on the pacing thread's path
    }
    let Some(pending) = PENDING
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take()
    else {
        return guard;
    };
    unlocked(guard, relock, || present(pending))
}

/// `act` with `guard` let go, then the lock taken again; the gate opened
/// after `act`, whatever it does.
fn unlocked<G>(guard: G, relock: impl FnOnce() -> G, act: impl FnOnce()) -> G {
    drop(guard);
    act();
    GATE.open();
    relock()
}

fn present(pending: Pending) {
    let _zone =
        larp_tracy::zone!("frame generation: swap chain Present (Anti-Lag 2, without the lock)");
    frame_type(pending.interpolated);
    let before = Instant::now();
    // SAFETY: the pacing thread's swap chain, whose current buffer a list on
    // the queue writes; no other present is made until the gate opens.
    let result = unsafe { pending.swap_chain.Present(0, crate::host::present_flags()) };
    let took = before.elapsed();
    crate::host::presented(result);
    // V22's pacing times the picture once it is presented, as `show` does
    // for the presents it makes itself.
    porto_fgpace::presented(!pending.interpolated);
    if pending.interpolated {
        GENERATED_PRESENTS.add(took);
        watch(
            &PRESENTS_HELD,
            took,
            PRESENT_HELD,
            "presents of generated pictures",
        );
    } else {
        REAL_PRESENTS.add(took);
    }
}

/// The window's line, right after the log's frame line (from
/// `reflex::line`): the delays given, the pictures typed, and frame
/// generation's state. Only with V28's switch, while V23 runs.
pub(crate) fn line() {
    let delayed = DELAYED.swap(0, Relaxed);
    let real = REAL.swap(0, Relaxed);
    let generated = GENERATED.swap(0, Relaxed);
    let delay = DELAY_TIMES.take();
    let presents = (GENERATED_PRESENTS.take(), REAL_PRESENTS.take());
    if !RUNNING.load(Relaxed) || !fg_marked() {
        return;
    }
    let generation = Generation::from_code(LAST_GENERATION.load(Relaxed));
    let by = crate::dlssfg::running().map(|g| g.name());
    tracing::info!("{}", window_text(delayed, real, generated, generation, by));
    if generation == Generation::Marked {
        tracing::info!(
            "  Anti-Lag 2 ({FG_SWITCH}): the delay {:.1} ms on average, the longest {:.1}; presents without the lock: generated {:.1} ms on average, the longest {:.1}, the title's own {:.1}, the longest {:.1}{}",
            delay.0,
            delay.1,
            presents.0.0,
            presents.0.1,
            presents.1.0,
            presents.1.1,
            if GAVE_UP.load(Relaxed) {
                "; given up"
            } else {
                ""
            },
        );
    }
}

fn window_text(
    delayed: u64,
    real: u64,
    generated: u64,
    generation: Generation,
    by: Option<&str>,
) -> String {
    let fg = match (generation, by) {
        (Generation::Off, _) => "frame generation off".to_owned(),
        (Generation::Marked, Some(by)) => format!("frame generation on ({by}), frames marked"),
        (Generation::Marked, None) => "frame generation on, frames marked".to_owned(),
        // larp's own generation, unmarked: V28 gave up (`GAVE_UP`).
        (Generation::Unmarked, Some(by)) => {
            format!("frame generation on ({by}), no longer marked (given up), Anti-Lag 2 told off")
        }
        (Generation::Unmarked, None) => {
            "frame generation on (Streamline's DLSS-G), Anti-Lag 2 told off".to_owned()
        }
    };
    format!(
        "  Anti-Lag 2 ({SWITCH}): {delayed} real frames delayed before a game tick, {generated} generated and {real} real frames marked to the driver since the last line; {fg}"
    )
}

#[cfg(test)]
mod tests {
    use super::{
        END_OF_FRAME, FRAME_TYPE, Generation, INTERPOLATED, MODE_OFF, MODE_ON, StateV2,
        end_of_frame_flags, frame_type_flags, on, runs, tick, upstream_on, window_text,
    };
    use super::{Gate, HELD_IN_A_ROW, held_in_a_row, unlocked};
    use std::sync::atomic::AtomicU32;
    use std::sync::{Condvar, Mutex};
    use std::time::Duration;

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
        assert!(runs(true, false, false));
        // By its variable, or by its settings file or F10 menu (live).
        assert!(!runs(true, true, false));
        assert!(!runs(true, false, true));
        assert!(!runs(true, true, true));
        assert!(!runs(false, true, false));
        assert!(!runs(false, false, true));
        assert!(!runs(false, false, false));
    }

    /// Runs ticks over a sequence of generation states as `before_input`
    /// does, from the driver as `make` leaves it (on): each tick's mode
    /// change and delay.
    fn run(states: &[Generation]) -> Vec<(Option<u32>, bool)> {
        let mut given_on = true;
        states
            .iter()
            .map(|&g| {
                let (change, delay) = tick(Some(given_on), g);
                if let Some(m) = change {
                    given_on = m == MODE_ON;
                }
                (change, delay)
            })
            .collect()
    }

    #[test]
    fn fsr_frame_generation_keeps_it_on_with_the_delay_per_real_frame() {
        use Generation::{Marked, Off};
        // Off, FSR's generation starts, runs, stops, starts again: never a
        // mode change, the delay at every tick (one per real frame).
        let ticks = run(&[Off, Marked, Marked, Off, Marked, Off]);
        assert!(ticks.iter().all(|&t| t == (None, true)), "{ticks:?}");
    }

    #[test]
    fn streamline_generation_turns_it_off_once_and_back_on_once() {
        use Generation::{Marked, Off, Unmarked};
        assert_eq!(
            run(&[Off, Unmarked, Unmarked, Off, Off]),
            vec![
                (None, true),
                (Some(MODE_OFF), false),
                (None, false),
                (Some(MODE_ON), true),
                (None, true)
            ]
        );
        // From Streamline's to larp's own: on again, with this tick's delay.
        assert_eq!(
            run(&[Marked, Unmarked, Marked, Marked]),
            vec![
                (None, true),
                (Some(MODE_OFF), false),
                (Some(MODE_ON), true),
                (None, true)
            ]
        );
    }

    #[test]
    fn larps_own_generation_comes_before_streamlines() {
        assert_eq!(Generation::of(false, false), Generation::Off);
        assert_eq!(Generation::of(true, false), Generation::Marked);
        assert_eq!(Generation::of(true, true), Generation::Marked);
        assert_eq!(Generation::of(false, true), Generation::Unmarked);
        for g in [Generation::Off, Generation::Marked, Generation::Unmarked] {
            assert_eq!(Generation::from_code(g.code()), g);
        }
    }

    #[test]
    fn generated_and_real_pictures_are_marked_as_the_sdk_marks_them() {
        // `SetFrameGenFrameType(ctx, true)`: signalFgFrameType (bit 2) and
        // isInterpolatedFrame (bit 3); `(ctx, false)`: bit 2 alone.
        assert_eq!(FRAME_TYPE, 0b0100);
        assert_eq!(INTERPOLATED, 0b1000);
        assert_eq!(frame_type_flags(Some(true), true), Some(0b1100));
        assert_eq!(frame_type_flags(Some(true), false), Some(0b0100));
        // `MarkEndOfFrameRendering`: signalEndOfFrameIdx (bit 5).
        assert_eq!(end_of_frame_flags(Some(true)), Some(1 << 5));
        assert_eq!(END_OF_FRAME, 1 << 5);
        // Told off (Streamline's generation): nothing is marked.
        assert_eq!(frame_type_flags(Some(false), true), None);
        assert_eq!(frame_type_flags(Some(false), false), None);
        assert_eq!(end_of_frame_flags(Some(false)), None);
        // The SDK's `APIData_v2` layout: flags at 8, the frame index at 16.
        assert_eq!(std::mem::offset_of!(StateV2, flags), 8);
        assert_eq!(std::mem::offset_of!(StateV2, frame), 16);
    }

    #[test]
    fn the_switch_off_does_nothing() {
        // V23 not running (switch unset, upstream's on, or no driver): no
        // mode, no delay, no mark, whatever frame generation does.
        for g in [Generation::Off, Generation::Marked, Generation::Unmarked] {
            assert_eq!(tick(None, g), (None, false), "{g:?}");
        }
        assert_eq!(frame_type_flags(None, true), None);
        assert_eq!(frame_type_flags(None, false), None);
        assert_eq!(end_of_frame_flags(None), None);
        assert!(!runs(false, false, false));
    }

    #[test]
    fn without_v28_any_generation_turns_v23_off_as_before() {
        use Generation::{Marked, Off, Unmarked};
        assert_eq!(Marked.under(false), Unmarked);
        assert_eq!(Unmarked.under(false), Unmarked);
        assert_eq!(Off.under(false), Off);
        assert_eq!(Marked.under(true), Marked);
        // V23's control arm: told off once when FSR's generation starts, no
        // delay while it runs, on again (with the delay) when it stops.
        let fsr = [Off, Marked, Marked, Off].map(|g| g.under(false));
        assert_eq!(
            run(&fsr),
            vec![
                (None, true),
                (Some(MODE_OFF), false),
                (None, false),
                (Some(MODE_ON), true)
            ]
        );
        // Told off: no picture is marked either.
        assert_eq!(frame_type_flags(Some(false), true), None);
    }

    #[test]
    fn the_window_line_says_what_was_given() {
        let line = window_text(30, 30, 30, Generation::Marked, Some("FSR"));
        assert!(line.contains("30 real frames delayed"), "{line}");
        assert!(
            line.contains("30 generated and 30 real frames marked"),
            "{line}"
        );
        assert!(
            line.ends_with("frame generation on (FSR), frames marked"),
            "{line}"
        );
        let line = window_text(30, 0, 0, Generation::Off, None);
        assert!(line.ends_with("frame generation off"), "{line}");
        let line = window_text(0, 0, 0, Generation::Unmarked, None);
        assert!(line.contains("told off"), "{line}");
        // Given up under larp's own generation: not Streamline's.
        let line = window_text(0, 0, 0, Generation::Unmarked, Some("FSR"));
        assert!(
            line.ends_with(
                "frame generation on (FSR), no longer marked (given up), Anti-Lag 2 told off"
            ),
            "{line}"
        );
    }

    /// The first build's failure, as a model: the pacing thread presents
    /// while it holds the presenting lock, and the present waits (the
    /// driver's hold) for something only the title gives, while the title
    /// needs that lock to give it. Under the lock the present only ends at
    /// its timeout (about 100 ms each in the game: 5 frames a second);
    /// without it, as `present_deferred` makes it, the title gives it at
    /// once.
    fn present_waits_for_the_title(without_the_lock: bool, timeout: Duration) -> bool {
        static PRESENTING: Mutex<()> = Mutex::new(());
        let given = std::sync::Arc::new((Mutex::new(false), Condvar::new()));
        let guard = PRESENTING.lock().unwrap();
        let title = {
            let given = given.clone();
            std::thread::spawn(move || {
                let _lock = PRESENTING.lock().unwrap();
                *given.0.lock().unwrap() = true;
                given.1.notify_all();
            })
        };
        let got = std::sync::Arc::new(Mutex::new(false));
        let present = {
            let (given, got) = (given.clone(), got.clone());
            move || {
                let waited = given
                    .1
                    .wait_timeout_while(given.0.lock().unwrap(), timeout, |g| !*g)
                    .unwrap();
                *got.lock().unwrap() = !waited.1.timed_out();
            }
        };
        let guard = if without_the_lock {
            unlocked(guard, || PRESENTING.lock().unwrap(), present)
        } else {
            present();
            guard
        };
        drop(guard);
        title.join().unwrap();
        *got.lock().unwrap()
    }

    #[test]
    fn a_held_present_does_not_hold_the_title() {
        // Under the lock: the title cannot give what the present waits for.
        assert!(!present_waits_for_the_title(
            false,
            Duration::from_millis(100)
        ));
        // Without it: the title gives it, long before the timeout.
        assert!(present_waits_for_the_title(true, Duration::from_secs(5)));
    }

    #[test]
    fn the_gate_keeps_the_order_and_never_waits_past_its_bound() {
        let gate: &'static Gate = Box::leak(Box::new(Gate::new()));
        // Open: no wait.
        let at = std::time::Instant::now();
        gate.wait(Duration::from_secs(5));
        assert!(at.elapsed() < Duration::from_secs(1));
        // Closed: waited for until it opens.
        gate.close();
        let opener = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            gate.open();
        });
        let at = std::time::Instant::now();
        gate.wait(Duration::from_secs(5));
        let waited = at.elapsed();
        opener.join().unwrap();
        assert!(
            waited >= Duration::from_millis(20) && waited < Duration::from_secs(4),
            "{waited:?}"
        );
        // Closed and never opened: the bound.
        gate.close();
        let at = std::time::Instant::now();
        gate.wait(Duration::from_millis(50));
        assert!(at.elapsed() >= Duration::from_millis(50));
        gate.open();
    }

    #[test]
    fn eight_held_calls_in_a_row_give_up_and_one_short_call_starts_anew() {
        let row = AtomicU32::new(0);
        for _ in 1..HELD_IN_A_ROW {
            assert!(!held_in_a_row(&row, true));
        }
        // A short one: the row starts anew.
        assert!(!held_in_a_row(&row, false));
        for _ in 1..HELD_IN_A_ROW {
            assert!(!held_in_a_row(&row, true));
        }
        assert!(held_in_a_row(&row, true));
    }
}
