//! E25's probe (`LARP_E25_PROBE`, off by default; moesuito-dev/porto#679):
//! the denominator of the draw-command seam study. The title's draw and
//! dispatch calls are counted per kind where they reach larp's command
//! list (`list.rs`), before larp drops or runs any of them, and closed on
//! the same Present, so a candidate layer's counts can be set against them
//! inside one window.
//!
//! Counters only: nothing is hooked by this module and nothing drawn
//! changes. Off, each call does one `OnceLock` read and the log says once
//! that nothing is counted.
//!
//! One line per window, `LARP_E25_WINDOW_SECS` seconds long (30 by default),
//! closed on the first Present after the time is up:
//! `E25 probe: window N frames=F0..F1 secs=S draw= draw_indexed= mesh=
//! dispatch= indirect_draw= indirect_indexed= indirect_mesh=
//! indirect_dispatch= indirect_other= draws_per_frame= dispatches_per_frame=`.
//! The counters are swapped one by one: a call recorded on another thread
//! while the window closes can land in either window.
//!
//! Candidate `list-wrapper` (porto#679): the title's own wrappers around the
//! list's draw and dispatch calls, [`WRAPPERS`]. `larp-hle`'s `e25_hook`
//! counts each one's entries (an entry hook per wrapper, armed only when the
//! wrapper's bytes are the reference build's), and the window's second line
//! sets them against the totals above, in the same window:
//! `E25 wrappers: window N armed=A/16 <name>=… draws_covered=% dispatches_covered=%`.

use std::ffi::OsStr;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

/// The switch.
pub const SWITCH: &str = "LARP_E25_PROBE";
/// The window length, in seconds.
pub const WINDOW_SWITCH: &str = "LARP_E25_WINDOW_SECS";
const WINDOW_SECS: u64 = 30;

/// The kinds counted, in the order of [`NAMES`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Draw,
    DrawIndexed,
    Mesh,
    Dispatch,
    IndirectDraw,
    IndirectIndexed,
    IndirectMesh,
    IndirectDispatch,
    /// An indirect execution whose signature larp cannot read, or of a kind
    /// none of the above.
    IndirectOther,
}

const KINDS: usize = 9;
const NAMES: [&str; KINDS] = [
    "draw",
    "draw_indexed",
    "mesh",
    "dispatch",
    "indirect_draw",
    "indirect_indexed",
    "indirect_mesh",
    "indirect_dispatch",
    "indirect_other",
];
/// Whether each kind is a draw (else a dispatch; `indirect_other` is
/// neither and stays out of both per-frame figures).
const DRAWS: [bool; KINDS] = [true, true, true, false, true, true, true, false, false];
const DISPATCHES: [bool; KINDS] = [false, false, false, true, false, false, false, true, false];

static COUNTS: [AtomicU64; KINDS] = [const { AtomicU64::new(0) }; KINDS];

/// The wrappers counted: our name (as `porto-hooks`' table names it) and the
/// kind of the list call each one makes. One entry is one list call.
pub const WRAPPERS: [(&str, Kind); 16] = [
    ("gfx_draw", Kind::Draw),
    ("gfx_draw_indexed", Kind::DrawIndexed),
    ("gfx_draw_indexed_alt", Kind::DrawIndexed),
    ("gfx_dispatch", Kind::Dispatch),
    ("gfx_compute_dispatch", Kind::Dispatch),
    ("gfx_dispatch_mesh", Kind::Mesh),
    ("gfx_execute_indirect", Kind::IndirectDispatch),
    ("gfx_execute_indirect_v2", Kind::IndirectDispatch),
    ("gfx_execute_indirect_v3", Kind::IndirectDispatch),
    ("gfx_execute_indirect_v4", Kind::IndirectDispatch),
    ("gfx_execute_indirect_v5", Kind::IndirectDraw),
    ("gfx_execute_indirect_v6", Kind::IndirectDraw),
    ("gfx_execute_indirect_v7", Kind::IndirectIndexed),
    ("gfx_execute_indirect_v8", Kind::IndirectIndexed),
    ("gfx_execute_indirect_v9", Kind::IndirectMesh),
    ("gfx_execute_indirect_v10", Kind::IndirectMesh),
];
static ENTERED: [AtomicU64; 16] = [const { AtomicU64::new(0) }; 16];
/// Entries made while the title's render phase is known on the calling
/// thread (larp's hook around the title's call of a render phase, installed
/// with `LARP_M25_SPANS`).
static PHASED: [AtomicU64; 16] = [const { AtomicU64::new(0) }; 16];
static ARMED: AtomicU64 = AtomicU64::new(0);
/// One entry in [`SAMPLE`] has its phase recorded in [`PHASES`].
const SAMPLE: u64 = 1024;
static SAMPLED: AtomicU64 = AtomicU64::new(0);
/// Per sampled phase, how many samples each wrapper gave.
static PHASES: Mutex<Vec<(Option<&'static str>, [u64; 16])>> = Mutex::new(Vec::new());

/// Wrapper `i` of [`WRAPPERS`] was entered (from its entry hook).
#[inline]
pub fn note_wrapper(i: usize) {
    let Some(c) = ENTERED.get(i) else { return };
    c.fetch_add(1, Relaxed);
    let phase = crate::cardzones::recording_now();
    if phase.is_some() {
        PHASED[i].fetch_add(1, Relaxed);
    }
    if SAMPLED.fetch_add(1, Relaxed) % SAMPLE == 0 {
        let mut phases = PHASES.lock().unwrap_or_else(|e| e.into_inner());
        match phases.iter_mut().find(|(p, _)| *p == phase) {
            Some((_, n)) => n[i] += 1,
            None => {
                let mut n = [0; 16];
                n[i] = 1;
                phases.push((phase, n));
            }
        }
    }
}

/// Wrapper `i`'s entry hook is placed.
pub fn wrapper_armed(i: usize) {
    if i < WRAPPERS.len() {
        ARMED.fetch_or(1 << i, Relaxed);
    }
}

/// Whether the probe is on. Off, nothing below is reached past this check.
#[inline]
pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = switch_is_on(std::env::var_os(SWITCH).as_deref());
        if on {
            tracing::info!(
                window_secs = window_secs(),
                "E25 probe: on ({SWITCH}); the title's draws and dispatches per kind at larp's command list, one line per window; counters only"
            );
        } else {
            tracing::info!("E25 probe: off ({SWITCH} is not 1); nothing is counted");
        }
        on
    })
}

