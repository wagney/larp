//! State handover between native and fallback command lists (P43, part of N3).

use std::collections::BTreeMap;

use porto_types::{Generation, ResourceId};

/// One subresource of a canonical resource instance. Generation distinguishes reused IDs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Subresource {
    pub resource: ResourceId,
    pub generation: Generation,
    pub index: u32,
}

#[derive(Clone, Copy)]
struct RequiredAndFinal<S> {
    required: S,
    final_state: S,
}

/// A recording's state summary for one host-list part. Start a fresh summary after a cut.
pub struct PartSummary<S> {
    states: BTreeMap<Subresource, RequiredAndFinal<S>>,
}

impl<S> Default for PartSummary<S> {
    fn default() -> Self {
        Self {
            states: BTreeMap::new(),
        }
    }
}

impl<S: Copy> PartSummary<S> {
    /// Keep the first required state and the latest state this use leaves behind.
    /// The recorder remains responsible for transitions within a part.
    pub fn record(&mut self, subresource: Subresource, required: S, final_state: S) {
        self.states
            .entry(subresource)
            .and_modify(|states| states.final_state = final_state)
            .or_insert(RequiredAndFinal {
                required,
                final_state,
            });
    }
}

/// An abstract transition for the caller's prologue before a host-list part.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Transition<S> {
    pub subresource: Subresource,
    pub before: S,
    pub required: S,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnknownState {
    pub subresource: Subresource,
}

/// Known state at submission time. Recording parts does not consult this tracker.
pub struct StateTracker<S> {
    states: BTreeMap<Subresource, S>,
    unknown_state_fallbacks: u64,
}

impl<S> Default for StateTracker<S> {
    fn default() -> Self {
        Self {
            states: BTreeMap::new(),
            unknown_state_fallbacks: 0,
        }
    }
}

impl<S: Copy> StateTracker<S> {
    /// Record an observed state from the caller, or pass `None` when it becomes unknown.
    /// When a resource is destroyed, the caller must pass `None` for each tracked
    /// subresource of that resource instance so retired generations do not accumulate.
    pub fn set_state(&mut self, subresource: Subresource, state: Option<S>) {
        if let Some(state) = state {
            self.states.insert(subresource, state);
        } else {
            self.states.remove(&subresource);
        }
    }

    pub fn state(&self, subresource: Subresource) -> Option<S> {
        self.states.get(&subresource).copied()
    }

    /// Total unknown-state fallbacks recorded since this tracker was created.
    pub fn unknown_state_fallbacks(&self) -> u64 {
        self.unknown_state_fallbacks
    }
}

impl<S: Copy + Eq> StateTracker<S> {
    /// Resolve the ordered parts of one submission against the latest submitted state.
    /// An unknown state refuses the whole submission and counts one fallback.
    pub fn prepare(
        &mut self,
        parts: &[PartSummary<S>],
    ) -> Result<PreparedSubmission<'_, S>, UnknownState> {
        let mut final_states = BTreeMap::new();
        let mut prologues = Vec::with_capacity(parts.len());
        for part in parts {
            let mut prologue = Vec::new();
            for (&subresource, &states) in &part.states {
                let Some(before) = final_states
                    .get(&subresource)
                    .copied()
                    .or_else(|| self.state(subresource))
                else {
                    self.unknown_state_fallbacks = self.unknown_state_fallbacks.saturating_add(1);
                    return Err(UnknownState { subresource });
                };
                if before != states.required {
                    prologue.push(Transition {
                        subresource,
                        before,
                        required: states.required,
                    });
                }
                final_states.insert(subresource, states.final_state);
            }
            prologues.push(prologue);
        }

        Ok(PreparedSubmission {
            tracker: self,
            prologues,
            final_states,
        })
    }
}

/// Prologues in part order and state updates for a successful submission.
/// Dropping this plan leaves the tracker unchanged.
pub struct PreparedSubmission<'a, S> {
    tracker: &'a mut StateTracker<S>,
    prologues: Vec<Vec<Transition<S>>>,
    final_states: BTreeMap<Subresource, S>,
}

