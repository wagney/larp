//! Whether a list may be native, and why not (piece P27, part of N3; porto#509).
//!
//! The router asks one question when it acquires a list: may this list be native? The answer
//! is a permission, not a policy: [`Verdict::Native`] says the class is allowed to be native,
//! and P11's policy still chooses. [`Verdict::Fallback`] is a hard constraint and carries the
//! one reason that put the list there.
//!
//! Eligibility is per **context class**, because a list is empty at acquisition: the class's
//! required paths and state groups are known up front, and one missing path sends the whole
//! class to the fallback. A failure locks the class for the rest of the session, as the
//! failure rules require ([`command-recorder`](../../../docs/specs/command-recorder.md) §4.6).
//! Compute classes stay on the fallback until N10, and the five pre-recorded lists stay there
//! until N6/N8 verifies them.
//!
//! Graphics lists are judged per **family**, named by the caller with a [`FamilyId`] (piece
//! P44, porto#525): each family has its own required and proven capabilities, its own lock and
//! its own counts, so one gap or one failure no longer sends every graphics list to the
//! fallback. A family nobody declared goes to the fallback with its own reason. The class
//! methods act on [`FamilyId::DEFAULT`], so with one family the answers are the same as before.
//!
//! One [`Eligibility`] lives for one game session. It uses std only, has no graphics API type
//! and stores nothing from the game.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// A context class: graphics or compute.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ContextClass {
    Graphics,
    Compute,
}

impl ContextClass {
    /// Every class, in line order.
    pub const ALL: [Self; 2] = [Self::Graphics, Self::Compute];

    /// The name the line prints.
    pub fn name(self) -> &'static str {
        match self {
            Self::Graphics => "graphics",
            Self::Compute => "compute",
        }
    }

    fn index(self) -> usize {
        match self {
            Self::Graphics => 0,
            Self::Compute => 1,
        }
    }
}

/// What kind of list is being acquired.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ListKind {
    /// A list the game acquires for one submission.
    Acquired,
    /// One of the five lists the game records once at init and submits again.
    PreRecorded,
}

/// A path the recorder can take over. The names follow the coverage table; the rectangle
/// list is the one §4.7 path here, and the pre-recorded lists are a [`ListKind`], not a path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Path {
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
    ShadingRate,
    PendingBarriers,
    PipelineSync,
    GpuWaitAndStamp,
    DrawCallback,
    RectangleTopology,
}

impl Path {
    /// Every path, in the order a missing one is reported.
    pub const ALL: [Self; 16] = [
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
        Self::ShadingRate,
        Self::PendingBarriers,
        Self::PipelineSync,
        Self::GpuWaitAndStamp,
        Self::DrawCallback,
        Self::RectangleTopology,
    ];

    /// The name the line and the reason print.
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
            Self::ShadingRate => "shading-rate",
            Self::PendingBarriers => "pending-barriers",
            Self::PipelineSync => "pipeline-sync",
            Self::GpuWaitAndStamp => "gpu-wait-and-stamp",
            Self::DrawCallback => "draw-callback",
            Self::RectangleTopology => "rectangle-topology",
        }
    }
}

/// A state group the engine flushes, as E2 names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum StateGroup {
    RenderTargets,
    PipelineAndRoot,
    InputAssembly,
    ComputeFlush,
    RemainingGraphicsState,
    ViewportAndScissor,
}

impl StateGroup {
    /// Every group, in the order a missing one is reported.
    pub const ALL: [Self; 6] = [
        Self::RenderTargets,
        Self::PipelineAndRoot,
        Self::InputAssembly,
        Self::ComputeFlush,
        Self::RemainingGraphicsState,
        Self::ViewportAndScissor,
    ];

    /// The name the line and the reason print.
    pub fn name(self) -> &'static str {
        match self {
            Self::RenderTargets => "render-targets",
            Self::PipelineAndRoot => "pipeline-and-root",
            Self::InputAssembly => "input-assembly",
            Self::ComputeFlush => "compute-flush",
            Self::RemainingGraphicsState => "remaining-graphics-state",
            Self::ViewportAndScissor => "viewport-and-scissor",
        }
    }
}

/// One capability a class may need: a whole path, or a state group.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Capability {
    /// A path outside the state flush.
    Path(Path),
    /// A state group inside the flush.
    Group(StateGroup),
}

/// Why a class lost the native path at runtime.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Failure {
    /// A host or recorder call failed.
    HostError,
    /// An unexpected platform BVH builder library entry ran on a native graphics list.
    LibraryEntry,
    /// A path the class uses has no native recording.
    CoverageMiss(Path),
    /// The oracle marked a dirty group divergent.
    DivergentGroup(StateGroup),
    /// A resource could not be named through the address map.
    UnresolvedResource,
}

impl Failure {
    /// The name the line and the reason print.
    pub fn name(self) -> String {
        match self {
            Self::HostError => "host-error".into(),
            Self::LibraryEntry => "library-entry".into(),
            Self::CoverageMiss(path) => format!("coverage-miss({})", path.name()),
            Self::DivergentGroup(group) => format!("divergent-group({})", group.name()),
            Self::UnresolvedResource => "unresolved-resource".into(),
        }
    }
}

