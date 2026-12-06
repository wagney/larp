//! Fence-keyed retirement for N4 (porto#476).
//!
//! The caller snapshots retirement after descriptor neutralisation. Keep each list
//! incarnation under a distinct ID until it is submitted or aborted. If multiple
//! threads deliver events, serialize all calls on the same queue instance.

use std::collections::{BTreeMap, BTreeSet};

use porto_types::{FenceValue, ListId, QueueId};

/// The lifetime of a reusable or fallback list that can still name a resource.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct PinId(pub u64);

#[derive(Debug, PartialEq, Eq)]
pub enum EventError {
    ListAlreadyActive,
    UnknownList,
    DuplicateSubmission,
    InvalidSignal,
    DeviceLost,
}

struct Retired<T> {
    resource: T,
    horizon: BTreeSet<ListId>,
    required: BTreeMap<QueueId, FenceValue>,
    pins: BTreeSet<PinId>,
}

/// The owner must keep this queue alive until GPU work is quiescent or until
/// device-loss teardown makes dropping the pending resources safe.
pub struct DestructionQueue<T> {
    active: BTreeSet<ListId>,
    signalled: BTreeMap<QueueId, FenceValue>,
    completed: BTreeMap<QueueId, FenceValue>,
    retired: Vec<Retired<T>>,
    device_lost: bool,
}

impl<T> Default for DestructionQueue<T> {
    fn default() -> Self {
        Self {
            active: BTreeSet::new(),
            signalled: BTreeMap::new(),
            completed: BTreeMap::new(),
            retired: Vec::new(),
            device_lost: false,
        }
    }
}

impl<T> DestructionQueue<T> {
    pub fn open_list(&mut self, list: ListId) -> Result<(), EventError> {
        if !self.active.insert(list) {
            return Err(EventError::ListAlreadyActive);
        }
        Ok(())
    }

    /// Closed lists are still in the recording horizon until submission or abort.
    pub fn close_list(&self, list: ListId) -> Result<(), EventError> {
        self.require_active(list)
    }

    fn require_active(&self, list: ListId) -> Result<(), EventError> {
        if !self.active.contains(&list) {
            return Err(EventError::UnknownList);
        }
        Ok(())
    }

    /// Observe a fresh host signal for work outside the transient-list horizon.
    pub fn signal(&mut self, queue: QueueId, value: FenceValue) -> Result<(), EventError> {
        let previous = self.signalled.get(&queue).copied().unwrap_or(FenceValue(0));
        if value.0 == u64::MAX || value <= previous {
            return Err(EventError::InvalidSignal);
        }
        self.signalled.insert(queue, value);
        Ok(())
    }

    /// Publish one fresh fence and remove all lists carried by that host submission.
    /// A rejected batch leaves the active horizon and the last signal unchanged.
    pub fn submit(
        &mut self,
        lists: &[ListId],
        queue: QueueId,
        value: FenceValue,
    ) -> Result<(), EventError> {
        let mut submitted = BTreeSet::new();
        for &list in lists {
            self.require_active(list)?;
            if !submitted.insert(list) {
                return Err(EventError::DuplicateSubmission);
            }
        }
        self.signal(queue, value)?;
        self.active.retain(|list| !submitted.contains(list));
        for entry in &mut self.retired {
            let previous_len = entry.horizon.len();
            entry.horizon.retain(|list| !submitted.contains(list));
            if entry.horizon.len() != previous_len {
                let required = entry.required.entry(queue).or_insert(FenceValue(0));
                *required = (*required).max(value);
            }
        }
        Ok(())
    }

    pub fn abort(&mut self, list: ListId) -> Result<(), EventError> {
        self.require_active(list)?;
        self.active.remove(&list);
        for entry in &mut self.retired {
            entry.horizon.remove(&list);
        }
        Ok(())
    }

    /// Provide pins for all reusable or fallback lists that can still name this resource.
    /// A pin ID represents one live lifetime and can protect multiple retired resources.
    /// The caller must not pass an ID whose pin has already ended.
    pub fn retire(&mut self, resource: T, pins: impl IntoIterator<Item = PinId>) {
        self.retired.push(Retired {
            resource,
            horizon: self.active.clone(),
            required: self.signalled.clone(),
            pins: pins.into_iter().collect(),
        });
    }

    /// End a pin after publishing every submission that could still use it.
    /// Snapshot those signals under the same exclusive borrow as pin removal.
    pub fn release_pin(&mut self, pin: PinId) {
        for entry in &mut self.retired {
            if entry.pins.remove(&pin) {
                for (&queue, &signal) in &self.signalled {
                    let required = entry.required.entry(queue).or_insert(FenceValue(0));
                    *required = (*required).max(signal);
                }
            }
        }
    }

