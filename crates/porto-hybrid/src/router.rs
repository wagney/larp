//! The choice of owner for each command list (piece P11, part of N3; porto#479).
//!
//! The router selects an owner at acquire time. An emergency library handover ends
//! the native recording before starting a separate fallback continuation. A failure that
//! hits the whole session ([`Router::lock_session`], piece P57, porto#568) sends every
//! later list of every family to the fallback.

use porto_types::{ContextId, ListId};

use crate::{
    eligibility::{ContextClass, Eligibility, Failure, FamilyId, ListKind, LockOutcome},
    handover::{Handover, Rebind},
};

/// The backend that records and owns a command list part.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Owner {
    Fallback,
    Native,
}

/// Identity and eligibility inputs for one acquisition, supplied by the caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ListRequest {
    pub context: ContextId,
    pub list: ListId,
    pub class: ContextClass,
    pub kind: ListKind,
    pub family: FamilyId,
}

/// One element of a closed list's submission, in order. Recordings can carry
/// the state summary for their part alongside the caller's command list handle.
#[derive(Debug, PartialEq, Eq)]
pub enum SubmissionStep<P, W> {
    Part { owner: Owner, recording: P },
    Wait(W),
}

/// One acquisition, including the parts sealed by cuts. Pooled IDs may be reused
/// after close. The caller owns the pool and keeps one open list per engine context.
pub struct OpenList<P, W> {
    request: ListRequest,
    owner: Owner,
    steps: Vec<SubmissionStep<P, W>>,
}

impl<P, W> OpenList<P, W> {
    pub fn request(&self) -> ListRequest {
        self.request
    }

    /// The owner of the currently open recording.
    pub fn owner(&self) -> Owner {
        self.owner
    }

    /// Seal the current part before the wait. The next part keeps the same owner.
    pub fn cut_at_wait(&mut self, recording: P, wait: W) -> Option<Rebind> {
        self.seal_part(recording);
        self.steps.push(SubmissionStep::Wait(wait));
        (self.owner == Owner::Native).then_some(Rebind::NativeWait)
    }

    /// Seal the final part. The caller submits the returned steps in order at the
    /// engine's submission boundary, after resolving any native state prologues.
    pub fn close(mut self, recording: P) -> Vec<SubmissionStep<P, W>> {
        self.seal_part(recording);
        self.steps
    }

    fn seal_part(&mut self, recording: P) {
        self.steps.push(SubmissionStep::Part {
            owner: self.owner,
            recording,
        });
    }
}

/// A session's routing and per-context handover history.
#[derive(Default)]
pub struct Router {
    handover: Handover,
    session: Option<Failure>,
}

impl Router {
    /// Lock the whole session on a failure that hits more than one family. Every later
    /// acquisition of every graphics family goes to the fallback until the game closes (see
    /// [`Router::acquire`]); compute is there already. The first cause stays, and there is no
    /// unlock: a later call returns [`LockOutcome::AlreadyLocked`] and counts nothing.
    ///
    /// Lists open now keep their owner. The caller hands each native one over, as for a
    /// library entry, or discards it.
    pub fn lock_session(&mut self, failure: Failure) -> LockOutcome {
        match self.session {
            Some(first) => LockOutcome::AlreadyLocked(first),
            None => {
                self.session = Some(failure);
                LockOutcome::First
            }
        }
    }

    /// The session's first failure, if [`Router::lock_session`] locked it.
    pub fn session_lock(&self) -> Option<Failure> {
        self.session
    }