/// The one reason a verdict said no.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Reason {
    /// Every compute list stays on the fallback until N10.
    ComputeContext,
    /// A pre-recorded list stays on the fallback until N6/N8 verifies it.
    PreRecordedList,
    /// A required path is not proven for this class.
    MissingPath(Path),
    /// A required state group is not proven for this class.
    UnprovenGroup(StateGroup),
    /// A runtime failure locked the class, or the family, for the session.
    Locked(Failure),
    /// The list's graphics family was never declared (P44).
    UndeclaredFamily,
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ComputeContext => f.write_str("compute-context"),
            Self::PreRecordedList => f.write_str("pre-recorded-list"),
            Self::MissingPath(path) => write!(f, "missing-path({})", path.name()),
            Self::UnprovenGroup(group) => write!(f, "unproven-group({})", group.name()),
            Self::Locked(failure) => write!(f, "locked({})", failure.name()),
            Self::UndeclaredFamily => f.write_str("undeclared-family"),
        }
    }
}

/// The answer to one acquisition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// The class may be native; P11's policy still chooses.
    Native,
    /// The class must go to the fallback, for this one reason.
    Fallback(Reason),
}

impl Verdict {
    /// True for [`Verdict::Native`].
    pub fn is_native(self) -> bool {
        matches!(self, Self::Native)
    }
}

/// What a lock call did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockOutcome {
    /// This call set the first lock of the class or family.
    First,
    /// It was already locked; the first failure stays the cause.
    AlreadyLocked(Failure),
}

/// A family of graphics lists, named by the caller (piece P44, porto#525).
///
/// Each family has its own required and proven capabilities, its own lock and its own counts,
/// so one gap or one failure sends only its own family to the fallback. Which families the
/// game has is the caller's choice; this module does not decide it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FamilyId(u32);

impl FamilyId {
    /// The one graphics family the class methods ([`Eligibility::verdict`] and the others)
    /// act on. [`Eligibility::new`] declares it.
    pub const DEFAULT: Self = Self(0);

    /// A family with this number. `new(0)` is [`FamilyId::DEFAULT`].
    pub const fn new(id: u32) -> Self {
        Self(id)
    }

    /// The family's number, as the line prints it.
    pub const fn get(self) -> u32 {
        self.0
    }
}

/// What one class or family needs, has proven, and was told.
#[derive(Clone, Debug)]
struct Rules {
    required: BTreeSet<Capability>,
    proven: BTreeSet<Capability>,
    locked: Option<Failure>,
    native: u64,
    fallback: u64,
}

impl Rules {
    /// Every path and group required, nothing proven, no lock.
    fn new() -> Self {
        let mut required = BTreeSet::new();
        for path in Path::ALL {
            required.insert(Capability::Path(path));
        }
        for group in StateGroup::ALL {
            required.insert(Capability::Group(group));
        }
        Self {
            required,
            proven: BTreeSet::new(),
            locked: None,
            native: 0,
            fallback: 0,
        }
    }

    /// The first required capability that is not proven: groups first, then paths.
    fn first_gap(&self) -> Option<Reason> {
        let gap = |capability: Capability| {
            self.required.contains(&capability) && !self.proven.contains(&capability)
        };
        for group in StateGroup::ALL {
            if gap(Capability::Group(group)) {
                return Some(Reason::UnprovenGroup(group));
            }
        }
        for path in Path::ALL {
            if gap(Capability::Path(path)) {
                return Some(Reason::MissingPath(path));
            }
        }
        None
    }

    /// Set the first lock; a later failure does not replace it.
    fn lock(&mut self, failure: Failure) -> LockOutcome {
        match self.locked {
            Some(first) => LockOutcome::AlreadyLocked(first),
            None => {
                self.locked = Some(failure);
                LockOutcome::First
            }
        }
    }
}

/// The eligibility of both context classes, and of each graphics family, for one game session.
///
/// The default is conservative: every path and group is required, and nothing is proven. A
/// caller proves what N4 to N9 have verified, relaxes what a class or family does not use, and
/// locks it on the first runtime failure. Compute is always fallback, whatever is proven.
///
/// Graphics lists are judged per [`FamilyId`]. The class methods act on
/// [`FamilyId::DEFAULT`], so with one family they answer as before families existed. The class
/// counts are totals over every family.
///
/// Every method takes `&mut self`; call one `Eligibility` from one recording thread at a time,
/// or synchronize the calls outside it.
#[derive(Clone, Debug)]
pub struct Eligibility {
    compute: Rules,
    families: BTreeMap<FamilyId, Rules>,
    native: [u64; 2],
    fallback: [u64; 2],
    reasons: BTreeMap<(ContextClass, Reason), u64>,
    locks: u64,
    bvh_hits: u64,
}

impl Default for Eligibility {
    fn default() -> Self {
        Self::new()
    }
}

impl Eligibility {
    /// A new session: every path and group required, nothing proven, no locks, and one
    /// graphics family declared, [`FamilyId::DEFAULT`].
    pub fn new() -> Self {
        let mut families = BTreeMap::new();
        families.insert(FamilyId::DEFAULT, Rules::new());
        Self {
            compute: Rules::new(),
            families,
            native: [0, 0],
            fallback: [0, 0],
            reasons: BTreeMap::new(),
            locks: 0,
            bvh_hits: 0,
        }
    }

