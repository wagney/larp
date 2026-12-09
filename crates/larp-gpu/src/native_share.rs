//! porto: V41 (moesuito-dev/porto#744), `LARP_V41_NATIVE_ROW=1`, off by default.
//!
//! Porto's native share, for one row of the F9 performance panel (`overlay::perf`): how many
//! of the host's draws and dispatches a frame Porto's recorders put on a host list themselves,
//! out of all larp runs on the host. A display only: it changes nothing drawn.
//!
//! - **N**, per recorder: each recorder counts its recorded calls here with one line in its own
//!   per-list accounting ([`count!`]: `Dispatches::record` in `v21c_direct`, `Draws::record` in
//!   `v21d_direct`). A later recorder registers the same way, with its own name.
//! - **M**: `draw::drawn() + draw::dispatched()`, larp's own totals since the start. A recorded
//!   call is already in them (`v21c_hold_table` counts a dispatch, `v21d_hold_table` a draw), so
//!   N is never added to M again. A recorder whose calls bypass those counters would add them to
//!   M here, never in `draw.rs`; none does today.
//! - **The unit is one API call,** as larp's: an `ExecuteIndirect` counts once whatever its
//!   command count, a `DispatchMesh` as a draw.
//! - **Under V21b's comparator** (`LARP_V21B_COMPARE=1`) a compared call runs twice (larp's path,
//!   then the recorder) and both count in M: the row says `compare` instead of a share.
//!
//! Both figures are per title frame over the panel's last second: the panel samples them at
//! each refresh ([`row`]) with the title frames counted here ([`frame`]) and differences the
//! oldest sample of the last second against the newest.
//!
//! With the switch off: no row, nothing counted (each entry point is one cached load and a
//! branch), the panel as larp's.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// The switch: `1` shows the row and counts; anything else (or unset) does neither.
const SWITCH: &str = "LARP_V41_NATIVE_ROW";

/// The most recorders the table holds; a recorder past it is not counted (and says so once).
pub(crate) const SLOTS: usize = 8;

/// The samples the share is over: the panel refreshes every 250 ms, so five span its second.
const SAMPLES: usize = 5;
/// A sample older than this is dropped (the panel was hidden in between).
const MAX_AGE: Duration = Duration::from_millis(1500);

/// Whether the switch is on (read once).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| switch_is_on(std::env::var(SWITCH).ok().as_deref()))
}

fn switch_is_on(value: Option<&str>) -> bool {
    value.map(str::trim) == Some("1")
}

/// The recorders' table: a name and a count of recorded calls per slot.
pub(crate) struct Table {
    names: Mutex<[Option<&'static str>; SLOTS]>,
    calls: [AtomicU64; SLOTS],
}

impl Table {
    pub(crate) const fn new() -> Self {
        Table {
            names: Mutex::new([None; SLOTS]),
            calls: [const { AtomicU64::new(0) }; SLOTS],
        }
    }

    /// The slot of the recorder `name`: the one it had if it registered before, else the next
    /// free one; `None` when the table is full.
    pub(crate) fn register(&self, name: &'static str) -> Option<usize> {
        let mut names = self.names.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(at) = names.iter().position(|n| *n == Some(name)) {
            return Some(at);
        }
        let at = names.iter().position(Option::is_none)?;
        names[at] = Some(name);
        Some(at)
    }