    /// Query eligibility exactly once for this acquire or re-acquire. A native
    /// verdict lets the routing policy choose the requested owner. The caller
    /// applies and confirms any returned handover before recording the new list.
    ///
    /// Once the session is locked, a graphics request's family is locked with the session's
    /// cause before that query, unless it was locked before. The verdict is then the
    /// fallback: for `Locked` with the family's first cause, or for `PreRecordedList` on a
    /// pre-recorded list, which eligibility checks first. A family nobody declared is declared
    /// by that lock, as [`Eligibility::lock_family`] does: it counts as one more lock, shows on
    /// the line, and its lists count as `Locked`, not `UndeclaredFamily`.
    pub fn acquire<P, W>(
        &mut self,
        eligibility: &mut Eligibility,
        request: ListRequest,
        requested_owner: Owner,
    ) -> (OpenList<P, W>, Option<Rebind>) {
        if request.class == ContextClass::Graphics {
            self.lock_family_for_session(eligibility, request.family);
        }
        let verdict = eligibility.verdict_for_family(request.class, request.kind, request.family);
        let owner = if verdict.is_native() {
            requested_owner
        } else {
            Owner::Fallback
        };
        let rebind = self.handover.begin(request.context, owner);
        let list = OpenList {
            request,
            owner,
            steps: Vec::new(),
        };
        (list, rebind)
    }

    /// Call only after applying `Rebind::Handover` for this list's current owner.
    /// An unconfirmed handover forces rebinding again on the next acquisition,
    /// even when that acquisition requests the same owner.
    pub fn confirm_handover<P, W>(&mut self, list: &OpenList<P, W>) {
        self.handover.confirm(list.request.context, list.owner);
    }

    /// Seal the native prefix before opening a separate fallback continuation
    /// for the library call. The caller applies and confirms the rebind before
    /// recording it. On a seal failure the family stays locked. The caller must
    /// stop recording the library call and recover or discard the native prefix.
    ///
    /// On a list opened before [`Router::lock_session`], the family is locked with the
    /// session's cause first, so that cause stays its first; the entry is still counted.
    pub fn unexpected_library_entry<P, W, E>(
        &mut self,
        eligibility: &mut Eligibility,
        list: &mut OpenList<P, W>,
        seal_native: impl FnOnce() -> Result<P, E>,
    ) -> Result<Option<Rebind>, E> {
        if list.owner == Owner::Fallback {
            return Ok(None);
        }

        self.lock_family_for_session(eligibility, list.request.family);
        eligibility.unexpected_library_entry_for_family(list.request.family);
        self.handover.invalidate(list.request.context);
        list.seal_part(seal_native()?);
        list.owner = Owner::Fallback;
        Ok(Some(Rebind::Handover(Owner::Fallback)))
    }