    /// Mark a capability supported on this class, or explicitly delegated at its own hook.
    /// On graphics it acts on [`FamilyId::DEFAULT`].
    pub fn prove(&mut self, class: ContextClass, capability: Capability) {
        self.class_rules(class).proven.insert(capability);
    }

    /// Stop requiring a capability for this class, because the class does not use it. On
    /// graphics it acts on [`FamilyId::DEFAULT`].
    pub fn relax(&mut self, class: ContextClass, capability: Capability) {
        self.class_rules(class).required.remove(&capability);
    }

    /// Ask whether a list of `kind` on `class` may be native. On graphics it asks for
    /// [`FamilyId::DEFAULT`]; see [`Eligibility::verdict_for_family`].
    pub fn verdict(&mut self, class: ContextClass, kind: ListKind) -> Verdict {
        self.verdict_for_family(class, kind, FamilyId::DEFAULT)
    }

    /// Lock a class on a runtime failure. The first cause stays, and there is no unlock. On
    /// graphics it locks [`FamilyId::DEFAULT`] only.
    pub fn lock(&mut self, class: ContextClass, failure: Failure) -> LockOutcome {
        match class {
            ContextClass::Graphics => self.lock_family(FamilyId::DEFAULT, failure),
            ContextClass::Compute => {
                let outcome = self.compute.lock(failure);
                self.count_lock(outcome)
            }
        }
    }

    /// An unexpected platform BVH builder library entry ran on a native graphics list of
    /// [`FamilyId::DEFAULT`]; see [`Eligibility::unexpected_library_entry_for_family`].
    ///
    /// Call this only for a graphics list: compute-context library entries are expected and
    /// must not be passed here.
    pub fn unexpected_library_entry(&mut self, class: ContextClass) -> LockOutcome {
        match class {
            ContextClass::Graphics => self.unexpected_library_entry_for_family(FamilyId::DEFAULT),
            ContextClass::Compute => {
                self.bvh_hits += 1;
                self.lock(class, Failure::LibraryEntry)
            }
        }
    }

    /// The class's first failure, if it is locked. On graphics, the lock of
    /// [`FamilyId::DEFAULT`]; see [`Eligibility::family_lock`] for the others.
    pub fn is_locked(&self, class: ContextClass) -> Option<Failure> {
        match class {
            ContextClass::Graphics => self.family_lock(FamilyId::DEFAULT),
            ContextClass::Compute => self.compute.locked,
        }
    }

    /// Declare a graphics family: every path and group required, nothing proven, no lock.
    /// Returns false, and changes nothing, when the family already exists.
    pub fn declare_family(&mut self, family: FamilyId) -> bool {
        if self.families.contains_key(&family) {
            return false;
        }
        self.families.insert(family, Rules::new());
        true
    }

    /// Mark a capability supported on this family. Returns false, and changes nothing, when
    /// nobody declared the family.
    pub fn prove_for_family(&mut self, family: FamilyId, capability: Capability) -> bool {
        match self.families.get_mut(&family) {
            Some(rules) => {
                rules.proven.insert(capability);
                true
            }
            None => false,
        }
    }

    /// Stop requiring a capability for this family, because its lists do not use it. Returns
    /// false, and changes nothing, when nobody declared the family.
    pub fn relax_for_family(&mut self, family: FamilyId, capability: Capability) -> bool {
        match self.families.get_mut(&family) {
            Some(rules) => {
                rules.required.remove(&capability);
                true
            }
            None => false,
        }
    }

    /// Ask whether a list of `kind` on `class`, in `family`, may be native.
    ///
    /// The answer is counted: a native verdict or exactly one fallback reason. The checks run
    /// in this order: compute, pre-recorded, a family nobody declared, the family's lock, its
    /// state groups, its paths. `family` is ignored on compute.
    pub fn verdict_for_family(
        &mut self,
        class: ContextClass,
        kind: ListKind,
        family: FamilyId,
    ) -> Verdict {
        if class == ContextClass::Compute {
            return self.fallback(class, Reason::ComputeContext);
        }
        let reason = if kind == ListKind::PreRecorded {
            Some(Reason::PreRecordedList)
        } else {
            match self.families.get(&family) {
                None => Some(Reason::UndeclaredFamily),
                Some(rules) => rules
                    .locked
                    .map(Reason::Locked)
                    .or_else(|| rules.first_gap()),
            }
        };
        let rules = self.families.get_mut(&family);
        match reason {
            Some(reason) => {
                if let Some(rules) = rules {
                    rules.fallback += 1;
                }
                self.fallback(class, reason)
            }
            None => {
                if let Some(rules) = rules {
                    rules.native += 1;
                }
                self.native[class.index()] += 1;
                Verdict::Native
            }
        }
    }

    /// Lock a graphics family on a runtime failure. The first cause stays, and there is no
    /// unlock. The other families keep their answer. A family nobody declared is declared by
    /// its lock, so a later [`Eligibility::declare_family`] keeps it locked.
    pub fn lock_family(&mut self, family: FamilyId, failure: Failure) -> LockOutcome {
        let outcome = self
            .families
            .entry(family)
            .or_insert_with(Rules::new)
            .lock(failure);
        self.count_lock(outcome)
    }

