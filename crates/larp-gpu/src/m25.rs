//! Porto M25 (moesuito-dev/porto#607): where a frame's time goes, written
//! to a CSV file a measurement reads back.
//!
//! - **Card time** per title render phase and per pipeline (or compute
//!   program): every stretch between two of [`crate::cardzones`]'
//!   timestamps, under the phase that was recording when its mark was
//!   taken and the mark's name (`draws: <stage> <hash> + …` for a graphics
//!   pipeline, `<stage> <hash>` for a compute program, the layer's own work
//!   by its name). The hashes are the shader hashes the pipeline catalog's
//!   keys are made of.
//! - **CPU time** per render phase on the thread that records it: from the
//!   title's call of the phase to its return, wall-clock on that thread.
//!
//! Off unless `LARP_M25_SPANS` is set (`1`: `m25-spans.csv` in the working
//! directory; any other value: that file). Off, every entry returns at its
//! first test and nothing else runs; the start says which, once. On, it
//! turns on larp's own sums (`LARP_CARD_TIMES`) and the render-phase hook,
//! and each sums report (about every 5 s) appends one window of rows:
//!
//! `unix_ms,frames,kind,queue,pass,name,ms_per_frame,count_per_frame,longest_ms,rt`
//!
//! `kind` is `card` (`queue`: `graphics` or `compute`) or `cpu` (`queue`:
//! `recording`); `pass` is the title's render phase (empty where none was
//! recording: the layer's own lists). Times are per frame of the window.
//! `rt` is 1 on a row whose name holds a program that asked for a
//! ray-tracing structure in this run (its ray queries), so the passes of
//! ray tracing can be ranked; the structure builds are their own row
//! (`layer: ray-tracing structure builds`).
//!
//! `LARP_M25_RT_OFF=1`, also for measuring only: every dispatch of a
//! program with ray queries is dropped, the way larp drops them before its
//! host side of ray tracing is ready (counted as dropped there; with the
//! spans on, a `dropped` row, `queue` `rt`, counts the ones it dropped per
//! frame, apart from those dropped before ray tracing is ready). Only `1`
//! turns it on, as for `LARP_M25_RGP`. The structure
//! builds still run, so a run with it gives the card time of ray tracing's
//! passes and what follows from their absence; the builds' own time is
//! their row. Off, [`ray_queries`] answers true at its first test.

use std::collections::HashMap;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// The switch (`docs/fork/SWITCHES.md`).
pub const SWITCH: &str = "LARP_M25_SPANS";

/// The switch that drops ray tracing's dispatches (measuring only).
pub const RT_OFF: &str = "LARP_M25_RT_OFF";

/// Whether an on/off switch is on: only `1` (spaces around it ignored).
fn set(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim() == "1")
}

/// Dispatches dropped by [`RT_OFF`] since the last report, apart from
/// those dropped because ray tracing was not ready (`rt.rs` counts both).
static DROPPED: AtomicU64 = AtomicU64::new(0);

fn rt_off() -> bool {
    static OFF: OnceLock<bool> = OnceLock::new();
    *OFF.get_or_init(|| {
        let off = set(std::env::var(RT_OFF).ok().as_deref());
        if off {
            tracing::warn!("M25: {RT_OFF} set: ray tracing's dispatches are dropped (measuring only; the image is wrong)");
        }
        off
    })
}

/// Programs that asked for a ray-tracing structure in this run.
static RAY_QUERIES: Mutex<Option<std::collections::HashSet<String>>> = Mutex::new(None);

/// At a dispatch of the program `hash`, which reads ray-tracing
/// structures: whether it may run (false: dropped, under [`RT_OFF`]). With
/// the spans on, the program is noted for the `rt` column.
#[inline]
pub(crate) fn ray_queries(hash: &str) -> bool {
    if on() {
        let mut seen = RAY_QUERIES.lock().unwrap_or_else(|e| e.into_inner());
        let seen = seen.get_or_insert_with(Default::default);
        if !seen.contains(hash) {
            seen.insert(hash.to_owned());
        }
    }
    let off = rt_off();
    if off {
        DROPPED.fetch_add(1, Ordering::Relaxed);
    }
    !off
}

/// The file the rows go to, when the switch is on.
fn target() -> Option<&'static PathBuf> {
    static TARGET: OnceLock<Option<PathBuf>> = OnceLock::new();
    TARGET
        .get_or_init(|| {
            let value = std::env::var(SWITCH).ok()?;
            match value.trim() {
                "" | "0" => None,
                "1" => Some(PathBuf::from("m25-spans.csv")),
                path => Some(PathBuf::from(path)),
            }
        })
        .as_ref()
}