fn switch_is_on(value: Option<&OsStr>) -> bool {
    value.and_then(|v| v.to_str()) == Some("1")
}

fn window_secs() -> u64 {
    secs_of(std::env::var(WINDOW_SWITCH).ok().as_deref())
}

fn secs_of(value: Option<&str>) -> u64 {
    value
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&s| s > 0)
        .unwrap_or(WINDOW_SECS)
}

/// The title has called one of the command list's draw or dispatch methods.
#[inline]
pub(crate) fn note(kind: Kind) {
    if on() {
        COUNTS[kind as usize].fetch_add(1, Relaxed);
    }
}

/// The kind of an indirect execution from its signature's single argument
/// (`None`: larp could not read the signature). The title's console-only
/// single-pass dispatch (105) counts as a dispatch, as `list.rs` runs it.
pub(crate) fn indirect_kind(argument: Option<u32>) -> Kind {
    const DRAW: u32 = 0;
    const DRAW_INDEXED: u32 = 1;
    const DISPATCH: u32 = 2;
    const DISPATCH_MESH: u32 = 10;
    const DISPATCH_SINGLE: u32 = 105;
    match argument {
        Some(DRAW) => Kind::IndirectDraw,
        Some(DRAW_INDEXED) => Kind::IndirectIndexed,
        Some(DISPATCH_MESH) => Kind::IndirectMesh,
        Some(DISPATCH | DISPATCH_SINGLE) => Kind::IndirectDispatch,
        _ => Kind::IndirectOther,
    }
}

struct Window {
    n: u64,
    opened: Instant,
    first_frame: u64,
}

static WINDOW: Mutex<Option<Window>> = Mutex::new(None);

/// A Present (`host::presented`): the first opens the clock; the first
/// after the window's time closes it and logs its line.
pub(crate) fn end_frame() {
    if !on() {
        return;
    }
    let frame = crate::queue::presented();
    let mut window = WINDOW.lock().unwrap_or_else(|e| e.into_inner());
    let Some(w) = window.as_mut() else {
        // The first window starts every counter from zero, so entries made
        // before the first Present do not land in window 1's wrapper and
        // phase lines without their totals.
        for c in COUNTS.iter().chain(&ENTERED).chain(&PHASED) {
            c.swap(0, Relaxed);
        }
        PHASES.lock().unwrap_or_else(|e| e.into_inner()).clear();
        *window = Some(Window {
            n: 1,
            opened: Instant::now(),
            first_frame: frame,
        });
        return;
    };
    let secs = w.opened.elapsed().as_secs_f64();
    if secs < window_secs() as f64 {
        return;
    }
    let counts: [u64; KINDS] = std::array::from_fn(|i| COUNTS[i].swap(0, Relaxed));
    let entered: [u64; 16] = std::array::from_fn(|i| ENTERED[i].swap(0, Relaxed));
    let phased: [u64; 16] = std::array::from_fn(|i| PHASED[i].swap(0, Relaxed));
    let phases = std::mem::take(&mut *PHASES.lock().unwrap_or_else(|e| e.into_inner()));
    tracing::info!("{}", line(w.n, w.first_frame, frame, secs, &counts));
    let armed = ARMED.load(Relaxed);
    if armed != 0 {
        tracing::info!("{}", wrapper_line(w.n, armed, &entered, &counts));
        tracing::info!("{}", phase_kinds_line(w.n, &phases));
        tracing::info!("{}", phase_line(w.n, &entered, &phased, phases));
    }
    w.n += 1;
    w.opened = Instant::now();
    w.first_frame = frame;
}