    /// Observe completion. A poll can arrive before its matching signal event.
    pub fn complete(&mut self, queue: QueueId, value: FenceValue) -> Result<(), EventError> {
        self.device_lost |= value.0 == u64::MAX;
        if self.device_lost {
            return Err(EventError::DeviceLost);
        }
        let completed = self.completed.entry(queue).or_insert(FenceValue(0));
        *completed = (*completed).max(value);
        Ok(())
    }

    /// Transfer eligible resources to the caller for destruction off the submission thread.
    pub fn drain_ready(&mut self) -> Vec<T> {
        if self.device_lost {
            return Vec::new();
        }
        self.retired
            .extract_if(.., |entry| {
                entry.horizon.is_empty()
                    && entry.pins.is_empty()
                    && entry.required.iter().all(|(queue, required)| {
                        self.completed.get(queue).copied().unwrap_or(FenceValue(0)) >= *required
                    })
            })
            .map(|entry| entry.resource)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closed_list_remains_pending_and_submission_is_seen_by_later_retirements() {
        let mut queue = DestructionQueue::default();
        queue.open_list(ListId(1)).unwrap();
        queue.retire(10, []);
        queue.close_list(ListId(1)).unwrap();
        assert!(queue.drain_ready().is_empty());
        queue
            .submit(&[ListId(1)], QueueId(2), FenceValue(5))
            .unwrap();
        queue.retire(11, []);
        queue.complete(QueueId(2), FenceValue(4)).unwrap();
        assert!(queue.drain_ready().is_empty());
        queue.complete(QueueId(2), FenceValue(5)).unwrap();
        assert_eq!(queue.drain_ready(), [10, 11]);
    }

    #[test]
    fn abort_removes_the_list_but_a_pin_and_existing_fence_still_hold() {
        let mut queue = DestructionQueue::default();
        queue.signal(QueueId(1), FenceValue(3)).unwrap();
        queue.open_list(ListId(1)).unwrap();
        queue.retire(10, [PinId(7), PinId(8)]);
        queue.abort(ListId(1)).unwrap();
        queue.release_pin(PinId(7));
        queue.complete(QueueId(1), FenceValue(3)).unwrap();
        assert!(queue.drain_ready().is_empty());
        queue.release_pin(PinId(8));
        assert_eq!(queue.drain_ready(), [10]);
        assert!(queue.drain_ready().is_empty());
    }

    #[test]
    fn device_loss_blocks_even_ready_entries() {
        let mut queue = DestructionQueue::default();
        queue.retire(10, []);
        assert_eq!(
            queue.complete(QueueId(9), FenceValue(u64::MAX)),
            Err(EventError::DeviceLost)
        );
        assert_eq!(
            queue.complete(QueueId(9), FenceValue(1)),
            Err(EventError::DeviceLost)
        );
        assert!(queue.drain_ready().is_empty());
    }

    #[test]
    fn invalid_submission_leaves_the_horizon_intact() {
        let mut queue = DestructionQueue::default();
        queue.signal(QueueId(0), FenceValue(5)).unwrap();
        queue.open_list(ListId(1)).unwrap();
        queue.retire(10, []);
        assert_eq!(
            queue.submit(&[ListId(1)], QueueId(0), FenceValue(4)),
            Err(EventError::InvalidSignal)
        );
        queue.complete(QueueId(0), FenceValue(5)).unwrap();
        assert!(queue.drain_ready().is_empty());
        queue.abort(ListId(1)).unwrap();
        assert_eq!(queue.drain_ready(), [10]);
    }

    #[test]
    fn both_queues_must_complete_even_without_open_lists() {
        let mut queue = DestructionQueue::default();
        queue.signal(QueueId(0), FenceValue(4)).unwrap();
        queue.signal(QueueId(1), FenceValue(8)).unwrap();
        queue.retire(10, []);
        queue.complete(QueueId(1), FenceValue(8)).unwrap();
        assert!(queue.drain_ready().is_empty());
        queue.complete(QueueId(0), FenceValue(4)).unwrap();
        assert_eq!(queue.drain_ready(), [10]);
    }

    #[test]
    fn unpin_waits_for_replays_on_every_queue() {
        let mut queue = DestructionQueue::default();
        queue.signal(QueueId(0), FenceValue(1)).unwrap();
        queue.complete(QueueId(0), FenceValue(1)).unwrap();
        queue.retire(10, [PinId(7)]);

        queue.signal(QueueId(0), FenceValue(2)).unwrap();
        queue.signal(QueueId(1), FenceValue(5)).unwrap();
        queue.release_pin(PinId(7));
        assert!(queue.drain_ready().is_empty());

        queue.complete(QueueId(0), FenceValue(2)).unwrap();
        assert!(queue.drain_ready().is_empty());
        queue.complete(QueueId(1), FenceValue(5)).unwrap();
        assert_eq!(queue.drain_ready(), [10]);
        assert!(queue.drain_ready().is_empty());
    }

    #[test]
    fn one_fresh_fence_covers_a_batch_but_cannot_be_reused() {
        let mut queue = DestructionQueue::default();
        let direct = QueueId(0);
        let lists = [ListId(1), ListId(2)];
        for list in lists {
            queue.open_list(list).unwrap();
        }
        queue.retire(10, []);
        assert_eq!(
            queue.submit(&[ListId(1), ListId(1)], direct, FenceValue(1)),
            Err(EventError::DuplicateSubmission)
        );
        assert_eq!(
            queue.submit(&[ListId(1), ListId(99)], direct, FenceValue(1)),
            Err(EventError::UnknownList)
        );
        assert_eq!(
            queue.submit(&lists, direct, FenceValue(0)),
            Err(EventError::InvalidSignal)
        );
        queue.submit(&lists, direct, FenceValue(1)).unwrap();
        assert!(queue.drain_ready().is_empty());
        queue.complete(direct, FenceValue(1)).unwrap();
        assert_eq!(queue.drain_ready(), [10]);

        queue.open_list(ListId(3)).unwrap();
        queue.retire(11, []);
        assert_eq!(
            queue.submit(&[ListId(3)], direct, FenceValue(1)),
            Err(EventError::InvalidSignal)
        );
        assert!(queue.drain_ready().is_empty());
        queue.submit(&[ListId(3)], direct, FenceValue(2)).unwrap();
        queue.complete(direct, FenceValue(2)).unwrap();
        assert_eq!(queue.drain_ready(), [11]);
    }

    #[test]
    fn a_stale_completion_cannot_erase_an_observed_completion() {
        let mut queue = DestructionQueue::default();
        let direct = QueueId(0);
        queue.complete(direct, FenceValue(5)).unwrap();
        queue.complete(direct, FenceValue(2)).unwrap();
        queue.signal(direct, FenceValue(5)).unwrap();
        queue.retire(10, []);
        assert_eq!(queue.drain_ready(), [10]);
    }

    #[test]
    fn seeded_100000_steps_match_the_recorded_event_history() {
        #[derive(Clone, Copy)]
        enum ListState {
            Open,
            Aborted,
            Submitted(usize, u64),
        }

        let mut queue = DestructionQueue::default();
        let mut lists = Vec::new();
        let mut pending = Vec::new();
        let mut signalled = [0; 2];
        let mut completed = [0; 2];
        let mut pins = [None; 4];
        let mut seed = 0xcafef00d_u64;
        let mut active = Vec::new();
        for step in 0..100_000 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let lane = ((seed >> 8) & 1) as usize;
            let pin = ((seed >> 12) & 3) as usize;
            match seed % 10 {
                0 | 1 if active.len() < 8 => {
                    let id = lists.len();
                    lists.push(ListState::Open);
                    active.push(id);
                    queue.open_list(ListId(id as u64)).unwrap();
                }
                2..=5 if !active.is_empty() => {
                    let pos = ((seed >> 16) as usize) % active.len();
                    let list = active.swap_remove(pos);
                    if seed % 10 == 2 {
                        lists[list] = ListState::Aborted;
                        queue.abort(ListId(list as u64)).unwrap();
                    } else {
                        signalled[lane] += 1;
                        lists[list] = ListState::Submitted(lane, signalled[lane]);
                        queue
                            .submit(
                                &[ListId(list as u64)],
                                QueueId(lane as u32),
                                FenceValue(signalled[lane]),
                            )
                            .unwrap();
                    }
                }
                6 => {
                    completed[lane] = signalled[lane];
                    queue
                        .complete(QueueId(lane as u32), FenceValue(completed[lane]))
                        .unwrap();
                }
                7 => {
                    if let Some(id) = pins[pin].take() {
                        for (_, _, required, pinned) in &mut pending {
                            if *pinned == Some(id) {
                                *required = signalled;
                            }
                        }
                        queue.release_pin(PinId(id));
                    }
                }
                8 if pending.len() < 64 => {
                    let pin_id = (seed & 0x10000 != 0).then(|| *pins[pin].get_or_insert(step));
                    pending.push((step, active.clone(), signalled, pin_id));
                    queue.retire(step, pin_id.map(PinId));
                }
                9 => {
                    signalled[lane] += 1;
                    queue
                        .signal(QueueId(lane as u32), FenceValue(signalled[lane]))
                        .unwrap();
                }
                _ => {}
            }
            let mut expected = Vec::new();
            pending.retain(|(id, horizon, required, pin)| {
                let wait = pin.is_some_and(|id| pins.contains(&Some(id)))
                    || required[0] > completed[0]
                    || required[1] > completed[1]
                    || horizon.iter().any(|&list| match lists[list] {
                        ListState::Open => true,
                        ListState::Aborted => false,
                        ListState::Submitted(lane, fence) => completed[lane] < fence,
                    });
                if !wait {
                    expected.push(*id);
                }
                wait
            });
            assert_eq!(queue.drain_ready(), expected, "event {step}");
        }
    }
}
