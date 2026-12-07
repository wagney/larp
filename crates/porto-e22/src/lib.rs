//! E22 (moesuito-dev/porto#656): larp's thread priorities, measured.
//!
//! Two switches, both off, both in `docs/fork/switches/`:
//!
//! - **`LARP_E22_PROBE=1`** counts, per thread: the priority it ran at and
//!   what it was called; and per window, the CPU time each thread spent. The
//!   map in `docs/re/larp-thread-priorities.md` says which threads exist and
//!   what the code gives them; this says what they actually had in a run.
//! - **`LARP_E22_PRIORITY=<arm>`** sets the arm the A/B runs: `critical`
//!   raises the frame threads one step, `aux` lowers the pipeline workers and
//!   the blob writer one step, `both` does both. Unset or `off`: no change,
//!   and the code paths are the ones upstream wrote.
//!
//!   `aux` has **two** sites on this tree, not three: the reaper sets no
//!   priority here (`larp-copy` is `NORMAL`), so it is not one of them.
//!
//! The arms exist because the source has four `SetThreadPriority` calls and no
//! MMCSS anywhere (`docs/re/larp-thread-priorities.md`): the `critical` arm
//! must add a call, and it extends `placement.rs`'s `frame_thread` rather than
//! registering a second callback, because `host::on_frame_thread` keeps only
//! the first (`host.rs:1965-1967`).
//!
//! Nothing here decides whether any arm helps. That is the A/B, and it has not
//! run.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

/// The probe's switch.
pub const PROBE: &str = "LARP_E22_PROBE";

/// The A/B's switch.
pub const PRIORITY: &str = "LARP_E22_PRIORITY";

/// Says which of the two blocks the title's input, when a run cannot tell
/// why a scripted press never arrived. Diagnostic only.
pub const INPUT_PROBE: &str = "LARP_E22_INPUT_PROBE";

/// Whether the input diagnostic is on.
#[inline]
pub fn input_probe() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var(INPUT_PROBE).is_ok_and(|v| v.trim() == "1"))
}

/// How often the probe logs its window.
pub const WINDOW: Duration = Duration::from_secs(30);

/// Whether the probe is on.
#[inline]
pub fn probe_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var(PROBE).is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!(
                "E22 probe ({PROBE}): per-thread priority and CPU time, one line per window"
            );
        }
        on
    })
}

/// Which arm this run is, or `Off`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arm {
    Off,
    Critical,
    Aux,
    Both,
}

/// The arm `LARP_E22_PRIORITY` names. A typo is `Off` with a warning, not the
/// nearest arm: a measurement must not run as a different arm than it says.
pub fn arm() -> Arm {
    static ARM: OnceLock<Arm> = OnceLock::new();
    *ARM.get_or_init(|| {
        let parsed = parse_arm(std::env::var(PRIORITY).ok().as_deref());
        if matches!(parsed, Arm::Off)
            && std::env::var(PRIORITY).is_ok_and(|v| {
                let v = v.trim();
                !v.is_empty() && v != "0" && !v.eq_ignore_ascii_case("off")
            })
        {
            tracing::warn!("{PRIORITY} is not off, critical, aux or both; no priority is changed");
        }
        parsed
    })
}

/// [`arm`] without the environment, so the parse is tested as it is.
pub fn parse_arm(value: Option<&str>) -> Arm {
    match value.map(str::trim) {
        None | Some("") | Some("0") => Arm::Off,
        Some(v) if v.eq_ignore_ascii_case("off") => Arm::Off,
        Some(v) if v.eq_ignore_ascii_case("critical") => Arm::Critical,
        Some(v) if v.eq_ignore_ascii_case("aux") => Arm::Aux,
        Some(v) if v.eq_ignore_ascii_case("both") => Arm::Both,
        Some(_) => Arm::Off,
    }
}