    /// Once the session is locked, lock `family` with its cause; a family locked before
    /// keeps its own first cause.
    fn lock_family_for_session(&self, eligibility: &mut Eligibility, family: FamilyId) {
        if let Some(failure) = self.session {
            eligibility.lock_family(family, failure);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eligibility::{Capability, Failure, Path, Reason, StateGroup};

    fn graphics(context: u64, list: u64, family: FamilyId) -> ListRequest {
        ListRequest {
            context: ContextId(context),
            list: ListId(list),
            class: ContextClass::Graphics,
            kind: ListKind::Acquired,
            family,
        }
    }

    fn prove_family(eligibility: &mut Eligibility, family: FamilyId) {
        eligibility.declare_family(family);
        for group in StateGroup::ALL {
            assert!(eligibility.prove_for_family(family, Capability::Group(group)));
        }
        for path in Path::ALL {
            assert!(eligibility.prove_for_family(family, Capability::Path(path)));
        }
    }

    fn part(owner: Owner, recording: &str) -> SubmissionStep<&str, u32> {
        SubmissionStep::Part { owner, recording }
    }

    #[test]
    fn one_verdict_per_acquire_and_policy_cannot_override_a_denial() {
        let mut router = Router::default();
        let mut eligibility = Eligibility::new();
        let family = FamilyId::DEFAULT;
        prove_family(&mut eligibility, family);
        let request = graphics(1, 7, family);
        let (list, bind) = router.acquire::<(), ()>(&mut eligibility, request, Owner::Fallback);
        assert_eq!(list.owner(), Owner::Fallback);
        assert_eq!(bind, None);
        list.close(());

        for (request, reason) in [
            (
                ListRequest {
                    class: ContextClass::Compute,
                    ..request
                },
                Reason::ComputeContext,
            ),
            (
                ListRequest {
                    kind: ListKind::PreRecorded,
                    ..request
                },
                Reason::PreRecordedList,
            ),
            (
                ListRequest {
                    family: FamilyId::new(999),
                    ..request
                },
                Reason::UndeclaredFamily,
            ),
        ] {
            let (list, _) = router.acquire::<(), ()>(&mut eligibility, request, Owner::Native);
            assert_eq!(list.owner(), Owner::Fallback);
            assert_eq!(eligibility.reason_count(request.class, reason), 1);
            list.close(());
        }
        assert_eq!(eligibility.native_count(ContextClass::Graphics), 1);
        assert_eq!(eligibility.reason_total(), 3);
        assert_eq!(eligibility.lock_count(), 0);
    }

    #[test]
    fn handover_uses_context_history_even_when_the_same_pooled_id_is_reused() {
        let mut router = Router::default();
        let mut eligibility = Eligibility::new();
        let family = FamilyId::DEFAULT;
        prove_family(&mut eligibility, family);

        for (context, pooled_id, owner, expected) in [
            (1, 10, Owner::Fallback, None),
            (2, 10, Owner::Native, None),
            (1, 11, Owner::Native, Some(Rebind::Handover(Owner::Native))),
            (2, 11, Owner::Native, None),
            (
                1,
                10,
                Owner::Fallback,
                Some(Rebind::Handover(Owner::Fallback)),
            ),
            (2, 10, Owner::Native, None),
        ] {
            let request = graphics(context, pooled_id, family);
            let (list, rebind) = router.acquire::<(), ()>(&mut eligibility, request, owner);
            assert_eq!(list.request(), request);
            assert_eq!(list.owner(), owner);
            assert_eq!(rebind, expected);
            if let Some(rebind) = rebind {
                assert_eq!(rebind.dirty_groups(), &StateGroup::ALL);
                router.confirm_handover(&list);
            }
            list.close(());
        }
    }

    #[test]
    fn an_unconfirmed_handover_requires_rebinding_even_back_to_the_previous_owner() {
        let mut router = Router::default();
        let mut eligibility = Eligibility::new();
        let family = FamilyId::DEFAULT;
        prove_family(&mut eligibility, family);
        let request = graphics(1, 10, family);

        let (fallback, _) = router.acquire::<(), ()>(&mut eligibility, request, Owner::Fallback);
        fallback.close(());
        let (native, rebind) = router.acquire::<(), ()>(&mut eligibility, request, Owner::Native);
        assert_eq!(rebind, Some(Rebind::Handover(Owner::Native)));
        drop(native);

        let (fallback, rebind) =
            router.acquire::<(), ()>(&mut eligibility, request, Owner::Fallback);
        assert_eq!(rebind, Some(Rebind::Handover(Owner::Fallback)));
        router.confirm_handover(&fallback);
        fallback.close(());
        let (fallback, rebind) =
            router.acquire::<(), ()>(&mut eligibility, request, Owner::Fallback);
        assert_eq!(rebind, None);
        fallback.close(());
    }

    #[test]
    fn memory_waits_keep_the_acquired_owner_and_submission_order_after_a_lock() {
        let mut router = Router::default();
        let mut eligibility = Eligibility::new();
        let family = FamilyId::DEFAULT;
        prove_family(&mut eligibility, family);
        let request = graphics(1, 10, family);
        let (mut list, _) = router.acquire(&mut eligibility, request, Owner::Native);

        eligibility.lock_family(family, Failure::HostError);
        let rebind = list.cut_at_wait("before wait 1", 1);
        assert_eq!(rebind, Some(Rebind::NativeWait));
        assert_eq!(rebind.unwrap().dirty_groups(), &StateGroup::ALL);
        assert_eq!(list.cut_at_wait("between waits", 2), rebind);
        assert_eq!(list.owner(), Owner::Native);
        assert_eq!(
            list.close("after wait 2"),
            [
                part(Owner::Native, "before wait 1"),
                SubmissionStep::Wait(1),
                part(Owner::Native, "between waits"),
                SubmissionStep::Wait(2),
                part(Owner::Native, "after wait 2"),
            ]
        );
        assert_eq!(eligibility.family_native_count(family), 1);
        assert_eq!(eligibility.family_fallback_count(family), 0);

        let (mut next, rebind) = router.acquire(&mut eligibility, request, Owner::Native);
        assert_eq!(rebind, Some(Rebind::Handover(Owner::Fallback)));
        router.confirm_handover(&next);
        assert_eq!(next.cut_at_wait("fallback prefix", 3), None);
        assert_eq!(
            next.close("fallback tail"),
            [
                part(Owner::Fallback, "fallback prefix"),
                SubmissionStep::Wait(3),
                part(Owner::Fallback, "fallback tail"),
            ]
        );
        assert_eq!(eligibility.family_fallback_count(family), 1);
    }

    #[test]
    fn unexpected_library_entry_preserves_the_prefix_and_locks_only_the_stored_family() {
        let mut router = Router::default();
        let mut eligibility = Eligibility::new();
        let family = FamilyId::new(42);
        let other_family = FamilyId::DEFAULT;
        prove_family(&mut eligibility, family);
        prove_family(&mut eligibility, other_family);
        let request = graphics(1, 10, family);
        let (mut list, _) = router.acquire(&mut eligibility, request, Owner::Native);
        list.cut_at_wait("native before wait", 1);

        let rebind = router.unexpected_library_entry(&mut eligibility, &mut list, || {
            Ok::<_, ()>("native after wait")
        });
        assert_eq!(rebind, Ok(Some(Rebind::Handover(Owner::Fallback))));
        router.confirm_handover(&list);
        assert_eq!(list.owner(), Owner::Fallback);
        assert_eq!(eligibility.family_lock(family), Some(Failure::LibraryEntry));
        assert_eq!(eligibility.family_lock(other_family), None);
        assert_eq!(eligibility.family_native_count(family), 1);
        assert_eq!(eligibility.family_fallback_count(family), 0);

        let already_fallback =
            router.unexpected_library_entry::<_, _, ()>(&mut eligibility, &mut list, || {
                panic!("a fallback list must keep recording")
            });
        assert_eq!(already_fallback, Ok(None));
        assert_eq!(eligibility.bvh_hits(), 1);
        assert_eq!(
            list.close("library and remainder"),
            [
                part(Owner::Native, "native before wait"),
                SubmissionStep::Wait(1),
                part(Owner::Native, "native after wait"),
                part(Owner::Fallback, "library and remainder"),
            ]
        );

        let (locked, rebind) = router.acquire::<(), ()>(&mut eligibility, request, Owner::Native);
        assert_eq!(locked.owner(), Owner::Fallback);
        assert_eq!(rebind, None);
        locked.close(());
        let other = graphics(2, 10, other_family);
        let (allowed, _) = router.acquire::<(), ()>(&mut eligibility, other, Owner::Native);
        assert_eq!(allowed.owner(), Owner::Native);
        allowed.close(());
    }

    #[test]
    fn failed_prefix_seal_never_opens_a_fallback_continuation() {
        let mut router = Router::default();
        let mut eligibility = Eligibility::new();
        let family = FamilyId::DEFAULT;
        prove_family(&mut eligibility, family);
        let request = graphics(1, 10, family);
        let (mut list, _) = router.acquire(&mut eligibility, request, Owner::Native);
        list.cut_at_wait("earlier part", 1);
        eligibility.lock_family(family, Failure::HostError);

        let result = router.unexpected_library_entry(&mut eligibility, &mut list, || {
            Err("could not seal native prefix")
        });
        assert_eq!(result, Err("could not seal native prefix"));
        assert_eq!(list.owner(), Owner::Native);
        assert_eq!(eligibility.family_lock(family), Some(Failure::HostError));
        assert_eq!(eligibility.bvh_hits(), 1);
        assert_eq!(
            list.close("successfully sealed later"),
            [
                part(Owner::Native, "earlier part"),
                SubmissionStep::Wait(1),
                part(Owner::Native, "successfully sealed later"),
            ]
        );

        let other_family = FamilyId::new(42);
        prove_family(&mut eligibility, other_family);
        let next_request = graphics(1, 10, other_family);
        let (next, rebind) =
            router.acquire::<(), ()>(&mut eligibility, next_request, Owner::Native);
        assert_eq!(next.owner(), Owner::Native);
        assert_eq!(rebind, Some(Rebind::Handover(Owner::Native)));
        router.confirm_handover(&next);
        next.close(());
    }

    /// The default family and two more, each proven, with one native list confirmed on its
    /// own context (1, 2 and 3).
    fn three_native_families(router: &mut Router, eligibility: &mut Eligibility) -> [FamilyId; 3] {
        let families = [FamilyId::DEFAULT, FamilyId::new(7), FamilyId::new(42)];
        for (context, family) in (1..).zip(families) {
            prove_family(eligibility, family);
            let request = graphics(context, 10, family);
            let (list, _) = router.acquire::<(), ()>(eligibility, request, Owner::Native);
            assert_eq!(list.owner(), Owner::Native);
            router.confirm_handover(&list);
            list.close(());
        }
        families
    }

    #[test]
    fn a_session_failure_sends_every_family_and_every_later_list_to_the_fallback() {
        let mut router = Router::default();
        let mut eligibility = Eligibility::new();
        let families = three_native_families(&mut router, &mut eligibility);
        let locked = Reason::Locked(Failure::HostError);

        // Reported while family 7 was recording: the session, not the family.
        assert_eq!(router.lock_session(Failure::HostError), LockOutcome::First);
        assert_eq!(router.session_lock(), Some(Failure::HostError));

        for (context, family) in (1..).zip(families) {
            for (list, expected) in [(11, Some(Rebind::Handover(Owner::Fallback))), (12, None)] {
                let request = graphics(context, list, family);
                let (open, rebind) =
                    router.acquire::<(), ()>(&mut eligibility, request, Owner::Native);
                assert_eq!(open.owner(), Owner::Fallback, "family {}", family.get());
                assert_eq!(rebind, expected, "family {}", family.get());
                if rebind.is_some() {
                    router.confirm_handover(&open);
                }
                open.close(());
            }
            assert_eq!(eligibility.family_lock(family), Some(Failure::HostError));
            assert_eq!(eligibility.family_native_count(family), 1);
            assert_eq!(eligibility.family_fallback_count(family), 2);
        }

        // A family declared and proven after the lock, and one nobody declared.
        let late = FamilyId::new(99);
        prove_family(&mut eligibility, late);
        for family in [late, FamilyId::new(1000)] {
            let request = graphics(4, 10, family);
            let (open, _) = router.acquire::<(), ()>(&mut eligibility, request, Owner::Native);
            assert_eq!(open.owner(), Owner::Fallback, "family {}", family.get());
            router.confirm_handover(&open);
            open.close(());
            assert_eq!(eligibility.family_lock(family), Some(Failure::HostError));
        }

        // Compute stays on its own reason, and its request's family is not touched.
        let compute = ListRequest {
            class: ContextClass::Compute,
            ..graphics(5, 10, FamilyId::new(555))
        };
        let (open, _) = router.acquire::<(), ()>(&mut eligibility, compute, Owner::Native);
        assert_eq!(open.owner(), Owner::Fallback);
        open.close(());
        assert_eq!(eligibility.family_lock(FamilyId::new(555)), None);

        let graphics_class = ContextClass::Graphics;
        assert_eq!(eligibility.native_count(graphics_class), 3);
        assert_eq!(eligibility.reason_count(graphics_class, locked), 8);
        assert_eq!(
            eligibility.reason_count(graphics_class, Reason::UndeclaredFamily),
            0
        );
        assert_eq!(
            eligibility.reason_count(ContextClass::Compute, Reason::ComputeContext),
            1
        );
        assert_eq!(eligibility.reason_total(), 9);
        assert_eq!(eligibility.lock_count(), 5, "one per family, as P44 counts");
    }

    #[test]
    fn a_second_session_failure_keeps_the_first_cause_and_a_family_keeps_its_own() {
        let mut router = Router::default();
        let mut eligibility = Eligibility::new();
        let [default, seven, forty_two] = three_native_families(&mut router, &mut eligibility);
        eligibility.lock_family(forty_two, Failure::LibraryEntry);

        assert_eq!(router.lock_session(Failure::HostError), LockOutcome::First);
        assert_eq!(
            router.lock_session(Failure::UnresolvedResource),
            LockOutcome::AlreadyLocked(Failure::HostError)
        );
        assert_eq!(router.session_lock(), Some(Failure::HostError));

        for (context, family, first) in [
            (1, default, Failure::HostError),
            (2, seven, Failure::HostError),
            (3, forty_two, Failure::LibraryEntry),
        ] {
            let request = graphics(context, 11, family);
            let (open, _) = router.acquire::<(), ()>(&mut eligibility, request, Owner::Native);
            assert_eq!(open.owner(), Owner::Fallback);
            router.confirm_handover(&open);
            open.close(());
            assert_eq!(eligibility.family_lock(family), Some(first));
        }
        for (first, lists) in [(Failure::HostError, 2), (Failure::LibraryEntry, 1)] {
            let reason = Reason::Locked(first);
            assert_eq!(
                eligibility.reason_count(ContextClass::Graphics, reason),
                lists
            );
        }
        assert_eq!(eligibility.lock_count(), 3);
    }

    #[test]
    fn without_a_session_lock_one_family_s_failure_locks_that_family_only() {
        let mut router = Router::default();
        let mut eligibility = Eligibility::new();
        let [default, seven, forty_two] = three_native_families(&mut router, &mut eligibility);
        assert_eq!(
            eligibility.lock_family(seven, Failure::HostError),
            LockOutcome::First
        );
        assert_eq!(router.session_lock(), None);

        for (context, family, owner) in [
            (1, default, Owner::Native),
            (2, seven, Owner::Fallback),
            (3, forty_two, Owner::Native),
        ] {
            let request = graphics(context, 11, family);
            let (open, _) = router.acquire::<(), ()>(&mut eligibility, request, Owner::Native);
            assert_eq!(open.owner(), owner, "family {}", family.get());
            open.close(());
        }
        assert_eq!(eligibility.family_lock(default), None);
        assert_eq!(eligibility.family_lock(forty_two), None);
        assert_eq!(eligibility.lock_count(), 1);
    }

    #[test]
    fn a_library_entry_after_the_session_lock_keeps_the_session_s_cause() {
        let mut router = Router::default();
        let mut eligibility = Eligibility::new();
        let [_, seven, forty_two] = three_native_families(&mut router, &mut eligibility);
        let (mut open, rebind) =
            router.acquire(&mut eligibility, graphics(2, 11, seven), Owner::Native);
        assert_eq!((open.owner(), rebind), (Owner::Native, None));

        assert_eq!(router.lock_session(Failure::HostError), LockOutcome::First);
        // Eligibility hears of the session per family, at the router's next call for it.
        assert_eq!(eligibility.family_lock(seven), None);
        let rebind = router.unexpected_library_entry(&mut eligibility, &mut open, || {
            Ok::<_, ()>("native before the library")
        });
        assert_eq!(rebind, Ok(Some(Rebind::Handover(Owner::Fallback))));
        router.confirm_handover(&open);
        assert_eq!(eligibility.family_lock(seven), Some(Failure::HostError));
        assert_eq!(eligibility.bvh_hits(), 1);
        assert_eq!(eligibility.lock_count(), 1);
        assert_eq!(
            open.close("library and the rest"),
            [
                part(Owner::Native, "native before the library"),
                part(Owner::Fallback, "library and the rest"),
            ]
        );

        // A pre-recorded list keeps its own reason, its family locked all the same.
        let pre_recorded = ListRequest {
            kind: ListKind::PreRecorded,
            ..graphics(3, 11, forty_two)
        };
        let (open, _) = router.acquire::<(), ()>(&mut eligibility, pre_recorded, Owner::Native);
        assert_eq!(open.owner(), Owner::Fallback);
        open.close(());
        let graphics_class = ContextClass::Graphics;
        assert_eq!(
            eligibility.reason_count(graphics_class, Reason::PreRecordedList),
            1
        );
        assert_eq!(
            eligibility.reason_count(graphics_class, Reason::Locked(Failure::HostError)),
            0
        );
        assert_eq!(eligibility.family_lock(forty_two), Some(Failure::HostError));
    }
}