fn line(n: u64, from: u64, to: u64, secs: f64, counts: &[u64; KINDS]) -> String {
    let frames = to.saturating_sub(from).max(1) as f64;
    let sum = |which: &[bool; KINDS]| {
        counts
            .iter()
            .zip(which)
            .filter(|(_, w)| **w)
            .map(|(c, _)| c)
            .sum::<u64>()
    };
    let mut out = format!("E25 probe: window {n} frames={from}..{to} secs={secs:.1}");
    for (name, c) in NAMES.iter().zip(counts) {
        out.push_str(&format!(" {name}={c}"));
    }
    out.push_str(&format!(
        " draws_per_frame={:.1} dispatches_per_frame={:.1}",
        sum(&DRAWS) as f64 / frames,
        sum(&DISPATCHES) as f64 / frames
    ));
    out
}

fn wrapper_line(n: u64, armed: u64, entered: &[u64; 16], counts: &[u64; KINDS]) -> String {
    let total = |which: &[bool; KINDS]| {
        counts
            .iter()
            .zip(which)
            .filter(|(_, w)| **w)
            .map(|(c, _)| *c)
            .sum::<u64>()
    };
    let wrapped = |which: &[bool; KINDS]| {
        WRAPPERS
            .iter()
            .zip(entered)
            .filter(|((_, k), _)| which[*k as usize])
            .map(|(_, c)| *c)
            .sum::<u64>()
    };
    let pct = |a: u64, b: u64| {
        if b == 0 {
            0.0
        } else {
            100.0 * a as f64 / b as f64
        }
    };
    let mut out = format!(
        "E25 wrappers: window {n} armed={}/{}",
        armed.count_ones(),
        WRAPPERS.len()
    );
    for (i, ((name, _), c)) in WRAPPERS.iter().zip(entered).enumerate() {
        if armed & (1 << i) != 0 {
            out.push_str(&format!(" {name}={c}"));
        } else {
            out.push_str(&format!(" {name}=unarmed"));
        }
    }
    out.push_str(&format!(
        " draws_covered={:.1}% dispatches_covered={:.1}%",
        pct(wrapped(&DRAWS), total(&DRAWS)),
        pct(wrapped(&DISPATCHES), total(&DISPATCHES))
    ));
    out
}