/// The state's line, said once at startup, for the reason V26's probe says
/// one: a run with the switches off and a run whose event never came must not
/// read the same.
pub fn enabled_line() -> String {
    format!(
        "E22: probe {}, arm {:?}",
        if probe_on() { "on" } else { "off (inert)" },
        arm()
    )
}

/// One thread the probe saw.
#[derive(Clone, Debug)]
pub struct Seen {
    pub id: u32,
    pub name: String,
    /// The priority the OS reports for it (`GetThreadPriority`), at the last
    /// reading.
    pub priority: i32,
}

/// Records a thread's name and priority, once per thread. Called at the points
/// the map names, so the record is what the code did rather than a guess.
pub fn note_thread(id: u32, name: &str) {
    if !probe_on() {
        return;
    }
    // What the thread HAS, not what was asked for: a set can be refused (a
    // level out of range), and a probe that reports the request would be
    // wrong exactly when the arm failed to take.
    let priority = {
        #[cfg(windows)]
        {
            priority_of(id).unwrap_or(i32::MIN)
        }
        #[cfg(not(windows))]
        {
            let _ = id;
            i32::MIN
        }
    };
    let mut t = threads().lock().unwrap_or_else(|e| e.into_inner());
    t.entry(id).or_insert_with(|| Seen {
        id,
        name: name.to_owned(),
        priority,
    });
    if let Some(e) = t.get_mut(&id) {
        e.priority = priority;
    }
    drop(t);
    // porto: E22 seed the first window's baseline from here. A thread noted at
    // boot that burns 20 s before the first report had no `last_cpu` entry, so
    // its first window read `cpu 0.0%` -- and the boot and menu window is where
    // the `aux` workers do most of their work.
    #[cfg(windows)]
    if let Some(total) = cpu_time_us(id) {
        last_cpu()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, total);
    }
    start_reporter();
}

fn threads() -> &'static Mutex<HashMap<u32, Seen>> {
    static T: OnceLock<Mutex<HashMap<u32, Seen>>> = OnceLock::new();
    T.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Drains a window into one line, or `None` when nothing was seen. Pure over
/// its inputs so the formatting is tested without a run.
pub fn report_line(seen: &[Seen], cpu_us: &HashMap<u32, u64>, secs: f64) -> Option<String> {
    if seen.is_empty() && cpu_us.is_empty() {
        return None;
    }
    let mut rows: Vec<String> = seen
        .iter()
        .map(|s| {
            let us = cpu_us.get(&s.id).copied().unwrap_or(0);
            let pct = if secs > 0.0 {
                us as f64 / (secs * 1_000_000.0) * 100.0
            } else {
                0.0
            };
            format!(
                "{} ({}): priority {:+}, cpu {:.1}%",
                s.name, s.id, s.priority, pct
            )
        })
        .collect();
    rows.sort();
    Some(format!(
        "E22 probe ({PROBE}): {} threads over {:.0} s: {}",
        rows.len(),
        secs,
        rows.join("; ")
    ))
}

fn report() -> Option<String> {
    if !probe_on() {
        return None;
    }
    let seen: Vec<Seen> = threads()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .values()
        .cloned()
        .collect();
    // CPU per thread, read here rather than charged at call sites: nothing in
    // the tree calls `charged`, so a `charged`-based report would have been
    // all zeros. One `GetThreadTimes` per noted thread per window.
    let mut cpu_us: HashMap<u32, u64> = HashMap::new();
    let mut gone: Vec<u32> = Vec::new();
    for s in &seen {
        #[cfg(windows)]
        let cpu = cpu_time_us(s.id);
        #[cfg(not(windows))]
        let cpu = None::<u64>;
        match cpu {
            Some(total) => {
                let prev = last_cpu()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(s.id, total);
                if let Some(prev) = prev {
                    cpu_us.insert(s.id, total.saturating_sub(prev));
                }
            }
            // porto: E22 an exited thread has no times to read: a hold-role
            // worker returns when the hold ends, and its id would otherwise
            // print its last priority and `0.0%` like a live idle thread. Drop
            // the row and the record, so a reused id starts fresh.
            None => gone.push(s.id),
        }
    }
    let seen: Vec<Seen> = if gone.is_empty() {
        seen
    } else {
        let mut t = threads().lock().unwrap_or_else(|e| e.into_inner());
        let mut lc = last_cpu().lock().unwrap_or_else(|e| e.into_inner());
        for id in &gone {
            t.remove(id);
            lc.remove(id);
        }
        drop(lc);
        t.values().cloned().collect()
    };
    report_line(&seen, &cpu_us, WINDOW.as_secs_f64())
}