/// Whether the spans are taken in this run.
#[inline]
pub fn on() -> bool {
    target().is_some()
}

/// Says once whether the spans are on, and where they go; returns [`on`].
pub fn announce() -> bool {
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Ordering::Relaxed) {
        match target() {
            Some(path) => tracing::info!(
                file = %path.display(),
                "M25 spans: on ({SWITCH}): card time per render phase and pipeline, CPU time per render phase"
            ),
            None => tracing::info!("M25 spans: off ({SWITCH} not set); nothing is timed by them"),
        }
        if !rt_off() {
            tracing::info!("M25: {RT_OFF} not set; ray tracing runs as larp runs it");
        }
    }
    on()
}

#[derive(Default, Clone, Copy)]
struct Sum {
    count: u64,
    total: u64,
    longest: u64,
}

impl Sum {
    fn add(&mut self, value: u64) {
        self.count += 1;
        self.total += value;
        self.longest = self.longest.max(value);
    }
}

/// Card ticks by (host queue, render phase), then by mark name.
type Card = HashMap<(usize, Option<&'static str>), HashMap<String, Sum>>;
static CARD: Mutex<Option<Card>> = Mutex::new(None);
/// Nanoseconds by render phase.
static CPU: Mutex<Option<HashMap<Option<&'static str>, Sum>>> = Mutex::new(None);

/// A stretch of `ticks` on `queue`'s clock, under the mark `name` taken
/// while `phase` recorded.
pub(crate) fn card_stretch(queue: usize, phase: Option<&'static str>, name: &str, ticks: u64) {
    if !on() {
        return;
    }
    let mut card = CARD.lock().unwrap_or_else(|e| e.into_inner());
    let by_name = card
        .get_or_insert_with(Default::default)
        .entry((queue, phase))
        .or_default();
    match by_name.get_mut(name) {
        Some(sum) => sum.add(ticks),
        None => by_name.entry(name.to_owned()).or_default().add(ticks),
    }
}

/// At the title's call of a render phase: when it began, if timed.
#[inline]
pub fn phase_begin() -> Option<Instant> {
    on().then(Instant::now)
}

/// At its return: the phase's time on this thread.
#[inline]
pub fn phase_end(begun: Option<Instant>, phase: Option<&'static str>) {
    let Some(begun) = begun else {
        return;
    };
    let nanos = begun.elapsed().as_nanos() as u64;
    CPU.lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(Default::default)
        .entry(phase)
        .or_default()
        .add(nanos);
}

/// One field of a CSV row.
fn field(text: &str) -> String {
    if text.contains([',', '"', '\n']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text.to_owned()
    }
}

/// The rows of one window of `frames` frames, appended to the file.
pub(crate) fn report(frames: f64) {
    let Some(path) = target() else {
        return;
    };
    let card = CARD
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
        .unwrap_or_default();
    let cpu = CPU
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
        .unwrap_or_default();
    let rt: Vec<String> = RAY_QUERIES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .flatten()
        .cloned()
        .collect();
    let is_rt = |name: &str| u8::from(rt.iter().any(|hash| name.contains(hash.as_str())));
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let mut rows = String::new();
    let mut row = |kind: &str,
                   queue: &str,
                   phase: Option<&str>,
                   name: &str,
                   ms: f64,
                   count: f64,
                   longest: f64| {
        rows.push_str(&format!(
            "{now},{frames:.0},{kind},{queue},{},{},{ms:.4},{count:.2},{longest:.4},{}\n",
            field(phase.unwrap_or("")),
            field(name),
            is_rt(name)
        ));
    };
    for ((queue, phase), by_name) in &card {
        let hz = crate::host::host()
            .and_then(|h| h.queue_clock(*queue))
            .map(|(_, hz)| hz)
            .filter(|&hz| hz != 0);
        let Some(hz) = hz else {
            continue;
        };
        let ms = |ticks: u64| ticks as f64 * 1e3 / hz as f64;
        let queue = if *queue == crate::queues::GRAPHICS {
            "graphics"
        } else {
            "compute"
        };
        for (name, s) in by_name {
            row(
                "card",
                queue,
                *phase,
                name,
                ms(s.total) / frames,
                s.count as f64 / frames,
                ms(s.longest),
            );
        }
    }
    for (phase, s) in &cpu {
        let ms = |nanos: u64| nanos as f64 / 1e6;
        row(
            "cpu",
            "recording",
            *phase,
            "",
            ms(s.total) / frames,
            s.count as f64 / frames,
            ms(s.longest),
        );
    }
    let dropped = DROPPED.swap(0, Ordering::Relaxed);
    if dropped != 0 {
        row(
            "dropped",
            "rt",
            None,
            RT_OFF,
            0.0,
            dropped as f64 / frames,
            0.0,
        );
    }
    if rows.is_empty() {
        return;
    }
    let fresh = !path.exists();
    let written = std::fs::OpenOptions::new().create(true).append(true).open(path).and_then(|mut file| {
        if fresh {
            file.write_all(b"unix_ms,frames,kind,queue,pass,name,ms_per_frame,count_per_frame,longest_ms,rt\n")?;
        }
        file.write_all(rows.as_bytes())
    });
    if let Err(e) = written {
        tracing::warn!(file = %path.display(), "M25 spans: not written: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::{field, set};

    #[test]
    fn only_1_turns_a_switch_on() {
        for off in [
            None,
            Some(""),
            Some("0"),
            Some(" true "),
            Some("2"),
            Some("yes"),
        ] {
            assert!(!set(off), "{off:?}");
        }
        assert!(set(Some("1")));
        assert!(set(Some(" 1 ")));
    }

    #[test]
    fn fields_are_quoted_only_when_needed() {
        assert_eq!(
            field("draws: vertex ab + pixel cd"),
            "draws: vertex ab + pixel cd"
        );
        assert_eq!(field("phase 3: a, b"), "\"phase 3: a, b\"");
        assert_eq!(field("say \"x\""), "\"say \"\"x\"\"\"");
    }
}

/// The switch that puts the spans' marks where Radeon GPU Profiler shows
/// them (measuring only): each render phase a user event (push/pop) on the
/// host list, each mark's name a marker inside it, through the AMD driver's
/// marker extension (`AmdExtD3DCreateInterface` in `amdxc64.dll`, the way
/// RGP's `AmdPix3.h` reaches it; larp's Agility SDK is older than the one
/// RGP reads PIX events from natively). For checking the spans' card time
/// against an RGP capture, phase by phase. No AMD driver: nothing is done.
pub const RGP: &str = "LARP_M25_RGP";

mod rgp {
    use std::ffi::{CString, c_void};
    use std::sync::OnceLock;

    use windows::Win32::Graphics::Direct3D12::{ID3D12Device, ID3D12GraphicsCommandList};
    use windows::core::{GUID, HRESULT, Interface};
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};

    const FACTORY: GUID = GUID::from_u128(0x014937ec_9288_446f_a9ac_d75a8e3a984f);
    const DEVICE1: GUID = GUID::from_u128(0x4bbcaf68_eaf7_4fa4_b653_cb458c334a4e);

    type Create = unsafe extern "C" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT;
    type CreateInterface = unsafe extern "system" fn(
        *mut c_void,
        *mut c_void,
        *const GUID,
        *mut *mut c_void,
    ) -> HRESULT;
    type Marker = unsafe extern "system" fn(*mut c_void, *mut c_void, *const u8);
    type Pop = unsafe extern "system" fn(*mut c_void, *mut c_void);

    /// The vtable entry `index` of the COM object `this`.
    ///
    /// SAFETY: `this` is a live COM object with at least `index + 1` entries.
    unsafe fn entry(this: *mut c_void, index: usize) -> *const c_void {
        // SAFETY: the caller's contract (see above): a live COM object with index + 1 entries.
        unsafe { *(*(this as *const *const *const c_void)).add(index) }
    }

    pub(super) fn on() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| {
            let on = super::set(std::env::var(super::RGP).ok().as_deref());
            if on {
                tracing::info!(
                    "M25: {} set: render phases and marks as RGP user events",
                    super::RGP
                );
            }
            on
        })
    }

    /// The driver's extension object with the marker calls, made once from
    /// `list`'s device; `None` without an AMD driver.
    fn device(list: &ID3D12GraphicsCommandList) -> Option<usize> {
        static DEVICE: OnceLock<Option<usize>> = OnceLock::new();
        *DEVICE.get_or_init(|| {
            let made = (|| {
                let name: Vec<u16> = "amdxc64.dll".encode_utf16().chain([0]).collect();
                // SAFETY: a module the driver has loaded, by name.
                let module = unsafe { GetModuleHandleW(name.as_ptr()) };
                if module.is_null() {
                    return None;
                }
                // SAFETY: an export of that module, by name.
                let create =
                    unsafe { GetProcAddress(module, c"AmdExtD3DCreateInterface".as_ptr().cast()) }?;
                // SAFETY: the export's documented signature (AmdExtD3D.h).
                let create: Create = unsafe { std::mem::transmute(create) };
                let mut device: Option<ID3D12Device> = None;
                // SAFETY: an open list's own device.
                unsafe { list.GetDevice(&mut device) }.ok()?;
                let device = device?;
                let mut factory = std::ptr::null_mut();
                // SAFETY: the device, the factory's id and room for it.
                unsafe { create(device.as_raw(), &FACTORY, &mut factory) }
                    .ok()
                    .ok()?;
                if factory.is_null() {
                    return None;
                }
                let mut ext = std::ptr::null_mut();
                // SAFETY: the factory's `CreateInterface` (entry 3), then its
                // `Release` (entry 2); the device stays alive with the list's.
                unsafe {
                    let made = std::mem::transmute::<*const c_void, CreateInterface>(entry(
                        factory, 3,
                    ))(factory, device.as_raw(), &DEVICE1, &mut ext);
                    std::mem::transmute::<
                        *const c_void,
                        unsafe extern "system" fn(*mut c_void) -> u32,
                    >(entry(factory, 2))(factory);
                    made.ok().ok()?;
                }
                (!ext.is_null()).then_some(ext as usize)
            })();
            match made {
                Some(_) => {
                    tracing::info!("M25: RGP markers through the AMD driver's marker extension")
                }
                None => tracing::warn!(
                    "M25: no AMD marker extension (amdxc64.dll); RGP markers are off"
                ),
            }
            made
        })
    }

    fn call(list: &ID3D12GraphicsCommandList, index: usize, text: Option<&str>) {
        let Some(ext) = device(list) else {
            return;
        };
        let ext = ext as *mut c_void;
        // SAFETY: entries 4 (push), 5 (pop) and 6 (set) of
        // `IAmdExtD3DDevice1`, with an open list and a nul-ended text.
        unsafe {
            match text {
                Some(text) => {
                    let text = CString::new(text.replace('\0', " ")).unwrap_or_default();
                    std::mem::transmute::<*const c_void, Marker>(entry(ext, index))(
                        ext,
                        list.as_raw(),
                        text.as_ptr().cast(),
                    )
                }
                None => {
                    std::mem::transmute::<*const c_void, Pop>(entry(ext, index))(ext, list.as_raw())
                }
            }
        }
    }

    pub(super) fn push(list: &ID3D12GraphicsCommandList, text: &str) {
        call(list, 4, Some(text));
    }

    pub(super) fn pop(list: &ID3D12GraphicsCommandList) {
        call(list, 5, None);
    }

    pub(super) fn set(list: &ID3D12GraphicsCommandList, text: &str) {
        call(list, 6, Some(text));
    }
}