    /// One recorded call in `slot`; nothing when `on` is false or the slot is out of range.
    #[inline]
    pub(crate) fn note(&self, on: bool, slot: usize) {
        if !on {
            return;
        }
        if let Some(calls) = self.calls.get(slot) {
            calls.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Each registered recorder's name and calls so far, in slot order.
    pub(crate) fn recorders(&self) -> Vec<(&'static str, u64)> {
        let names = self.names.lock().unwrap_or_else(|e| e.into_inner());
        names
            .iter()
            .zip(&self.calls)
            .filter_map(|(n, c)| n.map(|n| (n, c.load(Ordering::Relaxed))))
            .collect()
    }
}

static TABLE: Table = Table::new();
/// Title frames counted while the switch is on and the medium panel shows ([`frame`]).
static FRAMES: AtomicU64 = AtomicU64::new(0);

/// The slot of the recorder `name` in the process's table ([`Table::register`]).
pub(crate) fn register(name: &'static str) -> Option<usize> {
    let slot = TABLE.register(name);
    if slot.is_none() {
        tracing::warn!("V41 native share: no free slot for {name}; its calls are not counted");
    }
    slot
}

/// One recorded call by the recorder in `slot`: one relaxed add, after one cached load of the
/// switch; nothing with the switch off.
#[inline]
pub(crate) fn note(slot: usize) {
    TABLE.note(on(), slot);
}

/// One recorded call by the recorder `$name` (a string literal): registers it the first time
/// (with the switch on) and notes the call. The one line a recorder adds to its accounting:
/// `crate::native_share::count!("V21c"); // porto: V41 ...`.
macro_rules! count {
    ($name:literal) => {{
        if $crate::native_share::on() {
            static SLOT: ::std::sync::OnceLock<Option<usize>> = ::std::sync::OnceLock::new();
            if let Some(slot) = *SLOT.get_or_init(|| $crate::native_share::register($name)) {
                $crate::native_share::note(slot);
            }
        }
    }};
}
pub(crate) use count;

/// One of the title's frames at the medium panel (`overlay::perf`'s sampler); nothing with the
/// switch off.
#[inline]
pub(crate) fn frame() {
    if on() {
        FRAMES.fetch_add(1, Ordering::Relaxed);
    }
}

/// The counts at one moment, for the panel to difference.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Sample {
    /// Title frames counted so far ([`frame`]).
    pub(crate) frames: u64,
    /// M: every draw and dispatch larp ran on the host so far (recorded calls included).
    pub(crate) total: u64,
    /// N per recorder: its name and calls recorded so far, in slot order.
    pub(crate) recorders: Vec<(&'static str, u64)>,
}

/// N per recorder and M, now.
pub(crate) fn sample() -> Sample {
    Sample {
        frames: FRAMES.load(Ordering::Relaxed),
        total: crate::draw::drawn() + crate::draw::dispatched(),
        recorders: TABLE.recorders(),
    }
}

/// N and M per title frame between two samples.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PerFrame {
    /// N, all recorders together.
    pub(crate) native: f64,
    /// M.
    pub(crate) total: f64,
    /// N per recorder.
    pub(crate) recorders: Vec<(&'static str, f64)>,
}

/// The per-frame figures from `older` to `newer`; `None` when no frame came between them. A
/// recorder missing from `older` (it registered in between) started at zero.
pub(crate) fn per_frame(older: &Sample, newer: &Sample) -> Option<PerFrame> {
    let frames = newer.frames.checked_sub(older.frames).filter(|&f| f > 0)? as f64;
    let recorders: Vec<(&'static str, f64)> = newer
        .recorders
        .iter()
        .enumerate()
        .map(|(at, &(name, now))| {
            let then = older
                .recorders
                .get(at)
                .filter(|r| r.0 == name)
                .map_or(0, |r| r.1);
            (name, now.saturating_sub(then) as f64 / frames)
        })
        .collect();
    Some(PerFrame {
        native: recorders.iter().map(|r| r.1).sum(),
        total: newer.total.saturating_sub(older.total) as f64 / frames,
        recorders,
    })
}

/// A count a frame: one decimal under 100, whole above.
fn calls(n: f64) -> String {
    if n < 99.95 {
        format!("{n:.1}")
    } else {
        format!("{n:.0}")
    }
}

/// N's share of M, in percent with two decimals; `<0.01%` for a share that would round to
/// zero but is not, so one call in a few thousand never reads `0`.
pub(crate) fn share(native: f64, total: f64) -> String {
    if total <= 0.0 {
        return "-".to_owned();
    }
    let percent = native / total * 100.0;
    if native > 0.0 && percent < 0.005 {
        "<0.01%".to_owned()
    } else {
        format!("{percent:.2}%")
    }
}

/// The row's text: `N / M (x%)` (or `N / M compare` under V21b's comparator, where a compared
/// call counts twice in M), then each recorder's name and N.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Row {
    pub(crate) head: String,
    pub(crate) recorders: Vec<(&'static str, String)>,
}

pub(crate) fn text(figures: Option<&PerFrame>, compare: bool) -> Row {
    let Some(f) = figures else {
        return Row {
            head: "-".to_owned(),
            recorders: Vec::new(),
        };
    };
    let tail = if compare {
        "compare".to_owned()
    } else {
        format!("({})", share(f.native, f.total))
    };
    Row {
        head: format!("{} / {:.0} {tail}", calls(f.native), f.total),
        recorders: f
            .recorders
            .iter()
            .map(|&(name, n)| (name, calls(n)))
            .collect(),
    }
}

/// Keeps the samples of the last second, oldest first: `now`'s added, then the oldest dropped
/// while more than [`SAMPLES`] remain or it is older than [`MAX_AGE`] (one is always kept).
fn window(samples: &mut VecDeque<(Instant, Sample)>, now: Instant, sample: Sample) {
    samples.push_back((now, sample));
    while samples.len() > 1
        && (samples.len() > SAMPLES
            || samples
                .front()
                .is_some_and(|(at, _)| now.duration_since(*at) > MAX_AGE))
    {
        samples.pop_front();
    }
}

/// The row at a refresh of the medium panel: `None` with the switch off (no row).
pub(crate) fn row() -> Option<Row> {
    if !on() {
        return None;
    }
    static SAMPLED: Mutex<VecDeque<(Instant, Sample)>> = Mutex::new(VecDeque::new());
    let mut samples = SAMPLED.lock().unwrap_or_else(|e| e.into_inner());
    window(&mut samples, Instant::now(), sample());
    let figures = match (samples.front(), samples.back()) {
        (Some((_, older)), Some((_, newer))) => per_frame(older, newer),
        _ => None,
    };
    Some(text(figures.as_ref(), crate::v21b::on()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(frames: u64, total: u64, recorders: &[(&'static str, u64)]) -> Sample {
        Sample {
            frames,
            total,
            recorders: recorders.to_vec(),
        }
    }

    #[test]
    fn the_switch_is_on_only_for_one() {
        assert!(switch_is_on(Some("1")));
        assert!(switch_is_on(Some(" 1 ")));
        for off in [None, Some(""), Some("0"), Some("true"), Some("on")] {
            assert!(!switch_is_on(off), "{off:?}");
        }
    }

    #[test]
    fn the_counter_adds_per_slot_and_nothing_with_the_switch_off() {
        let t = Table::new();
        let c = t.register("V21c").unwrap();
        let d = t.register("V21d").unwrap();
        assert_ne!(c, d);
        t.note(true, c);
        t.note(true, c);
        t.note(true, d);
        t.note(false, c);
        t.note(false, d);
        t.note(true, SLOTS); // out of range: ignored
        assert_eq!(t.recorders(), vec![("V21c", 2), ("V21d", 1)]);
    }

    #[test]
    fn a_second_register_of_a_name_gets_the_same_slot_and_a_full_table_none() {
        let t = Table::new();
        let first = t.register("V21c");
        assert_eq!(first, Some(0));
        assert_eq!(t.register("V21d"), Some(1));
        assert_eq!(t.register("V21c"), first);
        const NAMES: [&str; SLOTS] = ["a", "b", "c", "d", "e", "f", "g", "h"];
        for name in &NAMES[2..] {
            assert!(t.register(name).is_some());
        }
        assert_eq!(t.register("V31"), None);
        assert_eq!(t.register("V21d"), Some(1));
        assert_eq!(t.recorders().len(), SLOTS);
    }

    #[test]
    fn per_frame_figures_are_the_difference_over_the_frames_between() {
        let older = at(100, 10_000, &[("V21c", 50), ("V21d", 7)]);
        let newer = at(160, 214_000, &[("V21c", 110), ("V21d", 7), ("V31", 120)]);
        let f = per_frame(&older, &newer).unwrap();
        assert_eq!(f.total, 3400.0);
        // V21d's counter did not move: 0; V31 registered in between: from 0.
        assert_eq!(
            f.recorders,
            vec![("V21c", 1.0), ("V21d", 0.0), ("V31", 2.0)]
        );
        assert_eq!(f.native, 3.0);
    }

    #[test]
    fn a_window_with_no_frame_has_no_figures_and_the_row_a_dash() {
        let s = at(100, 10_000, &[("V21c", 50)]);
        assert_eq!(per_frame(&s, &at(100, 20_000, &[("V21c", 60)])), None);
        assert_eq!(
            text(None, false),
            Row {
                head: "-".to_owned(),
                recorders: Vec::new()
            }
        );
    }

    #[test]
    fn one_call_in_four_thousand_reads_with_two_decimals_not_zero() {
        // 0.025 %: two decimals either way, never 0.
        assert!(matches!(share(1.0, 4000.0).as_str(), "0.02%" | "0.03%"));
        assert_eq!(share(1.0, 3412.0), "0.03%");
        assert_eq!(share(1.0, 40_000.0), "<0.01%");
        assert_eq!(share(0.0, 4000.0), "0.00%");
        assert_eq!(share(1.0, 0.0), "-");
        let f = PerFrame {
            native: 1.0,
            total: 3412.0,
            recorders: vec![("V21c", 1.0)],
        };
        let row = text(Some(&f), false);
        assert_eq!(row.head, "1.0 / 3412 (0.03%)");
        assert_eq!(row.recorders, vec![("V21c", "1.0".to_owned())]);
        assert!(row.head.len() <= 30 - "Porto ".len());
    }

    #[test]
    fn under_the_comparator_the_row_says_compare_instead_of_a_share() {
        let f = PerFrame {
            native: 2.0,
            total: 3402.0,
            recorders: vec![("V21c", 2.0)],
        };
        let row = text(Some(&f), true);
        assert_eq!(row.head, "2.0 / 3402 compare");
        assert!(!row.head.contains('%'));
    }

    #[test]
    fn the_window_keeps_the_last_second_and_drops_a_stale_sample() {
        let start = Instant::now();
        let mut w = VecDeque::new();
        for i in 0..8u64 {
            window(
                &mut w,
                start + Duration::from_millis(250 * i),
                at(i, i, &[]),
            );
        }
        assert_eq!(w.len(), SAMPLES);
        assert_eq!(w.front().unwrap().1.frames, 3);
        // Hidden for a minute: the old samples go, the new one stays alone.
        window(&mut w, start + Duration::from_secs(60), at(99, 99, &[]));
        assert_eq!(w.len(), 1);
        assert_eq!(w.front().unwrap().1.frames, 99);
    }
}