fn last_cpu() -> &'static Mutex<HashMap<u32, u64>> {
    static C: OnceLock<Mutex<HashMap<u32, u64>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

fn start_reporter() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        std::thread::Builder::new()
            .name("e22-report".into())
            .spawn(|| {
                loop {
                    std::thread::sleep(WINDOW);
                    if let Some(line) = report() {
                        tracing::info!("{line}");
                    }
                }
            })
            .ok();
    });
}

/// Whether the `critical` arm raises, and by how much: one step above normal
/// is `THREAD_PRIORITY_ABOVE_NORMAL` (1) on Windows.
pub fn raises_critical() -> bool {
    matches!(arm(), Arm::Critical | Arm::Both)
}

/// The step the arms move by. One, because MMCSS is not in the tree and the
/// study measures "one priority step" first; a task that wants MMCSS adds it
/// here.
pub const STEP: i32 = 1;

/// The priority an auxiliary thread should run at under this arm: unchanged
/// when the arm is off.
pub fn aux_priority(base: i32) -> i32 {
    aux_priority_for(arm(), base)
}

/// [`aux_priority`] with the arm given, so the arithmetic is tested without
/// reading the process environment.
pub fn aux_priority_for(arm: Arm, base: i32) -> i32 {
    if matches!(arm, Arm::Aux | Arm::Both) {
        base - STEP
    } else {
        base
    }
}

/// The priority a frame thread should run at under this arm: unchanged when
/// the arm is off.
pub fn critical_priority(base: i32) -> i32 {
    critical_priority_for(arm(), base)
}