/// At a mark taken into `list` (`last`: the list's previous mark's phase,
/// if it has one): with [`RGP`] set, the phase's user event is closed and
/// the next one opened where the phase changes, and the mark's name is a
/// marker. Off, it returns at its first test.
#[inline]
pub(crate) fn rgp_mark(
    list: &windows::Win32::Graphics::Direct3D12::ID3D12GraphicsCommandList,
    last: Option<Option<&'static str>>,
    phase: Option<&'static str>,
    name: &str,
) {
    if !rgp::on() {
        return;
    }
    let changed = last.is_none_or(|last| !same_phase(last, phase));
    if changed {
        if let Some(Some(_)) = last {
            rgp::pop(list);
        }
        if let Some(phase) = phase {
            rgp::push(list, phase);
        }
    }
    rgp::set(list, name);
}

/// At the close of `list` (`last`: its last mark's phase): the open user
/// event, if any, is closed.
#[inline]
pub(crate) fn rgp_close(
    list: &windows::Win32::Graphics::Direct3D12::ID3D12GraphicsCommandList,
    last: Option<Option<&'static str>>,
) {
    if rgp::on() && matches!(last, Some(Some(_))) {
        rgp::pop(list);
    }
}

fn same_phase(a: Option<&'static str>, b: Option<&'static str>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => std::ptr::eq(a, b) || a == b,
        (None, None) => true,
        _ => false,
    }
}