/// The share of the wrappers' entries whose render phase was known at the
/// call, per wrapper that was entered, and the sampled phases (one entry in
/// [`SAMPLE`]), most seen first.
fn phase_line(
    n: u64,
    entered: &[u64; 16],
    phased: &[u64; 16],
    phases: Vec<(Option<&'static str>, [u64; 16])>,
) -> String {
    let mut phases: Vec<(Option<&'static str>, u64)> = phases
        .into_iter()
        .map(|(p, n)| (p, n.iter().sum()))
        .collect();
    let share = |a: u64, b: u64| {
        if b == 0 {
            0.0
        } else {
            100.0 * a as f64 / b as f64
        }
    };
    let (all, known) = (entered.iter().sum::<u64>(), phased.iter().sum::<u64>());
    let mut out = format!("E25 phases: window {n} known={:.1}%", share(known, all));
    for (i, (name, _)) in WRAPPERS.iter().enumerate() {
        if entered[i] != 0 {
            out.push_str(&format!(" {name}={:.1}%", share(phased[i], entered[i])));
        }
    }
    phases.sort_by(|a, b| b.1.cmp(&a.1));
    let sampled = phases.iter().map(|p| p.1).sum::<u64>();
    out.push_str(&format!(" sampled={sampled} distinct={}", phases.len()));
    for (p, c) in phases.iter().take(12) {
        out.push_str(&format!(" [{}]={c}", p.unwrap_or("none")));
    }
    out
}

/// Every sampled phase, the most sampled first, with the wrappers its
/// samples came from: `[phase]=total wrapper:count ...`.
fn phase_kinds_line(n: u64, phases: &[(Option<&'static str>, [u64; 16])]) -> String {
    let mut rows: Vec<_> = phases
        .iter()
        .map(|(p, c)| (*p, c.iter().sum::<u64>(), c))
        .collect();
    rows.sort_by(|a, b| b.1.cmp(&a.1));
    let mut out = format!("E25 phase kinds: window {n}");
    for (p, total, c) in rows {
        out.push_str(&format!(" [{}]={total}", p.unwrap_or("none")));
        for (i, k) in c.iter().enumerate() {
            if *k != 0 {
                out.push_str(&format!(" {}:{k}", WRAPPERS[i].0));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switch_is_on_only_for_one() {
        assert!(!switch_is_on(None));
        assert!(!switch_is_on(Some(OsStr::new(""))));
        assert!(!switch_is_on(Some(OsStr::new("0"))));
        assert!(!switch_is_on(Some(OsStr::new("true"))));
        assert!(switch_is_on(Some(OsStr::new("1"))));
    }

    #[test]
    fn window_defaults_to_thirty_seconds() {
        assert_eq!(secs_of(None), 30);
        assert_eq!(secs_of(Some("0")), 30);
        assert_eq!(secs_of(Some("x")), 30);
        assert_eq!(secs_of(Some(" 120 ")), 120);
    }

    #[test]
    fn indirect_kinds_follow_the_signature() {
        assert_eq!(indirect_kind(Some(0)), Kind::IndirectDraw);
        assert_eq!(indirect_kind(Some(1)), Kind::IndirectIndexed);
        assert_eq!(indirect_kind(Some(2)), Kind::IndirectDispatch);
        assert_eq!(indirect_kind(Some(105)), Kind::IndirectDispatch);
        assert_eq!(indirect_kind(Some(10)), Kind::IndirectMesh);
        assert_eq!(indirect_kind(Some(5)), Kind::IndirectOther);
        assert_eq!(indirect_kind(None), Kind::IndirectOther);
    }

    #[test]
    fn a_line_names_every_kind_and_splits_draws_from_dispatches() {
        let counts = [10, 20, 30, 40, 1, 2, 3, 4, 5];
        let text = line(2, 100, 110, 30.0, &counts);
        for name in NAMES {
            assert!(
                text.contains(&format!(" {name}=")),
                "{name} missing: {text}"
            );
        }
        // Draws: 10 + 20 + 30 + 1 + 2 + 3 = 66 over 10 frames; dispatches: 40 + 4.
        assert!(
            text.ends_with("draws_per_frame=6.6 dispatches_per_frame=4.4"),
            "{text}"
        );
    }

    #[test]
    fn the_wrapper_line_sets_entries_against_the_totals() {
        // Totals: 66 draws, 44 dispatches (as above).
        let counts = [10, 20, 30, 40, 1, 2, 3, 4, 5];
        let mut entered = [0u64; 16];
        entered[0] = 10; // gfx_draw
        entered[14] = 23; // gfx_execute_indirect_v9 (mesh, indirect)
        entered[3] = 22; // gfx_dispatch
        let text = wrapper_line(3, 0b0100_0000_0000_1001, &entered, &counts);
        assert!(
            text.starts_with("E25 wrappers: window 3 armed=3/16 gfx_draw=10 "),
            "{text}"
        );
        assert!(text.contains(" gfx_draw_indexed=unarmed "), "{text}");
        assert!(
            text.ends_with("draws_covered=50.0% dispatches_covered=50.0%"),
            "{text}"
        );
    }

    #[test]
    fn the_phase_line_gives_the_known_share_and_the_most_seen_phases() {
        let mut entered = [0u64; 16];
        let mut phased = [0u64; 16];
        entered[0] = 10;
        phased[0] = 5;
        entered[3] = 30;
        phased[3] = 30;
        let at = |pairs: &[(usize, u64)]| {
            let mut n = [0u64; 16];
            for &(i, k) in pairs {
                n[i] = k;
            }
            n
        };
        let phases = vec![
            (None, at(&[(0, 1)])),
            (Some("phase 1: lighting"), at(&[(0, 2), (3, 1)])),
        ];
        let text = phase_line(1, &entered, &phased, phases.clone());
        assert!(
            text.starts_with(
                "E25 phases: window 1 known=87.5% gfx_draw=50.0% gfx_dispatch=100.0% "
            ),
            "{text}"
        );
        assert!(
            text.ends_with("sampled=4 distinct=2 [phase 1: lighting]=3 [none]=1"),
            "{text}"
        );
        let kinds = phase_kinds_line(1, &phases);
        assert_eq!(
            kinds,
            "E25 phase kinds: window 1 [phase 1: lighting]=3 gfx_draw:2 gfx_dispatch:1 [none]=1 gfx_draw:1"
        );
    }

    #[test]
    fn every_kind_of_wrapper_is_a_draw_or_a_dispatch() {
        for (name, kind) in WRAPPERS {
            let k = kind as usize;
            assert!(DRAWS[k] ^ DISPATCHES[k], "{name}");
        }
    }
}