    /// An unexpected platform BVH builder library entry ran on a native graphics list of this
    /// family.
    ///
    /// The counter goes up on every entry; the lock keeps the first failure, and it locks this
    /// family only. The caller does the prefix commit and opens the fallback continuation.
    pub fn unexpected_library_entry_for_family(&mut self, family: FamilyId) -> LockOutcome {
        self.bvh_hits += 1;
        self.lock_family(family, Failure::LibraryEntry)
    }

    /// The family's first failure, if it is locked. `None` too when nobody declared it.
    pub fn family_lock(&self, family: FamilyId) -> Option<Failure> {
        self.families.get(&family).and_then(|rules| rules.locked)
    }

    /// Native verdicts for this family (0 when nobody declared it).
    pub fn family_native_count(&self, family: FamilyId) -> u64 {
        self.families.get(&family).map_or(0, |rules| rules.native)
    }

    /// Fallback verdicts for this family (0 when nobody declared it: those are counted on the
    /// class, under [`Reason::UndeclaredFamily`]).
    pub fn family_fallback_count(&self, family: FamilyId) -> u64 {
        self.families.get(&family).map_or(0, |rules| rules.fallback)
    }

    /// Native verdicts for this class; on graphics, over every family.
    pub fn native_count(&self, class: ContextClass) -> u64 {
        self.native[class.index()]
    }

    /// Fallback verdicts for this class; on graphics, over every family and for families
    /// nobody declared.
    pub fn fallback_count(&self, class: ContextClass) -> u64 {
        self.fallback[class.index()]
    }

    /// How often this reason was the one that sent a list to the fallback.
    pub fn reason_count(&self, class: ContextClass, reason: Reason) -> u64 {
        self.reasons.get(&(class, reason)).copied().unwrap_or(0)
    }

    /// The sum of every reason count, which equals the total fallback count.
    pub fn reason_total(&self) -> u64 {
        self.reasons.values().sum()
    }

    /// How many locks were set: the compute class and each graphics family count once.
    pub fn lock_count(&self) -> u64 {
        self.locks
    }

    /// Unexpected platform BVH builder library entries on native graphics lists.
    pub fn bvh_hits(&self) -> u64 {
        self.bvh_hits
    }

    /// One deterministic line with both classes, their counts and the fallback reasons. The
    /// graphics lock is [`FamilyId::DEFAULT`]'s. When more than that one family is declared,
    /// the line ends with each family's counts and lock.
    pub fn line(&self) -> String {
        let mut line = String::new();
        for class in ContextClass::ALL {
            if !line.is_empty() {
                line.push_str("; ");
            }
            let lock = match self.is_locked(class) {
                Some(failure) => failure.name(),
                None => "none".into(),
            };
            line.push_str(&format!(
                "{} native={} fallback={} lock={lock}",
                class.name(),
                self.native_count(class),
                self.fallback_count(class)
            ));
        }
        line.push_str(&format!("; bvh-unexpected-native-hit={}", self.bvh_hits));
        line.push_str("; fallback-reasons:");
        if self.reasons.is_empty() {
            line.push_str(" none");
        } else {
            for ((class, reason), count) in &self.reasons {
                line.push_str(&format!(" {}/{}={count}", class.name(), reason));
            }
        }
        if self.families.len() > 1 {
            line.push_str("; families:");
            for (family, rules) in &self.families {
                let lock = match rules.locked {
                    Some(failure) => failure.name(),
                    None => "none".into(),
                };
                line.push_str(&format!(
                    " {} native={} fallback={} lock={lock}",
                    family.get(),
                    rules.native,
                    rules.fallback
                ));
            }
        }
        line
    }

    fn class_rules(&mut self, class: ContextClass) -> &mut Rules {
        match class {
            ContextClass::Graphics => self
                .families
                .get_mut(&FamilyId::DEFAULT)
                .expect("new() declares the default family and nothing removes it"),
            ContextClass::Compute => &mut self.compute,
        }
    }

    fn count_lock(&mut self, outcome: LockOutcome) -> LockOutcome {
        if outcome == LockOutcome::First {
            self.locks += 1;
        }
        outcome
    }

