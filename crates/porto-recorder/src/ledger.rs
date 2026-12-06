//! The coverage ledger: the commands with no native path (piece P12, part of N6; porto#480).
//!
//! One counter per recording path and context class, for the work recorded natively and
//! for the work handed back to the fallback (spec section 4.1). The list adds to it as it
//! records, and [`CoverageLedger::line`] writes the one line the run logs and N8 reads.

use std::collections::BTreeMap;
use std::fmt;

/// Which kind of context records the list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ContextClass {
    Graphics,
    Compute,
}

impl ContextClass {
    /// The two classes, in the order the ledger prints them.
    pub const ALL: [Self; 2] = [Self::Graphics, Self::Compute];

    /// The name the ledger line prints.
    pub fn name(self) -> &'static str {
        match self {
            Self::Graphics => "graphics",
            Self::Compute => "compute",
        }
    }
}

impl fmt::Display for ContextClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// The recording paths of spec section 4.3, plus the list lifecycle.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RecordingPath {
    GraphicsStateFlush,
    GraphicsRootFlush,
    ComputeFlushOnGraphics,
    ComputeFlushOnCompute,
    Draws,
    Dispatch,
    ExecuteIndirect,
    Clears,
    Copies,
    Queries,
    PendingBarriers,
    ShadingRate,
    PipelineSync,
    GpuWaitAndStamp,
    DrawCallback,
    PreRecordedList,
    ListLifecycle,
}

impl RecordingPath {
    /// Every path, in the order the ledger prints them.
    pub const ALL: [Self; 17] = [
        Self::GraphicsStateFlush,
        Self::GraphicsRootFlush,
        Self::ComputeFlushOnGraphics,
        Self::ComputeFlushOnCompute,
        Self::Draws,
        Self::Dispatch,
        Self::ExecuteIndirect,
        Self::Clears,
        Self::Copies,
        Self::Queries,
        Self::PendingBarriers,
        Self::ShadingRate,
        Self::PipelineSync,
        Self::GpuWaitAndStamp,
        Self::DrawCallback,
        Self::PreRecordedList,
        Self::ListLifecycle,
    ];

    /// The name the ledger line prints.
    pub fn name(self) -> &'static str {
        match self {
            Self::GraphicsStateFlush => "graphics-state-flush",
            Self::GraphicsRootFlush => "graphics-root-flush",
            Self::ComputeFlushOnGraphics => "compute-flush-on-graphics",
            Self::ComputeFlushOnCompute => "compute-flush-on-compute",
            Self::Draws => "draws",
            Self::Dispatch => "dispatch",
            Self::ExecuteIndirect => "execute-indirect",
            Self::Clears => "clears",
            Self::Copies => "copies",
            Self::Queries => "queries",
            Self::PendingBarriers => "pending-barriers",
            Self::ShadingRate => "shading-rate",
            Self::PipelineSync => "pipeline-sync",
            Self::GpuWaitAndStamp => "gpu-wait-and-stamp",
            Self::DrawCallback => "draw-callback",
            Self::PreRecordedList => "pre-recorded-list",
            Self::ListLifecycle => "list-lifecycle",
        }
    }

    /// The byte that carries this path in a command stream.
    pub fn code(self) -> u8 {
        match self {
            Self::GraphicsStateFlush => 0,
            Self::GraphicsRootFlush => 1,
            Self::ComputeFlushOnGraphics => 2,
            Self::ComputeFlushOnCompute => 3,
            Self::Draws => 4,
            Self::Dispatch => 5,
            Self::ExecuteIndirect => 6,
            Self::Clears => 7,
            Self::Copies => 8,
            Self::Queries => 9,
            Self::PendingBarriers => 10,
            Self::ShadingRate => 11,
            Self::PipelineSync => 12,
            Self::GpuWaitAndStamp => 13,
            Self::DrawCallback => 14,
            Self::PreRecordedList => 15,
            Self::ListLifecycle => 16,
        }
    }

    /// `None` if the code is not one of [`RecordingPath::ALL`].
    pub fn from_code(code: u8) -> Option<Self> {
        Self::ALL.get(usize::from(code)).copied()
    }
}