/// [`critical_priority`] with the arm given.
pub fn critical_priority_for(arm: Arm, base: i32) -> i32 {
    if matches!(arm, Arm::Critical | Arm::Both) {
        base + STEP
    } else {
        base
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(id: u32, name: &str, priority: i32) -> Seen {
        Seen {
            id,
            name: name.into(),
            priority,
        }
    }

    #[test]
    fn the_switch_is_on_only_for_one() {
        let on = |v: Option<&str>| v.is_some_and(|v| v.trim() == "1");
        for off in [None, Some("0"), Some("on"), Some(""), Some("yes")] {
            assert!(!on(off), "{off:?}");
        }
        assert!(on(Some("1")));
        assert!(on(Some(" 1 ")));
    }

    #[test]
    fn the_arm_is_off_unless_it_is_named() {
        // The REAL parse: an edit to `parse_arm` fails here, which a local
        // closure in the test would not have caught (review at ae237cd).
        assert_eq!(parse_arm(None), Arm::Off);
        assert_eq!(parse_arm(Some("")), Arm::Off);
        assert_eq!(parse_arm(Some("0")), Arm::Off);
        assert_eq!(parse_arm(Some("off")), Arm::Off);
        assert_eq!(parse_arm(Some("OFF")), Arm::Off);
        assert_eq!(parse_arm(Some("critical")), Arm::Critical);
        assert_eq!(parse_arm(Some(" critical ")), Arm::Critical);
        assert_eq!(parse_arm(Some("aux")), Arm::Aux);
        assert_eq!(parse_arm(Some("both")), Arm::Both);
        // A typo is Off, not the nearest arm: a measurement must not run as a
        // different arm than the one it says.
        assert_eq!(parse_arm(Some("critcal")), Arm::Off);
        assert_eq!(parse_arm(Some("everything")), Arm::Off);
    }

    #[test]
    fn an_off_arm_changes_no_priority() {
        // The identity the switch-off path relies on, tested through the
        // functions' own step arithmetic rather than the process environment:
        // `arm()` reads `LARP_E22_PRIORITY` once, so a test that called it
        // would pass or fail with the shell's value (review at ae237cd).
        // The REAL functions, with the arm given: an edit to either fails
        // here, which a local closure would not have caught (review at 4eb5298).
        for (arm, name) in [
            (Arm::Off, "off"),
            (Arm::Aux, "aux"),
            (Arm::Critical, "critical"),
            (Arm::Both, "both"),
        ] {
            let want_aux = if matches!(arm, Arm::Aux | Arm::Both) {
                -2
            } else {
                -1
            };
            let want_crit = if matches!(arm, Arm::Critical | Arm::Both) {
                1
            } else {
                0
            };
            assert_eq!(aux_priority_for(arm, -1), want_aux, "aux, arm {name}");
            assert_eq!(
                critical_priority_for(arm, 0),
                want_crit,
                "critical, arm {name}"
            );
        }
    }

    #[test]
    fn the_report_names_each_thread_and_its_priority() {
        let seen = vec![seen(11, "larp-reaper", -1), seen(22, "title-main", 0)];
        let mut cpu = HashMap::new();
        cpu.insert(11u32, 1_000_000u64);
        cpu.insert(22u32, 500_000u64);
        let line = report_line(&seen, &cpu, 30.0).expect("two threads, a line");
        assert!(line.contains("larp-reaper"), "{line}");
        assert!(line.contains("priority -1"), "{line}");
        assert!(line.contains("title-main"), "{line}");
        assert!(line.contains("cpu 3.3%"), "one second in thirty: {line}");
        assert!(line.contains("cpu 1.7%"), "half a second in thirty: {line}");
    }

    #[test]
    fn an_empty_window_says_nothing() {
        assert_eq!(report_line(&[], &HashMap::new(), 30.0), None);
    }

    #[test]
    fn the_step_is_one() {
        assert_eq!(STEP, 1);
    }
}

/// A thread's priority as the OS reports it, or `None` when the id is gone.
#[cfg(windows)]
fn priority_of(id: u32) -> Option<i32> {
    use windows_sys::Win32::System::Threading::{
        GetThreadPriority, OpenThread, THREAD_QUERY_LIMITED_INFORMATION,
    };
    // SAFETY: a handle opened and closed here.
    unsafe {
        let h = OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, id);
        if h.is_null() {
            return None;
        }
        let p = GetThreadPriority(h);
        windows_sys::Win32::Foundation::CloseHandle(h);
        // `THREAD_PRIORITY_ERROR_RETURN` is `i32::MAX` (the `WindowsProgramming`
        // module, not `Foundation`; the value is stable and spelled out here so
        // this crate does not pull that module in for one constant).
        (p != i32::MAX).then_some(p)
    }
}

/// A thread's CPU time in microseconds (user + kernel), or `None` when the id
/// is gone.
#[cfg(windows)]
fn cpu_time_us(id: u32) -> Option<u64> {
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME};
    use windows_sys::Win32::System::Threading::{
        GetThreadTimes, OpenThread, THREAD_QUERY_LIMITED_INFORMATION,
    };
    // SAFETY: a handle opened and closed here, four valid out pointers.
    unsafe {
        let h = OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, id);
        if h.is_null() {
            return None;
        }
        let z = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let (mut c, mut e, mut k, mut u) = (z, z, z, z);
        let ok = GetThreadTimes(h, &mut c, &mut e, &mut k, &mut u);
        CloseHandle(h);
        if ok == 0 {
            return None;
        }
        let ticks = |t: FILETIME| ((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64;
        Some((ticks(k) + ticks(u)) / 10)
    }
}