    fn fallback(&mut self, class: ContextClass, reason: Reason) -> Verdict {
        self.fallback[class.index()] += 1;
        *self.reasons.entry((class, reason)).or_default() += 1;
        Verdict::Fallback(reason)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prove_all(eligibility: &mut Eligibility, class: ContextClass) {
        for path in Path::ALL {
            eligibility.prove(class, Capability::Path(path));
        }
        for group in StateGroup::ALL {
            eligibility.prove(class, Capability::Group(group));
        }
    }

    fn graphics() -> Eligibility {
        let mut eligibility = Eligibility::new();
        prove_all(&mut eligibility, ContextClass::Graphics);
        eligibility
    }

    #[test]
    fn a_missing_path_sends_the_whole_class_to_the_fallback() {
        for path in Path::ALL {
            let mut eligibility = Eligibility::new();
            for other in Path::ALL {
                if other != path {
                    eligibility.prove(ContextClass::Graphics, Capability::Path(other));
                }
            }
            for group in StateGroup::ALL {
                eligibility.prove(ContextClass::Graphics, Capability::Group(group));
            }
            assert_eq!(
                eligibility.verdict(ContextClass::Graphics, ListKind::Acquired),
                Verdict::Fallback(Reason::MissingPath(path))
            );
            eligibility.prove(ContextClass::Graphics, Capability::Path(path));
            assert_eq!(
                eligibility.verdict(ContextClass::Graphics, ListKind::Acquired),
                Verdict::Native
            );
        }
    }

    #[test]
    fn a_missing_group_sends_the_whole_class_to_the_fallback() {
        for group in StateGroup::ALL {
            let mut eligibility = Eligibility::new();
            for path in Path::ALL {
                eligibility.prove(ContextClass::Graphics, Capability::Path(path));
            }
            for other in StateGroup::ALL {
                if other != group {
                    eligibility.prove(ContextClass::Graphics, Capability::Group(other));
                }
            }
            assert_eq!(
                eligibility.verdict(ContextClass::Graphics, ListKind::Acquired),
                Verdict::Fallback(Reason::UnprovenGroup(group))
            );
        }
    }

    #[test]
    fn the_first_unproven_group_is_the_one_reason() {
        let mut eligibility = Eligibility::new();
        assert_eq!(
            eligibility.verdict(ContextClass::Graphics, ListKind::Acquired),
            Verdict::Fallback(Reason::UnprovenGroup(StateGroup::RenderTargets))
        );
        assert_eq!(eligibility.reason_total(), 1);
        assert_eq!(
            eligibility.reason_count(
                ContextClass::Graphics,
                Reason::UnprovenGroup(StateGroup::RenderTargets)
            ),
            1
        );
    }

    #[test]
    fn a_denied_class_stays_on_the_fallback_until_the_gap_is_proven() {
        let mut eligibility = Eligibility::new();
        for _ in 0..10 {
            assert!(matches!(
                eligibility.verdict(ContextClass::Graphics, ListKind::Acquired),
                Verdict::Fallback(_)
            ));
        }
        prove_all(&mut eligibility, ContextClass::Graphics);
        assert_eq!(
            eligibility.verdict(ContextClass::Graphics, ListKind::Acquired),
            Verdict::Native
        );
    }

    #[test]
    fn pre_recorded_lists_fall_back_without_locking_the_class() {
        let mut eligibility = graphics();
        assert_eq!(
            eligibility.verdict(ContextClass::Graphics, ListKind::PreRecorded),
            Verdict::Fallback(Reason::PreRecordedList)
        );
        assert_eq!(eligibility.is_locked(ContextClass::Graphics), None);
        assert_eq!(
            eligibility.verdict(ContextClass::Graphics, ListKind::Acquired),
            Verdict::Native
        );
    }

    #[test]
    fn compute_stays_on_the_fallback_even_when_everything_is_proven() {
        let mut eligibility = Eligibility::new();
        prove_all(&mut eligibility, ContextClass::Compute);
        for _ in 0..100 {
            assert_eq!(
                eligibility.verdict(ContextClass::Compute, ListKind::Acquired),
                Verdict::Fallback(Reason::ComputeContext)
            );
        }
        assert_eq!(eligibility.native_count(ContextClass::Compute), 0);
        assert_eq!(eligibility.fallback_count(ContextClass::Compute), 100);
    }

    #[test]
    fn compute_pre_recorded_is_still_a_compute_context() {
        let mut eligibility = Eligibility::new();
        prove_all(&mut eligibility, ContextClass::Compute);
        assert_eq!(
            eligibility.verdict(ContextClass::Compute, ListKind::PreRecorded),
            Verdict::Fallback(Reason::ComputeContext)
        );
    }

    #[test]
    fn the_first_failure_is_the_one_the_class_keeps() {
        let mut eligibility = graphics();
        assert_eq!(
            eligibility.lock(ContextClass::Graphics, Failure::HostError),
            LockOutcome::First
        );
        assert_eq!(
            eligibility.lock(ContextClass::Graphics, Failure::LibraryEntry),
            LockOutcome::AlreadyLocked(Failure::HostError)
        );
        assert_eq!(
            eligibility.is_locked(ContextClass::Graphics),
            Some(Failure::HostError)
        );
        assert_eq!(eligibility.lock_count(), 1);
        assert_eq!(
            eligibility.verdict(ContextClass::Graphics, ListKind::Acquired),
            Verdict::Fallback(Reason::Locked(Failure::HostError))
        );
    }

    #[test]
    fn a_new_session_is_not_locked() {
        let mut eligibility = Eligibility::new();
        eligibility.lock(ContextClass::Graphics, Failure::HostError);
        let mut fresh = Eligibility::new();
        assert_eq!(fresh.is_locked(ContextClass::Graphics), None);
        prove_all(&mut fresh, ContextClass::Graphics);
        assert_eq!(
            fresh.verdict(ContextClass::Graphics, ListKind::Acquired),
            Verdict::Native
        );
    }

    #[test]
    fn a_lock_on_graphics_does_not_lock_compute() {
        let mut eligibility = Eligibility::new();
        eligibility.lock(ContextClass::Graphics, Failure::HostError);
        assert_eq!(
            eligibility.verdict(ContextClass::Compute, ListKind::Acquired),
            Verdict::Fallback(Reason::ComputeContext)
        );
        assert_eq!(eligibility.is_locked(ContextClass::Compute), None);
    }

    #[test]
    fn the_bvh_hit_counts_every_entry_and_locks_once() {
        let mut eligibility = graphics();
        assert_eq!(
            eligibility.unexpected_library_entry(ContextClass::Graphics),
            LockOutcome::First
        );
        assert_eq!(
            eligibility.unexpected_library_entry(ContextClass::Graphics),
            LockOutcome::AlreadyLocked(Failure::LibraryEntry)
        );
        assert_eq!(eligibility.bvh_hits(), 2);
        assert_eq!(eligibility.lock_count(), 1);
        assert_eq!(
            eligibility.is_locked(ContextClass::Graphics),
            Some(Failure::LibraryEntry)
        );
    }

    #[test]
    fn a_coverage_miss_and_an_unresolved_resource_lock_the_class() {
        for failure in [
            Failure::CoverageMiss(Path::PendingBarriers),
            Failure::DivergentGroup(StateGroup::PipelineAndRoot),
            Failure::UnresolvedResource,
        ] {
            let mut eligibility = graphics();
            assert_eq!(
                eligibility.lock(ContextClass::Graphics, failure),
                LockOutcome::First
            );
            assert_eq!(
                eligibility.verdict(ContextClass::Graphics, ListKind::Acquired),
                Verdict::Fallback(Reason::Locked(failure))
            );
        }
    }

    #[test]
    fn every_no_has_exactly_one_reason_and_each_is_counted() {
        let mut eligibility = Eligibility::new();
        let mut calls = 0;
        for _ in 0..3 {
            eligibility.verdict(ContextClass::Graphics, ListKind::Acquired);
            calls += 1;
        }
        eligibility.verdict(ContextClass::Graphics, ListKind::PreRecorded);
        calls += 1;
        eligibility.lock(ContextClass::Graphics, Failure::HostError);
        eligibility.verdict(ContextClass::Graphics, ListKind::Acquired);
        calls += 1;
        prove_all(&mut eligibility, ContextClass::Graphics);
        eligibility.verdict(ContextClass::Graphics, ListKind::Acquired);
        calls += 1;
        eligibility.verdict(ContextClass::Compute, ListKind::Acquired);
        calls += 1;

        let fallback: u64 = ContextClass::ALL
            .into_iter()
            .map(|class| eligibility.fallback_count(class))
            .sum();
        let native: u64 = ContextClass::ALL
            .into_iter()
            .map(|class| eligibility.native_count(class))
            .sum();
        assert_eq!(native + fallback, calls);
        assert_eq!(eligibility.reason_total(), fallback);
    }

    #[test]
    fn relax_removes_a_requirement() {
        let mut eligibility = Eligibility::new();
        for group in StateGroup::ALL {
            if group != StateGroup::ViewportAndScissor {
                eligibility.prove(ContextClass::Graphics, Capability::Group(group));
            }
        }
        for path in Path::ALL {
            eligibility.prove(ContextClass::Graphics, Capability::Path(path));
        }
        assert_eq!(
            eligibility.verdict(ContextClass::Graphics, ListKind::Acquired),
            Verdict::Fallback(Reason::UnprovenGroup(StateGroup::ViewportAndScissor))
        );
        eligibility.relax(
            ContextClass::Graphics,
            Capability::Group(StateGroup::ViewportAndScissor),
        );
        assert_eq!(
            eligibility.verdict(ContextClass::Graphics, ListKind::Acquired),
            Verdict::Native
        );
    }

    #[test]
    fn pending_barriers_are_required_by_default() {
        let mut eligibility = Eligibility::new();
        for group in StateGroup::ALL {
            eligibility.prove(ContextClass::Graphics, Capability::Group(group));
        }
        for path in Path::ALL {
            if path != Path::PendingBarriers {
                eligibility.prove(ContextClass::Graphics, Capability::Path(path));
            }
        }
        assert_eq!(
            eligibility.verdict(ContextClass::Graphics, ListKind::Acquired),
            Verdict::Fallback(Reason::MissingPath(Path::PendingBarriers))
        );
    }

    #[test]
    fn the_line_is_deterministic_and_counts_reasons() {
        let mut eligibility = Eligibility::new();
        eligibility.verdict(ContextClass::Graphics, ListKind::Acquired);
        eligibility.verdict(ContextClass::Compute, ListKind::Acquired);
        let line = eligibility.line();
        assert!(line.starts_with("graphics native=0 fallback=1 lock=none"));
        assert!(line.contains("compute native=0 fallback=1 lock=none"));
        assert!(line.contains("bvh-unexpected-native-hit=0"));
        assert!(line.contains("graphics/unproven-group(render-targets)=1"));
        assert!(line.contains("compute/compute-context=1"));
        assert_eq!(line, eligibility.line());
    }

    #[test]
    fn pre_recorded_takes_precedence_over_a_lock() {
        let mut eligibility = graphics();
        eligibility.lock(ContextClass::Graphics, Failure::HostError);
        assert_eq!(
            eligibility.verdict(ContextClass::Graphics, ListKind::PreRecorded),
            Verdict::Fallback(Reason::PreRecordedList)
        );
        assert_eq!(
            eligibility.verdict(ContextClass::Graphics, ListKind::Acquired),
            Verdict::Fallback(Reason::Locked(Failure::HostError))
        );
    }

    #[test]
    fn compute_takes_precedence_over_a_lock() {
        let mut eligibility = Eligibility::new();
        eligibility.lock(ContextClass::Compute, Failure::HostError);
        assert_eq!(
            eligibility.verdict(ContextClass::Compute, ListKind::Acquired),
            Verdict::Fallback(Reason::ComputeContext)
        );
        assert_eq!(
            eligibility.is_locked(ContextClass::Compute),
            Some(Failure::HostError)
        );
        eligibility.lock(ContextClass::Graphics, Failure::LibraryEntry);
        assert_eq!(
            eligibility.verdict(ContextClass::Graphics, ListKind::Acquired),
            Verdict::Fallback(Reason::Locked(Failure::LibraryEntry))
        );
        assert_eq!(eligibility.lock_count(), 2);
        let line = eligibility.line();
        assert!(line.contains("compute native=0 fallback=1 lock=host-error"));
        assert!(line.contains("graphics native=0 fallback=1 lock=library-entry"));
    }

    #[test]
    fn missing_paths_are_reported_in_a_fixed_order() {
        let mut eligibility = Eligibility::new();
        for group in StateGroup::ALL {
            eligibility.prove(ContextClass::Graphics, Capability::Group(group));
        }
        assert_eq!(
            eligibility.verdict(ContextClass::Graphics, ListKind::Acquired),
            Verdict::Fallback(Reason::MissingPath(Path::GraphicsStateFlush))
        );
    }

    #[test]
    fn the_line_names_a_lock() {
        let mut eligibility = graphics();
        eligibility.lock(ContextClass::Graphics, Failure::HostError);
        let line = eligibility.line();
        assert!(line.contains("graphics native=0 fallback=0 lock=host-error"));
        assert!(line.contains("compute native=0 fallback=0 lock=none"));
    }

    // P44 (porto#525): families of graphics lists.

    const SHADOWS: FamilyId = FamilyId::new(1);
    const INTERFACE: FamilyId = FamilyId::new(2);

    fn prove_family(eligibility: &mut Eligibility, family: FamilyId) {
        for path in Path::ALL {
            assert!(eligibility.prove_for_family(family, Capability::Path(path)));
        }
        for group in StateGroup::ALL {
            assert!(eligibility.prove_for_family(family, Capability::Group(group)));
        }
    }

    fn acquire(eligibility: &mut Eligibility, family: FamilyId) -> Verdict {
        eligibility.verdict_for_family(ContextClass::Graphics, ListKind::Acquired, family)
    }

    #[test]
    fn two_families_get_their_own_answer() {
        let mut eligibility = Eligibility::new();
        assert!(eligibility.declare_family(SHADOWS));
        assert!(eligibility.declare_family(INTERFACE));
        prove_family(&mut eligibility, SHADOWS);
        for path in Path::ALL {
            if path != Path::RectangleTopology {
                eligibility.prove_for_family(INTERFACE, Capability::Path(path));
            }
        }
        for group in StateGroup::ALL {
            eligibility.prove_for_family(INTERFACE, Capability::Group(group));
        }
        assert_eq!(acquire(&mut eligibility, SHADOWS), Verdict::Native);
        assert_eq!(
            acquire(&mut eligibility, INTERFACE),
            Verdict::Fallback(Reason::MissingPath(Path::RectangleTopology))
        );
        assert_eq!(eligibility.family_native_count(SHADOWS), 1);
        assert_eq!(eligibility.family_fallback_count(INTERFACE), 1);
        assert_eq!(eligibility.native_count(ContextClass::Graphics), 1);
        assert_eq!(eligibility.fallback_count(ContextClass::Graphics), 1);
    }

    #[test]
    fn a_failure_in_one_family_leaves_the_other_native() {
        let mut eligibility = Eligibility::new();
        for family in [SHADOWS, INTERFACE] {
            eligibility.declare_family(family);
            prove_family(&mut eligibility, family);
        }
        assert_eq!(
            eligibility.unexpected_library_entry_for_family(SHADOWS),
            LockOutcome::First
        );
        assert_eq!(
            eligibility.lock_family(SHADOWS, Failure::HostError),
            LockOutcome::AlreadyLocked(Failure::LibraryEntry)
        );
        assert_eq!(
            acquire(&mut eligibility, SHADOWS),
            Verdict::Fallback(Reason::Locked(Failure::LibraryEntry))
        );
        assert_eq!(acquire(&mut eligibility, INTERFACE), Verdict::Native);
        assert_eq!(
            eligibility.family_lock(SHADOWS),
            Some(Failure::LibraryEntry)
        );
        assert_eq!(eligibility.family_lock(INTERFACE), None);
        assert_eq!(eligibility.is_locked(ContextClass::Graphics), None);
        assert_eq!(eligibility.lock_count(), 1);
        assert_eq!(eligibility.bvh_hits(), 1);
    }

    #[test]
    fn a_family_without_barriers_is_native_while_another_waits_for_n7() {
        let mut eligibility = Eligibility::new();
        for family in [SHADOWS, INTERFACE] {
            eligibility.declare_family(family);
            for path in Path::ALL {
                if path != Path::PendingBarriers {
                    eligibility.prove_for_family(family, Capability::Path(path));
                }
            }
            for group in StateGroup::ALL {
                eligibility.prove_for_family(family, Capability::Group(group));
            }
        }
        assert!(eligibility.relax_for_family(INTERFACE, Capability::Path(Path::PendingBarriers)));
        assert_eq!(acquire(&mut eligibility, INTERFACE), Verdict::Native);
        assert_eq!(
            acquire(&mut eligibility, SHADOWS),
            Verdict::Fallback(Reason::MissingPath(Path::PendingBarriers))
        );
    }

    #[test]
    fn compute_and_pre_recorded_stay_on_the_fallback_in_any_family() {
        let mut eligibility = Eligibility::new();
        eligibility.declare_family(SHADOWS);
        prove_family(&mut eligibility, SHADOWS);
        prove_all(&mut eligibility, ContextClass::Compute);
        assert_eq!(
            eligibility.verdict_for_family(ContextClass::Compute, ListKind::Acquired, SHADOWS),
            Verdict::Fallback(Reason::ComputeContext)
        );
        assert_eq!(
            eligibility.verdict_for_family(ContextClass::Graphics, ListKind::PreRecorded, SHADOWS),
            Verdict::Fallback(Reason::PreRecordedList)
        );
        assert_eq!(
            eligibility.verdict_for_family(
                ContextClass::Graphics,
                ListKind::PreRecorded,
                INTERFACE
            ),
            Verdict::Fallback(Reason::PreRecordedList)
        );
        assert_eq!(acquire(&mut eligibility, SHADOWS), Verdict::Native);
    }

    #[test]
    fn a_family_nobody_declared_goes_to_the_fallback() {
        let mut eligibility = graphics();
        assert!(!eligibility.prove_for_family(SHADOWS, Capability::Path(Path::Draws)));
        assert!(!eligibility.relax_for_family(SHADOWS, Capability::Path(Path::Draws)));
        assert_eq!(
            acquire(&mut eligibility, SHADOWS),
            Verdict::Fallback(Reason::UndeclaredFamily)
        );
        assert_eq!(eligibility.family_fallback_count(SHADOWS), 0);
        assert_eq!(
            eligibility.reason_count(ContextClass::Graphics, Reason::UndeclaredFamily),
            1
        );
        assert_eq!(
            acquire(&mut eligibility, FamilyId::DEFAULT),
            Verdict::Native
        );
        assert!(eligibility.line().contains("graphics/undeclared-family=1"));
    }

    #[test]
    fn declaring_again_keeps_proofs_and_a_lock() {
        let mut eligibility = Eligibility::new();
        assert!(!eligibility.declare_family(FamilyId::DEFAULT));
        assert_eq!(FamilyId::new(0), FamilyId::DEFAULT);
        eligibility.lock_family(SHADOWS, Failure::UnresolvedResource);
        assert!(!eligibility.declare_family(SHADOWS));
        prove_family(&mut eligibility, SHADOWS);
        assert_eq!(
            acquire(&mut eligibility, SHADOWS),
            Verdict::Fallback(Reason::Locked(Failure::UnresolvedResource))
        );
        eligibility.declare_family(INTERFACE);
        prove_family(&mut eligibility, INTERFACE);
        assert!(!eligibility.declare_family(INTERFACE));
        assert_eq!(acquire(&mut eligibility, INTERFACE), Verdict::Native);
    }

    #[test]
    fn the_class_methods_are_the_default_family() {
        let mut eligibility = Eligibility::new();
        prove_family(&mut eligibility, FamilyId::DEFAULT);
        assert_eq!(
            eligibility.verdict(ContextClass::Graphics, ListKind::Acquired),
            Verdict::Native
        );
        eligibility.lock(ContextClass::Graphics, Failure::HostError);
        assert_eq!(
            eligibility.family_lock(FamilyId::DEFAULT),
            Some(Failure::HostError)
        );
        assert_eq!(eligibility.family_native_count(FamilyId::DEFAULT), 1);
    }

    #[test]
    fn the_line_lists_families_only_when_there_are_more_than_one() {
        let mut eligibility = graphics();
        acquire(&mut eligibility, FamilyId::DEFAULT);
        let one = eligibility.line();
        assert!(!one.contains("families:"));
        eligibility.declare_family(INTERFACE);
        acquire(&mut eligibility, INTERFACE);
        eligibility.lock_family(INTERFACE, Failure::HostError);
        let line = eligibility.line();
        assert!(line.ends_with(
            "; families: 0 native=1 fallback=0 lock=none 2 native=0 fallback=1 lock=host-error"
        ));
        assert_eq!(line, eligibility.line());
    }
}