impl fmt::Display for RecordingPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// The counters of one path and one context class.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// Commands that reached the recorder.
    pub native: u64,
    /// Events that handed a path to the fallback: a stop point or a recorder refusal. This
    /// counts the event, not the commands the abandoned list would have carried.
    pub fallback: u64,
    /// The part of `fallback` that stopped the list because the path has no native path.
    pub no_native_path: u64,
}

impl Counts {
    fn add(self, other: Self) -> Self {
        Self {
            native: self.native + other.native,
            fallback: self.fallback + other.fallback,
            no_native_path: self.no_native_path + other.no_native_path,
        }
    }
}

/// The coverage ledger of one session.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CoverageLedger {
    counts: BTreeMap<(RecordingPath, ContextClass), Counts>,
    skipped_draws: BTreeMap<ContextClass, u64>,
}

impl CoverageLedger {
    /// An empty ledger.
    pub fn new() -> Self {
        Self::default()
    }

    /// Add another ledger's counters into this one. Merge each source ledger once: `merge`
    /// adds the counters and does not drain them.
    pub fn merge(&mut self, other: &Self) {
        for (key, counts) in &other.counts {
            let entry = self.counts.entry(*key).or_default();
            entry.native += counts.native;
            entry.fallback += counts.fallback;
            entry.no_native_path += counts.no_native_path;
        }
        for (class, count) in &other.skipped_draws {
            *self.skipped_draws.entry(*class).or_default() += count;
        }
    }

    fn counts_mut(&mut self, path: RecordingPath, class: ContextClass) -> &mut Counts {
        self.counts.entry((path, class)).or_default()
    }

    /// A command reached the recorder and was recorded. State sent again after a split is a
    /// new host call and counts again.
    pub fn record_native(&mut self, path: RecordingPath, class: ContextClass) {
        self.counts_mut(path, class).native += 1;
    }

    /// An event handed a path to the fallback: a refusal or a closed list that failed.
    pub fn hand_to_fallback(&mut self, path: RecordingPath, class: ContextClass) {
        self.counts_mut(path, class).fallback += 1;
    }

    /// A command with no native path stopped its list. It is both a fallback and a gap.
    pub fn no_native_path(&mut self, path: RecordingPath, class: ContextClass) {
        let counts = self.counts_mut(path, class);
        counts.fallback += 1;
        counts.no_native_path += 1;
    }

    /// A draw or dispatch was skipped because no pipeline was bound ("no pipeline, no draw").
    pub fn draw_without_pipeline(&mut self, class: ContextClass) {
        *self.skipped_draws.entry(class).or_default() += 1;
    }

    /// The counters of one path and class, zero when nothing happened there.
    pub fn counts(&self, path: RecordingPath, class: ContextClass) -> Counts {
        self.counts.get(&(path, class)).copied().unwrap_or_default()
    }

    /// The sum of every path and class.
    pub fn total(&self) -> Counts {
        self.counts
            .values()
            .copied()
            .fold(Counts::default(), Counts::add)
    }

    /// How many draws and dispatches were skipped for want of a pipeline, per class.
    pub fn skipped_draws(&self, class: ContextClass) -> u64 {
        self.skipped_draws.get(&class).copied().unwrap_or(0)
    }

    /// The one line the run logs: totals first, then every non-zero path and class.
    pub fn line(&self) -> String {
        let total = self.total();
        let skipped: u64 = self.skipped_draws.values().sum();
        let mut line = format!(
            "coverage native={} fallback={} no-native-path={} skipped-draws={skipped}",
            total.native, total.fallback, total.no_native_path
        );
        for path in RecordingPath::ALL {
            for class in ContextClass::ALL {
                let counts = self.counts(path, class);
                if counts == Counts::default() {
                    continue;
                }
                line.push_str(&format!(
                    " | {path}/{class} native={} fallback={} no-native-path={}",
                    counts.native, counts.fallback, counts.no_native_path
                ));
            }
        }
        line
    }
}