impl<S> PreparedSubmission<'_, S> {
    pub fn prologues(&self) -> &[Vec<Transition<S>>] {
        &self.prologues
    }

    /// Apply the final states after the caller has submitted the prepared parts.
    pub fn commit(self) {
        self.tracker.states.extend(self.final_states);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum State {
        Read,
        Write,
        Copy,
    }

    fn subresource(index: u32) -> Subresource {
        Subresource {
            resource: ResourceId(7),
            generation: Generation(1),
            index,
        }
    }

    #[test]
    fn resolves_against_submission_order_instead_of_recording_order() {
        let key = subresource(0);
        let mut first_recording = PartSummary::default();
        first_recording.record(key, State::Read, State::Write);
        let mut second_recording = PartSummary::default();
        second_recording.record(key, State::Write, State::Read);

        let mut tracker = StateTracker::default();
        tracker.set_state(key, Some(State::Read));
        let second = tracker.prepare(&[second_recording]).unwrap();
        assert_eq!(
            second.prologues(),
            &[vec![Transition {
                subresource: key,
                before: State::Read,
                required: State::Write,
            }]]
        );
        second.commit();

        let first = tracker.prepare(&[first_recording]).unwrap();
        assert_eq!(first.prologues(), &[vec![]]);
        first.commit();
        assert_eq!(tracker.state(key), Some(State::Write));
    }

    #[test]
    fn cut_parts_have_separate_prologues_and_use_the_preceding_parts_final_state() {
        let key = subresource(0);
        let mut before_cut = PartSummary::default();
        before_cut.record(key, State::Read, State::Write);
        before_cut.record(key, State::Write, State::Copy);
        let mut after_cut = PartSummary::default();
        after_cut.record(key, State::Write, State::Read);

        let mut tracker = StateTracker::default();
        // The pre-submission state differs from the first part's exit state (Copy).
        tracker.set_state(key, Some(State::Write));
        let plan = tracker
            .prepare(&[before_cut, PartSummary::default(), after_cut])
            .unwrap();
        assert_eq!(
            plan.prologues(),
            &[
                vec![Transition {
                    subresource: key,
                    before: State::Write,
                    required: State::Read
                }],
                vec![],
                vec![Transition {
                    subresource: key,
                    before: State::Copy,
                    required: State::Write
                }],
            ]
        );
        plan.commit();
        assert_eq!(tracker.state(key), Some(State::Read));
    }

    #[test]
    fn an_unknown_generation_falls_back_once_and_leaves_earlier_parts_uncommitted() {
        let known = subresource(0);
        let unknown = Subresource {
            generation: Generation(2),
            ..known
        };
        let mut before_cut = PartSummary::default();
        before_cut.record(known, State::Read, State::Write);
        let mut after_cut = PartSummary::default();
        after_cut.record(unknown, State::Read, State::Write);

        let mut tracker = StateTracker::default();
        tracker.set_state(known, Some(State::Copy));
        assert!(matches!(
            tracker.prepare(&[before_cut, after_cut]),
            Err(UnknownState { subresource }) if subresource == unknown
        ));
        assert_eq!(tracker.unknown_state_fallbacks(), 1);
        assert_eq!(tracker.state(known), Some(State::Copy));
        assert_eq!(tracker.state(unknown), None);
    }

    #[test]
    fn dropping_a_plan_including_an_empty_submission_does_not_change_state() {
        let key = subresource(0);
        let mut part = PartSummary::default();
        part.record(key, State::Write, State::Copy);
        let mut tracker = StateTracker::default();
        tracker.set_state(key, Some(State::Read));

        let plan = tracker.prepare(&[part]).unwrap();
        assert_eq!(plan.prologues()[0].len(), 1);
        drop(plan);
        tracker.prepare(&[]).unwrap().commit();
        assert_eq!(tracker.state(key), Some(State::Read));
        assert_eq!(tracker.unknown_state_fallbacks(), 0);
    }

    const MODEL_KEYS: usize = 8;

    #[derive(Clone, Copy)]
    struct Use {
        key: usize,
        required: State,
        final_state: State,
    }

    struct Random(u64);

    impl Random {
        fn below(&mut self, upper: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % upper as u64) as usize
        }

        fn state(&mut self) -> State {
            [State::Read, State::Write, State::Copy][self.below(3)]
        }
    }

    fn reference_submission(
        parts: &[Vec<Use>],
        mut states: [Option<State>; MODEL_KEYS],
        keys: &[Subresource; MODEL_KEYS],
    ) -> Result<(Vec<Vec<Transition<State>>>, [Option<State>; MODEL_KEYS]), UnknownState> {
        let mut prologues = Vec::new();
        for part in parts {
            let mut prologue = Vec::new();
            // Replay the original event vector without using the production summaries or tracker.
            for (index, (key, state)) in keys.iter().zip(states.iter_mut()).enumerate() {
                if let Some(first) = part.iter().find(|event| event.key == index) {
                    let before = state.ok_or(UnknownState { subresource: *key })?;
                    if before != first.required {
                        prologue.push(Transition {
                            subresource: *key,
                            before,
                            required: first.required,
                        });
                    }
                    let last = part.iter().rev().find(|event| event.key == index).unwrap();
                    *state = Some(last.final_state);
                }
            }
            prologues.push(prologue);
        }
        Ok((prologues, states))
    }

    #[test]
    fn one_hundred_thousand_submissions_match_an_independent_model() {
        let mut rng = Random(0xc499_310e_ba2a_f17d);
        let keys: [Subresource; MODEL_KEYS] = std::array::from_fn(|i| Subresource {
            resource: ResourceId((i / 4) as u64),
            generation: Generation((i / 2 % 2) as u64),
            index: (i % 2) as u32,
        });
        let mut expected_states = [Some(State::Read); MODEL_KEYS];
        let mut tracker = StateTracker::default();
        for key in keys {
            tracker.set_state(key, Some(State::Read));
        }
        let mut expected_fallbacks = 0;

        // Record four lists independently before submitting any of them, then shuffle them.
        for batch in 0..25_000 {
            let mut recordings: [(Vec<PartSummary<State>>, Vec<Vec<Use>>); 4] =
                std::array::from_fn(|_| {
                    let mut summaries = Vec::new();
                    let mut parts = Vec::new();
                    for _ in 0..(1 + rng.below(3)) {
                        let mut summary = PartSummary::default();
                        let mut events = Vec::new();
                        let mut previous = [None; MODEL_KEYS];
                        for _ in 0..rng.below(9) {
                            let index = rng.below(MODEL_KEYS);
                            let required = previous[index].unwrap_or_else(|| rng.state());
                            let final_state = rng.state();
                            summary.record(keys[index], required, final_state);
                            events.push(Use {
                                key: index,
                                required,
                                final_state,
                            });
                            previous[index] = Some(final_state);
                        }
                        summaries.push(summary);
                        parts.push(events);
                    }
                    (summaries, parts)
                });
            for i in (1..recordings.len()).rev() {
                recordings.swap(i, rng.below(i + 1));
            }

            for (step, (summaries, parts)) in recordings.into_iter().enumerate() {
                // Model states observed from emulation between native submissions.
                if rng.below(3) == 0 {
                    let index = rng.below(MODEL_KEYS);
                    let observed = (rng.below(4) != 0).then(|| rng.state());
                    expected_states[index] = observed;
                    tracker.set_state(keys[index], observed);
                }
                match (
                    tracker.prepare(&summaries),
                    reference_submission(&parts, expected_states, &keys),
                ) {
                    (Ok(plan), Ok((prologues, states))) => {
                        assert_eq!(plan.prologues(), prologues, "batch {batch}, step {step}");
                        plan.commit();
                        expected_states = states;
                    }
                    (Err(actual), Err(expected)) => {
                        assert_eq!(actual, expected, "batch {batch}, step {step}");
                        expected_fallbacks += 1;
                    }
                    _ => panic!(
                        "model and tracker disagree on fallback in batch {batch}, step {step}"
                    ),
                }
                assert_eq!(tracker.unknown_state_fallbacks(), expected_fallbacks);
                for (key, expected) in keys.iter().zip(expected_states) {
                    assert_eq!(
                        tracker.state(*key),
                        expected,
                        "batch {batch}, step {step}, {key:?}"
                    );
                }
            }
        }
        assert!(expected_fallbacks > 0);
    }
}