impl fmt::Display for CoverageLedger {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.line())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_and_classes_are_counted_apart() {
        let mut ledger = CoverageLedger::new();
        ledger.record_native(RecordingPath::GraphicsStateFlush, ContextClass::Graphics);
        ledger.record_native(RecordingPath::GraphicsStateFlush, ContextClass::Graphics);
        ledger.record_native(RecordingPath::GraphicsStateFlush, ContextClass::Compute);
        ledger.hand_to_fallback(RecordingPath::PendingBarriers, ContextClass::Graphics);
        ledger.draw_without_pipeline(ContextClass::Graphics);

        assert_eq!(
            ledger.counts(RecordingPath::GraphicsStateFlush, ContextClass::Graphics),
            Counts {
                native: 2,
                fallback: 0,
                no_native_path: 0
            }
        );
        assert_eq!(
            ledger.counts(RecordingPath::GraphicsStateFlush, ContextClass::Compute),
            Counts {
                native: 1,
                fallback: 0,
                no_native_path: 0
            }
        );
        assert_eq!(ledger.skipped_draws(ContextClass::Graphics), 1);
        assert_eq!(
            ledger.total(),
            Counts {
                native: 3,
                fallback: 1,
                no_native_path: 0
            }
        );
    }

    #[test]
    fn merging_ledgers_adds_their_counts() {
        let mut first = CoverageLedger::new();
        first.record_native(RecordingPath::Draws, ContextClass::Graphics);
        first.draw_without_pipeline(ContextClass::Graphics);
        let mut second = CoverageLedger::new();
        second.record_native(RecordingPath::Draws, ContextClass::Graphics);
        second.hand_to_fallback(RecordingPath::Copies, ContextClass::Compute);
        second.draw_without_pipeline(ContextClass::Graphics);
        first.merge(&second);
        assert_eq!(
            first
                .counts(RecordingPath::Draws, ContextClass::Graphics)
                .native,
            2
        );
        assert_eq!(
            first
                .counts(RecordingPath::Copies, ContextClass::Compute)
                .fallback,
            1
        );
        assert_eq!(first.skipped_draws(ContextClass::Graphics), 2);
    }

    #[test]
    fn a_missing_native_path_is_both_a_gap_and_a_fallback() {
        let mut ledger = CoverageLedger::new();
        ledger.no_native_path(RecordingPath::PipelineSync, ContextClass::Graphics);
        let counts = ledger.counts(RecordingPath::PipelineSync, ContextClass::Graphics);
        assert_eq!(counts.fallback, 1);
        assert_eq!(counts.no_native_path, 1);
    }

    #[test]
    fn the_line_lists_only_what_happened_in_ledger_order() {
        let mut ledger = CoverageLedger::new();
        ledger.no_native_path(RecordingPath::PendingBarriers, ContextClass::Graphics);
        ledger.record_native(RecordingPath::Draws, ContextClass::Graphics);
        ledger.record_native(RecordingPath::Copies, ContextClass::Compute);

        assert_eq!(
            ledger.line(),
            "coverage native=2 fallback=1 no-native-path=1 skipped-draws=0 \
             | draws/graphics native=1 fallback=0 no-native-path=0 \
             | copies/compute native=1 fallback=0 no-native-path=0 \
             | pending-barriers/graphics native=0 fallback=1 no-native-path=1"
        );
    }

    #[test]
    fn the_codes_are_a_bijection_over_the_paths() {
        for (index, path) in RecordingPath::ALL.iter().enumerate() {
            assert_eq!(usize::from(path.code()), index);
            assert_eq!(RecordingPath::from_code(path.code()), Some(*path));
        }
        assert_eq!(
            RecordingPath::from_code(RecordingPath::ALL.len() as u8),
            None
        );
    }
}
